//! Workspace Groups in this window, under
//! [ADR 0067](../../../docs/adr/0067-give-each-worktree-its-own-workspace-and-group-workspaces.md).
//!
//! Each Workspace's Core keeps the Group the Workspace is in, so a Group here is every presented
//! Workspace that carries one Group identity. This window keeps the order, which Groups are
//! collapsed, and the dialogs that name and choose Groups. Each Group edit goes to every Core it
//! changes: one Machine's edits wait for each answer in turn, while Machines answer
//! independently, as a batch Kill does.

use std::collections::BTreeMap;

use gpui::{SharedString, accesskit, px};
use spaceterm_core::hierarchy::{Group, Id, Mutation, Outcome, RetainedOutcome};
use spaceterm_ui::{
    Dialog, DialogCloseDecision, DialogCompletion, DialogInitialFocus, DialogOutcome,
    ModalActionEmphasis, TextInput, TextInputEscapeBehavior, TextInputEvent,
    TextInputReturnBehavior, TextInputVariant,
};

use super::*;
use crate::ui::workspace_groups::{self, Entry, EntryKey, Placed};
use crate::ui::workspace_sidebar::{
    GroupEditsBlocker, GroupId, GroupMenuCommand, GroupRowViewModel, ItemKey, SidebarItem,
};
use crate::ui::workspaces::{
    EditReservation, OutcomeOwner, ReservationInterrupted, WorkspaceEditNotifications,
    WorkspaceEditSource, WorkspaceRefusalReason,
};

/// The most a Group's name holds, as a Workspace's name does.
const MAXIMUM_NAME_BYTES: usize = 256;
/// How many member names the Move to Group dialog lists for each Group.
const LISTED_MEMBERS: usize = 3;
/// Why a Group edit after one its Machine could not confirm was not sent.
const NOT_SENT_DISCONNECTED: &str = "The Machine disconnected before the change was sent.";

/// What this window keeps about Group edits between frames.
#[derive(Default)]
pub(in crate::ui::workspace_manager) struct GroupEdits {
    /// The name each Machine's Core answered a repair of its copy of a Group with, and the
    /// Workspaces there that carried the Group when the repair was sent, each at its Group
    /// version. A
    /// Core that took or refused a name is not asked for it again until the newest name or those
    /// Workspaces change. A Workspace that leaves and rejoins, carrying another client's older
    /// name, returns at a newer Group version, so it is repaired. One that answered that no
    /// Workspace carries the Group is not recorded, so a member that returns there is repaired.
    repaired: BTreeMap<(MachineKey, Id), Repaired>,
    /// The repairs sent to each Machine's Core for each Group, until their answers arrive. One
    /// that is dropped before it is sent, or whose Machine disconnects before it is answered,
    /// leaves, so the next reading asks again.
    repairing: BTreeMap<(MachineKey, Id), Repair>,
    /// Whether Group edits are waiting for their Cores. One set of edits runs at a time.
    running: bool,
}

/// The route each presented Machine's Core takes Group edits over, by Machine. A Machine
/// whose Core this window can't identify is its own route.
struct EditRoutes(BTreeMap<MachineKey, MachineKey>);

impl EditRoutes {
    fn route(&self, machine: MachineKey) -> MachineKey {
        self.0.get(&machine).copied().unwrap_or(machine)
    }
}

/// One Group edit for one Machine, with the Workspace or Group it names for a result line.
struct GroupEdit {
    machine: MachineKey,
    label: String,
    mutation: Mutation,
}

enum EditResult {
    Done,
    Refused(&'static str),
    Unconfirmed,
}

/// What a Core answered a repair of its copy of a Group with.
#[derive(PartialEq, Eq)]
struct Repaired {
    name: (u64, String),
    /// Each member's identity and Group version.
    members: BTreeSet<(Id, u64)>,
}

/// One repair of a Core's copy of a Group's name, waiting for its answer.
struct Repair {
    name: (u64, String),
    /// The Workspaces there that carried the Group when the repair was sent, each at its Group
    /// version: the ones its answer covers. A member that leaves and rejoins before the answer
    /// is read returns at a newer Group version, so the answer does not cover it.
    members: BTreeSet<(Id, u64)>,
    answer: OutcomeOwner,
    completion: async_channel::Receiver<Result<RetainedOutcome, WorkspaceRefusalReason>>,
}

struct PendingEdit {
    edits: WorkspaceEditSource,
    updates: WorkspaceEditNotifications,
    answer: OutcomeOwner,
    completion: async_channel::Receiver<Result<RetainedOutcome, WorkspaceRefusalReason>>,
}

impl WorkspaceManager {
    /// Each presented Workspace in this window's order, with the Group its Core published.
    fn group_placements(&self) -> Vec<Placed<WorkspaceId>> {
        self.workspaces
            .iter()
            .map(|workspace| Placed {
                workspace: workspace.id(),
                group: self
                    .binding
                    .owning(workspace.id())
                    .and_then(|binding| binding.core_workspace(workspace.id()))
                    .and_then(|core| core.group.clone()),
            })
            .collect()
    }

    /// The sidebar's top-level items, by identity.
    pub(super) fn group_entries(&self) -> Vec<Entry<WorkspaceId>> {
        workspace_groups::arrange(&self.group_placements())
    }

    /// Every presented Workspace in sidebar order, top to bottom, members of collapsed Groups
    /// included. Position shortcuts and the Workspace Switcher number them this way.
    pub(super) fn numbered_workspaces(&self) -> Vec<WorkspaceId> {
        workspace_groups::rows(&self.group_entries())
    }

