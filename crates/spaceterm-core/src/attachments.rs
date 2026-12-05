//! Durable client attachment choices and exact deferred releases, separate from preferences.
use crate::CoreError;
use crate::hierarchy::{Id, Inventory, MAX_WORKSPACES};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

pub use spaceterm_protocol::attachments::Attachment;

/// What this client presents on its other Machines, for a Group that spans Machines.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OtherMachines {
    /// The Groups of the client's attached Workspaces on its other Machines.
    pub groups: std::collections::BTreeSet<Id>,
    /// Whether every other Machine has published a live inventory. Until then a new member of
    /// a Group none of them presents yet waits, since one may.
    pub complete: bool,
}
impl Default for OtherMachines {
    /// A client with no other Machine.
    fn default() -> Self {
        Self {
            groups: Default::default(),
            complete: true,
        }
    }
}

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Choices {
    initialized: bool,
    next_generation: u64,
    attached: Vec<Attachment>,
    pending: Vec<Attachment>,
    /// Owed once by a client whose choices predate Workspace Groups: its next reconciled
    /// inventory attaches each Workspace whose `split_from` names an attached one, so the
    /// Workspaces Core data generation 3 split from an attached Workspace stay presented
    /// (ADR 0067). A new client owes nothing.
    adopt_split_parts: bool,
    /// The Workspaces this client's last reconciled inventory held, or `None` before its first.
    /// A Workspace that later appears in a Group or repository this client presents is attached,
    /// so Worktrees the Core adopted reach it (ADR 0068). The field is
    /// required, `null` included, so a record from before it is never read as one with it.
    #[serde(deserialize_with = "required")]
    seen: Option<Vec<Id>>,
}
/// Reads a field that must be present, though it may be `null`.
fn required<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Vec<Id>>, D::Error> {
    Option::deserialize(deserializer)
}
/// Whether `value` is a `attachments.json` this build reads.
#[cfg(feature = "client")]
pub(crate) fn readable(value: &serde_json::Value) -> bool {
    Record::deserialize(value)
        .is_ok_and(|record| record.version == 1 && valid_choices(&record.choices))
}

