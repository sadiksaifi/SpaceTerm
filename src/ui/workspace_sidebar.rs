//! Workspace sidebar presentation and transient interaction lifecycle.
//! Workspace policy stays with the application; the sidebar emits typed requests.
#[cfg(test)]
mod motion_tests;
mod text;
mod view;

use super::drag_and_drop::{DragPreview, DragSession, ReorderableStrip};
use super::sidebar_motion::{SidebarFrame, SidebarMotion};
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
    Rename {
        workspace_id: WorkspaceId,
        name: String,
        /// The name version the draft began at, for a Workspace a SpaceTerm Server owns. The
        /// draft keeps it so a rename published while the editor was open conflicts instead of
        /// being silently overwritten.
        version: Option<u64>,
    },
    /// Moves a Workspace to `position` in the sidebar.
    Move {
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
    PinDirectory,
    UnpinDirectory,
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
    Detach,
    Kill,
}

/// A SpaceTerm Server, by the route this client reaches it.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(crate) enum MachineTarget {
    Local,
    Direct(crate::direct_connections::DirectRouteId),
}

#[derive(Clone, Copy)]
enum RowMenuCommand {
    Workspace(WorkspaceMenuCommand),
    Rename,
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
    /// Whether the menu offers Unpin Directory for a pinned Workspace on this client's own Machine.
    pub(super) unpins: bool,
    pub(super) active: bool,
    /// Present when a SpaceTerm Server owns the Workspace, which changes what its row offers.
    pub(super) binding: Option<WorkspaceRow>,
}

/// Names a Workspace's origin wherever the sidebar and the Tab strip describe it.
pub(super) const CORE_WORKSPACE_BADGE: &str = "SpaceTerm Core";

/// What a server Workspace's row presents and offers.
///
/// A shared edit goes to the server, so Rename, the pin commands, and Kill Workspace wait while
/// this client is offline or an earlier edit is unanswered.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct WorkspaceRow {
    /// The name version the server published, which a rename draft keeps from the moment it
    /// begins.
    pub(super) name_version: u64,
    /// Whether a shared edit can be asked for now.
    pub(super) edits: bool,
    /// Why shared edits are unavailable, announced with disabled commands.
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

struct OpenRowMenu {
    anchor: WorkspaceId,
    batch: Option<BTreeSet<WorkspaceId>>,
}

impl OpenRowMenu {
    fn targets(&self, key: WorkspaceId) -> bool {
        self.anchor == key
            || self
                .batch
                .as_ref()
                .is_some_and(|batch| batch.contains(&key))
    }
}

struct DepartedRow {
    row: WorkspaceRowViewModel,
    selected: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct SidebarLayout {
    pub(super) visible: bool,
    pub(super) width: Pixels,
}

/// The value a sidebar drag carries, scoped to the sidebar that lists it.
struct DraggedWorkspace {
    workspace_id: WorkspaceId,
    owner: EntityId,
}

/// Owns sidebar layout, scrolling, menus, inline rename, reordering, and focus transitions.
pub(super) struct WorkspaceSidebar {
    rows: Vec<WorkspaceRowViewModel>,
    /// The rows fading where they stood before their places close.
    departed_rows: std::collections::HashMap<WorkspaceId, DepartedRow>,
    layout: SidebarLayout,
    scroll_handle: ScrollHandle,
    scrollbar: Entity<OverlayScrollbar<f32>>,
    focus: FocusHandle,
    /// Whether sidebar focus emphasizes its selection. Keyboard navigation and explicit
    /// selection request it, while interacting with the scrollbar does not.
    focus_visible: bool,
    menu: Option<OpenRowMenu>,
    /// Whether the sidebar had focus when the open menu was requested, so a rename it starts
    /// returns focus to where it was.
    menu_from_sidebar: bool,
    /// The row the keyboard stands on when it differs from the Active Workspace.
    cursor: Option<WorkspaceId>,
    /// An explicit selection may be empty after the person toggles off the last marked row.
    batch_selection: Option<BTreeSet<WorkspaceId>>,
    range_anchor: Option<WorkspaceId>,
    create_workspace_menu_open: bool,
    rename: Option<WorkspaceRenameState>,
    resize_origin: Option<SidebarLayout>,
    suppress_pointer_until_release: bool,
    workspace_reorder: ReorderableStrip<WorkspaceId>,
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
            rows: Vec::new(),
            departed_rows: std::collections::HashMap::new(),
            layout: SidebarLayout {
                visible,
                width: px(WORKSPACE_SIDEBAR_DEFAULT_WIDTH),
            },
            scroll_handle: ScrollHandle::new(),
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
    fn batch_menu_selection(&self, key: WorkspaceId) -> Option<&BTreeSet<WorkspaceId>> {
        self.batch_selection
            .as_ref()
            .filter(|selection| selection.len() > 1 && selection.contains(&key))
    }