    /// The sidebar's items: each Workspace in no Group, and each Group with its members.
    pub(super) fn sidebar_items(&self, cx: &App) -> Vec<SidebarItem> {
        let mut rows: BTreeMap<WorkspaceId, WorkspaceRowViewModel> = self
            .sidebar_rows(cx)
            .into_iter()
            .map(|row| (row.workspace_id, row))
            .collect();
        let creates = self.local_core_reachable();
        self.group_entries()
            .into_iter()
            .filter_map(|entry| match entry {
                Entry::Workspace(workspace_id) => {
                    rows.remove(&workspace_id).map(SidebarItem::Workspace)
                }
                Entry::Group(entry) => {
                    let name = SharedString::from(entry.name.name.clone());
                    let members: Vec<WorkspaceRowViewModel> = entry
                        .members
                        .iter()
                        .filter_map(|member| rows.remove(member))
                        .map(|mut row| {
                            row.group = Some((entry.id, name.clone()));
                            row
                        })
                        .collect();
                    let edits_blocker =
                        self.group_holder_blocking(entry.id, cx)
                            .map(|(machine, reason)| GroupEditsBlocker {
                                machine: self.machine_name(machine, cx),
                                reason,
                            });
                    Some(SidebarItem::Group(GroupRowViewModel {
                        group: entry.id,
                        name,
                        expanded: !self.collapsed_groups().contains(&entry.id),
                        members,
                        edits_blocker,
                        creates,
                    }))
                }
            })
            .collect()
    }

    pub(super) fn set_group_expanded(&mut self, group: GroupId, expanded: bool) {
        self.set_group_collapsed(group, !expanded);
    }

    /// Shows a Workspace a collapsed Group hides.
    pub(super) fn expand_group_of(&mut self, workspace_id: WorkspaceId) {
        if let Some(group) = workspace_groups::group_of(&self.group_entries(), workspace_id)
            && self.collapsed_groups().contains(&group.id)
        {
            self.set_group_collapsed(group.id, false);
        }
    }

    /// Moves a Workspace standing alone, or a whole Group, among the sidebar's items.
    pub(super) fn move_sidebar_item(&mut self, item: ItemKey, position: usize) {
        let moved = match item {
            ItemKey::Workspace(workspace_id) => EntryKey::Workspace(workspace_id),
            ItemKey::Group(group) => EntryKey::Group(group),
        };
        if let Some(order) = workspace_groups::move_entry(&self.group_entries(), moved, position) {
            self.arrange_workspaces(&order);
        }
    }

    /// Moves a Workspace among its Group's members.
    pub(super) fn move_group_member(&mut self, workspace_id: WorkspaceId, position: usize) {
        if let Some(order) =
            workspace_groups::move_member(&self.group_entries(), workspace_id, position)
        {
            self.arrange_workspaces(&order);
        }
    }

    /// Puts the presented Workspaces in `order` and records it as this client's order.
    fn arrange_workspaces(&mut self, order: &[WorkspaceId]) {
        for (position, workspace_id) in order.iter().enumerate() {
            if let Err(error) = self.workspaces.move_workspace(*workspace_id, position) {
                Self::report_workspace_error("move", error);
            }
        }
        self.record_display_order();
    }

    /// Whether the Active Workspace has another member in its Group to step to.
    pub(super) fn steps_in_group(&self) -> bool {
        self.workspaces
            .active_workspace_id()
            .and_then(|active| workspace_groups::step_in_group(&self.group_entries(), active, true))
            .is_some()
    }

    /// Next Workspace in Group and Previous Workspace in Group: activates the Active
    /// Workspace's neighbor in its Group in sidebar order, wrapping at either end. Outside a
    /// Group nothing happens.
    pub(super) fn step_in_group(
        &mut self,
        forward: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(active) = self.workspaces.active_workspace_id() else {
            return;
        };
        let Some(target) = workspace_groups::step_in_group(&self.group_entries(), active, forward)
        else {
            return;
        };
        if self.activate_workspace(target, window, cx) {
            self.expand_group_of(target);
            self.focus(window, cx);
        }
        cx.notify();
    }

    /// `group` as this window presents it now, with its newest name, or why it can't be used: a
    /// Group chosen in a dialog may have ended while the dialog was open, when another client
    /// moved its last member this window reaches out of it.
    pub(super) fn current_group(&self, group: &Group) -> Result<Group, String> {
        self.group_entries()
            .into_iter()
            .find_map(|entry| match entry {
                Entry::Group(entry) if entry.id == group.id => Some(entry.name),
                _ => None,
            })
            .ok_or_else(|| {
                format!(
                    "The Group \u{201c}{}\u{201d} has ended: no Workspace is in it anymore.",
                    group.name
                )
            })
    }

    /// The Group the Active Workspace is in, with its newest name.
    pub(super) fn active_group(&self) -> Option<Group> {
        let active = self.workspaces.active_workspace_id()?;
        workspace_groups::group_of(&self.group_entries(), active).map(|group| group.name.clone())
    }

    /// New Workspace in Group and New Scratch Workspace in Group: creates a Local Workspace as
    /// the creation Command does, whose Core puts it in `group` as it creates it.
    pub(super) fn create_workspace_in_group(
        &mut self,
        group: Group,
        creation: WorkspaceCreation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if creation != WorkspaceCreation::Scratch {
            self.sidebar.update(cx, |sidebar, cx| {
                sidebar.dismiss_editing(window, cx);
            });
        }
        self.start_workspace_creation(creation, String::new(), Some(group), window, cx);
    }

    /// The edit that puts a Workspace in `group`, or in none, fenced to the Group version its
    /// Core published.
    fn group_mutation(&self, workspace_id: WorkspaceId, group: Option<Group>) -> Option<Mutation> {
        let core = self
            .binding
            .owning(workspace_id)?
            .core_workspace(workspace_id)?;
        Some(Mutation::SetWorkspaceGroup {
            workspace: core.id,
            version: core.group_version,
            group,
        })
    }

