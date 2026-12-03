//! Workspace sidebar presentation and transient interaction lifecycle.
//! Workspace policy stays with the application; the sidebar emits typed requests.
#[cfg(test)]
mod motion_tests;
mod text;
mod view;

use super::drag_and_drop::{DragPreview, DragSession, ReorderableStrip};
use super::sidebar_motion::{Reveal, SidebarFrame, SidebarMotion};
use super::workspace_chrome::{
    WorkspaceChromeIdentity, WorkspaceChromeLayout, WorkspaceChromeStatus,
};
use super::workspace_creation::WorkspaceCreation;
use super::workspace_status::{WorkspaceStatusPaint, resolve as resolve_workspace_status};
use super::{WORKSPACE_SIDEBAR_DEFAULT_WIDTH, WORKSPACE_SIDEBAR_MINIMUM_WIDTH};
use crate::appearance::ChromeColors;
use crate::appearance::Color;
use crate::domain::{MachineConnectionPhase, WorkspaceId};
use gpui::prelude::*;
use gpui::{
    AnyElement, App, Context, DispatchPhase, Entity, EntityId, EventEmitter, FocusHandle,
    KeyDownEvent, Modifiers, MouseButton, MouseMoveEvent, MouseUpEvent, Pixels, Render,
    ScrollHandle, SharedString, WeakEntity, Window, canvas, div, point, px,
};
use spaceterm_ui::{
    AnchoredAlignment, AnchoredPlacement, AnchoredPlacementConfig, ButtonSize, ButtonVariant,
    ContextMenu, CustomIconName, Icon, IconButton, IconName, Menu, MenuEntry, MenuLifecycleEvent,
    MenuSize, OverlayScrollbar, OverlayScrollbarEvent, ResizeAxis, ResizeFinishReason,
    ResizeHandle, ResizeHandleEvent, ResizeHandleTarget, ResizeInputSource, ScrollMetrics,
    TextInput, TextInputEvent, TextInputVariant, Tooltip, TooltipTargetVisibility,
    dismiss_active_menu,
};
use std::{collections::BTreeSet, ops::RangeInclusive};

const CHROME_DIVIDER_SIZE: f32 = super::control_theme::resize_handle::VISIBLE_THICKNESS;
const SIDEBAR_FOOTER_HORIZONTAL_PADDING: f32 = 4.0;

/// A Workspace Group's identity, which every member's Core carries.
pub(super) type GroupId = spaceterm_core::hierarchy::Id;

#[derive(Clone)]
pub(super) enum SidebarEvent {
    Activate {
        workspace_id: WorkspaceId,
        focus_pane: bool,
    },
    Command {
        workspace_id: WorkspaceId,
        command: WorkspaceMenuCommand,
    },
    BatchCommand {
        workspaces: Vec<WorkspaceId>,
        command: WorkspaceBatchCommand,
    },
    GroupCommand {
        group: GroupId,
        command: GroupMenuCommand,
    },
    SetGroupExpanded {
        group: GroupId,
        expanded: bool,
    },
    Rename {
        workspace_id: WorkspaceId,
        name: String,
        /// The name version the draft began at, for a Workspace a SpaceTerm Server owns. The
        /// draft keeps it so a rename published while the editor was open conflicts instead of
        /// being silently overwritten.
        version: Option<u64>,
    },
    /// Moves a Workspace that stands alone, or a whole Group, to `position` among the sidebar's
    /// top-level items.
    MoveItem {
        item: ItemKey,
        position: usize,
    },
    /// Moves a Workspace to `position` among its Group's members.
    MoveMember {
        workspace_id: WorkspaceId,
        position: usize,
    },
    Create(WorkspaceCreation),
    FocusChanged,
    LayoutChanged,
    FocusPane,
}
impl EventEmitter<SidebarEvent> for WorkspaceSidebar {}

/// Minimum Workspace row height before semantic text requires more room.
pub(super) const SIDEBAR_ROW_HEIGHT: f32 = 58.0;
pub(super) const SIDEBAR_ROW_TITLE_LINE_PADDING: f32 = 6.0;
pub(super) const SIDEBAR_ROW_DETAIL_LINE_PADDING: f32 = 3.0;
pub(super) const SIDEBAR_ROW_LINE_GAP: f32 = 2.0;
/// The air a row's content keeps inside the chip that carries its selection.
pub(super) const SIDEBAR_ROW_CHIP_PADDING: f32 = 6.0;
/// The vertical inset of the chip that carries a row's selection.
pub(super) const SIDEBAR_ROW_SELECTION_INSET_Y: f32 = 3.0;
/// The footer's height, which holds Settings and the Create Workspace menu.
pub(super) const SIDEBAR_FOOTER_HEIGHT: f32 = 40.0;
pub(super) const SIDEBAR_MAXIMUM_WIDTH: f32 = 420.0;
pub(super) const TERMINAL_CONTENT_MINIMUM_WIDTH: f32 = 240.0;
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum WorkspaceMenuCommand {
    NewTab,
    /// Presents the New Worktree dialog for the Workspace's repository.
    NewWorktree,
    PinDirectory,
    UnpinDirectory,
    /// Asks to delete the Worktree the Workspace is pinned to, with every Workspace pinned in it.
    RemoveWorktree,
    /// Presents the Move to Group dialog.
    MoveToGroup,
    RemoveFromGroup,
    Reconnect,
    /// Starts This Mac's SpaceTerm Core after the person stopped it.
    StartCore,
    /// Removes this client's Workspace Attachment, leaving the Workspace and its Terminal
    /// Sessions running on its server. It has no default Shortcut.
    Detach,
    Close,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum WorkspaceBatchCommand {
    /// Presents the name dialog for a new Group of the selected Workspaces.
    Group,
    Detach,
    Kill,
}

/// What a Group row's menu asks of the application.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum GroupMenuCommand {
    NewWorkspace,
    NewScratchWorkspace,
    Rename,
    Ungroup,
    Detach,
    Kill,
}

/// A SpaceTerm Server, by the route this client reaches it.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(crate) enum MachineTarget {
    Local,
    Direct(crate::direct_connections::DirectRouteId),
}

/// Whether a Workspace pinned to a Worktree other than the Main Worktree offers Remove
/// Worktree, and why not.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum WorktreeRemoval {
    Allowed,
    Locked,
    /// Another removal is being checked or run. One runs at a time.
    RemovalRunning,
    /// This client has no writer for the owning server, or shared edits wait for a connection
    /// or the previous server answer.
    NeedsCore,
}

#[derive(Clone, Copy)]
enum RowMenuCommand {
    Workspace(WorkspaceMenuCommand),
    Rename,
}

/// What a Group row's menu offers, which the sidebar acts on itself or asks the application for.
#[derive(Clone, Copy)]
enum GroupRowCommand {
    Group(GroupMenuCommand),
    ToggleExpanded,
}

struct WorkspaceRenameState {
    workspace_id: WorkspaceId,
    initial_value: String,
    /// The name version the row showed when editing began, kept for a Workspace.
    version: Option<u64>,
    input: Entity<TextInput>,
    focus_handle: FocusHandle,
    context_menu_open: bool,
    /// How many window modals borrow the keyboard and return it to the draft when they close.
    modal_holds: usize,
    /// Whether finishing returns focus to the sidebar rather than the Pane.
    return_to_sidebar: bool,
}

#[derive(Clone, PartialEq)]
pub(super) struct WorkspaceRowViewModel {
    pub(super) workspace_id: WorkspaceId,
    pub(super) name: SharedString,
    pub(super) path: SharedString,
    pub(super) machine: Option<SharedString>,
    pub(super) tooltip: SharedString,
    pub(super) pinned: bool,
    pub(super) remote_connection_phase: Option<MachineConnectionPhase>,
    /// The branch or Pull Request that ends line 2, after the directory.
    pub(super) repository: Option<crate::repository_status::presentation::SidebarBadge>,
    /// The Workspace reads a repository its server can create Worktrees in.
    pub(super) creates_worktrees: bool,
    /// Present for a Workspace pinned to a Worktree other than its repository's Main Worktree.
    pub(super) worktree_removal: Option<WorktreeRemoval>,
    /// Whether the menu offers Unpin Directory: a pinned Workspace on this client's own Machine
    /// whose Pinned Directory is not a Worktree.
    pub(super) unpins: bool,
    /// The Group the Workspace is in, by its identity and the name the sidebar presents.
    pub(super) group: Option<(GroupId, SharedString)>,
    pub(super) active: bool,
    /// Present when a SpaceTerm Server owns the Workspace, which changes what its row offers.
    pub(super) binding: Option<WorkspaceRow>,
}

/// Names a Workspace's origin wherever the sidebar and the Tab strip describe it.
pub(super) const CORE_WORKSPACE_BADGE: &str = "SpaceTerm Core";

/// What a server Workspace's row presents and offers.
///
/// A shared edit goes to the server, so Rename, the pin commands, and Kill Workspace wait while
/// this client is offline or an earlier edit is unanswered. Its Repository Status and Worktrees
/// are what the owning server read; Worktree writes use that server too.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct WorkspaceRow {
    /// The name version the server published, which a rename draft keeps from the moment it
    /// begins.
    pub(super) name_version: u64,
    /// Whether a shared edit can be asked for now.
    pub(super) edits: bool,
    /// Why a shared edit is unavailable, for a disabled command and its row status.
    pub(super) edits_reason: &'static str,
    /// Why a batch Kill cannot capture this Workspace's current Terminal Sessions yet.
    pub(super) batch_kill_blocked: Option<&'static str>,
    /// The short status line 2 shows in place of the directory while an edit that changes this
    /// row waits, or after the server connection was lost.
    pub(super) status: Option<crate::ui::workspaces::WorkspaceRowStatus>,
    /// Whether this client can change its Workspace Attachments now. Detaching needs no server,
    /// so being offline never withholds it; an attachment write SpaceTerm could not confirm does,
    /// until SpaceTerm reopens.
    pub(super) detaches: bool,
    /// The person stopped this computer's server, which owns the Workspace.
    pub(super) stopped: bool,
}

