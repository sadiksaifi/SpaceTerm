//! The client's bounded connected intent, separate from the transport's durable Original Operation.
use super::core_workspaces::{
    CloseKeyboard, SubmittedClose, WorkspaceAcceptance, WorkspaceCloseIntent,
    WorkspaceRefusalReason,
};
use crate::terminal::core_session::restart::RECONNECT_LIMIT;
use crate::terminal::workspace_client::WorkspaceSnapshot;
use spaceterm_core::hierarchy::{
    CloseConfirmation, CloseTarget, Id, Inventory, Mutation, Outcome, Pane, PaneDestination,
    RetainedOutcome, Side, Tab, TabPosition, Workspace,
};
use std::collections::{BTreeMap, VecDeque};
use std::time::Instant;

const CAPACITY: usize = 32;
type Reply = async_channel::Sender<Result<RetainedOutcome, WorkspaceRefusalReason>>;
/// Where a surface that presents its own answer learns that answer's sequence.
type Owner = std::rc::Weak<std::cell::Cell<Option<u64>>>;

struct Edit {
    mutation: Mutation,
    close: Option<SubmittedClose>,
    creation: Option<Creation>,
    /// Whether the interaction that submitted this edit presented its result at once, so its
    /// answer opens nothing again.
    presented: bool,
    dispatched: bool,
    projected: bool,
    reply: Option<Reply>,
    owner: Option<Owner>,
    /// Whether this edit was admitted only to go to the server at once, never to wait out a
    /// lost connection or a Core restart before the server admits it.
    live: bool,
}

impl Edit {
    fn is_batch_close(&self) -> bool {
        self.owner.is_some() && matches!(self.mutation, Mutation::Close { .. })
    }

    /// Whether the surface that owns this edit presents its refusal itself.
    fn owner_presents(&self) -> bool {
        self.is_batch_close() || self.live
    }

    /// Whether this edit waits for a restarting Core to reconnect before the Core admits it.
    fn waits_for_restart(&self) -> bool {
        !self.owner_presents()
    }

    /// Returns whether the window still owes a disconnect notice for this edit.
    fn reject_disconnected(&self) -> bool {
        let delivered = self
            .reply
            .as_ref()
            .is_some_and(|reply| reply.try_send(Err(WorkspaceRefusalReason::Offline)).is_ok());
        !delivered || !self.owner_presents()
    }
}

/// The identities this client invented for what one edit creates, until the server answers
/// with its own. A moved Pane keeps its identity, so its move creates only a Tab.
#[derive(Clone, Copy)]
struct Creation {
    workspace: Option<Id>,
    tab: Option<Id>,
    pane: Option<Id>,
}

impl Creation {
    fn ids(self) -> impl Iterator<Item = Id> {
        self.workspace.into_iter().chain(self.tab).chain(self.pane)
    }

    /// What the creation presents: its Workspace, else its Tab, else its Pane.
    fn target(self) -> Option<Id> {
        self.workspace.or(self.tab).or(self.pane)
    }
}

pub(super) struct Completion {
    pub outcome: RetainedOutcome,
    pub inventory: Option<Inventory>,
    pub optimistic: bool,
    pub close: Option<SubmittedClose>,
}

#[derive(Default)]
pub(super) struct PendingEdits {
    edits: VecDeque<Edit>,
    completed: VecDeque<Completion>,
    close_intents: VecDeque<WorkspaceCloseIntent>,
    /// Delivered outcomes keep admission capacity while their rejected drafts await review.
    unread_conflicts: usize,
    presentations: VecDeque<WorkspaceAcceptance>,
    aliases: BTreeMap<Id, Id>,
    /// Pane aliases one holder no longer needs. Another Tab can hold the same Pane while a move
    /// is pending, so they retire only once every Tab has translated its identities.
    retiring: Vec<Id>,
    observed: Option<u64>,
    pub disconnected: bool,
    waiting_for_restart: bool,
    /// When the intents retained for a Core restart stop waiting, counted from the moment the
    /// wait began. It stays while the restart facts last, so an expired wait does not start again.
    restart_deadline: Option<Instant>,
}