#[cfg(feature = "client")]
fn valid_choices(choices: &Choices) -> bool {
    let unique: std::collections::BTreeSet<_> =
        choices.attached.iter().map(|a| a.workspace).collect();
    let generations: std::collections::BTreeSet<_> = choices
        .attached
        .iter()
        .chain(&choices.pending)
        .map(|a| a.generation)
        .collect();
    let seen: std::collections::BTreeSet<_> = choices.seen.iter().flatten().collect();
    unique.len() == choices.attached.len()
        && unique.len() <= MAX_WORKSPACES
        && choices
            .seen
            .as_ref()
            .is_none_or(|all| all.len() <= MAX_WORKSPACES && seen.len() == all.len())
        && choices.pending.len() <= MAX_WORKSPACES
        && (choices.initialized || *choices == Choices::default())
        && generations.len() == choices.attached.len() + choices.pending.len()
        && generations
            .iter()
            .all(|g| *g != 0 && *g <= choices.next_generation)
}
#[cfg(feature = "client")]
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    version: u32,
    core: Id,
    client: Id,
    choices: Choices,
}
struct State {
    choices: Choices,
    catalog: BTreeMap<Id, Id>,
    blocked: bool,
    /// Called after a detach leaves a release to send.
    watchers: Vec<std::sync::Weak<dyn Fn() + Send + Sync>>,
    #[cfg(feature = "client")]
    storage: Option<(crate::storage::Directory, crate::storage::Lock, Id, Id)>,
}
/// Clones share one attachment writer and invalidate old subscriptions on detach.
#[derive(Clone)]
pub struct Attachments(Arc<Mutex<State>>);
/// An attachment writer that another handle to the same client directory may share while it
/// stays open.
#[cfg(feature = "client")]
pub(crate) struct WeakAttachments(std::sync::Weak<Mutex<State>>);
#[cfg(feature = "client")]
impl WeakAttachments {
    pub(crate) fn alive(&self) -> bool {
        self.0.strong_count() > 0
    }
    /// The open writer, when it writes for exactly this server and client.
    pub(crate) fn upgrade(&self, core: Id, client: Id) -> Option<Attachments> {
        let state = self.0.upgrade()?;
        let binds = state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .storage
            .as_ref()
            .is_some_and(|(_, _, s, c)| *s == core && *c == client);
        binds.then_some(Attachments(state))
    }
}
/// One presentation's authority to resume control. Reattachment issues a new authority.
#[derive(Clone)]
pub struct AttachmentPermit {
    attachments: Attachments,
    attachment: Attachment,
    #[cfg(feature = "client")]
    pane: Id,
}
impl Attachments {
    pub fn memory() -> Self {
        Self(Arc::new(Mutex::new(State {
            choices: Choices::default(),
            catalog: BTreeMap::new(),
            blocked: false,
            watchers: Vec::new(),
            #[cfg(feature = "client")]
            storage: None,
        })))
    }
    /// A writer as a relaunched client opens it: its saved choices attach `workspaces`, and it
    /// has reconciled no inventory yet, so it permits no Pane.
    #[cfg(feature = "test-support")]
    pub fn relaunched(workspaces: &[Id]) -> Result<Self, CoreError> {
        let attachments = Self::memory();
        {
            let mut state = attachments.0.lock().unwrap_or_else(|e| e.into_inner());
            for workspace in workspaces {
                state.choices.attach(*workspace)?;
            }
            state.choices.initialized = true;
        }
        Ok(attachments)
    }
    #[cfg(feature = "client")]
    pub(crate) fn downgrade(&self) -> WeakAttachments {
        WeakAttachments(Arc::downgrade(&self.0))
    }
    #[cfg(feature = "client")]
    pub(crate) fn open(
        directory: crate::storage::Directory,
        core: Id,
        client: Id,
    ) -> Result<Self, CoreError> {
        Self::try_open(directory, core, client)?.ok_or(CoreError::StorageUnavailable)
    }
    #[cfg(feature = "client")]
    pub(crate) fn try_open(
        directory: crate::storage::Directory,
        core: Id,
        client: Id,
    ) -> Result<Option<Self>, CoreError> {
        let Some(lock) = directory.try_lock("attachments.lock")? else {
            return Ok(None);
        };
        let record = directory
            .read_json::<Record>("attachments.json")?
            .unwrap_or(Record {
                version: 1,
                core,
                client,
                choices: Choices::default(),
            });
        if record.version != 1 || record.core != core || record.client != client {
            return Err(CoreError::AuthenticationRefused);
        }
        let choices = record.choices;
        if !valid_choices(&choices) {
            return Err(CoreError::UnsafeStorage);
        }
        Ok(Some(Self(Arc::new(Mutex::new(State {
            choices,
            catalog: BTreeMap::new(),
            blocked: false,
            watchers: Vec::new(),
            storage: Some((directory, lock, core, client)),
        })))))
    }
    /// Prepare a new client's exact initial attachment, or its deliberately empty view.
    /// Retained choices always win. Returns whether this call made the client's initial choice.
    pub fn initialize(
        &self,
        inventory: &Inventory,
        workspace: Option<Id>,
    ) -> Result<bool, CoreError> {
        self.initialize_with(inventory, workspace, &OtherMachines::default())
    }
    /// [`Self::initialize`], where `elsewhere` names the Groups this client presents through
    /// attached Workspaces on its other Machines (see [`Self::reconcile_with`]).
    pub fn initialize_with(
        &self,
        inventory: &Inventory,
        workspace: Option<Id>,
        elsewhere: &OtherMachines,
    ) -> Result<bool, CoreError> {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if state.choices.initialized {
            drop(state);
            self.reconcile_with(inventory, elsewhere)?;
            return Ok(false);
        }
        let mut next = state.choices.clone();
        if let Some(workspace) = workspace {
            if !inventory.workspaces.iter().any(|w| w.id == workspace) {
                return Err(CoreError::SessionUnavailable);
            }
            next.attach(workspace)?;
        }
        next.initialized = true;
        state.save(next)?;
        drop(state);
        self.reconcile_with(inventory, elsewhere)?;
        Ok(true)
    }
    /// Forget attachments to Workspaces the server no longer has. It attaches a Workspace that
    /// appeared since the last reconciled inventory where it joins what this client presents, and
    /// the split parts a client that predates Workspace Groups adopts once. A detached Workspace
    /// stays detached.
    pub fn reconcile(&self, inventory: &Inventory) -> Result<bool, CoreError> {
        self.reconcile_with(inventory, &OtherMachines::default())
    }
    /// [`Self::reconcile`], where a Group in `elsewhere` also counts as presented: this client
    /// has an attached member of it on another Machine, so a Group spanning Machines shows its
    /// new members on this one too. Returns whether it attached a Workspace.
    pub fn reconcile_with(
        &self,
        inventory: &Inventory,
        elsewhere: &OtherMachines,
    ) -> Result<bool, CoreError> {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let mut next = state.choices.clone();
        next.attached
            .retain(|a| inventory.workspaces.iter().any(|w| w.id == a.workspace));
        if next.adopt_split_parts {
            let originals: std::collections::BTreeSet<Id> =
                next.attached.iter().map(|a| a.workspace).collect();
            for workspace in &inventory.workspaces {
                if workspace
                    .split_from
                    .is_some_and(|original| originals.contains(&original))
                {
                    next.attach(workspace.id)?;
                }
            }
            next.adopt_split_parts = false;
        }
        let mut attached = false;
        if next.initialized {
            // A new Workspace that does not join yet stays unseen while facts that could join it
            // are still to come: git has not placed its pin or an attached Workspace's pin, or
            // another Machine that may present its Group has not published yet.
            let mut undecided = Vec::new();
            let attached_unplaced = inventory
                .workspaces
                .iter()
                .filter(|w| next.attached.iter().any(|a| a.workspace == w.id))
                .any(|w| !placed(w, inventory));
            if let Some(seen) = next.seen.take() {
                let new: Vec<&crate::hierarchy::Workspace> = inventory
                    .workspaces
                    .iter()
                    .filter(|w| !seen.contains(&w.id))
                    .collect();
                for workspace in new {
                    if joins_presented(workspace, inventory, &next, elsewhere) {
                        next.attach(workspace.id)?;
                        attached = true;
                    } else if (workspace.pinned_directory.is_some()
                        && (attached_unplaced || !placed(workspace, inventory)))
                        || (workspace.group.is_some() && !elsewhere.complete)
                    {
                        undecided.push(workspace.id);
                    }
                }
            }
            // Sorted, so a reordered inventory writes nothing.
            let mut seen: Vec<Id> = inventory
                .workspaces
                .iter()
                .map(|w| w.id)
                .filter(|id| !undecided.contains(id))
                .collect();
            seen.sort_unstable();
            next.seen = Some(seen);
        }
        state.save(next)?;
        state.catalog = inventory
            .workspaces
            .iter()
            .flat_map(|w| {
                w.tabs
                    .iter()
                    .flat_map(move |t| t.panes.iter().map(move |p| (p.id, w.id)))
            })
            .collect();
        Ok(attached)
    }
    pub fn changeable(&self) -> bool {
        !self.0.lock().unwrap_or_else(|e| e.into_inner()).blocked
    }
    pub fn is_attached(&self, workspace: Id) -> bool {
        let state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        !state.blocked
            && state
                .choices
                .attached
                .iter()
                .any(|a| a.workspace == workspace)
    }
    pub fn attach(&self, workspace: Id) -> Result<bool, CoreError> {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if !state.catalog.values().any(|id| *id == workspace) {
            return Ok(false);
        }
        let mut next = state.choices.clone();
        next.attach(workspace)?;
        next.see(workspace);
        state.save(next)?;
        Ok(true)
    }
    /// Publish removal and its exact deferred release together, without contacting the server.
    /// Watchers learn that a release waits.
    pub fn detach(&self, workspace: Id) -> Result<(), CoreError> {
        let watchers = {
            let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
            let mut next = state.choices.clone();
            // An explicit choice decides the Workspace, so no later reconciliation reverses it.
            next.see(workspace);
            if let Some(index) = next.attached.iter().position(|a| a.workspace == workspace) {
                let attachment = next.attached.remove(index);
                // A later release subsumes earlier generations of the same Workspace, since server
                // claims are fenced by the highest released generation for this exact client.
                next.pending.retain(|a| a.workspace != workspace);
                next.pending.push(attachment);
            }
            state.save(next)?;
            state.watchers.retain(|watcher| watcher.strong_count() > 0);
            state.watchers.clone()
        };
        for watcher in watchers.iter().filter_map(std::sync::Weak::upgrade) {
            watcher();
        }
        Ok(())
    }
    /// Calls `watcher` after each detach while it lives, outside this writer's lock.
    pub fn watch(&self, watcher: std::sync::Weak<dyn Fn() + Send + Sync>) {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .watchers
            .push(watcher);
    }
    pub fn permit(&self, pane: Id) -> Option<AttachmentPermit> {
        let state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let workspace = *state.catalog.get(&pane)?;
        let attachment = *state
            .choices
            .attached
            .iter()
            .find(|a| a.workspace == workspace)?;
        (!state.blocked).then(|| AttachmentPermit {
            attachments: self.clone(),
            attachment,
            #[cfg(feature = "client")]
            pane,
        })
    }
    pub fn pending(&self) -> Vec<Attachment> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .choices
            .pending
            .clone()
    }
    /// A lost reply retains the original release. A later attachment cannot be retired with it.
    pub fn released(&self, attachment: Attachment) -> Result<(), CoreError> {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let mut next = state.choices.clone();
        next.pending.retain(|old| *old != attachment);
        state.save(next)
    }
    #[cfg(feature = "client")]
    pub fn release_pending(
        &self,
        link: &crate::connection::link::CoreLink,
    ) -> Result<(), CoreError> {
        for attachment in self.pending() {
            match link
                .request(crate::protocol::Operation::ReleaseAttachment { attachment })?
                .wait()?
            {
                crate::protocol::ReplyBody::Done => self.released(attachment)?,
                _ => return Err(CoreError::Protocol),
            }
        }
        Ok(())
    }
}
impl AttachmentPermit {
    pub fn active(&self) -> bool {
        let state = self.attachments.0.lock().unwrap_or_else(|e| e.into_inner());
        !state.blocked && state.choices.attached.contains(&self.attachment)
    }
    pub fn attachment(&self) -> Attachment {
        self.attachment
    }
    /// Calls `watcher` after each detach while it lives, so a holder learns when this permit
    /// may have stopped being active.
    pub fn watch(&self, watcher: std::sync::Weak<dyn Fn() + Send + Sync>) {
        self.attachments.watch(watcher);
    }
    /// The claim this permit makes for a Pane request that selects, starts, repairs or takes over
    /// its Pane. Releases of earlier attachments go first, and the saved generation precedes every
    /// claim, including one whose reply is lost.
    #[cfg(feature = "client")]
    pub fn claim(
        &self,
        link: &crate::connection::link::CoreLink,
        request: &crate::pane::Request,
    ) -> Result<Option<PaneClaim>, CoreError> {
        use crate::pane::{AttachmentClaim, Request};
        if !self.active() {
            return Err(CoreError::SessionUnavailable);
        }
        let (claim, size, style) = match request {
            Request::RepairDirectory {
                target,
                replacement,
                size,
                style,
            } => (
                AttachmentClaim::Repair {
                    target: target.clone(),
                    replacement: replacement.clone(),
                },
                *size,
                style.clone(),
            ),
            Request::SelectPane {
                explicit,
                size,
                style,
                ..
            } => (
                AttachmentClaim::Select {
                    explicit: *explicit,
                },
                *size,
                style.clone(),
            ),
            Request::StartRestored {
                core, size, style, ..
            } => (AttachmentClaim::Start { core: *core }, *size, style.clone()),
            Request::PrepareRestored {
                core, size, style, ..
            } => (
                AttachmentClaim::Prepare { core: *core },
                *size,
                style.clone(),
            ),
            Request::TakeOver {
                target,
                size,
                style,
            } => (
                AttachmentClaim::TakeOver { target: *target },
                *size,
                style.clone(),
            ),
            _ => return Ok(None),
        };
        self.attachments.release_pending(link)?;
        Ok(Some(PaneClaim {
            attachment: self.attachment,
            pane: self.pane,
            claim,
            size,
            style,
        }))
    }
}
/// What [`crate::connection::link::ChannelHandle::claim`] sends for one Pane.
#[cfg(feature = "client")]
pub struct PaneClaim {
    pub attachment: Attachment,
    pub pane: Id,
    pub claim: crate::pane::AttachmentClaim,
    pub size: crate::pane::PaneSize,
    pub style: Option<crate::pane::PresentationStyle>,
}