/// A Workspace Group as the sidebar presents it: one row naming it, and its members below.
#[derive(Clone, PartialEq)]
pub(super) struct GroupRowViewModel {
    pub(super) group: GroupId,
    pub(super) name: SharedString,
    pub(super) expanded: bool,
    /// The members this client presents, in its order.
    pub(super) members: Vec<WorkspaceRowViewModel>,
    /// Why Rename Group and Ungroup wait: a Machine holding the Group that is not connected,
    /// detached members included, or `None` while every one takes edits. Kill waits only for
    /// the members it closes.
    pub(super) edits_blocker: Option<GroupEditsBlocker>,
    /// Whether this client can create a Workspace now.
    pub(super) creates: bool,
}

/// A Machine holding a Group that takes no edits now, and why.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct GroupEditsBlocker {
    pub(super) machine: SharedString,
    pub(super) reason: &'static str,
}

/// One top-level item of the sidebar: a Workspace in no Group, or a Group with its members.
#[derive(Clone, PartialEq)]
#[expect(
    clippy::large_enum_variant,
    reason = "the Workspace Manager builds and compares every item each frame; boxing each row \
              would allocate once per Workspace"
)]
pub(super) enum SidebarItem {
    Workspace(WorkspaceRowViewModel),
    Group(GroupRowViewModel),
}

impl SidebarItem {
    pub(super) fn key(&self) -> ItemKey {
        match self {
            Self::Workspace(row) => ItemKey::Workspace(row.workspace_id),
            Self::Group(group) => ItemKey::Group(group.group),
        }
    }

    /// The Workspace rows this item presents, top to bottom, collapsed members included.
    pub(super) fn rows(&self) -> &[WorkspaceRowViewModel] {
        match self {
            Self::Workspace(row) => std::slice::from_ref(row),
            Self::Group(group) => &group.members,
        }
    }

    fn section(&self) -> Option<&GroupRowViewModel> {
        match self {
            Self::Workspace(_) => None,
            Self::Group(group) => Some(group),
        }
    }
}

/// A top-level item by identity.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) enum ItemKey {
    Workspace(WorkspaceId),
    Group(GroupId),
}

impl ItemKey {
    /// A number for element identities.
    fn number(self) -> u64 {
        match self {
            Self::Workspace(workspace_id) => workspace_id.get(),
            Self::Group(group) => group_number(group),
        }
    }
}

/// A Group's number for element identities.
fn group_number(group: GroupId) -> u64 {
    let mut bytes = [0; 8];
    bytes.copy_from_slice(&group[..8]);
    u64::from_le_bytes(bytes) | (1 << 63)
}

/// One row the keyboard can stand on.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum SidebarRowKey {
    Workspace(WorkspaceId),
    Group(GroupId),
}

struct OpenRowMenu {
    anchor: SidebarRowKey,
    batch: Option<BTreeSet<WorkspaceId>>,
}

impl OpenRowMenu {
    fn targets(&self, key: SidebarRowKey) -> bool {
        self.anchor == key
            || matches!(key, SidebarRowKey::Workspace(id) if self.batch.as_ref().is_some_and(|batch| batch.contains(&id)))
    }
}

/// One row of an item, by what it shows.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum GroupRow {
    /// The row that heads the item: a Workspace standing alone, or a Group's own row.
    Header,
    Member(WorkspaceId),
}

/// A member row below a Group row, with its position among the members and their count.
type MemberRowContent<'a> = (&'a WorkspaceRowViewModel, (usize, usize));

/// How one item moves as its member rows disclose, come, and go.
struct GroupMotion {
    /// How far the member rows are disclosed. One progress moves the chevron's turn, the member
    /// rows' reveal, and the items below.
    disclosed: Reveal,
    /// The Group the item last presented, kept while its rows close after the item leaves.
    section: Option<GroupRowViewModel>,
    /// The item's rows while its member rows are drawn, as they grow in and close. It starts
    /// afresh each time they are disclosed, so disclosure never reads as rows arriving. A member
    /// drag reorders it.
    rows: ReorderableStrip<GroupRow>,
    /// The rows that left the item, which draw in their closing places.
    departed: std::collections::HashMap<GroupRow, WorkspaceRowViewModel>,
    /// The item's rows as last painted.
    items: ScrollHandle,
    /// How the current frame presents the item.
    frame: GroupFrame,
    /// Whether the member rows are disclosing in the current frame, or finished in it.
    opening: bool,
}

/// How one frame presents an item.
#[derive(Clone, Copy, Debug, PartialEq)]
struct GroupFrame {
    disclosed: SidebarFrame,
}

impl GroupFrame {
    /// An item shown at rest with `section`.
    fn at_rest(section: Option<&GroupRowViewModel>) -> Self {
        let shown = section.is_some_and(|section| section.expanded);
        Self {
            disclosed: SidebarFrame {
                reveal: if shown { 1.0 } else { 0.0 },
                moving: false,
            },
        }
    }

    fn moving(self) -> bool {
        self.disclosed.moving
    }

    /// Whether the frame draws the member rows, which it does from the first frame that
    /// discloses them to the last that closes them.
    fn draws_members(self) -> bool {
        self.disclosed.reveal > 0.0 || self.disclosed.moving
    }
}

impl GroupMotion {
    /// An item first presented with `section`, at rest.
    fn new(section: Option<&GroupRowViewModel>) -> Self {
        Self {
            disclosed: Reveal::new(section.is_some_and(|section| section.expanded)),
            section: section.cloned(),
            rows: ReorderableStrip::new(gpui::Axis::Vertical),
            departed: std::collections::HashMap::new(),
            items: ScrollHandle::new(),
            frame: GroupFrame::at_rest(section),
            opening: false,
        }
    }

    /// Moves toward presenting `section`, from wherever the item was drawn.
    fn present(
        &mut self,
        section: Option<&GroupRowViewModel>,
        now: std::time::Instant,
        motion: spaceterm_ui::ControlMotion,
    ) {
        let expanded = section.is_some_and(|section| section.expanded);
        let disclosed = self.disclosed.present_at(expanded, true, now, motion);
        self.opening = expanded && (disclosed.moving || self.frame.disclosed.moving);
        self.frame = GroupFrame { disclosed };
        match section {
            Some(section) if self.section.as_ref() != Some(section) => {
                if let Some(previous) = self.section.replace(section.clone()) {
                    let current = member_rows(section)
                        .into_iter()
                        .map(|(row, _)| row)
                        .collect::<Vec<_>>();
                    for (row, (member, _)) in member_rows(&previous) {
                        if !current.contains(&row) {
                            self.departed.insert(row, member.clone());
                        }
                    }
                }
            }
            Some(_) => {}
            None if !self.frame.draws_members() => self.section = None,
            None => {}
        }
    }

    /// The rows the item draws this frame, in order.
    fn row_ids(&self) -> Vec<GroupRow> {
        let mut ids = vec![GroupRow::Header];
        if let Some(section) = self.section.as_ref().filter(|_| self.frame.draws_members()) {
            ids.extend(member_rows(section).into_iter().map(|(row, _)| row));
        }
        ids
    }

    /// Each member row of `section` as the item drew it in its last frame, for the item to keep
    /// drawing as it leaves.
    fn drawn_slots(&self, section: Option<&GroupRowViewModel>, cx: &App) -> Vec<DepartedSlot> {
        let Some(section) = section else {
            return Vec::new();
        };
        let ids = self.row_ids();
        member_rows(section)
            .into_iter()
            .filter_map(|(row, (member, _))| {
                let index = ids.iter().position(|id| *id == row)?;
                // Everything comes from the frame the slot was last painted in.
                let height = self.items.bounds_for_item(index)?.size.height;
                let painted_at = self.rows.painted_at(cx);
                let motion = self.rows.painted_motion(row, cx);
                let reveal = motion.reveal(view::ROW_REVEAL);
                let (before, after) = self.rows.leaving_beside(row);
                let shown = |rows: &[super::drag_and_drop::Leaving<GroupRow>]| {
                    rows.iter()
                        .map(|leaving| {
                            (
                                leaving.id.and_then(|id| self.departed.get(&id)).cloned(),
                                leaving.extent,
                                leaving.opacity_at(painted_at)
                                    * leaving.motion().reveal(view::ROW_REVEAL),
                            )
                        })
                        .collect()
                };
                Some(DepartedSlot {
                    member: member.clone(),
                    height,
                    reveal,
                    grows_from_end: motion.grows_from_end,
                    leading_gap: motion.leading_gap,
                    trailing_gap: motion.trailing_gap,
                    before: shown(before),
                    after: shown(after),
                })
            })
            .collect()
    }