    fn request_menu(
        &mut self,
        key: WorkspaceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.row(key).is_none() {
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
        key: WorkspaceId,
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
    /// Presents the Workspace rows in the given order. Returns whether they changed.
    pub(super) fn set_rows(
        &mut self,
        rows: Vec<WorkspaceRowViewModel>,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.rows == rows {
            return false;
        }
        let selected = self.selected_key();
        let present: BTreeSet<_> = rows.iter().map(|row| row.workspace_id).collect();
        for row in std::mem::replace(&mut self.rows, rows) {
            let id = row.workspace_id;
            if !present.contains(&id) {
                self.departed_rows.insert(
                    id,
                    DepartedRow {
                        row,
                        selected: selected == Some(id),
                    },
                );
            }
        }
        if let Some(selection) = &mut self.batch_selection {
            selection.retain(|id| present.contains(id));
        }
        self.range_anchor = self.range_anchor.filter(|id| present.contains(id));
        self.cursor = self.cursor.filter(|id| present.contains(id));
        cx.notify();
        true
    }

    fn row(&self, workspace_id: WorkspaceId) -> Option<&WorkspaceRowViewModel> {
        self.rows
            .iter()
            .find(|row| row.workspace_id == workspace_id)
    }

    fn collapsed_top_chrome_width(&self, window: &Window, cx: &App) -> Pixels {
        let active = self.rows.iter().find(|row| row.active);
        let identity = WorkspaceChromeIdentity {
            name: active.map_or_else(String::new, |row| row.name.to_string()),
            status: active
                .and_then(|row| WorkspaceChromeStatus::resolve(row.remote_connection_phase)),
        };
        WorkspaceChromeLayout::collapsed_width(&identity, window, cx)
    }
}
impl WorkspaceSidebar {
    /// Lifts a row for reordering. A press that becomes a drag never activates the row.
    fn begin_drag(
        &mut self,
        workspace_id: WorkspaceId,
        cursor_offset: gpui::Point<Pixels>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> DragPreview {
        let size = self.row_position(workspace_id).and_then(|position| {
            self.workspace_reorder
                .item_size(&self.scroll_handle, workspace_id, position)
        });
        let session = DragSession::begin(cx, |sidebar: &mut Self, _, cx| {
            let ids = sidebar.row_ids();
            sidebar
                .workspace_reorder
                .cancel(&sidebar.scroll_handle, &ids, cx);
            cx.notify();
        });
        let ids = self.row_ids();
        self.workspace_reorder
            .begin(workspace_id, session, &self.scroll_handle, &ids, window, cx);
        self.drag_to(workspace_id, window.mouse_position(), cx);
        cx.notify();
        let sidebar = cx.entity().downgrade();
        let placement = sidebar.clone();
        DragPreview::new(window, cx, move |window, cx| {
            sidebar
                .upgrade()
                .map(|owner| {
                    owner.read(cx).render_lifted_row(
                        workspace_id,
                        size,
                        sidebar.clone(),
                        window,
                        cx,
                    )
                })
                .unwrap_or_else(|| div().into_any_element())
        })
        .placed(cursor_offset, move |_, _, cx| {
            placement
                .upgrade()?
                .read(cx)
                .workspace_reorder
                .lifted_origin()
        })
    }

    /// The copy of a dragged row that follows the pointer, at the size its row was painted.
    fn render_lifted_row(
        &self,
        workspace_id: WorkspaceId,
        size: Option<gpui::Size<Pixels>>,
        sidebar: WeakEntity<Self>,
        window: &Window,
        cx: &App,
    ) -> AnyElement {
        let Some(row) = self.row(workspace_id).cloned() else {
            return div().into_any_element();
        };
        let row = self.render_workspace_row(
            row,
            view::RowRole::Lifted,
            view::RowHover {
                level: 1.0,
                tracker: None,
            },
            sidebar,
            crate::desktop_profile::DesktopPresentation::get(cx),
            window,
            super::appearance::chrome(cx),
            cx,
        );
        div()
            .when_some(size, |row, size| row.w(size.width))
            .child(row)
            .into_any_element()
    }

    fn drag_to(
        &mut self,
        workspace_id: WorkspaceId,
        pointer: gpui::Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        if self.workspace_reorder.dragged() != Some(workspace_id) {
            return;
        }
        let ids = self.row_ids();
        if self
            .workspace_reorder
            .track(&self.scroll_handle, &ids, pointer, cx)
        {
            cx.notify();
        }
    }

    fn finish_drag(&mut self, pointer: gpui::Point<Pixels>, cx: &mut Context<Self>) {
        let Some(workspace_id) = self.workspace_reorder.dragged() else {
            return;
        };
        self.drag_to(workspace_id, pointer, cx);
        let ids = self.row_ids();
        if let Some((workspace_id, position)) =
            self.workspace_reorder.finish(&self.scroll_handle, &ids, cx)
            && let Some(current) = self.row_position(workspace_id)
        {
            let row = self.rows.remove(current);
            self.rows.insert(position, row);
            cx.emit(SidebarEvent::Move {
                workspace_id,
                position,
            });
        }
        cx.notify();
    }

    fn row_ids(&self) -> Vec<WorkspaceId> {
        self.rows.iter().map(|row| row.workspace_id).collect()
    }

    fn row_position(&self, workspace_id: WorkspaceId) -> Option<usize> {
        self.rows
            .iter()
            .position(|row| row.workspace_id == workspace_id)
    }
}

impl Render for WorkspaceSidebar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let ids = self.row_ids();
        self.workspace_reorder
            .refresh(&self.scroll_handle, &ids, window, cx);
        let leaving = self.workspace_reorder.leaving().collect::<Vec<_>>();
        self.departed_rows.retain(|id, _| leaving.contains(id));
        if let Some(active) = self.rows.iter().find(|row| row.active) {
            self.workspace_reorder.reveal_while_entering(
                active.workspace_id,
                &self.scroll_handle,
                &ids,
            );
        }
        self.workspace_reorder
            .follow_selection(self.selected_key(), window, cx);
        self.sync_scrollbar(cx);
        let hovers = self.row_hovers(window, cx);
        self.render_body(hovers, cx.entity().downgrade(), window, cx)
    }
}

impl WorkspaceSidebar {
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
        (window.viewport_size().width - px(TERMINAL_CONTENT_MINIMUM_WIDTH))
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
                .or_else(|| self.keyboard_key())
                .unwrap_or(workspace_id);
            let shown = self.row_ids();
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
            let initial = self.keyboard_key();
            let selection = self
                .batch_selection
                .get_or_insert_with(|| initial.into_iter().collect());
            if !selection.remove(&workspace_id) {
                selection.insert(workspace_id);
            }
        }
        self.cursor = Some(workspace_id);
        cx.notify();
    }