/// Whether `workspace` joins what `choices` present: a Group with an attached member, on this
/// Machine or in `elsewhere`, or a repository with one, where a current listing of that repository names its Pinned Directory as
/// a Worktree, as a Worktree the Core adopted is pinned (ADR 0068).
fn joins_presented(
    workspace: &crate::hierarchy::Workspace,
    inventory: &Inventory,
    choices: &Choices,
    elsewhere: &OtherMachines,
) -> bool {
    let attached = || {
        inventory
            .workspaces
            .iter()
            .filter(|w| choices.attached.iter().any(|a| a.workspace == w.id))
    };
    if workspace.group.as_ref().is_some_and(|group| {
        elsewhere.groups.contains(&group.id)
            || attached().any(|w| w.group.as_ref().map(|g| g.id) == Some(group.id))
    }) {
        return true;
    }
    let (Some(pin), Some(snapshot)) = (
        workspace.pinned_directory.as_deref(),
        inventory.repositories.as_ref(),
    ) else {
        return false;
    };
    let repositories: std::collections::BTreeSet<&std::path::Path> = attached()
        .filter_map(|w| snapshot.facts(w.pinned_directory.as_deref()?))
        .filter_map(|facts| Some(facts.worktrees.as_ref()?.main_root.as_path()))
        .collect();
    snapshot
        .directories
        .iter()
        .filter(|facts| facts.failure.is_none())
        .filter_map(|facts| facts.worktrees.as_ref())
        .filter(|listing| repositories.contains(listing.main_root.as_path()))
        .any(|listing| listing.worktrees.iter().any(|tree| tree.root == pin))
}