    /// The rows that left from beside `row` and still draw in its closing gaps, before it and
    /// after it, each with how much of it shows from its top. A place with no row to draw, as a
    /// row that returned leaves, stays empty.
    fn departed_beside(
        &self,
        row: GroupRow,
        cx: &App,
    ) -> (Vec<DepartedRow<'_>>, Vec<DepartedRow<'_>>) {
        let (before, after) = self.rows.leaving_beside(row);
        let departed = |rows: &[super::drag_and_drop::Leaving<GroupRow>]| {
            rows.iter()
                .map(|leaving| DepartedRow {
                    row: leaving.id.and_then(|id| self.departed.get(&id)),
                    extent: leaving.extent,
                    opacity: leaving.opacity(cx),
                    motion: leaving.motion(),
                })
                .collect::<Vec<_>>()
        };
        (departed(before), departed(after))
    }
}

/// An item that left the list, as it drew as it left, which fades in its closing gap.
struct DepartedItem {
    item: SidebarItem,
    /// The member rows the item drew below its Group row, as it drew them.
    slots: Vec<DepartedSlot>,
    /// How far the member rows had disclosed.
    disclosed: f32,
    /// The row of the item that carried the selection.
    selected: Option<SidebarRowKey>,
}

/// A member row of an item that left, as the item drew it in its last frame.
struct DepartedSlot {
    member: WorkspaceRowViewModel,
    /// How tall the row's slot was drawn, the gaps it held included.
    height: Pixels,
    /// How opaque the row was as it grew in, and whether it grew from its slot's far end.
    reveal: f32,
    grows_from_end: bool,
    /// How tall the closing gaps before it and after it were drawn.
    leading_gap: Pixels,
    trailing_gap: Pixels,
    /// The rows that had left from beside it and still drew in its gaps, as much of each as
    /// showed and how opaque each was.
    before: Vec<(Option<WorkspaceRowViewModel>, Pixels, f32)>,
    after: Vec<(Option<WorkspaceRowViewModel>, Pixels, f32)>,
}

/// A row that left an item and still draws in a closing gap, as much of it as shows from its
/// top, fading before the gap closes.
struct DepartedRow<'a> {
    row: Option<&'a WorkspaceRowViewModel>,
    extent: Pixels,
    opacity: f32,
    /// How far the row had grown in as it left.
    motion: super::drag_and_drop::ItemMotion,
}

/// Each member row a Group draws below its own row, in order, with what it shows.
fn member_rows(section: &GroupRowViewModel) -> Vec<(GroupRow, MemberRowContent<'_>)> {
    let count = section.members.len();
    section
        .members
        .iter()
        .enumerate()
        .map(|(index, row)| {
            (
                GroupRow::Member(row.workspace_id),
                (row, (index + 1, count)),
            )
        })
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct SidebarLayout {
    pub(super) visible: bool,
    pub(super) width: Pixels,
}

/// What a sidebar drag carries: a top-level item, or a member moving among its Group's members.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DragTarget {
    Item(ItemKey),
    Member(GroupId, WorkspaceId),
}

/// The value a sidebar drag carries, scoped to the sidebar that lists it.
struct DraggedWorkspace {
    target: DragTarget,
    owner: EntityId,
}

/// Owns sidebar layout, scrolling, menus, inline rename, reordering, and focus transitions.
pub(super) struct WorkspaceSidebar {
    items: Vec<SidebarItem>,
    /// The items that left the list, which fade where they stood before their places close.
    departed_items: std::collections::HashMap<ItemKey, DepartedItem>,
    layout: SidebarLayout,
    scroll_handle: ScrollHandle,
    /// Each row's top and bottom within its item, as last painted. An item is one scroll child,
    /// so revealing a row inside a tall Group needs the row's own span.
    row_spans: std::collections::HashMap<SidebarRowKey, (Pixels, Pixels)>,
    scrollbar: Entity<OverlayScrollbar<f32>>,
    focus: FocusHandle,
    /// Whether sidebar focus emphasizes its selection. Keyboard navigation and explicit
    /// selection request it, while interacting with the scrollbar does not.
    focus_visible: bool,
    menu: Option<OpenRowMenu>,
    /// Whether the sidebar had focus when the open menu was requested, so a rename it starts
    /// returns focus to where it was.
    menu_from_sidebar: bool,
    /// The row the keyboard stands on when it is not the derived selection, such as a Group
    /// row.
    cursor: Option<SidebarRowKey>,
    /// An explicit selection may be empty after the person toggles off the last marked row.
    batch_selection: Option<BTreeSet<WorkspaceId>>,
    range_anchor: Option<WorkspaceId>,
    create_workspace_menu_open: bool,
    rename: Option<WorkspaceRenameState>,
    resize_origin: Option<SidebarLayout>,
    suppress_pointer_until_release: bool,
    /// The top-level items, whose selection rests on the item's own row or one of its members.
    workspace_reorder: ReorderableStrip<ItemKey, Option<WorkspaceId>>,
    /// How each item moves as its member rows disclose, come, and go.
    groups: std::collections::HashMap<ItemKey, GroupMotion>,
    /// The Group whose member a drag is moving.
    member_drag: Option<GroupId>,
    /// How the sidebar moves as it shows and hides.
    motion: SidebarMotion,
    /// How the current frame presents the sidebar.
    frame: SidebarFrame,
}

impl WorkspaceSidebar {
    pub(super) fn new(visible: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        // The Workspace Manager draws the sidebar as a cached view.
        super::cached_view::redraw_on_presentation_change(cx);
        let scrollbar = cx.new(|_| {
            OverlayScrollbar::<f32>::new("workspace-scrollbar").accessibility_name("Workspace list")
        });
        cx.subscribe_in(
            &scrollbar,
            window,
            |sidebar, _, event: &OverlayScrollbarEvent<f32>, window, cx| match event {
                OverlayScrollbarEvent::InteractionStarted => {
                    sidebar.focus_visible = false;
                    sidebar.focus.focus(window, cx);
                    cx.emit(SidebarEvent::FocusChanged);
                }
                OverlayScrollbarEvent::OffsetRequested(offset) => {
                    let current = sidebar.scroll_handle.offset();
                    sidebar
                        .scroll_handle
                        .set_offset(point(current.x, px(-*offset)));
                    cx.notify();
                }
            },
        )
        .detach();
        cx.observe_window_bounds(window, |sidebar, window, cx| {
            sidebar.constrain_to_window(window, cx);
        })
        .detach();
        let focus = cx.focus_handle().tab_stop(true);
        cx.on_focus(&focus, window, |_, _, cx| {
            cx.notify();
            cx.emit(SidebarEvent::FocusChanged);
        })
        .detach();
        cx.on_blur(&focus, window, |sidebar: &mut Self, _, cx| {
            // A menu borrows focus and returns it, so the keyboard keeps its row meanwhile.
            if sidebar.menu.is_none() {
                sidebar.cursor = None;
            }
            cx.notify();
            cx.emit(SidebarEvent::FocusChanged);
        })
        .detach();
        Self {
            items: Vec::new(),
            departed_items: std::collections::HashMap::new(),
            layout: SidebarLayout {
                visible,
                width: px(WORKSPACE_SIDEBAR_DEFAULT_WIDTH),
            },
            scroll_handle: ScrollHandle::new(),
            row_spans: std::collections::HashMap::new(),
            scrollbar,
            focus,
            focus_visible: false,
            menu: None,
            menu_from_sidebar: false,
            cursor: None,
            batch_selection: None,
            range_anchor: None,
            create_workspace_menu_open: false,
            rename: None,
            resize_origin: None,
            suppress_pointer_until_release: false,
            workspace_reorder: ReorderableStrip::new(gpui::Axis::Vertical),
            groups: std::collections::HashMap::new(),
            member_drag: None,
            motion: SidebarMotion::new(visible),
            frame: SidebarFrame {
                reveal: if visible { 1.0 } else { 0.0 },
                moving: false,
            },
        }
    }

    /// Presents the sidebar in the current frame, which the Workspace chrome around it follows.
    pub(super) fn present(&mut self, cx: &App) -> SidebarFrame {
        self.frame = self.motion.present(self.layout.visible, cx);
        self.frame
    }

    pub(super) fn dismiss_editing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.rename_is_focused(window) {
            self.focus.focus(window, cx);
        }
        self.rename = None;
        self.menu = None;
        cx.emit(SidebarEvent::FocusChanged);
        cx.notify();
    }

    fn begin_resize(&mut self, source: ResizeInputSource) {
        self.resize_origin = Some(self.layout);
        if source == ResizeInputSource::Pointer {
            self.suppress_pointer_until_release = false;
        }
    }

    /// Ends a resize when a toggle takes the sidebar's width from it. The handle's remaining events
    /// for that interaction change nothing.
    fn end_resize(&mut self) {
        self.resize_origin = None;
    }

    fn finish_resize(
        &mut self,
        source: ResizeInputSource,
        reason: ResizeFinishReason,
    ) -> (bool, Option<SidebarLayout>) {
        if source == ResizeInputSource::Pointer {
            self.suppress_pointer_until_release = !matches!(
                reason,
                ResizeFinishReason::Completed | ResizeFinishReason::PointerButtonLost
            );
        }
        let origin = self.resize_origin.take();
        (
            origin.is_some(),
            origin.filter(|_| reason == ResizeFinishReason::Escape),
        )
    }

    pub(super) fn rename_is_focused(&self, window: &Window) -> bool {
        self.rename
            .as_ref()
            .is_some_and(|rename| rename.focus_handle.is_focused(window))
    }

    /// Keeps an inline rename open while the window modal about to present borrows its keyboard,
    /// so closing the modal sequence returns typing to the draft. A focused rename, or one an
    /// earlier modal already holds, is held. Returns whether this modal holds it.
    pub(super) fn hold_rename_for_modal(&mut self, window: &Window) -> bool {
        let Some(rename) = self
            .rename
            .as_mut()
            .filter(|rename| rename.modal_holds > 0 || rename.focus_handle.is_focused(window))
        else {
            return false;
        };
        rename.modal_holds += 1;
        true
    }

    /// Ends one modal's hold. Once none holds it, a rename the closed modals did not return the
    /// keyboard to finishes as a blur does.
    pub(super) fn release_rename_hold(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(rename) = self.rename.as_mut().filter(|rename| rename.modal_holds > 0) else {
            return;
        };
        rename.modal_holds -= 1;
        if rename.modal_holds > 0 || rename.focus_handle.is_focused(window) {
            return;
        }
        let input_id = rename.input.entity_id();
        let value = rename.input.read(cx).value().to_owned();
        self.finish_rename(input_id, Some(value), false, window, cx);
    }

    fn scrollbar_metrics(&self) -> Option<ScrollMetrics<f32>> {
        let track_height_px = f32::from(self.scroll_handle.bounds().size.height);
        let maximum_offset_px = f32::from(self.scroll_handle.max_offset().y);
        let offset_px = -f32::from(self.scroll_handle.offset().y);
        ScrollMetrics::for_pixels(0.0, track_height_px, maximum_offset_px, offset_px)
    }

    fn sync_scrollbar(&self, cx: &mut App) {
        let metrics = self.scrollbar_metrics();
        self.scrollbar
            .update(cx, |scrollbar, cx| scrollbar.sync(metrics, cx));
    }

    pub(super) fn reveal_scrollbar(&self, cx: &mut App) {
        let metrics = self.scrollbar_metrics();
        self.scrollbar
            .update(cx, |scrollbar, cx| scrollbar.reveal(metrics, cx));
    }
}