impl PendingEdits {
    /// Follows a Core restart at `now`. Intents wait for the reconnect until
    /// [`RECONNECT_LIMIT`] after the wait began, and are refused once it passes, even when fresh
    /// facts no longer report the restart. Returns the deadline while intents wait.
    pub fn follow_restart(&mut self, restarting: bool, now: Instant) -> Option<Instant> {
        let expired = self
            .restart_deadline
            .is_some_and(|deadline| now >= deadline);
        if expired && self.waiting_for_restart {
            self.waiting_for_restart = false;
            self.disconnect();
        }
        if !restarting {
            self.restart_deadline = None;
            self.waiting_for_restart = false;
            return None;
        }
        let deadline = *self.restart_deadline.get_or_insert(now + RECONNECT_LIMIT);
        self.waiting_for_restart = !expired;
        self.waiting_for_restart.then_some(deadline)
    }

    pub fn full(&self) -> bool {
        self.edits.len() + self.completed.len() + self.close_intents.len() + self.unread_conflicts
            >= CAPACITY
    }
    pub fn has_pending(&self) -> bool {
        !self.edits.is_empty()
    }

    pub fn retain_conflict(&mut self) {
        self.unread_conflicts += 1;
    }

    pub fn release_conflicts(&mut self, count: usize) {
        self.unread_conflicts -= count;
    }

    pub fn push(
        &mut self,
        mutation: Mutation,
        reply: Option<Reply>,
        owner: Option<Owner>,
        close: Option<SubmittedClose>,
    ) -> Result<(), WorkspaceRefusalReason> {
        self.admit(mutation, reply, owner, close, false)
    }

    /// Admits an edit that goes to the server now or not at all: only while nothing waits ahead
    /// of it. The caller dispatches it at once and withdraws it with [`Self::withdraw_live`] if
    /// it could not. Once dispatched, a lost connection before the server admits it refuses it
    /// rather than keeping it for a reconnect.
    pub fn push_live(
        &mut self,
        mutation: Mutation,
        reply: Reply,
        owner: Owner,
    ) -> Result<(), WorkspaceRefusalReason> {
        if !self.edits.is_empty() {
            return Err(WorkspaceRefusalReason::Pending);
        }
        self.admit(mutation, Some(reply), Some(owner), None, true)
    }

    /// Withdraws the live edit [`Self::push_live`] admitted when it could not be dispatched at
    /// once. Returns whether one was withdrawn.
    pub fn withdraw_live(&mut self) -> bool {
        let undispatched = self
            .edits
            .back()
            .is_some_and(|edit| edit.live && !edit.dispatched);
        if undispatched {
            self.edits.pop_back();
        }
        undispatched
    }

    fn admit(
        &mut self,
        mut mutation: Mutation,
        reply: Option<Reply>,
        owner: Option<Owner>,
        close: Option<SubmittedClose>,
        live: bool,
    ) -> Result<(), WorkspaceRefusalReason> {
        if self.full() {
            return Err(WorkspaceRefusalReason::Pending);
        }
        // Observation can resolve a dependency before this edit arrives. Own its canonical
        // identity now, before binding retires the view's alias while acknowledgement waits.
        remap(&mut mutation, |id| self.canonical(id));
        let new_id = || -> Result<Id, WorkspaceRefusalReason> {
            let mut id = [0; 32];
            getrandom::fill(&mut id).map_err(|_| WorkspaceRefusalReason::Value)?;
            Ok(id)
        };
        let creation = match &mutation {
            Mutation::CreateWorkspace { .. } => Some(Creation {
                workspace: Some(new_id()?),
                tab: Some(new_id()?),
                pane: Some(new_id()?),
            }),
            Mutation::CreateTab { .. } => Some(Creation {
                workspace: None,
                tab: Some(new_id()?),
                pane: Some(new_id()?),
            }),
            Mutation::SplitPane { .. } => Some(Creation {
                workspace: None,
                tab: None,
                pane: Some(new_id()?),
            }),
            Mutation::MovePane { destination, .. } if destination.creates_tab() => Some(Creation {
                workspace: None,
                tab: Some(new_id()?),
                pane: None,
            }),
            _ => None,
        };
        if let Some(target) = creation.and_then(Creation::target) {
            self.presentations.push_back(WorkspaceAcceptance {
                mutation: mutation.clone(),
                target,
            });
        }
        let presented = creation.is_some()
            || matches!(
                mutation,
                Mutation::MovePane { .. } | Mutation::MergeTab { .. } | Mutation::ReorderTab { .. }
            );
        self.edits.push_back(Edit {
            mutation,
            close,
            creation,
            presented,
            dispatched: false,
            projected: false,
            reply,
            owner,
            live,
        });
        Ok(())
    }

    pub fn canonical(&self, mut id: Id) -> Id {
        // Dependencies are rewritten at settlement. The bound also prevents malformed alias cycles.
        for _ in 0..CAPACITY * 3 {
            let Some(next) = self.aliases.get(&id) else {
                break;
            };
            id = *next;
        }
        id
    }