    /// A Workspace's name, with its Machine's, for a result line.
    fn workspace_label(&self, workspace_id: WorkspaceId, cx: &App) -> String {
        let name = self
            .workspaces
            .workspace(workspace_id)
            .map(|workspace| workspace.name().to_owned())
            .unwrap_or_default();
        let machine = self.owning_machine(workspace_id).unwrap_or_else(|| {
            crate::desktop_profile::DesktopPresentation::get(cx)
                .wording()
                .this_computer
                .to_owned()
        });
        format!("\u{201c}{name}\u{201d} ({machine})")
    }

    /// Why one of these Workspaces' Cores can't take a Group edit now.
    fn group_edit_blocker(&self, workspaces: &[WorkspaceId]) -> Option<&'static str> {
        workspaces.iter().find_map(|workspace_id| {
            let Some(binding) = self.binding.owning(*workspace_id) else {
                return Some("A Workspace is no longer available.");
            };
            binding.group_edit_blocker()
        })
    }

    /// Group N Workspaces…: names a new Group and puts the selected Workspaces in it. Each
    /// leaves the Group it was in.
    pub(super) fn request_new_group(
        &mut self,
        workspaces: Vec<WorkspaceId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(reason) = self.group_edit_blocker(&workspaces) {
            Self::show_unavailable_with_title(
                "Couldn\u{2019}t Group Workspaces",
                reason,
                window,
                cx,
            );
            return;
        }
        let order = self.numbered_workspaces();
        let mut workspaces = workspaces;
        workspaces.sort_by_key(|workspace_id| order.iter().position(|id| id == workspace_id));
        self.present_group_name(
            "New Group",
            "Create",
            String::new(),
            move |manager, name, window, cx| {
                let Some(id) = new_group_id() else {
                    return;
                };
                let group = Group {
                    id,
                    name,
                    named_at: now_millis(),
                };
                manager.put_in_group(&workspaces, &group, window, cx);
            },
            window,
            cx,
        );
    }

    /// Puts each Workspace in `group`, which it leaves its own Group for.
    fn put_in_group(
        &mut self,
        workspaces: &[WorkspaceId],
        group: &Group,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let routes = self.edit_routes(cx);
        let mut seen = BTreeSet::new();
        let edits = workspaces
            .iter()
            .filter_map(|workspace_id| {
                let machine = routes.route(self.binding.owner(*workspace_id)?);
                let mutation = self.group_mutation(*workspace_id, Some(group.clone()))?;
                // One Workspace two routes present is edited once, over its Core's one route.
                let Mutation::SetWorkspaceGroup { workspace, .. } = &mutation else {
                    return None;
                };
                seen.insert((machine, *workspace)).then(|| GroupEdit {
                    machine,
                    label: self.workspace_label(*workspace_id, cx),
                    mutation,
                })
            })
            .collect();
        self.submit_group_edits("Couldn\u{2019}t Change Groups", edits, window, cx);
    }

    /// Remove from "<Group>": the Workspace leaves its Group.
    pub(super) fn remove_from_group(
        &mut self,
        workspace_id: WorkspaceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(reason) = self.group_edit_blocker(&[workspace_id]) {
            Self::show_unavailable_with_title(
                "Couldn\u{2019}t Remove from Group",
                reason,
                window,
                cx,
            );
            return;
        }
        let Some(owner) = self.binding.owner(workspace_id) else {
            return;
        };
        let machine = self.edit_routes(cx).route(owner);
        let label = self.workspace_label(workspace_id, cx);
        if let Some(mutation) = self.group_mutation(workspace_id, None) {
            self.submit_group_edits(
                "Couldn\u{2019}t Remove from Group",
                vec![GroupEdit {
                    machine,
                    label,
                    mutation,
                }],
                window,
                cx,
            );
        }
    }

    /// Move to Group…: chooses one of this window's Groups, or names a new one, for a
    /// Workspace.
    pub(super) fn request_move_to_group(
        &mut self,
        workspace_id: WorkspaceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(reason) = self.group_edit_blocker(&[workspace_id]) {
            Self::show_unavailable_with_title("Couldn\u{2019}t Move to Group", reason, window, cx);
            return;
        }
        let entries = self.group_entries();
        let current = workspace_groups::group_of(&entries, workspace_id).map(|group| group.id);
        let choices: Vec<GroupChoice> = entries
            .iter()
            .filter_map(|entry| match entry {
                Entry::Group(group) if Some(group.id) != current => Some(group),
                _ => None,
            })
            .map(|group| GroupChoice {
                group: group.name.clone(),
                members: group
                    .members
                    .iter()
                    .filter_map(|member| self.workspaces.workspace(*member))
                    .map(|member| member.name().to_owned())
                    .collect(),
            })
            .collect();
        let Some(handle) = window.window_handle().downcast::<Self>() else {
            return;
        };
        let body = cx.new(|_| MoveToGroupBody {
            choices,
            selected: None,
            completion: None,
        });
        let dialog = Dialog::new(
            ModalId::new("move-to-group"),
            "Move to Group",
            "Move to Group",
            vec![
                ModalAction::new(
                    MoveAction::Move,
                    "Move",
                    ModalActionRole::Affirmative,
                    "move-to-group-move",
                )
                .enabled(false)
                .default_action(true)
                .with_emphasis(ModalActionEmphasis::Prominent),
                ModalAction::new(
                    MoveAction::NewGroup,
                    "New Group\u{2026}",
                    ModalActionRole::Affirmative,
                    "move-to-group-new-group",
                ),
                ModalAction::new(
                    MoveAction::Cancel,
                    "Cancel",
                    ModalActionRole::Cancel,
                    "move-to-group-cancel",
                ),
            ],
            DialogInitialFocus::Action(MoveAction::Cancel),
        )
        .body(body.clone());
        let result_body = body.clone();
        let completion = self.with_sidebar_rename_held(
            window,
            cx,
            move |outcome: DialogOutcome<MoveAction>, cx| {
                let action = match outcome {
                    DialogOutcome::Completed { action_id, .. } => action_id,
                    _ => MoveAction::Cancel,
                };
                let chosen = result_body.read(cx).chosen();
                let _ = handle.update(cx, |manager, window, cx| match (action, chosen) {
                    (MoveAction::Move, Some(group)) => match manager.current_group(&group) {
                        Ok(group) => manager.put_in_group(&[workspace_id], &group, window, cx),
                        Err(reason) => {
                            Self::show_unavailable_with_title(
                                "Couldn\u{2019}t Move to Group",
                                &reason,
                                window,
                                cx,
                            );
                        }
                    },
                    (MoveAction::NewGroup, _) => {
                        // The name dialog opens once this one has closed.
                        cx.defer_in(window, move |manager, window, cx| {
                            manager.request_new_group(vec![workspace_id], window, cx);
                        });
                    }
                    _ => {}
                });
            },
            |window, cx, on_result| {
                dialog.present(window, cx, |_, _, _| DialogCloseDecision::Allow, on_result)
            },
        );
        if let Ok(completion) = completion {
            body.update(cx, |body, _| body.completion = Some(completion));
        }
    }