impl WorkspaceSidebar {
    fn batch_menu_selection(&self, key: SidebarRowKey) -> Option<&BTreeSet<WorkspaceId>> {
        let SidebarRowKey::Workspace(id) = key else {
            return None;
        };
        self.batch_selection
            .as_ref()
            .filter(|selection| selection.len() > 1 && selection.contains(&id))
    }

    fn request_menu(
        &mut self,
        key: SidebarRowKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.visible_keys().contains(&key) {
            return false;
        }
        // A secondary click highlights the menu targets while preserving selection and stored
        // focus. The keyboard opens the menu from the selected row of the focused sidebar.
        self.menu_from_sidebar = self.focus.is_focused(window);
        self.rename = None;
        self.menu = Some(OpenRowMenu {
            anchor: key,
            batch: self.batch_menu_selection(key).cloned(),
        });
        cx.notify();
        true
    }

    fn handle_menu_lifecycle(
        &mut self,
        key: SidebarRowKey,
        event: MenuLifecycleEvent,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if self.menu.as_ref().is_none_or(|menu| menu.anchor != key) {
            return;
        }
        if matches!(event, MenuLifecycleEvent::Closed(_)) {
            self.menu = None;
            // The keyboard's row outlives the menu only in the sidebar that kept focus.
            if !self.focus.is_focused(window) {
                self.cursor = None;
            }
        }
        cx.emit(SidebarEvent::FocusChanged);
        cx.notify();
    }

    pub(super) fn handle_create_workspace_menu_lifecycle(
        &mut self,
        event: MenuLifecycleEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            MenuLifecycleEvent::Opened => self.create_workspace_menu_open = true,
            MenuLifecycleEvent::Closed(_) => {
                if !self.create_workspace_menu_open {
                    return;
                }
                self.create_workspace_menu_open = false;
            }
        }
        cx.emit(SidebarEvent::FocusChanged);
        cx.notify();
    }

    fn perform_menu_command(
        &mut self,
        workspace_id: WorkspaceId,
        command: RowMenuCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match command {
            RowMenuCommand::Rename => {
                let Some(workspace) = self.row(workspace_id) else {
                    cx.emit(SidebarEvent::FocusChanged);
                    return;
                };
                let name = workspace.name.clone();
                let version = workspace
                    .binding
                    .as_ref()
                    .map(|binding| binding.name_version);
                let input = cx.new(|cx| {
                    TextInput::new("workspace-rename-input", "Workspace name", name, window, cx)
                        .variant(TextInputVariant::Bare)
                        .debug_selector("workspace-rename-input")
                });
                let input_id = input.entity_id();
                cx.subscribe_in(
                    &input,
                    window,
                    move |sidebar, input, event: &TextInputEvent, window, cx| match event {
                        TextInputEvent::Submitted => {
                            let value = input.read(cx).value().to_owned();
                            cx.defer_in(window, move |sidebar, window, cx| {
                                sidebar.finish_rename(input_id, Some(value), true, window, cx);
                            });
                        }
                        TextInputEvent::Cancelled => {
                            cx.defer_in(window, move |sidebar, window, cx| {
                                sidebar.finish_rename(input_id, None, true, window, cx);
                            });
                        }
                        TextInputEvent::FocusLost => {
                            let held = sidebar
                                .rename
                                .as_ref()
                                .filter(|rename| rename.input.entity_id() == input_id)
                                .is_some_and(|rename| {
                                    rename.context_menu_open || rename.modal_holds > 0
                                });
                            if !held {
                                let value = input.read(cx).value().to_owned();
                                cx.defer_in(window, move |sidebar, window, cx| {
                                    sidebar.finish_rename(input_id, Some(value), false, window, cx);
                                });
                            }
                        }
                        TextInputEvent::ContextMenuOpened => {
                            if let Some(rename) = &mut sidebar.rename
                                && rename.input.entity_id() == input_id
                            {
                                rename.context_menu_open = true;
                            }
                        }
                        TextInputEvent::ContextMenuClosed => {
                            let should_finish = sidebar
                                .rename
                                .as_mut()
                                .filter(|rename| rename.input.entity_id() == input_id)
                                .is_some_and(|rename| {
                                    rename.context_menu_open = false;
                                    !rename.focus_handle.is_focused(window)
                                });
                            if should_finish {
                                let value = input.read(cx).value().to_owned();
                                cx.defer_in(window, move |sidebar, window, cx| {
                                    sidebar.finish_rename(input_id, Some(value), false, window, cx);
                                });
                            }
                        }
                        _ => {}
                    },
                )
                .detach();
                self.rename = Some(WorkspaceRenameState {
                    workspace_id,
                    initial_value: input.read(cx).value().to_owned(),
                    // The draft is fenced to the value it opened on, so a rename another client
                    // publishes meanwhile is a conflict rather than something to overwrite.
                    version,
                    focus_handle: input.read(cx).focus_handle(),
                    input,
                    context_menu_open: false,
                    modal_holds: 0,
                    return_to_sidebar: self.menu_from_sidebar,
                });
                cx.emit(SidebarEvent::FocusChanged);
                cx.notify();
                cx.defer_in(window, |sidebar, window, cx| {
                    let Some(rename) = &sidebar.rename else {
                        return;
                    };
                    let input = rename.input.clone();
                    let focus_handle = rename.focus_handle.clone();
                    input.update(cx, |input, cx| input.select_all(cx));
                    focus_handle.focus(window, cx);
                    cx.emit(SidebarEvent::FocusChanged);
                });
            }
            RowMenuCommand::Workspace(command) => cx.emit(SidebarEvent::Command {
                workspace_id,
                command,
            }),
        }
    }
    fn finish_rename(
        &mut self,
        input_id: EntityId,
        value: Option<String>,
        restore_sidebar_focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(rename) = self.rename.as_ref() else {
            return;
        };
        if rename.input.entity_id() != input_id {
            return;
        }
        let workspace_id = rename.workspace_id;
        let version = rename.version;
        if let Some(value) = value
            && value.trim() != rename.initial_value
        {
            cx.emit(SidebarEvent::Rename {
                workspace_id,
                name: value,
                version,
            });
        }
        let return_to_sidebar = rename.return_to_sidebar;
        self.rename = None;
        if restore_sidebar_focus {
            if return_to_sidebar {
                self.focus.focus(window, cx);
            } else {
                cx.emit(SidebarEvent::FocusPane);
            }
        }
        cx.emit(SidebarEvent::FocusChanged);

        cx.notify();
    }
}
pub(super) fn remote_connection_status(phase: MachineConnectionPhase) -> Option<&'static str> {
    match phase {
        MachineConnectionPhase::Connected => None,
        MachineConnectionPhase::Reconnecting => Some("Reconnecting…"),
        MachineConnectionPhase::Disconnected => Some("Not connected"),
        MachineConnectionPhase::Failed => Some("Connection failed"),
    }
}

/// The color line 2 gives a remote Workspace's connection status.
pub(super) fn remote_connection_color(
    phase: MachineConnectionPhase,
    colors: &ChromeColors,
) -> Color {
    match phase {
        MachineConnectionPhase::Reconnecting => colors.info,
        MachineConnectionPhase::Connected => colors.success,
        MachineConnectionPhase::Disconnected => colors.icon_muted,
        MachineConnectionPhase::Failed => colors.error,
    }
}

/// The color of the alert before a remote Workspace's Machine name: orange while the connection
/// is lost or returning, red once it failed, and none while connected.
pub(super) fn connection_alert_color(
    phase: MachineConnectionPhase,
    colors: &ChromeColors,
) -> Option<Color> {
    match phase {
        MachineConnectionPhase::Connected => None,
        MachineConnectionPhase::Reconnecting | MachineConnectionPhase::Disconnected => {
            Some(colors.warning)
        }
        MachineConnectionPhase::Failed => Some(colors.error),
    }
}