    pub fn provisional(&self, id: Id) -> bool {
        self.edits
            .iter()
            .filter_map(|edit| edit.creation)
            .any(|ids| ids.ids().any(|created| created == id))
    }

    /// Retains an unapproved close while its Core restarts or its target depends on creation.
    pub fn defer_close(
        &mut self,
        intent: WorkspaceCloseIntent,
    ) -> Result<bool, WorkspaceRefusalReason> {
        if self.edits.iter().any(|edit| {
            matches!(&edit.mutation, Mutation::Close { target, .. } if *target == intent.core)
        }) {
            return Ok(true);
        }
        if !self.waiting_for_restart
            && !close_references(intent.core)
                .iter()
                .any(|id| self.provisional(*id))
        {
            return Ok(false);
        }
        self.queue_close(intent)?;
        Ok(true)
    }

    /// Keeps a shortcut behind the direct close whose target still holds the view.
    pub fn repeat_close(&mut self, target: CloseTarget) -> Result<bool, WorkspaceRefusalReason> {
        let Some(close) = self.edits.iter_mut().find_map(|edit| {
            let Mutation::Close {
                target: pending, ..
            } = &edit.mutation
            else {
                return None;
            };
            if *pending != target || optimistic_close(&edit.mutation).is_some() {
                return None;
            }
            edit.close.as_mut()
        }) else {
            return Ok(false);
        };
        if close.repeats == CAPACITY {
            return Err(WorkspaceRefusalReason::Pending);
        }
        close.repeats += 1;
        Ok(true)
    }

    /// Retains a close that must capture fresh confirmation after reconnecting.
    pub fn queue_close(
        &mut self,
        intent: WorkspaceCloseIntent,
    ) -> Result<(), WorkspaceRefusalReason> {
        if let Some(pending) = self
            .close_intents
            .iter_mut()
            .find(|pending| pending.core == intent.core)
        {
            // A Review of a queued close keeps asking when the close resumes. The first
            // request that knew where the keyboard was keeps its answer.
            pending.review |= intent.review;
            if pending.keyboard == CloseKeyboard::Unknown {
                pending.keyboard = intent.keyboard;
            }
            return Ok(());
        }
        if self.full() {
            return Err(WorkspaceRefusalReason::Pending);
        }
        self.close_intents.push_back(intent);
        Ok(())
    }

    /// Takes the queued close of exactly `core` and `local`, unless it still waits for a
    /// creation it names.
    pub fn take_close_intent_for(
        &mut self,
        core: CloseTarget,
        local: crate::close_confirmation::CloseTarget,
    ) -> Option<WorkspaceCloseIntent> {
        let index = self
            .close_intents
            .iter()
            .position(|intent| intent.core == core && intent.local == local)?;
        if close_references(core)
            .iter()
            .any(|id| self.provisional(*id))
        {
            return None;
        }
        self.close_intents.remove(index)
    }

    pub fn take_close_intent(&mut self) -> Option<WorkspaceCloseIntent> {
        let intent = self.close_intents.front()?;
        if close_references(intent.core)
            .iter()
            .any(|id| self.provisional(*id))
        {
            return None;
        }
        self.close_intents.pop_front()
    }

    pub fn closing_workspace(&self, workspace: Id, inventory: Option<&Inventory>) -> bool {
        let Some(inventory) =
            inventory.filter(|inventory| inventory.workspaces.iter().any(|w| w.id == workspace))
        else {
            return self
                .edits
                .iter()
                .any(|edit| closes_workspace(&edit.mutation, workspace));
        };
        // Separate approvals can hide every Tab without any one approval authorizing the
        // Workspace's removal. Parking follows that combined presentation, never broader consent.
        let mut projected = inventory.clone();
        for edit in &self.edits {
            project(&mut projected, &edit.mutation, edit.creation);
        }
        !projected.workspaces.iter().any(|w| w.id == workspace)
    }

    /// Whether a pending move or merge takes `pane` out of `tab`.
    pub fn moving(&self, tab: Id, pane: Id) -> bool {
        self.edits.iter().any(|edit| match &edit.mutation {
            Mutation::MovePane {
                tab: from,
                pane: moved,
                ..
            } => self.canonical(*from) == tab && self.canonical(*moved) == pane,
            Mutation::MergeTab { tab: from, .. } => self.canonical(*from) == tab,
            _ => false,
        })
    }