    /// The name dialog that creates or renames a Group. Its confirm button waits for a name.
    fn present_group_name(
        &mut self,
        title: &'static str,
        confirm: &'static str,
        initial: String,
        on_name: impl FnOnce(&mut Self, String, &mut Window, &mut Context<Self>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(handle) = window.window_handle().downcast::<Self>() else {
            return;
        };
        let body = cx.new(|cx| GroupNameBody::new(initial, window, cx));
        let focus = body.read(cx).input.read(cx).focus_handle();
        let enabled = body.read(cx).name(cx).is_some();
        let dialog = Dialog::new(
            ModalId::new("group-name"),
            title,
            title,
            vec![
                ModalAction::new(
                    NameAction::Confirm,
                    confirm,
                    ModalActionRole::Affirmative,
                    "group-name-confirm",
                )
                .enabled(enabled)
                .default_action(true)
                .with_emphasis(ModalActionEmphasis::Prominent),
                ModalAction::new(
                    NameAction::Cancel,
                    "Cancel",
                    ModalActionRole::Cancel,
                    "group-name-cancel",
                ),
            ],
            DialogInitialFocus::Body(focus),
        )
        .body(body.clone());
        let result_body = body.clone();
        let completion = self.with_sidebar_rename_held(
            window,
            cx,
            move |outcome: DialogOutcome<NameAction>, cx| {
                if !matches!(
                    outcome,
                    DialogOutcome::Completed {
                        action_id: NameAction::Confirm,
                        ..
                    }
                ) {
                    return;
                }
                let Some(name) = result_body.read(cx).name(cx) else {
                    return;
                };
                let _ = handle.update(cx, |manager, window, cx| on_name(manager, name, window, cx));
            },
            |window, cx, on_result| {
                dialog.present(window, cx, |_, _, _| DialogCloseDecision::Allow, on_result)
            },
        );
        if let Ok(completion) = completion {
            body.update(cx, |body, _| body.completion = Some(completion));
        }
    }

    /// The one route each Core this window presents takes Group edits over. Two Saved
    /// Connections may reach one Core, as one over the local network and one over Tailscale
    /// do, and each presents it. A Group edit goes to each Core once, over its first route that
    /// takes edits now, else its first route.
    fn edit_routes(&self, cx: &App) -> EditRoutes {
        let mut chosen = BTreeMap::<Id, MachineKey>::new();
        let mut routes = BTreeMap::new();
        for key in self.binding.keys() {
            let Some(core) = self
                .binding
                .origin(key)
                .and_then(|origin| super::desktop_requests::presented_core(origin, cx))
            else {
                continue;
            };
            let takes_edits = |key: MachineKey| {
                self.binding
                    .get(key)
                    .is_some_and(|binding| binding.group_edit_blocker().is_none())
            };
            let route = chosen.entry(core).or_insert(key);
            if !takes_edits(*route) && takes_edits(key) {
                *route = key;
            }
            routes.insert(key, core);
        }
        EditRoutes(
            routes
                .into_iter()
                .map(|(key, core)| (key, chosen[&core]))
                .collect(),
        )
    }

    /// The Machines whose Cores hold a Workspace in `group`, each with the name it holds and
    /// whether it takes edits now, each Core over its one edit route. Detached Workspaces
    /// count, because each Core edits all of its Workspaces in the Group at once.
    fn group_holders(&self, group: Id, cx: &App) -> Vec<(MachineKey, bool, Group)> {
        let routes = self.edit_routes(cx);
        self.binding
            .iter()
            .filter(|(key, _)| routes.route(*key) == *key)
            .flat_map(|(key, binding)| {
                let reachable = binding.group_edit_blocker().is_none();
                binding
                    .latest_inventory()
                    .into_iter()
                    .flat_map(|inventory| &inventory.workspaces)
                    .filter_map(|workspace| workspace.group.clone())
                    .filter(|held| held.id == group)
                    .map(move |held| (key, reachable, held))
            })
            .collect()
    }

    pub(super) fn perform_group_command(
        &mut self,
        group: GroupId,
        command: GroupMenuCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let entries = self.group_entries();
        let Some(entry) = entries.iter().find_map(|entry| match entry {
            Entry::Group(entry) if entry.id == group => Some(entry.clone()),
            _ => None,
        }) else {
            return;
        };
        match command {
            GroupMenuCommand::NewWorkspace => {
                self.focus(window, cx);
                self.create_workspace_in_group(entry.name, WorkspaceCreation::Local, window, cx);
            }
            GroupMenuCommand::NewScratchWorkspace => {
                self.create_workspace_in_group(entry.name, WorkspaceCreation::Scratch, window, cx);
            }
            GroupMenuCommand::Rename => {
                if let Some(reason) = self.group_holders_blocker(group, cx) {
                    Self::show_unavailable_with_title(
                        "Couldn\u{2019}t Rename Group",
                        reason,
                        window,
                        cx,
                    );
                    return;
                }
                self.present_group_name(
                    "Rename Group",
                    "Rename",
                    entry.name.name.clone(),
                    move |manager, name, window, cx| {
                        manager.rename_group(group, name, window, cx);
                    },
                    window,
                    cx,
                );
            }
            GroupMenuCommand::Ungroup => {
                let name = entry.name.name.clone();
                self.submit_to_group_holders(
                    "Couldn\u{2019}t Ungroup",
                    group,
                    |machine| GroupEdit {
                        machine,
                        label: format!("\u{201c}{name}\u{201d}"),
                        mutation: Mutation::Ungroup { group },
                    },
                    window,
                    cx,
                );
            }
            GroupMenuCommand::Detach => self.detach_workspaces(entry.members, window, cx),
            GroupMenuCommand::Kill => match entry.members.as_slice() {
                [workspace_id] => {
                    self.request_close(CloseTarget::KillWorkspace(*workspace_id), window, cx);
                }
                _ => self.request_batch_kill(entry.members, window, cx),
            },
        }
    }

    /// The Workspaces of `machine`'s Core that carry `group`, each with its Group version, as
    /// it published them last.
    fn group_members_on(&self, machine: MachineKey, group: Id) -> BTreeSet<(Id, u64)> {
        self.binding
            .get(machine)
            .and_then(|binding| binding.latest_inventory())
            .into_iter()
            .flat_map(|inventory| &inventory.workspaces)
            .filter(|workspace| {
                workspace
                    .group
                    .as_ref()
                    .is_some_and(|held| held.id == group)
            })
            .map(|workspace| (workspace.id, workspace.group_version))
            .collect()
    }

    /// Each Machine whose Core holds a Workspace in `group`, once, over its one edit route.
    fn holder_machines(&self, group: Id, cx: &App) -> Vec<MachineKey> {
        let mut machines: Vec<MachineKey> = self
            .group_holders(group, cx)
            .into_iter()
            .map(|(machine, _, _)| machine)
            .collect();
        machines.dedup();
        machines
    }

    /// Why a Core this window reaches that holds `group` can't take an edit now: the first such
    /// Machine's reason. Rename Group and Ungroup change every holder or none, so one holder
    /// that isn't connected holds them all.
    pub(super) fn group_holders_blocker(&self, group: Id, cx: &App) -> Option<&'static str> {
        self.group_holder_blocking(group, cx)
            .map(|(_, reason)| reason)
    }