/// Whether git on the Workspace's Core has placed its Pinned Directory, so the repository facts
/// that decide [`joins_presented`] have arrived. A Workspace without a pin has nothing to wait for.
fn placed(workspace: &crate::hierarchy::Workspace, inventory: &Inventory) -> bool {
    let Some(pin) = workspace.pinned_directory.as_deref() else {
        return true;
    };
    inventory
        .repositories
        .as_ref()
        .and_then(|snapshot| snapshot.facts(pin))
        .is_some_and(|facts| {
            facts.failure.is_some() || facts.repository.is_none() || facts.worktrees.is_some()
        })
}

impl Choices {
    /// Counts `workspace` as seen, so reconciliation never decides it again.
    fn see(&mut self, workspace: Id) {
        if let Some(seen) = &mut self.seen
            && !seen.contains(&workspace)
            && seen.len() < MAX_WORKSPACES
        {
            seen.push(workspace);
            seen.sort_unstable();
        }
    }
    /// An explicit attachment is itself the client's choice, so it completes initialization.
    fn attach(&mut self, workspace: Id) -> Result<(), CoreError> {
        self.initialized = true;
        if !self.attached.iter().any(|a| a.workspace == workspace) {
            self.next_generation = self
                .next_generation
                .checked_add(1)
                .ok_or(CoreError::Capacity)?;
            self.attached.push(Attachment {
                workspace,
                generation: self.next_generation,
            });
        }
        Ok(())
    }
}
impl State {
    fn save(&mut self, next: Choices) -> Result<(), CoreError> {
        if self.blocked {
            return Err(CoreError::StorageUnavailable);
        }
        if next.attached.len() > MAX_WORKSPACES || next.pending.len() > MAX_WORKSPACES {
            return Err(CoreError::Capacity);
        }
        #[cfg(feature = "client")]
        if let Some((directory, _, core, client)) = &self.storage
            && self.choices != next
            && let Err(error) = directory.write_json(
                c"attachments.json",
                &Record {
                    version: 1,
                    core: *core,
                    client: *client,
                    choices: next.clone(),
                },
            )
        {
            self.blocked = true;
            return Err(error);
        }
        self.choices = next;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hierarchy::{Pane, Side, Tab, Workspace};
    pub(super) fn inventory() -> Inventory {
        Inventory {
            repositories: None,
            revision: 1,
            close: None,
            workspaces: vec![Workspace {
                id: [1; 32],
                name: "work".into(),
                name_version: 0,
                group: None,
                group_version: 0,
                split_from: None,
                pin_version: 0,
                pinned_directory: None,
                root_tab: [2; 32],
                tabs: vec![Tab {
                    id: [2; 32],
                    root_pane: [3; 32],
                    panes: vec![Pane {
                        id: [3; 32],
                        source: None,
                        side: Side::Right,
                        starting_directory: "/tmp".into(),
                        current_directory: None,
                        repository_directory: None,
                        presentation: None,
                        observers: Default::default(),
                        activity: None,
                        confirmed_directory: None,
                        creator: None,
                    }],
                }],
            }],
        }
    }
    /// An inventory of `workspaces`, each a one-Tab Workspace `(id, group, split_from)` whose
    /// Tab and Pane ids follow its own.
    fn grouped(workspaces: &[(u8, Option<u8>, Option<u8>)]) -> Inventory {
        let template = inventory().workspaces.remove(0);
        Inventory {
            workspaces: workspaces
                .iter()
                .map(|&(id, group, split_from)| {
                    let mut workspace = template.clone();
                    workspace.id = [id; 32];
                    workspace.root_tab = [id + 100; 32];
                    workspace.tabs[0].id = [id + 100; 32];
                    workspace.tabs[0].root_pane = [id + 150; 32];
                    workspace.tabs[0].panes[0].id = [id + 150; 32];
                    workspace.group = group.map(|group| crate::hierarchy::Group {
                        id: [group; 32],
                        name: "api".into(),
                        named_at: 1,
                    });
                    workspace.split_from = split_from.map(|original| [original; 32]);
                    workspace
                })
                .collect(),
            ..inventory()
        }
    }

    /// A client that relaunched after the upgrade, with `attached` attached and adoption owed.
    fn upgraded(attached: &[u8]) -> Attachments {
        let attachments = Attachments::memory();
        {
            let mut state = attachments.0.lock().unwrap();
            for workspace in attached {
                state.choices.attach([*workspace; 32]).unwrap();
            }
            state.choices.adopt_split_parts = true;
        }
        attachments
    }

    /// Core data generation 3 split attached Workspace 1 into 1, 2 and 3 in Group 7, and
    /// detached Workspace 4 into 4 and 5 in Group 8. Workspace 6 stands alone.
    const SPLIT: [(u8, Option<u8>, Option<u8>); 6] = [
        (1, Some(7), None),
        (2, Some(7), Some(1)),
        (3, Some(7), Some(1)),
        (4, Some(8), None),
        (5, Some(8), Some(4)),
        (6, None, None),
    ];

    #[test]
    fn the_first_inventory_after_the_upgrade_attaches_the_parts_of_an_attached_workspace() {
        let attachments = upgraded(&[1]);
        attachments.initialize(&grouped(&SPLIT), None).unwrap();
        let attached: Vec<_> = (1..=6)
            .filter(|id| attachments.is_attached([*id; 32]))
            .collect();
        assert_eq!(
            attached,
            [1, 2, 3],
            "a detached Workspace's parts stay detached"
        );
    }

    #[test]
    fn a_part_moved_to_another_group_before_the_first_inventory_is_still_adopted() {
        let attachments = upgraded(&[1]);
        let mut moved = SPLIT.to_vec();
        moved[2].1 = Some(8);
        attachments.initialize(&grouped(&moved), None).unwrap();
        assert!(attachments.is_attached([3; 32]));
    }

    #[test]
    fn an_unrelated_workspace_added_to_the_split_group_is_not_adopted() {
        let attachments = upgraded(&[1]);
        let mut joined = SPLIT.to_vec();
        joined[5].1 = Some(7);
        attachments.initialize(&grouped(&joined), None).unwrap();
        assert!(!attachments.is_attached([6; 32]));
        assert!(attachments.is_attached([2; 32]));
    }

    #[test]
    fn only_the_first_inventory_after_the_upgrade_adopts_split_parts() {
        let attachments = upgraded(&[1]);
        attachments.initialize(&grouped(&SPLIT), None).unwrap();
        attachments.detach([2; 32]).unwrap();
        let mut later = SPLIT.to_vec();
        later.push((9, Some(7), None));
        attachments.reconcile(&grouped(&later)).unwrap();
        assert!(
            !attachments.is_attached([2; 32]),
            "a detached part stays detached"
        );
        assert!(
            attachments.is_attached([9; 32]),
            "a later member of a presented Group is attached"
        );
    }

    #[test]
    fn a_workspace_that_appears_in_a_presented_group_is_attached_once() {
        let attachments = Attachments::memory();
        let before = [(1, Some(7), None), (4, Some(8), None), (6, None, None)];
        attachments
            .initialize(&grouped(&before), Some([1; 32]))
            .unwrap();
        // The Core adopted Worktrees into Groups 7 and 8, and someone made an ungrouped one.
        let mut after = before.to_vec();
        after.extend([(2, Some(7), None), (5, Some(8), None), (9, None, None)]);
        attachments.reconcile(&grouped(&after)).unwrap();
        let attached: Vec<_> = [1, 2, 4, 5, 6, 9]
            .into_iter()
            .filter(|id| attachments.is_attached([*id; 32]))
            .collect();
        assert_eq!(attached, [1, 2], "only Group 7 has an attached member");

        attachments.detach([2; 32]).unwrap();
        attachments.reconcile(&grouped(&after)).unwrap();
        assert!(
            !attachments.is_attached([2; 32]),
            "a detached member stays detached"
        );
    }

    #[test]
    fn a_worktree_adopted_in_a_repository_with_an_attached_workspace_is_attached() {
        use crate::repository::{
            DirectoryFacts, GitToolStatus, Snapshot, WorktreeHead, WorktreeInventory,
            WorktreeRecord,
        };
        let listing = |roots: &[&str]| WorktreeInventory {
            main_root: "/srv/app".into(),
            current: Some(0),
            worktrees: roots
                .iter()
                .map(|root| WorktreeRecord {
                    root: root.into(),
                    head: WorktreeHead::Branch("main".into()),
                    locked: false,
                    missing: false,
                })
                .collect(),
        };
        // Workspace 1, attached, is pinned at the Main Worktree in Group 7. The Core adopted
        // Workspace 2 into Group 8, which another Workspace of the repository carries.
        let mut inventory = grouped(&[(1, Some(7), None), (3, Some(8), None)]);
        inventory.workspaces[0].pinned_directory = Some("/srv/app".into());
        let attachments = Attachments::memory();
        attachments.initialize(&inventory, Some([1; 32])).unwrap();
        let mut after = grouped(&[
            (1, Some(7), None),
            (3, Some(8), None),
            (2, Some(8), None),
            (4, None, None),
        ]);
        after.workspaces[0].pinned_directory = Some("/srv/app".into());
        after.workspaces[2].pinned_directory = Some("/srv/app-feature".into());
        after.workspaces[3].pinned_directory = Some("/srv/elsewhere".into());
        after.repositories = Some(Snapshot {
            boot: [1; 32],
            revision: 1,
            git: GitToolStatus::Unknown,
            directories: vec![DirectoryFacts {
                directory: "/srv/app".into(),
                repository: None,
                worktrees: Some(listing(&["/srv/app", "/srv/app-feature"])),
                failure: None,
            }],
        });
        attachments.reconcile(&after).unwrap();
        assert!(
            attachments.is_attached([2; 32]),
            "a Worktree of the repository"
        );
        assert!(!attachments.is_attached([3; 32]), "not new");
        assert!(!attachments.is_attached([4; 32]), "no Worktree of it");
    }

    #[test]
    fn a_new_workspace_whose_pin_git_has_not_placed_is_decided_when_it_is() {
        use crate::repository::{
            DirectoryFacts, GitToolStatus, Snapshot, WorktreeHead, WorktreeInventory,
            WorktreeRecord,
        };
        let mut before = grouped(&[(1, None, None)]);
        before.workspaces[0].pinned_directory = Some("/srv/app".into());
        let attachments = Attachments::memory();
        attachments.initialize(&before, Some([1; 32])).unwrap();
        // The Core restarted: the adopted Workspace arrives before any git facts.
        let mut after = grouped(&[(1, None, None), (2, None, None)]);
        after.workspaces[0].pinned_directory = Some("/srv/app".into());
        after.workspaces[1].pinned_directory = Some("/srv/app-feature".into());
        attachments.reconcile(&after).unwrap();
        assert!(!attachments.is_attached([2; 32]));
        let listing = WorktreeInventory {
            main_root: "/srv/app".into(),
            current: Some(0),
            worktrees: ["/srv/app", "/srv/app-feature"]
                .into_iter()
                .map(|root| WorktreeRecord {
                    root: root.into(),
                    head: WorktreeHead::Branch("main".into()),
                    locked: false,
                    missing: false,
                })
                .collect(),
        };
        let read = |directory: &str| DirectoryFacts {
            directory: directory.into(),
            repository: None,
            worktrees: Some(listing.clone()),
            failure: None,
        };
        after.repositories = Some(Snapshot {
            boot: [1; 32],
            revision: 1,
            git: GitToolStatus::Unknown,
            directories: vec![read("/srv/app"), read("/srv/app-feature")],
        });
        attachments.reconcile(&after).unwrap();
        assert!(attachments.is_attached([2; 32]));
    }

    #[test]
    fn a_new_member_of_a_group_presented_on_another_machine_is_attached() {
        let attachments = Attachments::memory();
        // Nothing of this Machine is attached; Group 7 is presented on another Machine.
        attachments
            .initialize(&grouped(&[(1, Some(8), None)]), None)
            .unwrap();
        let after = grouped(&[(1, Some(8), None), (2, Some(7), None), (3, Some(9), None)]);
        let elsewhere = OtherMachines {
            groups: std::collections::BTreeSet::from([[7; 32]]),
            complete: true,
        };
        assert!(attachments.reconcile_with(&after, &elsewhere).unwrap());
        assert!(attachments.is_attached([2; 32]));
        assert!(!attachments.is_attached([3; 32]));
        assert!(
            !attachments.reconcile_with(&after, &elsewhere).unwrap(),
            "attached once"
        );
    }

    #[test]
    fn a_workspace_the_person_detached_while_undecided_stays_detached() {
        use crate::repository::{
            DirectoryFacts, GitToolStatus, Snapshot, WorktreeHead, WorktreeInventory,
            WorktreeRecord,
        };
        let mut before = grouped(&[(1, None, None)]);
        before.workspaces[0].pinned_directory = Some("/srv/app".into());
        let attachments = Attachments::memory();
        attachments.initialize(&before, Some([1; 32])).unwrap();
        let mut after = grouped(&[(1, None, None), (2, None, None)]);
        after.workspaces[0].pinned_directory = Some("/srv/app".into());
        after.workspaces[1].pinned_directory = Some("/srv/app-feature".into());
        attachments.reconcile(&after).unwrap();
        // Undecided: the person attaches it, then detaches it.
        assert!(attachments.attach([2; 32]).unwrap());
        attachments.detach([2; 32]).unwrap();
        let listing = WorktreeInventory {
            main_root: "/srv/app".into(),
            current: Some(0),
            worktrees: ["/srv/app", "/srv/app-feature"]
                .into_iter()
                .map(|root| WorktreeRecord {
                    root: root.into(),
                    head: WorktreeHead::Branch("main".into()),
                    locked: false,
                    missing: false,
                })
                .collect(),
        };
        let read = |directory: &str| DirectoryFacts {
            directory: directory.into(),
            repository: None,
            worktrees: Some(listing.clone()),
            failure: None,
        };
        after.repositories = Some(Snapshot {
            boot: [1; 32],
            revision: 1,
            git: GitToolStatus::Unknown,
            directories: vec![read("/srv/app"), read("/srv/app-feature")],
        });
        attachments.reconcile(&after).unwrap();
        assert!(!attachments.is_attached([2; 32]));
    }

    #[test]
    fn a_new_group_member_waits_until_every_other_machine_has_published() {
        let attachments = Attachments::memory();
        attachments
            .initialize(&grouped(&[(1, Some(8), None)]), None)
            .unwrap();
        let after = grouped(&[(1, Some(8), None), (2, Some(7), None)]);
        let loading = OtherMachines {
            groups: Default::default(),
            complete: false,
        };
        assert!(!attachments.reconcile_with(&after, &loading).unwrap());
        let loaded = OtherMachines {
            groups: std::collections::BTreeSet::from([[7; 32]]),
            complete: true,
        };
        assert!(attachments.reconcile_with(&after, &loaded).unwrap());
        assert!(attachments.is_attached([2; 32]));
    }

    #[test]
    fn a_relaunched_client_attaches_nothing_at_its_first_inventory() {
        let attachments = Attachments::memory();
        attachments
            .0
            .lock()
            .unwrap()
            .choices
            .attach([1; 32])
            .unwrap();
        attachments
            .reconcile(&grouped(&[(1, Some(7), None), (2, Some(7), None)]))
            .unwrap();
        assert!(
            !attachments.is_attached([2; 32]),
            "it never saw what came before"
        );
        attachments
            .reconcile(&grouped(&[
                (1, Some(7), None),
                (2, Some(7), None),
                (3, Some(7), None),
            ]))
            .unwrap();
        assert!(attachments.is_attached([3; 32]));
    }

    #[test]
    fn a_fresh_client_adopts_no_split_parts() {
        let attachments = Attachments::memory();
        attachments
            .initialize(&grouped(&SPLIT), Some([1; 32]))
            .unwrap();
        assert!(attachments.is_attached([1; 32]));
        assert!(!attachments.is_attached([2; 32]));
    }

    /// A background start of an attached Pane makes the Prepare claim.
    #[cfg(feature = "client")]
    #[test]
    fn a_background_start_makes_the_prepare_claim() {
        use crate::connection::link::CoreLink;
        use crate::pane::{AttachmentClaim, PaneSize, Request};
        let attachments = Attachments::memory();
        attachments.initialize(&inventory(), Some([1; 32])).unwrap();
        let permit = attachments.permit([3; 32]).expect("the Pane is attached");
        let request = Request::PrepareRestored {
            core: [9; 32],
            pane: [3; 32],
            size: PaneSize {
                columns: 80,
                rows: 24,
                cell_width: 8,
                cell_height: 16,
            },
            style: None,
        };
        let link = CoreLink::new(
            std::sync::Arc::new(|_| {}),
            std::sync::Arc::new(|| {}),
            std::time::Instant::now(),
        );
        link.select_work(crate::protocol::version::WORK);
        let Ok(Some(claim)) = permit.claim(&link, &request) else {
            panic!("the background start makes a claim");
        };
        assert!(matches!(claim.claim, AttachmentClaim::Prepare { core } if core == [9; 32]));
    }
    #[test]
    fn reconciliation_attaches_nothing_until_one_explicit_initial_choice() {
        let choices = Attachments::memory();
        let inventory = inventory();
        choices.reconcile(&inventory).unwrap();
        assert!(!choices.is_attached([1; 32]));
        assert!(choices.permit([3; 32]).is_none());
        assert!(choices.initialize(&inventory, Some([1; 32])).unwrap());
        assert!(choices.is_attached([1; 32]));
        choices.detach([1; 32]).unwrap();
        assert!(
            !choices.initialize(&inventory, Some([1; 32])).unwrap(),
            "a client chooses its initial view once"
        );
        assert!(!choices.is_attached([1; 32]));
    }

    #[test]
    fn initializing_an_empty_view_never_adopts_available_work_on_reconciliation() {
        let choices = Attachments::memory();
        let inventory = inventory();
        choices.initialize(&inventory, None).unwrap();
        choices.reconcile(&inventory).unwrap();
        assert!(!choices.is_attached([1; 32]));
        assert!(choices.permit([3; 32]).is_none());
        assert!(choices.attach([1; 32]).unwrap());
        assert!(choices.permit([3; 32]).is_some());
    }

    #[test]
    fn initialization_attaches_only_the_selected_available_workspace() {
        let choices = Attachments::memory();
        let mut inventory = inventory();
        let mut other = inventory.workspaces[0].clone();
        other.id = [4; 32];
        other.root_tab = [5; 32];
        other.tabs[0].id = [5; 32];
        other.tabs[0].root_pane = [6; 32];
        other.tabs[0].panes[0].id = [6; 32];
        inventory.workspaces.push(other);
        assert_eq!(
            choices.initialize(&inventory, Some([9; 32])),
            Err(CoreError::SessionUnavailable)
        );
        choices.initialize(&inventory, Some([4; 32])).unwrap();
        choices.reconcile(&inventory).unwrap();
        assert!(choices.is_attached([4; 32]));
        assert!(!choices.is_attached([1; 32]));
        assert!(choices.permit([3; 32]).is_none());
        assert!(choices.permit([6; 32]).is_some());
    }

    #[cfg(feature = "client")]
    #[test]
    fn empty_and_detached_initial_choices_survive_reopen_without_renewing_control() {
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "st-initial-view-{}",
            u128::from_be_bytes(crate::protocol::random().unwrap()[..16].try_into().unwrap())
        ));
        let open = || {
            Attachments::open(
                crate::storage::Directory::open(&root, true).unwrap(),
                [8; 32],
                [9; 32],
            )
            .unwrap()
        };
        let inventory = inventory();
        {
            let choices = open();
            choices.initialize(&inventory, None).unwrap();
        }
        let original = {
            let choices = open();
            choices.initialize(&inventory, Some([1; 32])).unwrap();
            choices.reconcile(&inventory).unwrap();
            assert!(
                !choices.is_attached([1; 32]),
                "retained empty view wins over a startup default"
            );
            choices.attach([1; 32]).unwrap();
            let permit = choices.permit([3; 32]).unwrap();
            choices.detach([1; 32]).unwrap();
            assert!(!permit.active());
            permit.attachment()
        };
        {
            let choices = open();
            choices.initialize(&inventory, Some([1; 32])).unwrap();
            assert!(!choices.is_attached([1; 32]));
            assert!(choices.permit([3; 32]).is_none());
            assert_eq!(choices.pending(), vec![original]);
            choices.attach([1; 32]).unwrap();
            let later = choices.permit([3; 32]).unwrap().attachment();
            assert!(later.generation > original.generation);
            choices.released(original).unwrap();
            assert!(choices.is_attached([1; 32]));
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn offline_detach_invalidates_old_presentations_and_retains_exact_release_after_reattach() {
        let choices = Attachments::memory();
        let inventory = inventory();
        choices.initialize(&inventory, Some([1; 32])).unwrap();
        let original = choices.permit([3; 32]).unwrap();
        choices.detach([1; 32]).unwrap();
        assert!(!original.active());
        choices.reconcile(&inventory).unwrap();
        assert!(
            !choices.is_attached([1; 32]),
            "publications cannot undo detach"
        );
        assert!(choices.attach([1; 32]).unwrap());
        let later = choices.permit([3; 32]).unwrap();
        assert!(later.attachment().generation > original.attachment().generation);
        assert!(!original.active());
        assert_eq!(choices.pending(), vec![original.attachment()]);
        choices.released(original.attachment()).unwrap();
        assert!(later.active());
        choices.detach([1; 32]).unwrap();
        choices
            .reconcile(&Inventory {
                workspaces: vec![],
                ..inventory
            })
            .unwrap();
        assert!(
            !choices.attach([1; 32]).unwrap(),
            "killed work is never recreated"
        );
    }
}