fn workspace_row_status_paint(
    proposed: Color,
    selected: bool,
    minimum_contrast: f64,
    colors: &ChromeColors,
) -> WorkspaceStatusPaint {
    let (normal_background, hovered_background) = if selected {
        (
            colors.row_selected_background,
            colors.row_selected_hover_background,
        )
    } else {
        (colors.row_background, colors.row_hover_background)
    };
    resolve_workspace_status(
        proposed,
        normal_background,
        hovered_background,
        minimum_contrast,
    )
}

impl WorkspaceSidebar {
    /// Presents `items` as one list in the order given, whichever servers own their Workspaces.
    /// Returns whether they changed.
    pub(super) fn set_items(&mut self, items: Vec<SidebarItem>, cx: &mut Context<Self>) -> bool {
        // The Workspace Manager sets the items on every render, so only a change redraws the
        // sidebar.
        if self.items == items {
            return false;
        }
        let selected = self.selected_key();
        for departed in std::mem::take(&mut self.items) {
            let key = departed.key();
            if items.iter().any(|item| item.key() == key) {
                continue;
            }
            // An item that leaves keeps what it drew as it left: its rows, how far they had
            // disclosed, and which of them carried the selection.
            let group = self.groups.get(&key);
            let frame = group.map_or_else(
                || GroupFrame::at_rest(departed.section()),
                |group| group.frame,
            );
            let section = departed
                .section()
                .or_else(|| group.and_then(|group| group.section.as_ref()))
                .filter(|_| frame.draws_members());
            let slots = group
                .map(|group| group.drawn_slots(section, cx))
                .unwrap_or_default();
            let selected = selected.filter(|selected| Self::item_holds(&departed, *selected));
            self.departed_items.insert(
                key,
                DepartedItem {
                    item: departed,
                    slots,
                    disclosed: frame.disclosed.reveal,
                    selected,
                },
            );
        }
        self.items = items;
        let present: Vec<WorkspaceId> = self.all_rows().map(|row| row.workspace_id).collect();
        if let Some(selection) = &mut self.batch_selection {
            selection.retain(|id| present.contains(id));
        }
        self.range_anchor = self.range_anchor.filter(|id| present.contains(id));
        if self
            .cursor
            .is_some_and(|cursor| !self.visible_keys().contains(&cursor))
        {
            self.cursor = None;
        }
        cx.notify();
        true
    }

    /// Whether `item` shows the row `key`.
    fn item_holds(item: &SidebarItem, key: SidebarRowKey) -> bool {
        match (item, key) {
            (SidebarItem::Group(group), SidebarRowKey::Group(id)) => group.group == id,
            (_, SidebarRowKey::Workspace(workspace_id)) => item
                .rows()
                .iter()
                .any(|row| row.workspace_id == workspace_id),
            (SidebarItem::Workspace(_), SidebarRowKey::Group(_)) => false,
        }
    }

    /// Every Workspace row, top to bottom, members of collapsed Groups included.
    fn all_rows(&self) -> impl Iterator<Item = &WorkspaceRowViewModel> {
        self.items.iter().flat_map(SidebarItem::rows)
    }

    fn row(&self, workspace_id: WorkspaceId) -> Option<&WorkspaceRowViewModel> {
        self.all_rows().find(|row| row.workspace_id == workspace_id)
    }

    /// The Workspace rows a person sees, top to bottom: members of collapsed Groups are hidden.
    fn shown_rows(&self) -> Vec<&WorkspaceRowViewModel> {
        self.items
            .iter()
            .flat_map(|item| match item {
                SidebarItem::Group(group) if !group.expanded => &[][..],
                item => item.rows(),
            })
            .collect()
    }

    /// The item that shows the row `key`.
    fn item_of(&self, key: SidebarRowKey) -> Option<ItemKey> {
        self.items
            .iter()
            .find(|item| Self::item_holds(item, key))
            .map(SidebarItem::key)
    }

    /// Where the row `key` stands in its item.
    fn group_row(&self, key: SidebarRowKey) -> GroupRow {
        match (key, self.item_of(key)) {
            (SidebarRowKey::Workspace(workspace_id), Some(ItemKey::Group(_))) => {
                GroupRow::Member(workspace_id)
            }
            _ => GroupRow::Header,
        }
    }

    /// The Group that `workspace_id` is a member of.
    fn group_of(&self, workspace_id: WorkspaceId) -> Option<&GroupRowViewModel> {
        self.items.iter().find_map(|item| match item {
            SidebarItem::Group(group)
                if group
                    .members
                    .iter()
                    .any(|member| member.workspace_id == workspace_id) =>
            {
                Some(group)
            }
            _ => None,
        })
    }