    /// The first Machine holding `group` whose Core can't take an edit now, with its reason.
    fn group_holder_blocking(&self, group: Id, cx: &App) -> Option<(MachineKey, &'static str)> {
        self.holder_machines(group, cx)
            .into_iter()
            .find_map(|machine| {
                let Some(binding) = self.binding.get(machine) else {
                    return Some((machine, "The Machine is no longer available."));
                };
                binding.group_edit_blocker().map(|reason| (machine, reason))
            })
    }

    /// The name this window presents for `machine`: a paired Machine's own, else this
    /// computer's.
    fn machine_name(&self, machine: MachineKey, cx: &App) -> SharedString {
        self.binding
            .origin(machine)
            .and_then(super::MachineOrigin::remote_name)
            .map_or_else(
                || {
                    crate::desktop_profile::DesktopPresentation::get(cx)
                        .wording()
                        .this_computer
                        .into()
                },
                SharedString::from,
            )
    }

    /// Sends `edit`'s change to every Core this window reaches that holds `group`, checking
    /// each one's connection first. While any isn't connected, nothing is sent and its reason
    /// is presented under `title`.
    fn submit_to_group_holders(
        &mut self,
        title: &'static str,
        group: Id,
        edit: impl Fn(MachineKey) -> GroupEdit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(reason) = self.group_holders_blocker(group, cx) {
            Self::show_unavailable_with_title(title, reason, window, cx);
            return;
        }
        let edits = self
            .holder_machines(group, cx)
            .into_iter()
            .map(edit)
            .collect();
        self.submit_group_edits(title, edits, window, cx);
    }

    /// Renames a Group on every Core this window reaches that holds it, or on none.
    fn rename_group(
        &mut self,
        group: Id,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let named_at = now_millis();
        self.submit_to_group_holders(
            "Couldn\u{2019}t Rename Group",
            group,
            |machine| GroupEdit {
                machine,
                label: format!("\u{201c}{name}\u{201d}"),
                mutation: Mutation::RenameGroup {
                    group,
                    name: name.clone(),
                    named_at,
                },
            },
            window,
            cx,
        );
    }