    fn click_workspace_row(
        &mut self,
        workspace_id: WorkspaceId,
        modifiers: Modifiers,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if modifiers.shift || modifiers.platform {
            self.select_workspace_rows(workspace_id, modifiers.shift, cx);
            self.take_keyboard(true, window, cx);
        } else {
            self.activate_workspace_row(workspace_id, cx);
        }
    }

    fn select_with_keyboard(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(workspace) = self.keyboard_key() else {
            return false;
        };
        let modifiers = event.keystroke.modifiers;
        let keystroke = event.keystroke.key.as_str();
        let toggle = modifiers.number_of_modifiers() == 1 && modifiers.platform;
        let direction = match keystroke {
            "up" => -1,
            "down" => 1,
            _ => 0,
        };
        let extend = modifiers == Modifiers::shift();
        if direction != 0 && (extend || toggle) {
            let shown = &self.rows;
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
                    self.cursor = Some(target);
                }
                self.reveal_key(target);
            }
        } else if keystroke == "space" && toggle {
            self.select_workspace_rows(workspace, false, cx);
            self.reveal_key(workspace);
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
        let keys = self.row_ids();
        let Some(current) = self.keyboard_position(&keys) else {
            return;
        };
        let next = match event.keystroke.key.as_str() {
            "up" => current.saturating_sub(1),
            "down" => (current + 1).min(keys.len() - 1),
            "home" => 0,
            "end" => keys.len() - 1,
            "enter" => {
                cx.emit(SidebarEvent::FocusPane);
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

    /// Moves the keyboard to a row and activates its Workspace.
    fn land_on(&mut self, workspace_id: WorkspaceId, moved: bool, cx: &mut Context<Self>) {
        self.reveal_key(workspace_id);
        if moved {
            self.clear_workspace_selection();
            self.cursor = Some(workspace_id);
            cx.emit(SidebarEvent::Activate {
                workspace_id,
                focus_pane: false,
            });
        }
    }

    /// The row whose selection uses the moving chip. Explicit selections paint on their rows.
    fn selected_key(&self) -> Option<WorkspaceId> {
        if self.batch_selection.is_some() {
            return None;
        }
        self.keyboard_key()
    }

    /// The keyboard's row, otherwise the Active Workspace's row.
    fn keyboard_key(&self) -> Option<WorkspaceId> {
        self.cursor.or_else(|| {
            self.rows
                .iter()
                .find(|row| row.active)
                .map(|row| row.workspace_id)
        })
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
        if self.batch_selection.is_none() && self.cursor.is_some_and(|key| key != workspace) {
            self.cursor = None;
            cx.notify();
        }
    }

    fn keyboard_position(&self, keys: &[WorkspaceId]) -> Option<usize> {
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
    fn reveal_key(&self, key: WorkspaceId) {
        if let Some(index) = self.row_position(key) {
            self.scroll_handle.scroll_to_item(index);
        }
    }

    pub(super) fn reveal_workspace(&self, workspace_id: WorkspaceId, cx: &mut Context<Self>) {
        self.reveal_key(workspace_id);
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
            if let Some(active) = self.rows.iter().find(|row| row.active) {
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