    /// Whether a pending merge moves every Pane of `tab` into another Tab.
    pub fn merging(&self, tab: Id) -> bool {
        self.edits.iter().any(|edit| {
            matches!(&edit.mutation, Mutation::MergeTab { tab: from, .. } if self.canonical(*from) == tab)
        })
    }

    pub fn closing(&self, pane: Id) -> bool {
        self.edits
            .iter()
            .filter_map(|edit| optimistic_close(&edit.mutation))
            .any(|confirmation| confirmation.panes.iter().any(|p| p.id == pane))
    }

    pub fn next_dispatch(&self) -> Option<Mutation> {
        let edit = self.edits.front().filter(|edit| !edit.dispatched)?;
        if edit
            .close
            .as_ref()
            .is_some_and(|close| close.submitting_lines.iter().any(|line| !line.is_closed()))
        {
            return None;
        }
        // A provisional dependency never crosses the transport boundary.
        let mut mutation = edit.mutation.clone();
        remap(&mut mutation, |id| self.canonical(id));
        (!references(&mutation).iter().any(|id| self.provisional(*id))).then_some(mutation)
    }

    pub fn dispatched(&mut self, mutation: Mutation) {
        if let Some(edit) = self.edits.front_mut() {
            edit.dispatched = true;
            edit.mutation = mutation;
        }
    }

    /// Settles the dispatched edit an answer belongs to. Returns the sequences of answers a live
    /// owner presents itself.
    pub fn observe(&mut self, snapshot: &WorkspaceSnapshot) -> Vec<u64> {
        let mut owned = Vec::new();
        if let Some(outcome) = snapshot
            .outcome
            .as_ref()
            .filter(|outcome| self.observed != Some(outcome.sequence))
        {
            // The worker may publish a validated committed outcome before its acknowledgement
            // finishes. Membership can settle now; dispatch still waits for transport availability.
            let ours = self
                .edits
                .front()
                .is_some_and(|edit| edit.dispatched && edit.mutation == outcome.mutation);
            if ours && !matches!(outcome.outcome, Outcome::Pending) {
                self.observed = Some(outcome.sequence);
                let mut edit = self.edits.pop_front().expect("matched the front operation");
                let awaited = edit.reply.is_some();
                if let Some(owner) = edit.owner.take().and_then(|owner| owner.upgrade()) {
                    owner.set(Some(outcome.sequence));
                    owned.push(outcome.sequence);
                }
                if let Some(reply) = edit.reply.take() {
                    let _ = reply.try_send(Ok(outcome.clone()));
                }
                if let (Some(ids), Outcome::Accepted { target }, Some(inventory)) =
                    (edit.creation, &outcome.outcome, &snapshot.inventory)
                {
                    self.resolve(ids, *target, inventory);
                    if !edit.projected {
                        for id in ids.ids() {
                            self.aliases.remove(&id);
                        }
                    }
                } else if let Some(ids) = edit.creation {
                    self.reject_dependencies(ids);
                }
                // Accepted batch closes still tell the Workspace Window whose removal this is,
                // and New Worktree's accepted Workspace is attached and opened like any other
                // creation. Other awaited answers have their own surface.
                let accepted = matches!(outcome.outcome, Outcome::Accepted { .. });
                let accepted_close = accepted && matches!(edit.mutation, Mutation::Close { .. });
                let accepted_worktree = accepted
                    && matches!(
                        edit.mutation,
                        Mutation::Worktree(spaceterm_core::worktree::Operation::Create { .. })
                    );
                if !awaited || edit.creation.is_some() || accepted_close || accepted_worktree {
                    self.completed.push_back(Completion {
                        outcome: outcome.clone(),
                        inventory: snapshot.inventory.clone(),
                        optimistic: edit.presented,
                        close: edit.close,
                    });
                }
            }
        }
        if let Some(rejected) = &snapshot.rejected
            && self
                .edits
                .front()
                .is_some_and(|edit| edit.dispatched && &edit.mutation == rejected)
        {
            if self.waiting_for_restart && self.edits.front().is_some_and(Edit::waits_for_restart) {
                self.edits
                    .front_mut()
                    .expect("matched rejected operation")
                    .dispatched = false;
            } else {
                let edit = self.edits.pop_front().expect("matched rejected operation");
                self.disconnected |= edit.reject_disconnected();
                if let Some(ids) = edit.creation {
                    self.reject_dependencies(ids);
                }
            }
        }
        if !snapshot.connected {
            self.disconnect();
        }
        owned
    }