    /// Copies each Group's newest name to every Core this window reaches that holds an older
    /// one, so every client presents the same name. Every client and Core orders names by
    /// [`Group::named_after`] and a repair carries the newest name's own time, so a repair never
    /// makes a name newer and two clients repairing at once write the same name. A Group whose
    /// holders don't all take edits now is not repaired: one that isn't connected or is
    /// restarting may hold a newer name than this window read.
    pub(super) fn repair_group_names(&mut self, cx: &App) {
        self.settle_repairs();
        let groups: BTreeSet<Id> = self
            .group_entries()
            .into_iter()
            .filter_map(|entry| match entry {
                Entry::Group(group) => Some(group.id),
                Entry::Workspace(_) => None,
            })
            .collect();
        for group in groups {
            let holders = self.group_holders(group, cx);
            let Some((newest, stale)) = workspace_groups::stale_names(
                holders
                    .iter()
                    .map(|(machine, reachable, held)| (*machine, *reachable, held)),
            ) else {
                continue;
            };
            for machine in stale {
                let name = (newest.named_at, newest.name.clone());
                let current = Repaired {
                    name: name.clone(),
                    members: self.group_members_on(machine, group),
                };
                if self.groups.repairing.contains_key(&(machine, group))
                    || self.groups.repaired.get(&(machine, group)) == Some(&current)
                {
                    continue;
                }
                let Some(binding) = self.binding.get_mut(machine) else {
                    continue;
                };
                // A Core busy with another edit is repaired at a later reading.
                let Ok(reservation) = binding.reserve_group_edits() else {
                    continue;
                };
                let answer = binding.edits().owner();
                // A repair presents nothing: the next reading shows whether it took.
                let Ok(completion) = binding.submit_group_edit(
                    Mutation::RenameGroup {
                        group,
                        name: newest.name.clone(),
                        named_at: newest.named_at,
                    },
                    answer.ticket(),
                    &reservation,
                ) else {
                    continue;
                };
                self.groups.repairing.insert(
                    (machine, group),
                    Repair {
                        name,
                        members: current.members,
                        answer,
                        completion,
                    },
                );
            }
        }
    }

    /// Settles each repair whose answer arrived. A repair its Core answered is not asked again
    /// for the same name. One that was dropped before it was sent, or whose Machine is no longer
    /// connected to answer it, is forgotten, so the next reading asks again.
    fn settle_repairs(&mut self) {
        let repairing = std::mem::take(&mut self.groups.repairing);
        for ((machine, group), repair) in repairing {
            match repair.completion.try_recv() {
                Ok(Ok(answer)) => {
                    repair.answer.presented();
                    if answer.outcome == Outcome::Missing {
                        self.groups.repaired.remove(&(machine, group));
                    } else {
                        self.groups.repaired.insert(
                            (machine, group),
                            Repaired {
                                name: repair.name,
                                members: repair.members,
                            },
                        );
                    }
                }
                Ok(Err(_)) | Err(async_channel::TryRecvError::Closed) => {}
                Err(async_channel::TryRecvError::Empty) => {
                    let connected = self
                        .binding
                        .get(machine)
                        .is_some_and(|binding| binding.connected());
                    if connected {
                        self.groups.repairing.insert((machine, group), repair);
                    }
                }
            }
        }
    }

    /// Sends `edits`, one Machine's in turn and Machines independently, and presents any that
    /// did not take under `title`. Every Machine's Core is held for these edits before the first
    /// is sent: while any one isn't live and free, nothing is sent and its reason is presented,
    /// so a Core busy finishing another edit never refuses its part after another Core applied
    /// its own.
    fn submit_group_edits(
        &mut self,
        title: &'static str,
        edits: Vec<GroupEdit>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if edits.is_empty() {
            return;
        }
        if self.groups.running {
            Self::show_unavailable_with_title(
                "Group Change in Progress",
                "Wait for the current change to finish, then try again.",
                window,
                cx,
            );
            return;
        }
        let Some(handle) = window.window_handle().downcast::<Self>() else {
            return;
        };
        let mut machines = BTreeMap::<MachineKey, Vec<_>>::new();
        for (order, edit) in edits.into_iter().enumerate() {
            machines
                .entry(edit.machine)
                .or_default()
                .push((order, edit));
        }
        let mut held = Vec::with_capacity(machines.len());
        for (machine, edits) in machines {
            let reservation = self
                .binding
                .get(machine)
                .ok_or("The Machine is no longer available.")
                .and_then(crate::ui::workspaces::Workspaces::reserve_group_edits);
            match reservation {
                Ok(reservation) => held.push((reservation, edits)),
                Err(reason) => {
                    // Every reservation taken so far drops here, before anything was sent.
                    drop(held);
                    let detail = format!("{}: {reason}", self.machine_name(machine, cx));
                    Self::show_unavailable_with_title(title, &detail, window, cx);
                    return;
                }
            }
        }
        self.groups.running = true;
        let tasks: Vec<_> = held
            .into_iter()
            .map(|(reservation, edits)| {
                cx.spawn(async move |_, cx| {
                    let mut results = Vec::with_capacity(edits.len());
                    // Why this Machine's remaining edits are not sent, once one is.
                    let mut stopped: Option<&'static str> = None;
                    for (index, (order, edit)) in edits.into_iter().enumerate() {
                        let label = edit.label.clone();
                        // Each edit after the first goes once the Core has finished the one
                        // before, which it answers before it is free again.
                        if index > 0
                            && stopped.is_none()
                            && let Err(interruption) = reservation.idle().await
                        {
                            stopped = Some(match interruption {
                                ReservationInterrupted::Disconnected => NOT_SENT_DISCONNECTED,
                                ReservationInterrupted::Restarting => {
                                    "SpaceTerm Core began restarting before the change was sent."
                                }
                            });
                        }
                        let (result, answer) = if let Some(reason) = stopped {
                            (EditResult::Refused(reason), None)
                        } else {
                            let pending = handle.update(cx, |manager, window, cx| {
                                manager.submit_group_edit(edit, &reservation, window, cx)
                            });
                            match pending {
                                Ok(Ok(pending)) => pending.wait().await,
                                Ok(Err(reason)) => (EditResult::Refused(reason), None),
                                Err(_) => break,
                            }
                        };
                        if matches!(result, EditResult::Unconfirmed) {
                            stopped.get_or_insert(NOT_SENT_DISCONNECTED);
                        }
                        results.push((order, label, result, answer));
                    }
                    // The Core takes other edits again once this Machine's are answered.
                    drop(reservation);
                    results
                })
            })
            .collect();
        cx.spawn(async move |_, cx| {
            let mut results = Vec::new();
            for task in tasks {
                results.extend(task.await);
            }
            results.sort_by_key(|(order, ..)| *order);
            let _ = handle.update(cx, |manager, window, cx| {
                manager.present_group_results(title, results, window, cx);
            });
        })
        .detach();
    }