    fn collapsed_top_chrome_width(&self, window: &Window, cx: &App) -> Pixels {
        let active = self.all_rows().find(|row| row.active);
        let identity = WorkspaceChromeIdentity {
            name: active.map_or_else(String::new, |row| row.name.to_string()),
            status: active
                .and_then(|row| WorkspaceChromeStatus::resolve(row.remote_connection_phase)),
        };
        WorkspaceChromeLayout::collapsed_width(&identity, window, cx)
    }
}
impl WorkspaceSidebar {
    /// Lifts a row to move it. A Workspace standing alone or a Group row moves among the items;
    /// a member moves among its Group's members. A press that becomes a drag never activates it.
    fn begin_drag(
        &mut self,
        target: DragTarget,
        cursor_offset: gpui::Point<Pixels>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> DragPreview {
        let size = match target {
            DragTarget::Item(item) => self.item_position(item).and_then(|position| {
                self.workspace_reorder
                    .item_size(&self.scroll_handle, item, position)
            }),
            DragTarget::Member(group, workspace_id) => {
                self.groups.get(&ItemKey::Group(group)).and_then(|motion| {
                    let row = GroupRow::Member(workspace_id);
                    let position = motion.row_ids().iter().position(|id| *id == row)?;
                    motion.rows.item_size(&motion.items, row, position)
                })
            }
        };
        match target {
            DragTarget::Item(item) => {
                let session = DragSession::begin(cx, |sidebar: &mut Self, _, cx| {
                    let ids = sidebar.item_ids();
                    sidebar
                        .workspace_reorder
                        .cancel(&sidebar.scroll_handle, &ids, cx);
                    cx.notify();
                });
                let ids = self.item_ids();
                // The lifted copy shows the item's own row alone, without its members.
                let key = match item {
                    ItemKey::Workspace(workspace_id) => SidebarRowKey::Workspace(workspace_id),
                    ItemKey::Group(group) => SidebarRowKey::Group(group),
                };
                let length = self.row_spans.get(&key).map(|(top, bottom)| *bottom - *top);
                self.workspace_reorder.begin(
                    item,
                    length,
                    session,
                    &self.scroll_handle,
                    &ids,
                    window,
                    cx,
                );
            }
            DragTarget::Member(group, workspace_id) => {
                let session = DragSession::begin(cx, move |sidebar: &mut Self, _, cx| {
                    if let Some(motion) = sidebar.groups.get_mut(&ItemKey::Group(group)) {
                        let ids = motion.row_ids();
                        motion.rows.cancel(&motion.items, &ids, cx);
                    }
                    sidebar.member_drag = None;
                    cx.notify();
                });
                if let Some(motion) = self.groups.get_mut(&ItemKey::Group(group)) {
                    let ids = motion.row_ids();
                    motion.rows.begin(
                        GroupRow::Member(workspace_id),
                        None,
                        session,
                        &motion.items,
                        &ids,
                        window,
                        cx,
                    );
                    self.member_drag = Some(group);
                }
            }
        }
        self.drag_to(target, window.mouse_position(), cx);
        cx.notify();
        let sidebar = cx.entity().downgrade();
        let placement = sidebar.clone();
        DragPreview::new(window, cx, move |window, cx| {
            sidebar
                .upgrade()
                .map(|owner| {
                    owner
                        .read(cx)
                        .render_lifted_row(target, size, sidebar.clone(), window, cx)
                })
                .unwrap_or_else(|| div().into_any_element())
        })
        .placed(cursor_offset, move |_, _, cx| {
            let owner = placement.upgrade()?;
            let sidebar = owner.read(cx);
            match target {
                DragTarget::Item(_) => sidebar.workspace_reorder.lifted_origin(),
                DragTarget::Member(group, _) => sidebar
                    .groups
                    .get(&ItemKey::Group(group))
                    .and_then(|motion| motion.rows.lifted_origin()),
            }
        })
    }

    /// The copy of a dragged row that follows the pointer, at the size its row was painted.
    fn render_lifted_row(
        &self,
        target: DragTarget,
        size: Option<gpui::Size<Pixels>>,
        sidebar: WeakEntity<Self>,
        window: &Window,
        cx: &App,
    ) -> AnyElement {
        let appearance = super::appearance::chrome(cx);
        let presentation = crate::desktop_profile::DesktopPresentation::get(cx);
        let row = match target {
            DragTarget::Item(ItemKey::Group(group)) => {
                let Some(SidebarItem::Group(group)) = self
                    .items
                    .iter()
                    .find(|item| item.key() == ItemKey::Group(group))
                else {
                    return div().into_any_element();
                };
                self.render_group_row(
                    group.clone(),
                    view::RowRole::Lifted,
                    view::RowHover {
                        level: 1.0,
                        tracker: None,
                    },
                    if group.expanded { 1.0 } else { 0.0 },
                    sidebar,
                    window,
                    appearance,
                    cx,
                )
            }
            DragTarget::Item(ItemKey::Workspace(workspace_id))
            | DragTarget::Member(_, workspace_id) => {
                let Some(row) = self.row(workspace_id).cloned() else {
                    return div().into_any_element();
                };
                self.render_workspace_row(
                    row,
                    view::RowRole::Lifted,
                    view::RowHover {
                        level: 1.0,
                        tracker: None,
                    },
                    sidebar,
                    presentation,
                    window,
                    appearance,
                    cx,
                )
            }
        };
        div()
            .when_some(size, |row, size| row.w(size.width))
            .child(row)
            .into_any_element()
    }

    fn drag_to(
        &mut self,
        target: DragTarget,
        pointer: gpui::Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        match target {
            DragTarget::Item(item) => {
                if self.workspace_reorder.dragged() != Some(item) {
                    return;
                }
                let ids = self.item_ids();
                if self
                    .workspace_reorder
                    .track(&self.scroll_handle, &ids, pointer, cx)
                {
                    cx.notify();
                }
            }
            DragTarget::Member(group, workspace_id) => {
                let Some(motion) = self.groups.get_mut(&ItemKey::Group(group)) else {
                    return;
                };
                if motion.rows.dragged() != Some(GroupRow::Member(workspace_id)) {
                    return;
                }
                let ids = motion.row_ids();
                if motion.rows.track(&motion.items, &ids, pointer, cx) {
                    cx.notify();
                }
            }
        }
    }

    /// Lands the dragged row in the slot marked at the release point and asks the application to
    /// move it. The next items the application supplies confirm or replace this order. A member
    /// released outside its Group stays where it was: joining or leaving a Group is a menu
    /// command.
    fn finish_drag(&mut self, pointer: gpui::Point<Pixels>, cx: &mut Context<Self>) {
        if let Some(item) = self.workspace_reorder.dragged() {
            self.drag_to(DragTarget::Item(item), pointer, cx);
            let ids = self.item_ids();
            let landing = self.workspace_reorder.finish(&self.scroll_handle, &ids, cx);
            if let Some((item, position)) = landing
                && let Some(current) = self.item_position(item)
            {
                let moved = self.items.remove(current);
                self.items.insert(position, moved);
                cx.emit(SidebarEvent::MoveItem { item, position });
            }
            cx.notify();
            return;
        }
        let Some(group) = self.member_drag.take() else {
            return;
        };
        let Some(motion) = self.groups.get_mut(&ItemKey::Group(group)) else {
            return;
        };
        let Some(GroupRow::Member(workspace_id)) = motion.rows.dragged() else {
            return;
        };
        let ids = motion.row_ids();
        if !motion.items.bounds().contains(&pointer) {
            motion.rows.cancel(&motion.items, &ids, cx);
            cx.notify();
            return;
        }
        let _ = motion.rows.track(&motion.items, &ids, pointer, cx);
        // The Group row heads the item, so a member lands below it.
        let landing = motion
            .rows
            .finish(&motion.items, &ids, cx)
            .map(|(_, position)| position.saturating_sub(1));
        if let Some(position) = landing
            && let Some(SidebarItem::Group(entry)) = self
                .items
                .iter_mut()
                .find(|item| item.key() == ItemKey::Group(group))
            && let Some(current) = entry
                .members
                .iter()
                .position(|member| member.workspace_id == workspace_id)
        {
            let position = position.min(entry.members.len() - 1);
            let moved = entry.members.remove(current);
            entry.members.insert(position, moved);
            cx.emit(SidebarEvent::MoveMember {
                workspace_id,
                position,
            });
        }
        cx.notify();
    }

    fn item_ids(&self) -> Vec<ItemKey> {
        self.items.iter().map(SidebarItem::key).collect()
    }

    fn item_position(&self, item: ItemKey) -> Option<usize> {
        self.items
            .iter()
            .position(|candidate| candidate.key() == item)
    }
}

impl Render for WorkspaceSidebar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let ids = self.item_ids();
        self.workspace_reorder
            .refresh(&self.scroll_handle, &ids, window, cx);
        let leaving = self.workspace_reorder.leaving().collect::<Vec<_>>();
        self.departed_items.retain(|item, _| leaving.contains(item));
        if let Some(active) = self
            .all_rows()
            .find(|row| row.active)
            .and_then(|row| self.item_of(SidebarRowKey::Workspace(row.workspace_id)))
        {
            self.workspace_reorder
                .reveal_while_entering(active, &self.scroll_handle, &ids);
        }
        self.present_groups(window, cx);
        // A selection that moves starts from the rect its chip was drawn at, whatever moved
        // under it since, and changes size on its way.
        let selected = self.selected_key().and_then(|key| {
            let item = self.item_of(key)?;
            Some(match self.group_row(key) {
                GroupRow::Member(workspace_id) => (item, Some(workspace_id)),
                GroupRow::Header => (item, None),
            })
        });
        self.workspace_reorder
            .follow_row_selection(selected, window, cx);
        // A selected member row growing in or disclosing stays in view, as a new active
        // Workspace does, once it has been painted.
        if let Some(key) = self.selected_key()
            && let GroupRow::Member(workspace_id) = self.group_row(key)
            && self.row_spans.contains_key(&key)
            && let Some(item) = self.item_of(key)
            && self.groups.get(&item).is_some_and(|group| {
                group.opening || group.rows.is_entering(GroupRow::Member(workspace_id))
            })
        {
            self.reveal_key(key);
        }
        self.sync_scrollbar(cx);
        let hovers = self.row_hovers(window, cx);
        self.render_body(hovers, cx.entity().downgrade(), window, cx)
    }
}

impl WorkspaceSidebar {
    /// Moves each item toward its rows, and keeps frames coming while any moves. An item
    /// presented for the first time starts at rest.
    fn present_groups(&mut self, window: &mut Window, cx: &App) {
        let now = super::drag_and_drop::now(cx);
        let motion = super::drag_and_drop::presence_motion(cx);
        let items = &self.items;
        self.groups
            .retain(|key, _| items.iter().any(|item| item.key() == *key));
        let mut moving = false;
        for item in items {
            let section = item.section();
            let group = self
                .groups
                .entry(item.key())
                .and_modify(|group| group.present(section, now, motion))
                .or_insert_with(|| GroupMotion::new(section));
            moving |= group.frame.moving();
            if group.frame.draws_members() {
                let ids = group.row_ids();
                group.rows.refresh(&group.items, &ids, window, cx);
                let leaving = group.rows.leaving().collect::<Vec<_>>();
                group.departed.retain(|row, _| leaving.contains(row));
            } else {
                group.rows = ReorderableStrip::new(gpui::Axis::Vertical);
                group.departed.clear();
            }
        }
        if moving {
            window.request_animation_frame();
        }
    }

    pub(super) fn set_layout(
        &mut self,
        visible: bool,
        width: Pixels,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let width = width.clamp(
            px(WORKSPACE_SIDEBAR_MINIMUM_WIDTH),
            Self::maximum_width(window),
        );
        if self.layout == (SidebarLayout { visible, width }) {
            return;
        }
        self.layout = SidebarLayout { visible, width };
        if !visible {
            self.scrollbar
                .update(cx, |scrollbar, cx| scrollbar.reset(cx));
        }
        cx.emit(SidebarEvent::LayoutChanged);
        cx.notify();
    }
    /// The widest sidebar the window leaves room for beside the terminal content.
    fn maximum_width(window: &Window) -> Pixels {
        (spaceterm_ui::content_viewport(window).size.width - px(TERMINAL_CONTENT_MINIMUM_WIDTH))
            .min(px(SIDEBAR_MAXIMUM_WIDTH))
            .max(px(WORKSPACE_SIDEBAR_MINIMUM_WIDTH))
    }
    /// The widths a resize may request, including the divider's presented position.
    ///
    /// Every request below the minimum width collapses the sidebar, so the range reaches zero.
    pub(super) fn resize_range(divider_position: Pixels, window: &Window) -> RangeInclusive<f32> {
        0.0..=f32::from(Self::maximum_width(window).max(divider_position))
    }
    fn constrain_to_window(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.layout.visible {
            self.set_layout(true, self.layout.width, window, cx);
        }
    }
    pub(super) fn resize(
        &mut self,
        requested_width: Pixels,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let minimum_width = px(WORKSPACE_SIDEBAR_MINIMUM_WIDTH);
        if requested_width < minimum_width {
            let was_sidebar_focused =
                self.focus.is_focused(window) || self.rename_is_focused(window);
            self.rename = None;
            self.set_layout(false, minimum_width, window, cx);
            if was_sidebar_focused {
                cx.emit(SidebarEvent::FocusPane);
            }
            cx.emit(SidebarEvent::FocusChanged);
            return;
        }

        self.set_layout(true, requested_width, window, cx);
    }