    fn resolve(&mut self, ids: Creation, target: Id, inventory: &Inventory) {
        if let Some(workspace) = ids.workspace {
            if let Some(authority) = inventory.workspaces.iter().find(|w| w.id == target) {
                self.aliases.insert(workspace, target);
                if let Some(tab) = authority.tabs.iter().find(|t| t.id == authority.root_tab) {
                    if let Some(id) = ids.tab {
                        self.aliases.insert(id, tab.id);
                    }
                    if let Some(id) = ids.pane {
                        self.aliases.insert(id, tab.root_pane);
                    }
                }
            }
        } else if let Some(tab) = ids.tab {
            if let Some(authority) = inventory
                .workspaces
                .iter()
                .flat_map(|w| &w.tabs)
                .find(|t| t.id == target)
            {
                self.aliases.insert(tab, target);
                if let Some(id) = ids.pane {
                    self.aliases.insert(id, authority.root_pane);
                }
            }
        } else if let Some(id) = ids.pane {
            self.aliases.insert(id, target);
        }
        let aliases = &self.aliases;
        for edit in &mut self.edits {
            remap(&mut edit.mutation, |id| {
                aliases.get(&id).copied().unwrap_or(id)
            });
        }
        // Only an unapproved intent follows creation identities. Approved Close mutations
        // remain immutable, including the Sessions and control grants they name.
        for intent in &mut self.close_intents {
            let id = |id| aliases.get(&id).copied().unwrap_or(id);
            intent.core = match intent.core {
                CloseTarget::Pane {
                    workspace,
                    tab,
                    pane,
                } => CloseTarget::Pane {
                    workspace: id(workspace),
                    tab: id(tab),
                    pane: id(pane),
                },
                CloseTarget::Tab { workspace, tab } => CloseTarget::Tab {
                    workspace: id(workspace),
                    tab: id(tab),
                },
                CloseTarget::KillWorkspace { workspace } => CloseTarget::KillWorkspace {
                    workspace: id(workspace),
                },
            };
        }
        for presentation in &mut self.presentations {
            remap(&mut presentation.mutation, |id| {
                aliases.get(&id).copied().unwrap_or(id)
            });
            presentation.target = aliases
                .get(&presentation.target)
                .copied()
                .unwrap_or(presentation.target);
        }
    }

    fn reject_dependencies(&mut self, ids: Creation) {
        let mut rejected: Vec<Id> = ids.ids().collect();
        // Every dependency points backwards in this FIFO, so one pass rejects the transitive chain.
        self.edits.retain(|edit| {
            if references(&edit.mutation)
                .iter()
                .any(|id| rejected.contains(id))
            {
                if let Some(reply) = &edit.reply {
                    let _ = reply.try_send(Err(WorkspaceRefusalReason::Value));
                }
                if let Some(ids) = edit.creation {
                    rejected.extend(ids.ids());
                }
                false
            } else {
                true
            }
        });
        self.close_intents.retain(|intent| {
            !close_references(intent.core)
                .iter()
                .any(|id| rejected.contains(id))
        });
        self.presentations
            .retain(|event| !rejected.contains(&event.target));
    }

    pub fn disconnect(&mut self) {
        let before = self.edits.len();
        let had_close_intents = !self.waiting_for_restart && !self.close_intents.is_empty();
        if had_close_intents {
            self.close_intents.clear();
        }
        let mut needs_notice = had_close_intents;
        self.edits.retain(|edit| {
            if edit.dispatched || (self.waiting_for_restart && edit.waits_for_restart()) {
                return true;
            }
            needs_notice |= edit.reject_disconnected();
            false
        });
        if self.edits.len() != before || had_close_intents {
            self.presentations.retain(|event| {
                self.edits
                    .iter()
                    .filter_map(|e| e.creation)
                    .any(|ids| ids.target() == Some(event.target))
            });
            self.disconnected |= needs_notice;
        }
    }

    pub fn take_completions(&mut self) -> Vec<Completion> {
        self.completed.drain(..).collect()
    }
    pub fn take_presentation(&mut self) -> Option<WorkspaceAcceptance> {
        let latest = self.presentations.pop_back();
        if let Some(event) = &latest {
            for edit in &mut self.edits {
                if edit
                    .creation
                    .is_some_and(|ids| ids.target() == Some(event.target))
                {
                    edit.projected = true;
                }
            }
        }
        self.presentations.clear();
        latest
    }
    pub fn forget_alias(&mut self, id: Id) {
        self.aliases.remove(&id);
    }

    /// Retires `id` with the next [`Self::retire_deferred_aliases`].
    pub fn defer_alias_retirement(&mut self, id: Id) {
        self.retiring.push(id);
    }