    fn submit_group_edit(
        &mut self,
        edit: GroupEdit,
        reservation: &EditReservation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<PendingEdit, &'static str> {
        let binding = self
            .binding
            .get_mut(edit.machine)
            .ok_or("The Machine is no longer available.")?;
        let edits = binding.edits();
        let updates = binding.subscribe();
        let answer = edits.owner();
        let completion = binding.submit_group_edit(edit.mutation, answer.ticket(), reservation)?;
        self.sync_workspaces(edit.machine, window, cx);
        Ok(PendingEdit {
            edits,
            updates,
            answer,
            completion,
        })
    }

    fn present_group_results(
        &mut self,
        title: &'static str,
        results: Vec<(usize, String, EditResult, Option<OutcomeOwner>)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.groups.running = false;
        cx.notify();
        if results
            .iter()
            .all(|(_, _, result, _)| matches!(result, EditResult::Done))
        {
            return;
        }
        let lines: Vec<SharedString> = results
            .iter()
            .map(|(_, label, result, _)| {
                let status = match result {
                    // Beside a change that did not take, each that did says so.
                    EditResult::Done => "Changed.",
                    EditResult::Refused(reason) => *reason,
                    EditResult::Unconfirmed => {
                        "SpaceTerm couldn\u{2019}t confirm the change. Check the sidebar when the Machine reconnects."
                    }
                };
                SharedString::from(format!("{label}: {status}"))
            })
            .collect();
        let owners: Vec<_> = results
            .into_iter()
            .filter_map(|(_, _, _, answer)| answer)
            .map(OutcomeOwner::lifecycle)
            .collect();
        let dialog = Dialog::new(
            ModalId::new("group-edit-result"),
            title,
            title,
            vec![ModalAction::new(
                (),
                "OK",
                ModalActionRole::Cancel,
                "group-edit-result-ok",
            )],
            DialogInitialFocus::Action(()),
        )
        .description("Some changes were refused or could not be confirmed.")
        .body(cx.new(|_| GroupResultList(lines)));
        let _ = self.with_sidebar_rename_held(
            window,
            cx,
            |_, _| {},
            |window, cx, on_result| {
                dialog.present_with_lifecycle(
                    window,
                    cx,
                    |_, _, _| DialogCloseDecision::Allow,
                    on_result,
                    move |event, cx| {
                        for owner in &owners {
                            owner(event, cx);
                        }
                    },
                )
            },
        );
    }
}

impl PendingEdit {
    async fn wait(self) -> (EditResult, Option<OutcomeOwner>) {
        let result = loop {
            let snapshot = self.edits.snapshot();
            if let Ok(answer) = self.completion.try_recv() {
                break edit_result(answer);
            }
            if !snapshot.connected {
                break EditResult::Unconfirmed;
            }
            let next = futures_lite::future::race(
                async {
                    Some(
                        self.completion
                            .recv()
                            .await
                            .map_or(EditResult::Unconfirmed, edit_result),
                    )
                },
                async {
                    self.updates
                        .recv()
                        .await
                        .err()
                        .map(|_| EditResult::Unconfirmed)
                },
            )
            .await;
            if let Some(result) = next {
                break result;
            }
        };
        let owner = match result {
            EditResult::Done => {
                self.answer.presented();
                None
            }
            EditResult::Refused(_) => Some(self.answer),
            EditResult::Unconfirmed => None,
        };
        (result, owner)
    }
}

fn edit_result(answer: Result<RetainedOutcome, WorkspaceRefusalReason>) -> EditResult {
    match answer {
        Ok(answer) => match answer.outcome {
            Outcome::Accepted { .. } => EditResult::Done,
            Outcome::Missing => {
                EditResult::Refused("The Workspace or Group is no longer available.")
            }
            Outcome::Conflict => EditResult::Refused(
                "Another device changed its Group first. Review the sidebar and try again.",
            ),
            _ => EditResult::Refused("SpaceTerm Core refused the change."),
        },
        Err(WorkspaceRefusalReason::Value) => {
            EditResult::Refused("SpaceTerm couldn\u{2019}t submit the change.")
        }
        Err(reason) => EditResult::Refused(reason.explanation()),
    }
}

/// A new Group identity, or `None` when the system offers no random bytes.
fn new_group_id() -> Option<Id> {
    let mut id = [0; 32];
    getrandom::fill(&mut id).ok()?;
    Some(id)
}

/// Now, in Unix milliseconds, which a Group's name carries as the time it was set.
fn now_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
        })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum NameAction {
    Confirm,
    Cancel,
}

/// The name dialog's field.
struct GroupNameBody {
    input: Entity<TextInput>,
    completion: Option<DialogCompletion>,
}