    fn handle_resize_event(
        &mut self,
        event: ResizeHandleEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<f32> {
        let resize_request = matches!(event, ResizeHandleEvent::ResizeRequested { .. });
        match event {
            ResizeHandleEvent::InteractionStarted { source, .. } => {
                self.begin_resize(source);
                cx.emit(SidebarEvent::FocusChanged);
                cx.notify();
            }
            ResizeHandleEvent::ResizeRequested {
                source,
                requested_value,
                ..
            } if source != ResizeInputSource::Pointer || self.is_resizing() => {
                let reveal_width = self
                    .collapsed_top_chrome_width(window, cx)
                    .max(px(WORKSPACE_SIDEBAR_MINIMUM_WIDTH));
                if self.layout.visible || px(requested_value) >= reveal_width {
                    self.resize(px(requested_value), window, cx);
                } else if source == ResizeInputSource::Accessibility && requested_value > 0.0 {
                    // The hidden sidebar publishes zero width, so assistive technology steps up
                    // from zero. Any width above it shows the sidebar at its last width.
                    self.resize(self.layout.width.max(px(requested_value)), window, cx);
                }
            }
            ResizeHandleEvent::ResizeRequested { .. } => {}
            ResizeHandleEvent::ResetRequested { source } => {
                self.resize(px(WORKSPACE_SIDEBAR_DEFAULT_WIDTH), window, cx);
                if source == ResizeInputSource::Pointer {
                    cx.emit(SidebarEvent::FocusPane);
                }
            }
            ResizeHandleEvent::InteractionFinished { source, reason, .. } => {
                let (finished, restore) = self.finish_resize(source, reason);
                if let Some(origin) = restore {
                    self.set_layout(origin.visible, origin.width, window, cx);
                }
                if !finished {
                    return None;
                }
                cx.emit(SidebarEvent::FocusChanged);
                cx.notify();
                if source == ResizeInputSource::Pointer {
                    cx.emit(SidebarEvent::FocusPane);
                }
            }
        }
        resize_request.then(|| f32::from(self.layout.width))
    }
}

impl WorkspaceSidebar {
    fn activate_workspace_row(&mut self, workspace_id: WorkspaceId, cx: &mut Context<Self>) {
        self.clear_workspace_selection();
        self.cursor = None;
        cx.emit(SidebarEvent::Activate {
            workspace_id,
            focus_pane: true,
        });
        cx.notify();
    }

    fn select_workspace_rows(
        &mut self,
        workspace_id: WorkspaceId,
        extend: bool,
        cx: &mut Context<Self>,
    ) {
        if extend {
            let anchor = self
                .batch_selection
                .as_ref()
                .and(self.range_anchor)
                .or_else(|| self.keyboard_workspace())
                .unwrap_or(workspace_id);
            let shown: Vec<WorkspaceId> = self
                .shown_rows()
                .into_iter()
                .map(|row| row.workspace_id)
                .collect();
            let Some(first) = shown.iter().position(|id| *id == anchor) else {
                return;
            };
            let Some(last) = shown.iter().position(|id| *id == workspace_id) else {
                return;
            };
            self.range_anchor = Some(anchor);
            self.batch_selection = Some(
                shown[first.min(last)..=first.max(last)]
                    .iter()
                    .copied()
                    .collect(),
            );
        } else {
            self.range_anchor = Some(workspace_id);
            let initial = self.keyboard_workspace();
            let selection = self
                .batch_selection
                .get_or_insert_with(|| initial.into_iter().collect());
            if !selection.remove(&workspace_id) {
                selection.insert(workspace_id);
            }
        }
        self.cursor = Some(SidebarRowKey::Workspace(workspace_id));
        cx.notify();
    }

    /// The Workspace the keyboard stands on, or `None` on a Group row.
    fn keyboard_workspace(&self) -> Option<WorkspaceId> {
        match self.keyboard_key()? {
            SidebarRowKey::Workspace(workspace_id) => Some(workspace_id),
            SidebarRowKey::Group(_) => None,
        }
    }

    fn click_workspace_row(
        &mut self,
        workspace_id: WorkspaceId,
        modifiers: Modifiers,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if modifiers.shift || spaceterm_ui::PointerConventions::get(cx).activates_link(modifiers) {
            self.select_workspace_rows(workspace_id, modifiers.shift, cx);
            self.take_keyboard(true, window, cx);
        } else {
            self.activate_workspace_row(workspace_id, cx);
        }
    }

    /// A click on a Group row discloses or hides its members and gives it the keyboard.
    fn click_group_row(&mut self, group: GroupId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(expanded) = self.group_expanded(group) else {
            return;
        };
        self.clear_workspace_selection();
        self.cursor = Some(SidebarRowKey::Group(group));
        self.set_expanded(group, !expanded, window, cx);
    }

    fn group_expanded(&self, group: GroupId) -> Option<bool> {
        self.items.iter().find_map(|item| match item {
            SidebarItem::Group(entry) if entry.group == group => Some(entry.expanded),
            _ => None,
        })
    }

    fn select_with_keyboard(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(workspace) = self.keyboard_workspace() else {
            return false;
        };
        let modifiers = event.keystroke.modifiers;
        let keystroke = event.keystroke.key.as_str();
        let toggle = modifiers.number_of_modifiers() == 1
            && spaceterm_ui::PointerConventions::get(cx).activates_link(modifiers);
        let direction = match keystroke {
            "up" => -1,
            "down" => 1,
            _ => 0,
        };
        let extend = modifiers == Modifiers::shift();
        if direction != 0 && (extend || toggle) {
            let shown = self.shown_rows();
            let Some(position) = shown.iter().position(|row| row.workspace_id == workspace) else {
                return false;
            };
            if let Some(row) = position
                .checked_add_signed(direction)
                .and_then(|i| shown.get(i))
            {
                let target = row.workspace_id;
                if extend {
                    self.select_workspace_rows(target, true, cx);
                } else {
                    self.batch_selection
                        .get_or_insert_with(|| BTreeSet::from([workspace]));
                    self.cursor = Some(SidebarRowKey::Workspace(target));
                }
                self.reveal_key(SidebarRowKey::Workspace(target));
            }
        } else if keystroke == "space" && toggle {
            self.select_workspace_rows(workspace, false, cx);
            self.reveal_key(SidebarRowKey::Workspace(workspace));
        } else {
            return false;
        }
        self.focus_visible = true;
        cx.notify();
        window.prevent_default();
        cx.stop_propagation();
        true
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.focus.is_focused(window)
            || self.select_with_keyboard(event, window, cx)
            || event.keystroke.modifiers.modified()
        {
            return;
        }
        let keys = self.visible_keys();
        let Some(current) = self.keyboard_position(&keys) else {
            return;
        };
        let key = keys[current];
        let next = match event.keystroke.key.as_str() {
            "up" => current.saturating_sub(1),
            "down" => (current + 1).min(keys.len() - 1),
            "home" => 0,
            "end" => keys.len() - 1,
            "right" => match key {
                SidebarRowKey::Group(group) if self.group_expanded(group) == Some(false) => {
                    self.cursor = Some(key);
                    self.set_expanded(group, true, window, cx);
                    return;
                }
                SidebarRowKey::Group(_) => (current + 1).min(keys.len() - 1),
                SidebarRowKey::Workspace(_) => current,
            },
            "left" => match key {
                SidebarRowKey::Group(group) if self.group_expanded(group) == Some(true) => {
                    self.cursor = Some(key);
                    self.set_expanded(group, false, window, cx);
                    return;
                }
                SidebarRowKey::Workspace(workspace_id) => self
                    .group_of(workspace_id)
                    .and_then(|group| {
                        keys.iter()
                            .position(|key| *key == SidebarRowKey::Group(group.group))
                    })
                    .unwrap_or(current),
                SidebarRowKey::Group(_) => current,
            },
            "enter" | "space" => {
                match key {
                    // A Group row is a tree parent, so Return and Space toggle it.
                    SidebarRowKey::Group(group) => {
                        self.cursor = Some(key);
                        if let Some(expanded) = self.group_expanded(group) {
                            self.set_expanded(group, !expanded, window, cx);
                        }
                        return;
                    }
                    SidebarRowKey::Workspace(_) if event.keystroke.key == "enter" => {
                        cx.emit(SidebarEvent::FocusPane);
                    }
                    SidebarRowKey::Workspace(_) => return,
                }
                window.prevent_default();
                cx.stop_propagation();
                return;
            }
            "escape" => {
                if self.batch_selection.is_none() {
                    cx.emit(SidebarEvent::FocusPane);
                } else {
                    self.clear_workspace_selection();
                    self.cursor = None;
                    cx.notify();
                }
                window.prevent_default();
                cx.stop_propagation();
                return;
            }
            _ => return,
        };
        self.focus_visible = true;
        self.land_on(keys[next], next != current, cx);
        window.prevent_default();
        cx.stop_propagation();
        cx.notify();
    }

    /// Moves the keyboard to a row. A Workspace becomes active; a Group row only holds the
    /// keyboard.
    fn land_on(&mut self, key: SidebarRowKey, moved: bool, cx: &mut Context<Self>) {
        self.reveal_key(key);
        if !moved {
            return;
        }
        self.clear_workspace_selection();
        self.cursor = Some(key);
        if let SidebarRowKey::Workspace(workspace_id) = key {
            cx.emit(SidebarEvent::Activate {
                workspace_id,
                focus_pane: false,
            });
        }
    }

    fn set_expanded(
        &mut self,
        group: GroupId,
        expanded: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !expanded
            && matches!(self.cursor, Some(SidebarRowKey::Workspace(cursor)) if self.group_of(cursor).is_some_and(|entry| entry.group == group))
        {
            self.cursor = Some(SidebarRowKey::Group(group));
        }
        cx.emit(SidebarEvent::SetGroupExpanded { group, expanded });
        window.prevent_default();
        cx.stop_propagation();
        cx.notify();
    }

    /// Every row the keyboard can stand on, in order.
    fn visible_keys(&self) -> Vec<SidebarRowKey> {
        let mut keys = Vec::new();
        for item in &self.items {
            match item {
                SidebarItem::Workspace(row) => {
                    keys.push(SidebarRowKey::Workspace(row.workspace_id))
                }
                SidebarItem::Group(group) => {
                    keys.push(SidebarRowKey::Group(group.group));
                    if group.expanded {
                        keys.extend(
                            group
                                .members
                                .iter()
                                .map(|member| SidebarRowKey::Workspace(member.workspace_id)),
                        );
                    }
                }
            }
        }
        keys
    }