    pub fn retire_deferred_aliases(&mut self) {
        for id in std::mem::take(&mut self.retiring) {
            self.aliases.remove(&id);
        }
    }

    pub fn project(&mut self, mut inventory: Inventory) -> Inventory {
        for edit in &mut self.edits {
            edit.projected = true;
            project(&mut inventory, &edit.mutation, edit.creation);
        }
        inventory
    }
}

fn close_references(target: CloseTarget) -> Vec<Id> {
    match target {
        CloseTarget::Pane {
            workspace,
            tab,
            pane,
        } => vec![workspace, tab, pane],
        CloseTarget::Tab { workspace, tab } => vec![workspace, tab],
        CloseTarget::KillWorkspace { workspace } => vec![workspace],
    }
}

/// The Tab a relative position names.
const fn anchor(position: TabPosition) -> Option<Id> {
    match position {
        TabPosition::Before(anchor) | TabPosition::After(anchor) => Some(anchor),
        TabPosition::Index(_) => None,
    }
}

fn references(mutation: &Mutation) -> Vec<Id> {
    match mutation {
        Mutation::CreateWorkspace { .. } => vec![],
        Mutation::CreateTab {
            workspace,
            source,
            position,
            ..
        } => std::iter::once(*workspace)
            .chain(*source)
            .chain(position.and_then(anchor))
            .collect(),
        Mutation::SplitPane {
            workspace,
            tab,
            source,
            ..
        } => vec![*workspace, *tab, *source],
        Mutation::MovePane {
            workspace,
            tab,
            pane,
            destination,
        } => {
            let mut ids = vec![*workspace, *tab, *pane];
            match destination {
                PaneDestination::NewTab => {}
                PaneDestination::NewTabBefore(tab) => ids.push(*tab),
                PaneDestination::Beside { tab, pane, .. } => ids.extend([*tab, *pane]),
            }
            ids
        }
        Mutation::ReorderTab {
            workspace,
            tab,
            position,
        } => {
            let mut ids = vec![*workspace, *tab];
            ids.extend(anchor(*position));
            ids
        }
        Mutation::MergeTab {
            workspace,
            tab,
            into,
            beside,
            ..
        } => vec![*workspace, *tab, *into, *beside],
        Mutation::RenameWorkspace { workspace, .. }
        | Mutation::PinWorkspace { workspace, .. }
        | Mutation::SetWorkspaceGroup { workspace, .. } => vec![*workspace],
        // Close approvals and operations with external effects are never retargeted.
        _ => vec![],
    }
}

fn remap(mutation: &mut Mutation, id: impl Fn(Id) -> Id) {
    match mutation {
        Mutation::CreateTab {
            workspace,
            source,
            position,
            ..
        } => {
            *workspace = id(*workspace);
            if let Some(source) = source {
                *source = id(*source);
            }
            if let Some(TabPosition::Before(anchor) | TabPosition::After(anchor)) = position {
                *anchor = id(*anchor);
            }
        }
        Mutation::SplitPane {
            workspace,
            tab,
            source,
            ..
        } => {
            *workspace = id(*workspace);
            *tab = id(*tab);
            *source = id(*source);
        }
        Mutation::MovePane {
            workspace,
            tab,
            pane,
            destination,
        } => {
            *workspace = id(*workspace);
            *tab = id(*tab);
            *pane = id(*pane);
            match destination {
                PaneDestination::NewTab => {}
                PaneDestination::NewTabBefore(tab) => *tab = id(*tab),
                PaneDestination::Beside { tab, pane, .. } => {
                    *tab = id(*tab);
                    *pane = id(*pane);
                }
            }
        }
        Mutation::ReorderTab {
            workspace,
            tab,
            position,
        } => {
            *workspace = id(*workspace);
            *tab = id(*tab);
            if let TabPosition::Before(anchor) | TabPosition::After(anchor) = position {
                *anchor = id(*anchor);
            }
        }
        Mutation::MergeTab {
            workspace,
            tab,
            into,
            beside,
            ..
        } => {
            *workspace = id(*workspace);
            *tab = id(*tab);
            *into = id(*into);
            *beside = id(*beside);
        }
        Mutation::RenameWorkspace { workspace, .. }
        | Mutation::PinWorkspace { workspace, .. }
        | Mutation::SetWorkspaceGroup { workspace, .. } => *workspace = id(*workspace),
        _ => {}
    }
}