impl GroupNameBody {
    fn new(initial: String, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| {
            TextInput::new("group-name-input", "Group name", initial, window, cx)
                .variant(TextInputVariant::Bare)
                .input_length_limit(Some(MAXIMUM_NAME_BYTES))
                .return_behavior(TextInputReturnBehavior::Propagate)
                .escape_behavior(TextInputEscapeBehavior::Propagate)
                .debug_selector("group-name-input")
        });
        cx.subscribe_in(
            &input,
            window,
            |body, _, event: &TextInputEvent, window, cx| {
                if matches!(event, TextInputEvent::ValueChanged(_)) {
                    let enabled = body.name(cx).is_some();
                    if let Some(completion) = &body.completion {
                        let _ = completion.set_action_enabled(
                            &NameAction::Confirm,
                            enabled,
                            window,
                            cx,
                        );
                    }
                }
            },
        )
        .detach();
        input.update(cx, |input, cx| input.select_all(cx));
        Self {
            input,
            completion: None,
        }
    }

    /// The trimmed name, or `None` while it is empty.
    fn name(&self, cx: &App) -> Option<String> {
        let name = self.input.read(cx).value().trim();
        (!name.is_empty()).then(|| name.to_owned())
    }
}

impl Render for GroupNameBody {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let appearance = crate::ui::appearance::shared_chrome(cx);
        let colors = appearance.host_colors(spaceterm_ui::ControlHost::Floating);
        let focus = self.input.read(cx).focus_handle();
        div()
            .flex()
            .flex_col()
            .gap(appearance.spacing(5.0))
            .child(
                div()
                    .chrome_text(appearance.typography.style(TextRole::Body))
                    .text_color(gpui_color(colors.text_muted))
                    .child("Name"),
            )
            .child(
                spaceterm_ui::field_frame(
                    "group-name-input-frame",
                    &focus,
                    spaceterm_ui::FieldState::default(),
                    crate::ui::chrome_geometry::RadiusRole::Control.pixels(),
                    cx,
                )
                .h(appearance.height(28.0, 13.0))
                .w_full()
                .min_w_0()
                .flex()
                .items_center()
                .px(appearance.spacing(8.0))
                .chrome_text(appearance.typography.style(TextRole::Body))
                .text_color(gpui_color(colors.text))
                .on_click(move |_, window, cx| {
                    focus.focus(window, cx);
                    cx.stop_propagation();
                })
                .child(self.input.clone()),
            )
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum MoveAction {
    Move,
    NewGroup,
    Cancel,
}

/// One Group the Move to Group dialog offers.
struct GroupChoice {
    group: Group,
    members: Vec<String>,
}

/// The Move to Group dialog's list: each of this window's Groups with a few member names.
struct MoveToGroupBody {
    choices: Vec<GroupChoice>,
    selected: Option<usize>,
    completion: Option<DialogCompletion>,
}

impl MoveToGroupBody {
    fn chosen(&self) -> Option<Group> {
        Some(self.choices.get(self.selected?)?.group.clone())
    }
}

impl Render for MoveToGroupBody {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let appearance = crate::ui::appearance::shared_chrome(cx);
        let colors = appearance.host_colors(spaceterm_ui::ControlHost::Floating);
        if self.choices.is_empty() {
            return div()
                .chrome_text(appearance.typography.style(TextRole::Secondary))
                .text_color(gpui_color(colors.text_muted))
                .child("There are no other Groups. Choose New Group to make one.")
                .into_any_element();
        }
        div()
            .id("move-to-group-list")
            .role(accesskit::Role::ListBox)
            .aria_label("Groups")
            .flex()
            .flex_col()
            .gap(px(2.0))
            .children(self.choices.iter().enumerate().map(|(index, choice)| {
                let selected = self.selected == Some(index);
                let shown = choice.members.len().min(LISTED_MEMBERS);
                let mut members = choice.members[..shown].join(", ");
                if choice.members.len() > shown {
                    members.push_str(&format!(", and {} more", choice.members.len() - shown));
                }
                let name = choice.group.name.clone();
                div()
                    .id(("move-to-group-choice", index))
                    .debug_selector(move || format!("move-to-group-choice-{index}"))
                    .role(accesskit::Role::ListBoxOption)
                    .aria_label(SharedString::from(format!("{name}, {members}")))
                    .aria_selected(selected)
                    .w_full()
                    .px(appearance.spacing(8.0))
                    .py(appearance.spacing(4.0))
                    .rounded(crate::ui::chrome_geometry::RadiusRole::Control.pixels())
                    .cursor_pointer()
                    .when(selected, |row| {
                        row.bg(gpui_color(colors.row_selected_background))
                    })
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .chrome_text(appearance.typography.style(TextRole::BodyEmphasis))
                            .text_color(gpui_color(if selected {
                                colors.row_selected_foreground
                            } else {
                                colors.text
                            }))
                            .truncate()
                            .child(name),
                    )
                    .child(
                        div()
                            .chrome_text(appearance.typography.style(TextRole::Secondary))
                            .text_color(gpui_color(if selected {
                                colors.row_selected_secondary
                            } else {
                                colors.text_muted
                            }))
                            .truncate()
                            .child(members),
                    )
                    .on_click(cx.listener(move |body, _, window, cx| {
                        body.selected = Some(index);
                        if let Some(completion) = &body.completion {
                            let _ =
                                completion.set_action_enabled(&MoveAction::Move, true, window, cx);
                        }
                        cx.notify();
                    }))
            }))
            .into_any_element()
    }
}

/// The lines of a Group edit result.
struct GroupResultList(Vec<SharedString>);

impl Render for GroupResultList {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let appearance = crate::ui::appearance::chrome(cx);
        div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .children(self.0.iter().enumerate().map(|(index, line)| {
                div()
                    .id(("group-edit-result", index))
                    .role(accesskit::Role::Label)
                    .aria_value(line.clone())
                    .chrome_text(appearance.typography.style(TextRole::Body))
                    .whitespace_normal()
                    .child(line.clone())
            }))
    }
}