    /// The row whose selection uses the moving chip. Explicit selections paint on their rows.
    fn selected_key(&self) -> Option<SidebarRowKey> {
        if self.batch_selection.is_some() {
            return None;
        }
        self.keyboard_key()
    }

    /// The keyboard's row, otherwise the Active Workspace's row, or its Group's row while the
    /// Group hides it.
    fn keyboard_key(&self) -> Option<SidebarRowKey> {
        if let Some(cursor) = self.cursor {
            return Some(cursor);
        }
        let row = self.all_rows().find(|row| row.active)?;
        match self.group_of(row.workspace_id) {
            Some(group) if !group.expanded => Some(SidebarRowKey::Group(group.group)),
            _ => Some(SidebarRowKey::Workspace(row.workspace_id)),
        }
    }

    fn clear_workspace_selection(&mut self) {
        self.batch_selection = None;
        self.range_anchor = None;
    }

    pub(super) fn active_workspace_changed(
        &mut self,
        workspace: WorkspaceId,
        cx: &mut Context<Self>,
    ) {
        if self.batch_selection.is_none()
            && self
                .cursor
                .is_some_and(|key| key != SidebarRowKey::Workspace(workspace))
        {
            self.cursor = None;
            cx.notify();
        }
    }

    fn keyboard_position(&self, keys: &[SidebarRowKey]) -> Option<usize> {
        let selected = self.keyboard_key()?;
        keys.iter().position(|key| *key == selected)
    }
}

impl WorkspaceSidebar {
    pub(super) fn layout(&self) -> SidebarLayout {
        self.layout
    }
    pub(super) fn is_focused(&self, window: &Window) -> bool {
        self.focus.is_focused(window)
    }
    /// Gives the sidebar the keyboard, as a restored window does when the sidebar held it. A
    /// sidebar the keyboard brought focus to emphasizes its selection again.
    pub(super) fn take_keyboard(
        &mut self,
        focus_visible: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.layout.visible {
            self.focus_visible = focus_visible;
            self.focus.focus(window, cx);
            cx.notify();
        }
    }
    /// Whether the sidebar has focus that the keyboard brought to it.
    pub(super) fn has_visible_focus(&self, window: &Window) -> bool {
        self.focus_visible && self.is_focused(window)
    }
    pub(super) fn is_resizing(&self) -> bool {
        self.resize_origin.is_some()
    }
    pub(super) fn is_renaming(&self) -> bool {
        self.rename.is_some()
    }
    pub(super) fn menu_open(&self) -> bool {
        self.menu.is_some() || self.create_workspace_menu_open
    }
    pub(super) fn cancel_rename(&mut self, cx: &mut Context<Self>) {
        if self.rename.take().is_some() {
            cx.emit(SidebarEvent::FocusChanged);
            cx.notify();
        }
    }
    pub(super) fn cancel_rename_for(&mut self, workspace_id: WorkspaceId, cx: &mut Context<Self>) {
        if self
            .rename
            .as_ref()
            .is_some_and(|rename| rename.workspace_id == workspace_id)
        {
            self.cancel_rename(cx);
        }
    }
    /// Scrolls the least distance that shows a row whole, or the top of a row taller than the
    /// list. Before the row is painted, the list shows its item instead.
    fn reveal_key(&self, key: SidebarRowKey) {
        let Some(index) = self.item_of(key).and_then(|item| self.item_position(item)) else {
            return;
        };
        let (Some(group), Some(&(top, bottom))) = (
            self.scroll_handle.bounds_for_item(index),
            self.row_spans.get(&key),
        ) else {
            self.scroll_handle.scroll_to_item(index);
            return;
        };
        let viewport = self.scroll_handle.bounds();
        let mut offset = self.scroll_handle.offset();
        let (top, bottom) = (group.top() + top, group.top() + bottom);
        if top + offset.y < viewport.top() || bottom - top > viewport.size.height {
            offset.y = viewport.top() - top;
        } else if bottom + offset.y > viewport.bottom() {
            offset.y = viewport.bottom() - bottom;
        } else {
            return;
        }
        self.scroll_handle.set_offset(offset);
    }

    /// Records where an item painted its rows, as its scroll handle tracked them. `keys` names
    /// each child of the item in order.
    fn record_row_spans(&mut self, item: ItemKey, keys: &[SidebarRowKey]) {
        let children = self.groups.get(&item).map_or_else(Vec::new, |group| {
            (0..group.items.children_count())
                .filter_map(|position| group.items.bounds_for_item(position))
                .collect::<Vec<_>>()
        });
        self.row_spans.retain(|key, _| !keys.contains(key));
        let Some(origin) = children.first().map(|bounds| bounds.top()) else {
            return;
        };
        for (key, bounds) in keys.iter().zip(children) {
            self.row_spans
                .insert(*key, (bounds.top() - origin, bounds.bottom() - origin));
        }
    }

    pub(super) fn reveal_workspace(&self, workspace_id: WorkspaceId, cx: &mut Context<Self>) {
        self.reveal_key(SidebarRowKey::Workspace(workspace_id));
        cx.notify();
    }
    pub(super) fn toggle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let restore = self.is_focused(window) || self.rename_is_focused(window) || self.menu_open();
        if self.layout.visible && self.menu_open() {
            self.menu.take();
            self.create_workspace_menu_open = false;
            dismiss_active_menu(window, cx);
        }
        self.cancel_rename(cx);
        self.motion.expect_change();
        self.end_resize();
        self.set_layout(!self.layout.visible, self.layout.width, window, cx);
        if !self.layout.visible && restore {
            cx.emit(SidebarEvent::FocusPane);
        }
    }
    pub(super) fn toggle_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_focused(window) || self.rename_is_focused(window) {
            self.cancel_rename(cx);
            cx.emit(SidebarEvent::FocusPane);
        } else {
            if !self.layout.visible {
                self.motion.expect_change();
                self.end_resize();
            }
            self.set_layout(true, self.layout.width, window, cx);
            if let Some(active) = self.all_rows().find(|row| row.active) {
                self.reveal_workspace(active.workspace_id, cx);
            }
            self.cursor = None;
            cx.defer_in(window, |sidebar, window, cx| {
                sidebar.focus_visible = true;
                sidebar.focus.focus(window, cx);
                cx.emit(SidebarEvent::FocusChanged);
                cx.notify();
            });
        }
    }
}

#[cfg(test)]
impl WorkspaceSidebar {
    /// How far a Group's member rows are disclosed this frame, which turns its chevron.
    pub(super) fn members_disclosed(&self, group: GroupId) -> Option<f32> {
        self.groups
            .get(&ItemKey::Group(group))
            .map(|group| group.frame.disclosed.reveal)
    }

    pub(super) fn scroll_handle(&self) -> &ScrollHandle {
        &self.scroll_handle
    }
    pub(super) fn focus_handle(&self) -> FocusHandle {
        self.focus.clone()
    }
    pub(super) fn rename_input(&self) -> Option<&Entity<TextInput>> {
        self.rename.as_ref().map(|rename| &rename.input)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_machine_alert_should_warn_while_disconnected_and_alarm_once_failed() {
        let colors = ChromeColors::default();
        assert_eq!(
            connection_alert_color(MachineConnectionPhase::Connected, &colors),
            None
        );
        for phase in [
            MachineConnectionPhase::Reconnecting,
            MachineConnectionPhase::Disconnected,
        ] {
            assert_eq!(connection_alert_color(phase, &colors), Some(colors.warning));
        }
        assert_eq!(
            connection_alert_color(MachineConnectionPhase::Failed, &colors),
            Some(colors.error)
        );
    }

    #[test]
    fn connection_states_should_use_semantic_colors() {
        assert_eq!(
            remote_connection_color(
                MachineConnectionPhase::Reconnecting,
                &ChromeColors::default()
            ),
            ChromeColors::default().info
        );
        assert_eq!(
            remote_connection_color(MachineConnectionPhase::Failed, &ChromeColors::default()),
            ChromeColors::default().error
        );
        assert_eq!(
            remote_connection_color(
                MachineConnectionPhase::Disconnected,
                &ChromeColors::default()
            ),
            ChromeColors::default().icon_muted
        );
    }

    #[test]
    fn semantic_status_paints_should_remain_readable_in_every_row_state() {
        for colors in [
            crate::appearance::builtin_chrome_base(crate::appearance::Appearance::Dark),
            crate::appearance::builtin_chrome_base(crate::appearance::Appearance::Light),
        ] {
            for selected in [false, true] {
                let (normal_background, hovered_background) = if selected {
                    (
                        colors.row_selected_background,
                        colors.row_selected_hover_background,
                    )
                } else {
                    (colors.row_background, colors.row_hover_background)
                };
                for semantic in [colors.info, colors.success, colors.warning, colors.error] {
                    let paint = workspace_row_status_paint(semantic, selected, 4.5, &colors);
                    assert!(paint.normal.contrast_ratio(normal_background) >= 4.5);
                    assert!(paint.hovered.contrast_ratio(hovered_background) >= 4.5);
                }
            }
        }
    }

    #[test]
    fn remote_status_paints_should_preserve_distinct_semantic_states() {
        let colors = ChromeColors::default();
        for selected in [false, true] {
            let reconnecting = workspace_row_status_paint(colors.info, selected, 4.5, &colors);
            let failed = workspace_row_status_paint(colors.error, selected, 4.5, &colors);
            assert_ne!(reconnecting, failed);
        }
    }
}