fn new_pane(id: Id, source: Option<Id>, side: Side, directory: std::path::PathBuf) -> Pane {
    Pane {
        id,
        source,
        side,
        starting_directory: directory,
        current_directory: None,
        repository_directory: None,
        presentation: None,
        observers: Default::default(),
        activity: None,
        confirmed_directory: None,
        creator: None,
    }
}

/// Where SpaceTerm Core starts a Pane created from `source`, as far as this client can tell before
/// Core answers: the Pinned Directory, otherwise the directory Core confirmed for the source
/// Pane, otherwise its Starting Directory. A directory the source Pane's shell only reported
/// starts nothing.
fn launch_directory(workspace: &Workspace, source: Option<&Pane>) -> std::path::PathBuf {
    workspace
        .pinned_directory
        .as_deref()
        .or_else(|| {
            source.map(|pane| {
                pane.confirmed_directory
                    .as_deref()
                    .unwrap_or(&pane.starting_directory)
            })
        })
        .map(std::path::Path::to_owned)
        .unwrap_or_default()
}

/// The home of the Machine that published `inventory`, which any of its Panes' Terminal Metadata
/// names, and where SpaceTerm Core starts an unpinned Workspace.
fn machine_home(inventory: &Inventory) -> Option<std::path::PathBuf> {
    inventory
        .workspaces
        .iter()
        .flat_map(|workspace| &workspace.tabs)
        .flat_map(|tab| &tab.panes)
        .find_map(|pane| pane.presentation.as_ref()?.home.as_deref())
        .filter(|home| !home.is_empty())
        .map(Into::into)
}

fn project(inventory: &mut Inventory, mutation: &Mutation, creation: Option<Creation>) {
    if let Mutation::CreateWorkspace {
        name,
        directory,
        group,
        ..
    } = mutation
    {
        if let Some(ids) = creation {
            let tab = ids.tab.expect("a Workspace projection has a Tab");
            let pane = ids.pane.expect("a Workspace projection has a Pane");
            inventory.workspaces.push(Workspace {
                id: ids
                    .workspace
                    .expect("a Workspace projection has an identity"),
                name: if name.trim().is_empty() {
                    "Workspace".into()
                } else {
                    name.clone()
                },
                name_version: 0,
                group: group.clone(),
                group_version: 0,
                split_from: None,
                pin_version: 0,
                pinned_directory: directory.clone(),
                root_tab: tab,
                tabs: vec![Tab {
                    id: tab,
                    root_pane: pane,
                    panes: vec![new_pane(
                        pane,
                        None,
                        Side::Right,
                        // An unpinned Workspace starts in the Machine's home.
                        directory
                            .clone()
                            .or_else(|| machine_home(inventory))
                            .unwrap_or_default(),
                    )],
                }],
            });
        }
        return;
    }
    if let Some(confirmation) = optimistic_close(mutation) {
        // Hide only the exact approved Panes. A later publication never broadens consent.
        for workspace in &mut inventory.workspaces {
            for tab in &mut workspace.tabs {
                tab.panes
                    .retain(|pane| !confirmation.panes.iter().any(|p| p.id == pane.id));
                if !tab.panes.iter().any(|p| p.id == tab.root_pane)
                    && let Some(first) = tab.panes.first()
                {
                    tab.root_pane = first.id;
                }
            }
            workspace.tabs.retain(|tab| !tab.panes.is_empty());
            if !workspace.tabs.iter().any(|t| t.id == workspace.root_tab)
                && let Some(first) = workspace.tabs.first()
            {
                workspace.root_tab = first.id;
            }
        }
        inventory
            .workspaces
            .retain(|workspace| !workspace.tabs.is_empty());
        return;
    }
    match mutation {
        // A Group edit reaches every Workspace of this Core that carries the Group.
        Mutation::RenameGroup {
            group,
            name,
            named_at,
        } => {
            let named = spaceterm_core::hierarchy::Group {
                id: *group,
                name: name.clone(),
                named_at: *named_at,
            };
            for carried in inventory
                .workspaces
                .iter_mut()
                .filter_map(|workspace| workspace.group.as_mut())
                .filter(|carried| carried.id == *group && named.named_after(carried))
            {
                carried.clone_from(&named);
            }
            return;
        }
        Mutation::Ungroup { group } => {
            for workspace in &mut inventory.workspaces {
                if workspace
                    .group
                    .as_ref()
                    .is_some_and(|carried| carried.id == *group)
                {
                    workspace.group = None;
                    workspace.group_version += 1;
                }
            }
            return;
        }
        _ => {}
    }
    let workspace = match mutation {
        Mutation::RenameWorkspace { workspace, .. }
        | Mutation::PinWorkspace { workspace, .. }
        | Mutation::SetWorkspaceGroup { workspace, .. }
        | Mutation::CreateTab { workspace, .. }
        | Mutation::SplitPane { workspace, .. }
        | Mutation::MovePane { workspace, .. }
        | Mutation::MergeTab { workspace, .. }
        | Mutation::ReorderTab { workspace, .. } => *workspace,
        _ => return,
    };
    let Some(workspace) = inventory.workspaces.iter_mut().find(|w| w.id == workspace) else {
        return;
    };
    match mutation {
        Mutation::ReorderTab { tab, position, .. } => {
            let _ = workspace.reorder_tab(*tab, *position);
        }
        Mutation::RenameWorkspace { name, version, .. } => {
            workspace.name.clone_from(name);
            workspace.name_version = *version;
        }
        Mutation::PinWorkspace {
            directory, version, ..
        } => {
            workspace.pinned_directory.clone_from(directory);
            workspace.pin_version = *version;
        }
        Mutation::SetWorkspaceGroup { group, version, .. } => {
            workspace.group.clone_from(group);
            workspace.group_version = *version + 1;
        }
        Mutation::CreateTab {
            source, position, ..
        } => {
            let Some(ids) = creation else {
                return;
            };
            // A refusal leaves the presentation as the server will.
            let Ok(index) = workspace.insertion_index(*position) else {
                return;
            };
            let source_tab = source.and_then(|id| {
                workspace
                    .tabs
                    .iter()
                    .find(|t| t.panes.iter().any(|p| p.id == id))
            });
            let source_pane =
                source_tab.and_then(|t| t.panes.iter().find(|p| Some(p.id) == *source));
            let directory = launch_directory(workspace, source_pane);
            let pane = ids.pane.expect("a Tab projection has a Pane");
            workspace.tabs.insert(
                index,
                Tab {
                    id: ids.tab.expect("a Tab projection has an identity"),
                    root_pane: pane,
                    panes: vec![new_pane(pane, None, Side::Right, directory)],
                },
            );
        }
        // A refusal leaves the presentation as the server will.
        Mutation::MovePane {
            tab,
            pane,
            destination: destination @ (PaneDestination::NewTab | PaneDestination::NewTabBefore(_)),
            ..
        } => {
            if let Some(id) = creation.and_then(|ids| ids.tab) {
                let _ =
                    workspace.move_pane_to_new_tab_before(*tab, *pane, id, destination.before());
            }
        }
        Mutation::MovePane {
            tab,
            pane,
            destination:
                PaneDestination::Beside {
                    tab: into,
                    pane: beside,
                    side,
                },
            ..
        } => {
            let _ = workspace.move_pane_beside(*tab, *pane, *into, *beside, *side);
        }
        Mutation::MergeTab {
            tab,
            into,
            beside,
            side,
            ..
        } => {
            let _ = workspace.merge_tab(*tab, *into, *beside, *side);
        }
        Mutation::SplitPane {
            tab, source, axis, ..
        } => {
            let Some(pane) = creation.and_then(|ids| ids.pane) else {
                return;
            };
            let Some(index) = workspace.tabs.iter().position(|t| t.id == *tab) else {
                return;
            };
            let directory = launch_directory(
                workspace,
                workspace.tabs[index].panes.iter().find(|p| p.id == *source),
            );
            workspace.tabs[index].panes.push(new_pane(
                pane,
                Some(*source),
                (*axis).into(),
                directory,
            ));
        }
        _ => {}
    }
}

/// A direct close that could end a Terminal Session stays visible until Core checks its work.
fn optimistic_close(mutation: &Mutation) -> Option<&CloseConfirmation> {
    let Mutation::Close { confirmation, .. } = mutation else {
        return None;
    };
    (confirmation.own_controls.is_none() || confirmation.panes.iter().all(|p| p.session.is_none()))
        .then_some(confirmation)
}

pub(super) fn closes_workspace(mutation: &Mutation, workspace: Id) -> bool {
    let Mutation::Close {
        target,
        confirmation,
    } = mutation
    else {
        return false;
    };
    let core = match target {
        spaceterm_core::hierarchy::CloseTarget::Pane { workspace, .. }
        | spaceterm_core::hierarchy::CloseTarget::Tab { workspace, .. }
        | spaceterm_core::hierarchy::CloseTarget::KillWorkspace { workspace } => *workspace,
    };
    core == workspace && confirmation.removes_workspace
}
