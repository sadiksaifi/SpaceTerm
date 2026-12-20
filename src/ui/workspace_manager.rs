use super::chrome_icons::IconRole;
use super::pane_lifecycle::{PaneConstruction, PaneLifecycleDependencies};
use super::workspace_chrome::{
    TOGGLE_SIZE, WorkspaceChromeIdentity, WorkspaceChromeLayout, WorkspaceChromeStatus,
    WorkspaceChromeStatusHosts,
};
use super::workspace_sidebar::{
    CORE_WORKSPACE_BADGE, SidebarEvent, WorkspaceBatchCommand, WorkspaceMenuCommand,
    WorkspaceRowViewModel, WorkspaceSidebar, remote_connection_status,
};
#[cfg(test)]
use super::workspace_sidebar::{SIDEBAR_MAXIMUM_WIDTH, TERMINAL_CONTENT_MINIMUM_WIDTH};
use crate::platform::terminal_accessibility::TerminalAccessibilityAdapterFactory;
use crate::terminal::native_services::NativeServiceAdapters;
use crate::ui::appearance::gpui_color;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::rc::Rc;

use super::chrome_typography::{ChromeTextStyleExt, TextRole};
use super::directory_picker::{
    CoreDirectorySource, DirectoryPicker, DirectoryPickerEvent, DirectorySelection,
    DirectorySource, LocalDirectorySource,
};
use super::machine_chooser::{MachineChooser, MachineChooserEvent};
use super::terminal_focus::{TerminalFocusBlocker, TerminalFocusCoordinator, WorkspaceFocusOwners};
use super::workspace_creation::WorkspaceCreation;
use super::workspaces::CloseConsent;
use super::{
    ActivateTab1, ActivateTab2, ActivateTab3, ActivateTab4, ActivateTab5, ActivateTab6,
    ActivateTab7, ActivateTab8, ActivateTab9, ActivateWorkspace1, ActivateWorkspace2,
    ActivateWorkspace3, ActivateWorkspace4, ActivateWorkspace5, ActivateWorkspace6,
    ActivateWorkspace7, ActivateWorkspace8, ActivateWorkspace9, ChooseWorkspace, ClosePane,
    CloseTab, CloseTerminalFind, CopySelection, FindNext, FindPrevious, FocusNextPane,
    FocusPaneDown, FocusPaneLeft, FocusPaneRight, FocusPaneUp, FocusPreviousPane, KillWorkspace,
    MoveTabLeft, MoveTabRight, NewRemoteWorkspace, NewScratchWorkspace, NewScratchWorkspaceInGroup,
    NewTab, NewWorkspace, NewWorkspaceInGroup, NewWorktree, NextTab, NextWorkspaceInGroup,
    OpenTerminalFind, PreviousTab, PreviousWorkspaceInGroup, ScrollPageDown, ScrollPageUp,
    ScrollToBottom, ScrollToTop, ShowRepositoryStatus, SplitDown, SplitRight, TERMINAL_KEY_CONTEXT,
    TabManager, TabManagerEvent, TogglePaneZoom, ToggleSidebar, ToggleSidebarFocus,
};
use crate::appearance::Color;
use crate::close_confirmation::{CloseConfirmation, CloseTarget};
use crate::directory_selection::SystemDirectorySelection;
use crate::domain::{
    MachineConnectionPhase, PaneId, TabId, ValidatedLocalDirectory, WorkspaceCollection,
    WorkspaceEntry, WorkspaceError, WorkspaceId,
};
use crate::platform::local_filesystem::{LocalFilesystemAuthority, LocalFilesystemError};
use crate::platform::window_movement::{
    OperatingSystemWindowDragError, OperatingSystemWindowDragPlatform, WindowMoveStart,
};
use crate::settings::sidebar::SidebarState;
use crate::terminal::{
    NativeServiceOrigin, NativeServiceStatus, SelectionCopy, TerminalKeyInputAdapterFactory,
    WorkspaceTerminalSessionFactory,
};
use gpui::prelude::*;

use gpui::{
    Action, AnyElement, App, Context, Edges, Entity, FocusHandle, Pixels, Render, Task, WeakEntity,
    Window, div,
};
use spaceterm_ui::{
    Alert, AlertIntent, AlertOutcome, AnchoredAlignment, AnchoredPlacement,
    AnchoredPlacementConfig, ButtonVariant, ComboBox, ComboBoxCommand, ComboBoxCopy,
    ComboBoxHandle, ComboBoxItem, CommandPaletteReplacementFocus, CustomIconName, Icon, IconButton,
    ModalAction, ModalActionEmphasis, ModalActionIntent, ModalActionRole, ModalId, ModalLayer,
    Tooltip, WindowDragRegion, WindowDragRegionEvent, WindowDragRegionResponse,
    WindowDragRegionStatus, window_combo_box_is_open, window_modal_is_open,
};

#[cfg(test)]
const CHROME_DIVIDER_SIZE: f32 = super::control_theme::resize_handle::VISIBLE_THICKNESS;

fn sidebar_toggle_presentation(sidebar_visible: bool) -> (CustomIconName, &'static str) {
    if sidebar_visible {
        (CustomIconName::PanelLeft, "Hide Sidebar")
    } else {
        (CustomIconName::PanelRight, "Show Sidebar")
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CloseConfirmationAction {
    Confirm,
    Cancel,
}

struct TabManagerCreation {
    workspace_id: WorkspaceId,
    sidebar_visible: bool,
    sidebar_width: Pixels,
    operating_system_window_drag_platform: Rc<dyn OperatingSystemWindowDragPlatform>,
}

#[derive(Clone)]
pub(crate) struct WorkspaceManagerAdapters {
    pub(crate) local_filesystem: LocalFilesystemAuthority,
    pub(crate) key_input: Rc<dyn TerminalKeyInputAdapterFactory>,
    pub(crate) accessibility: Rc<dyn TerminalAccessibilityAdapterFactory>,
    pub(crate) native_services: NativeServiceAdapters,
    pub(crate) lifecycle: PaneLifecycleDependencies,
    pub(crate) directory_selection: Rc<dyn SystemDirectorySelection>,
    pub(crate) window_drag: Rc<dyn OperatingSystemWindowDragPlatform>,
    /// The account-local server this window launches and presents. It owns local Workspaces.
    pub(crate) local_core: launch::LocalCoreAdapters,
    /// Each presented server's directory channel, which answers questions about its own paths.
    pub(crate) core_directories: super::directory_picker::CoreDirectories,
}

/// Owns directory selection, its target, and the field version its draft began at.
struct WorkspaceTransientUi {
    pin_target: Option<PinTarget>,
    /// The Workspace whose pin version a chooser opened on, for a Workspace a SpaceTerm Server
    /// owns. It lives exactly as long as `pin_target`, so a publication while the chooser is open
    /// conflicts instead of being silently overwritten.
    pin_draft_version: Option<(WorkspaceId, u64)>,
    local_selection_pending: bool,
}

impl WorkspaceTransientUi {
    /// Begins one directory selection, keeping the pin version a Workspace showed.
    fn begin_pin(&mut self, target: PinTarget, version: Option<(WorkspaceId, u64)>) {
        self.pin_target = Some(target);
        self.pin_draft_version = version;
    }

    /// Ends the current directory selection and forgets the version it began at.
    fn end_pin(&mut self) {
        self.pin_target = None;
        self.pin_draft_version = None;
    }

    /// The pin version the open chooser began at, for `workspace_id` alone. Only a Workspace a
    /// SpaceTerm Server owns has one.
    fn pin_version(&self, workspace_id: WorkspaceId) -> Option<u64> {
        self.pin_draft_version
            .filter(|(owner, _)| *owner == workspace_id)
            .map(|(_, version)| version)
    }
}

/// What a directory chosen through the Directory Picker or System Directory Selection pins.
#[derive(Clone, Debug, Eq, PartialEq)]
enum PinTarget {
    /// An existing Workspace, whose Pinned Directory changes.
    Workspace(WorkspaceId),
    /// A new Local Workspace pinned from its first Terminal Session, named `name` unless blank,
    /// and in `group` from the start.
    NewLocalWorkspace {
        name: String,
        group: Option<spaceterm_core::hierarchy::Group>,
    },
    /// A new Remote Workspace on the paired Machine at `key`, pinned to a directory there and named
    /// `name` unless blank.
    NewRemoteWorkspace { key: MachineKey, name: String },
}

/// How applying a chosen directory to a pin target ended.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PinApplication {
    Applied,
    /// The directory could not be applied; the chooser that supplied it can retry.
    Failed,
    /// The attempt ended with an alert already presented to the user.
    Reported,
}

impl PinApplication {
    const fn from_applied(applied: bool) -> Self {
        if applied { Self::Applied } else { Self::Failed }
    }
}

/// The outcome of one System Directory Selection for a local pin.
enum LocalPinSelection {
    Chosen(Result<ValidatedLocalDirectory, LocalFilesystemError>),
    Cancelled,
    Failed,
}

/// The server and server identity of a detached Workspace the Workspace Switcher offers.
type DetachedWorkspace = (MachineKey, spaceterm_core::hierarchy::Id);

/// What one Workspace Switcher result chooses.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SwitcherChoice {
    /// A Workspace this window presents, which choosing activates.
    Presented(WorkspaceId),
    /// A server Workspace this client has detached, which choosing attaches and activates.
    Detached(DetachedWorkspace),
}

/// A Workspace a person asked to open on a paired server's directory, waiting for that server's
/// edits or its answer about an existing pin.
#[derive(Clone)]
pub(super) struct PendingCoreDirectory {
    key: MachineKey,
    name: String,
    directory: PathBuf,
    /// Where navigation stood when the person chose the directory. Navigation while the server
    /// answers wins over an existing pinned Workspace and over opening a new one.
    navigation: NavigationMark,
    /// What held the keyboard once the choice settled, after any chooser restored focus. `None`
    /// until then. A later sidebar edit, Terminal Find, chooser or other owner wins as navigation
    /// does.
    keyboard: Option<Option<FocusHandle>>,
    /// Whether the person moved the keyboard from that owner since, even if it came back.
    keyboard_moved: bool,
}

/// Where a person's explicit navigation stands in this window: Workspace activations and the
/// Active Workspace, then that Workspace's Tab activations, Active Tab, and Focused Pane changes.
/// Any change, even one returning to the same place, is newer navigation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct NavigationMark {
    activations: u64,
    workspace: Option<WorkspaceId>,
    within: Option<(u64, crate::domain::TabId, u64)>,
}

/// The review a refusal of this client's own direct close asks for: the refusal's notice, if
/// any, and what the refusal proved the close would end, from the reading that carried it.
struct RefusedCloseReview {
    notice: Option<super::workspaces::OutcomeNotice>,
    observed: spaceterm_core::hierarchy::CloseConfirmation,
}

/// One question to the owning server about the directory a person chose in Open Remote
/// Directory: which attached Workspace there, if any, is already pinned to it.
struct CoreDirectoryMatch {
    directory: PathBuf,
    /// The Workspaces asked about, with their pins, in sidebar order.
    pins: Vec<(WorkspaceId, PathBuf)>,
    core: crate::machine_connection::MachineConnection,
    /// The position in `pins` the server matched, once it answers.
    answer: Option<Result<Option<usize>, super::directory_picker::DirectorySourceError>>,
    _task: Task<()>,
}

impl CoreDirectoryMatch {
    fn asks(
        &self,
        directory: &PathBuf,
        pins: &[(WorkspaceId, PathBuf)],
        core: &crate::machine_connection::MachineConnection,
    ) -> bool {
        self.directory == *directory && self.pins == pins && self.core.same_handle(core)
    }
}

/// How long a Reveal waits for its server to publish what it shows.
const REVEAL_LIFETIME: std::time::Duration = std::time::Duration::from_secs(5);

/// A Reveal from a Focused Pane, waiting for its server's publication.
#[derive(Clone, Copy)]
struct PendingReveal {
    key: MachineKey,
    /// The origin Pane's Workspace.
    workspace_id: WorkspaceId,
    /// Where navigation in that Workspace stood when the Reveal arrived.
    navigation: (u64, TabId, u64),
    target: spaceterm_core::hierarchy::Placement,
    deadline: std::time::Instant,
}

pub(crate) struct WorkspaceManager {
    window_appearance: super::appearance_runtime::WindowAppearanceOwner,
    window_traffic_lights: super::appearance_runtime::WindowTrafficLightOwner,
    transient: WorkspaceTransientUi,
    workspace_switcher: ComboBoxHandle<SwitcherChoice, WorkspaceCreation>,
    /// The Remote Workspace New Remote Workspace is opening, until its server takes it.
    pub(super) pending_core_directory: Option<PendingCoreDirectory>,
    /// The owning server's answer to whether a Workspace there already uses the directory the
    /// person chose to open.
    core_directory_match: Option<CoreDirectoryMatch>,
    core_directories: super::directory_picker::CoreDirectories,
    sidebar: Entity<WorkspaceSidebar>,
    local_filesystem: LocalFilesystemAuthority,
    workspaces: WorkspaceCollection<Entity<TabManager>>,
    pane_construction: PaneConstruction,
    local_home_directory_path: PathBuf,
    directory_selection: Rc<dyn SystemDirectorySelection>,
    pin_picker: Option<Entity<DirectoryPicker>>,
    /// The Machine chooser New Remote Workspace opens before the Directory Picker.
    machine_chooser: Option<Entity<MachineChooser>>,
    /// Choosers that closed because the window deactivated. Each palette returns the keyboard to
    /// the owner it would restore once the window activates again, so they live until then.
    closed_while_inactive: Vec<gpui::AnyEntity>,
    pin_operation: u64,
    /// Counts Workspace activations, so a deferred completion can tell that navigation happened
    /// since it began, even navigation that returned to the same Workspace.
    activation_epoch: u64,
    /// The server whose creation this window presents without opening it, while the reading
    /// right after that creation's submission runs, because newer navigation superseded the
    /// person's original choice.
    quiet_creation: Option<MachineKey>,
    /// Follows the keyboard owner a pending New Remote Workspace settled on.
    core_directory_keyboard: Option<gpui::Subscription>,
    operating_system_window_drag_platform: Rc<dyn OperatingSystemWindowDragPlatform>,
    window_drag_status: WindowDragRegionStatus,
    update_control: Entity<super::updates::UpdateControl>,
    pending_final_tab_closes: BTreeSet<WorkspaceId>,
    /// A Reveal that waits for its server to publish what it shows.
    pending_reveal: Option<PendingReveal>,
    close_empty_after_removal: bool,
    close_confirmation: CloseConfirmation,
    batch_kill: workspace_batch::BatchKillState,
    /// Whether the Workspace a shared close names held the keyboard when the person asked for
    /// it. It is kept by confirmation generation, and a Review hands it to the fresh confirmation,
    /// because each confirmation takes the keyboard before an approved close moves it.
    close_keyboard: WorkspaceCloseKeyboard,
    /// A close waiting for a shell its target is still starting, and the close a wait that ran
    /// out lets through to review.
    close_start: CloseStartWait,
    /// Reviews waiting for the open confirmation to close.
    close_reviews: WaitingReviews,
    /// Set while a request follows the server's refusal of this client's own direct close for
    /// work in its unchanged Panes. The request asks for confirmation instead of closing
    /// directly, and the confirmation presents the refusal's notice, if any. The confirmation
    /// presents the refusal only while it ends exactly what the refusal proved.
    close_review: Option<RefusedCloseReview>,
    /// Reads every server again once the window's modal closes, while a reading waits on it.
    modal_reread: Option<gpui::Subscription>,
    /// The Workspace this client's own creation opened while a modal was open, whose Focused
    /// Pane takes the keyboard once the modal closes.
    opened_focus: Option<(WorkspaceId, gpui::Subscription)>,
    sidebar_worktrees: worktrees::SidebarWorktrees,
    workspace_repositories: workspace_repositories::WorkspaceRepositories,
    /// Group edits waiting for their Cores, and the Group name repairs this window sent.
    groups: workspace_groups::GroupEdits,
    /// Each presented SpaceTerm Server's Workspaces, their edit state, and the answers still to
    /// present. Adopting a server adds its Workspaces beside the others and changes none of them.
    binding: CoreBindings,
    /// Follows the desktop's paired connections while the window lives.
    _direct_machines: Option<crate::ui::direct_machines::DirectChanges>,
    /// Each presented paired route's Pane opener and the connection it follows.
    direct_routes: direct_machines::DirectRoutes,
    /// Where the keyboard rests while the window presents no Workspace.
    empty_focus: FocusHandle,
    /// Eases the empty stage's top edge as the band above it fills or empties, on the sidebar's
    /// curve. Created at the first frame, so a window opens at rest.
    empty_band: std::cell::RefCell<Option<super::sidebar_motion::SidebarMotion>>,
    /// Normal launch of the account-local server this window presents.
    launch: launch::LocalLaunchState,
    /// This client's one Workspace order across every server, kept across launches.
    display_order: display_order::DisplayOrder,
    /// The view the last closed Workspace Window left, which this window presents as its
    /// Workspaces arrive.
    restoration: crate::ui::remembered_view::Restoration,
    /// This window's keystrokes, followed only while a remembered choice is held.
    person_keys: Option<gpui::Subscription>,
}

impl WorkspaceManager {
    pub(crate) fn new_with_adapters(
        local_home_directory_path: PathBuf,
        adapters: WorkspaceManagerAdapters,
        default_sidebar: SidebarState,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let sidebar_visible = default_sidebar.is_expanded();
        let mut window_appearance = super::appearance_runtime::WindowAppearanceOwner::workspace();
        window_appearance.apply(window, cx);
        let mut window_traffic_lights =
            super::appearance_runtime::WindowTrafficLightOwner::workspace();
        window_traffic_lights.apply(window, cx);
        cx.observe_global_in::<super::appearance_runtime::InstalledAppearance>(
            window,
            |manager, window, cx| {
                manager.window_appearance.apply(window, cx);
                manager.window_traffic_lights.apply(window, cx);
                cx.notify();
            },
        )
        .detach();
        cx.observe_global_in::<super::background_image_runtime::BackgroundImageRuntime>(
            window,
            |manager, window, cx| manager.window_appearance.apply(window, cx),
        )
        .detach();
        let WorkspaceManagerAdapters {
            local_filesystem,
            key_input: key_input_adapter_factory,
            accessibility: accessibility_adapter_factory,
            native_services: native_service_adapters,
            lifecycle: lifecycle_dependencies,
            directory_selection,
            window_drag: operating_system_window_drag_platform,
            local_core,
            core_directories,
        } = adapters;
        let pane_construction = PaneConstruction::new(
            key_input_adapter_factory,
            accessibility_adapter_factory,
            native_service_adapters,
            lifecycle_dependencies,
        );
        // The server owns this window's local Workspaces, which arrive once it is ready.
        let workspaces = WorkspaceCollection::empty();
        cx.on_app_quit(|manager, cx| {
            manager.save_arrangements(cx);
            for binding in manager.binding.iter_mut() {
                binding.flush_client_views();
            }
            manager.flush_display_order();
            // The direct registry outlives this window's interest in it only until quit.
            manager._direct_machines = None;
            async {}
        })
        .detach();
        cx.on_release(|manager, cx| {
            manager.save_arrangements(cx);
        })
        .detach();
        let sidebar = cx.new(|cx| WorkspaceSidebar::new(sidebar_visible, window, cx));
        cx.subscribe_in(
            &sidebar,
            window,
            |manager, _, event: &SidebarEvent, window, cx| {
                manager.handle_sidebar_event(event.clone(), window, cx);
            },
        )
        .detach();
        cx.observe_window_activation(window, |manager, window, cx| {
            manager.launch_window_activation(window.is_window_active(), window, cx);
            if window.is_window_active() && !manager.closed_while_inactive.is_empty() {
                // Each palette restores its focus owner in this same activation.
                let closed = std::mem::take(&mut manager.closed_while_inactive);
                cx.defer(move |_| drop(closed));
            }
            if window.is_window_active()
                && let Some(store) =
                    crate::ui::repository_status_store::InstalledRepositoryStatus::store(cx)
            {
                store.update(cx, |store, cx| store.window_activated(cx));
            }
            cx.notify();
        })
        .detach();

        // The person's own launch opens the selection a previous launch left, unless they choose
        // something in this window first.
        let restoration = if local_core.intent == launch::LaunchIntent::Foreground {
            crate::ui::remembered_view::Restoration::landing()
        } else {
            crate::ui::remembered_view::Restoration::none()
        };
        let mut manager = Self {
            window_appearance,
            window_traffic_lights,
            transient: WorkspaceTransientUi {
                pin_target: None,
                pin_draft_version: None,
                local_selection_pending: false,
            },
            workspace_switcher: ComboBoxHandle::default(),
            pending_core_directory: None,
            core_directory_match: None,
            core_directories,
            sidebar,
            workspaces,
            local_filesystem,
            pane_construction,
            local_home_directory_path,
            directory_selection,
            pin_picker: None,
            machine_chooser: None,
            closed_while_inactive: Vec::new(),
            pin_operation: 0,
            activation_epoch: 0,
            quiet_creation: None,
            core_directory_keyboard: None,
            operating_system_window_drag_platform,
            window_drag_status: WindowDragRegionStatus::new(),
            update_control: cx.new(|cx| super::updates::UpdateControl::new(window, cx)),
            pending_final_tab_closes: BTreeSet::new(),
            pending_reveal: None,
            close_empty_after_removal: false,
            close_confirmation: CloseConfirmation::default(),
            batch_kill: workspace_batch::BatchKillState::Idle,
            close_keyboard: WorkspaceCloseKeyboard::default(),
            close_start: CloseStartWait::default(),
            close_reviews: WaitingReviews::default(),
            close_review: None,
            modal_reread: None,
            opened_focus: None,
            sidebar_worktrees: worktrees::SidebarWorktrees::default(),
            workspace_repositories: workspace_repositories::WorkspaceRepositories::default(),
            groups: workspace_groups::GroupEdits::default(),
            binding: CoreBindings::default(),
            _direct_machines: None,
            direct_routes: direct_machines::DirectRoutes::default(),
            empty_focus: cx.focus_handle(),
            empty_band: std::cell::RefCell::default(),
            launch: launch::LocalLaunchState::new(
                local_core,
                crate::desktop_profile::DesktopPresentation::get(cx)
                    .wording()
                    .this_computer,
            ),
            display_order: display_order::DisplayOrder::default(),
            restoration,
            person_keys: None,
        };
        manager.follow_person_input(window, cx);
        manager.follow_display_order(window, cx);
        manager.run_local_launch(None, window, cx);
        manager.follow_direct_machines(window, cx);
        manager
    }

    fn create_tab_manager(
        binding: super::workspaces::WorkspaceTabs,
        root: crate::ui::tab_manager::WorkspaceRoot,
        session_factory: WorkspaceTerminalSessionFactory,
        creation: TabManagerCreation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<TabManager> {
        let TabManagerCreation {
            workspace_id,
            sidebar_visible,
            sidebar_width,
            operating_system_window_drag_platform,
        } = creation;
        let manager = cx.new(|cx| {
            let mut manager = TabManager::new(
                binding,
                root,
                session_factory,
                operating_system_window_drag_platform,
                window,
                cx,
            );
            manager.set_sidebar_layout(sidebar_visible, sidebar_width, sidebar_width, cx);
            manager
        });
        cx.subscribe_in(
            &manager,
            window,
            move |workspace_manager, _, event: &TabManagerEvent, window, cx| match event {
                TabManagerEvent::ClosePaneRequested {
                    tab_id,
                    pane_id,
                    shortcut,
                } => {
                    workspace_manager.request_close_action(
                        CloseTarget::Pane {
                            workspace_id,
                            tab_id: *tab_id,
                            pane_id: *pane_id,
                        },
                        *shortcut,
                        window,
                        cx,
                    );
                }
                TabManagerEvent::CloseTabRequested { tab_id, shortcut } => {
                    workspace_manager.request_close_action(
                        CloseTarget::Tab {
                            workspace_id,
                            tab_id: *tab_id,
                        },
                        *shortcut,
                        window,
                        cx,
                    );
                }
                TabManagerEvent::FinalTabCloseRequested { .. } => {
                    if workspace_manager
                        .pending_final_tab_closes
                        .insert(workspace_id)
                    {
                        cx.defer_in(window, move |workspace_manager, window, cx| {
                            workspace_manager.close_workspace_for_final_tab(
                                workspace_id,
                                window,
                                cx,
                            );
                        });
                    }
                }
                TabManagerEvent::RevealRequested {
                    tab_id,
                    origin,
                    target,
                } => {
                    workspace_manager.request_reveal(
                        workspace_id,
                        (*tab_id, *origin),
                        *target,
                        window,
                        cx,
                    );
                }
                TabManagerEvent::PresentationChanged => {
                    // A Workspace's directory is its server's, and the sidebar shows what the
                    // server publishes.
                    workspace_manager.sync_terminal_focus_blocker(window, cx);
                    cx.notify();
                }
            },
        )
        .detach();
        manager
    }

    fn report_workspace_error(operation: &str, error: WorkspaceError) {
        eprintln!("failed to {operation} Workspace: {error}");
    }

    pub(crate) fn focus(&self, window: &mut Window, cx: &mut App) {
        // The empty view holds the keyboard while this window presents no Workspace.
        let Some(manager) = self.active_tab_manager() else {
            self.empty_focus.focus(window, cx);
            return;
        };
        manager.update(cx, |manager, cx| {
            manager.set_parent_focus_blocker(None, cx);
            manager.focus(window, cx);
        });
    }

    /// Whether the person stopped the server that owns the Active Workspace, or turned this
    /// computer's off in Login Items.
    fn active_core_stopped(&self) -> bool {
        self.local_core_turned_off_presented()
            || self
                .workspaces
                .active_workspace_id()
                .and_then(|workspace_id| self.binding.owner(workspace_id))
                .and_then(|key| self.binding.get(key))
                .is_some_and(|binding| {
                    binding.connection_error() == Some(spaceterm_core::CoreError::Stopped)
                })
    }

    /// The Active Workspace's Tab manager, absent while this window presents no Workspace.
    pub(crate) fn active_tab_manager(&self) -> Option<Entity<TabManager>> {
        self.workspaces
            .active_workspace()
            .map(|workspace| workspace.payload().clone())
    }

    #[cfg_attr(
        not(target_os = "macos"),
        allow(
            dead_code,
            reason = "only a desktop Services Adapter queries Services state"
        )
    )]
    pub(crate) fn native_service_status(
        &self,
        window: &Window,
        cx: &mut App,
    ) -> NativeServiceStatus {
        let blocker = self.terminal_focus_blocker(window, cx);
        let Some(workspace) = self.workspaces.active_workspace() else {
            return NativeServiceStatus::default();
        };
        let workspace_id = workspace.id();
        workspace.payload().update(cx, |manager, cx| {
            manager.set_parent_focus_blocker(blocker, cx);
            manager.native_service_status(workspace_id, window, cx)
        })
    }

    fn native_service_target(
        &self,
        origin: NativeServiceOrigin,
        cx: &App,
    ) -> Option<Entity<super::TerminalPane>> {
        if self.workspaces.active_workspace_id() != Some(origin.workspace_id()) {
            return None;
        }
        self.workspaces
            .workspace(origin.workspace_id())?
            .payload()
            .read(cx)
            .native_service_target(origin, cx)
    }

    #[cfg_attr(
        not(target_os = "macos"),
        allow(
            dead_code,
            reason = "only a desktop Services Adapter queries Services state"
        )
    )]
    pub(crate) fn native_service_selection(
        &self,
        origin: NativeServiceOrigin,
        window: &Window,
        cx: &mut App,
    ) -> Option<SelectionCopy> {
        self.native_service_target(origin, cx)?
            .update(cx, |terminal, cx| {
                terminal.native_service_selection(origin, window, cx)
            })
    }

    #[cfg_attr(
        not(target_os = "macos"),
        allow(
            dead_code,
            reason = "only a desktop Services Adapter queries Services state"
        )
    )]
    pub(crate) fn insert_native_service_text(
        &self,
        origin: NativeServiceOrigin,
        text: String,
        window: &Window,
        cx: &mut App,
    ) -> bool {
        self.native_service_target(origin, cx)
            .is_some_and(|terminal| {
                terminal.update(cx, |terminal, cx| {
                    terminal.insert_native_service_text(origin, text, window, cx)
                })
            })
    }

    fn terminal_focus_blocker(&self, window: &Window, cx: &App) -> Option<TerminalFocusBlocker> {
        TerminalFocusCoordinator::modal_blocker(
            self.non_modal_terminal_focus_blocker(window, cx),
            window_modal_is_open(window, cx),
        )
    }

    fn non_modal_terminal_focus_blocker(
        &self,
        window: &Window,
        cx: &App,
    ) -> Option<TerminalFocusBlocker> {
        TerminalFocusCoordinator::workspace_blocker(WorkspaceFocusOwners {
            picker: self
                .pin_picker
                .as_ref()
                .is_some_and(|picker| picker.read(cx).blocks_terminal_input())
                || self
                    .machine_chooser
                    .as_ref()
                    .is_some_and(|chooser| chooser.read(cx).blocks_terminal_input())
                || self.active_directory_recovery(cx).is_some(),
            switcher: window_combo_box_is_open(window, cx),
            window_drag: self.window_drag_status.is_active(),
            sidebar_resize: self.sidebar.read(cx).is_resizing(),
            rename: self.sidebar.read(cx).is_renaming(),
            context_menu: self.sidebar.read(cx).menu_open(),
            sidebar: self.sidebar.read(cx).is_focused(window),
        })
    }

    fn active_directory_recovery(
        &self,
        cx: &App,
    ) -> Option<Entity<super::core_pane::DirectoryRecovery>> {
        self.active_tab_manager()
            .and_then(|manager| manager.read(cx).directory_recovery(cx))
    }

    /// The presented Workspaces in sidebar order, then the detached ones the server offers.
    fn workspace_switcher_items(&self, cx: &App) -> Vec<ComboBoxItem<SwitcherChoice>> {
        let presentation = crate::desktop_profile::DesktopPresentation::get(cx);
        // The Workspaces take the numbers their sidebar rows have, top to bottom.
        let mut items: Vec<_> = self
            .numbered_workspaces()
            .into_iter()
            .filter_map(|workspace_id| self.workspaces.workspace(workspace_id))
            .enumerate()
            .map(|(index, workspace)| {
                // The icon says whether the Workspace has a Pinned Directory, as its sidebar row's
                // does.
                let icon = if self
                    .workspace_row_facts(workspace.id())
                    .is_some_and(|facts| facts.pinned)
                {
                    CustomIconName::LayersWorkspace
                } else {
                    CustomIconName::LayersScratch
                };
                let item = ComboBoxItem::new(
                    SwitcherChoice::Presented(workspace.id()),
                    workspace.name().to_owned(),
                )
                .leading_icon(move |foreground, size| {
                    div()
                        .child(Icon::custom(icon, size, foreground))
                        .into_any_element()
                })
                .debug_selector(format!(
                    "workspace-switcher-result-{}",
                    workspace.id().get()
                ));
                match workspace_activation_shortcut(index, presentation) {
                    Some(shortcut) => item.shortcut(shortcut),
                    None => item,
                }
            })
            .collect();
        items.extend(self.detached_switcher_items());
        items
    }

    pub(crate) fn open_workspace_switcher(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if window_modal_is_open(window, cx) {
            return;
        }
        // An open Directory Picker or Machine chooser hands the switcher the focus owner it
        // restores, so Escape there returns to the terminal; each ends as the switcher replaces it.
        self.sidebar.update(cx, |sidebar, cx| {
            sidebar.dismiss_editing(window, cx);
        });
        self.workspace_switcher.open(window, cx);
        self.sync_terminal_focus_blocker(window, cx);
        cx.notify();
    }

    fn sync_terminal_focus_blocker(&self, window: &Window, cx: &mut Context<Self>) {
        let blocker = self.non_modal_terminal_focus_blocker(window, cx);
        if let Some(manager) = self.active_tab_manager() {
            manager.update(cx, |manager, cx| {
                manager.set_parent_focus_blocker(blocker, cx);
            });
        }
    }

    fn handle_operating_system_window_drag_event(
        &mut self,
        event: WindowDragRegionEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> WindowDragRegionResponse {
        match event {
            WindowDragRegionEvent::InteractionStarted { .. } => {
                let response = match self
                    .operating_system_window_drag_platform
                    .interaction_started(window)
                {
                    Ok(WindowMoveStart::Started) => {
                        WindowDragRegionResponse::OperatingSystemWindowMoveStarted
                    }
                    Ok(WindowMoveStart::AwaitMovement) => WindowDragRegionResponse::Continue,
                    Err(error) => {
                        Self::report_operating_system_window_drag_error("begin", error);
                        WindowDragRegionResponse::Continue
                    }
                };
                self.sync_terminal_focus_blocker(window, cx);
                response
            }
            WindowDragRegionEvent::MoveRequested { .. } => {
                match self
                    .operating_system_window_drag_platform
                    .start_window_move(window)
                {
                    Ok(()) => WindowDragRegionResponse::OperatingSystemWindowMoveStarted,
                    Err(error) => {
                        Self::report_operating_system_window_drag_error("start", error);
                        WindowDragRegionResponse::Continue
                    }
                }
            }
            WindowDragRegionEvent::SecondaryActivationRequested { position } => {
                self.operating_system_window_drag_platform
                    .show_window_menu(window, position);
                WindowDragRegionResponse::Continue
            }
            WindowDragRegionEvent::MiddleActivationRequested => {
                window.titlebar_middle_click();
                WindowDragRegionResponse::Continue
            }
            WindowDragRegionEvent::DoubleActivationRequested => {
                window.titlebar_double_click();
                WindowDragRegionResponse::Continue
            }
            WindowDragRegionEvent::InteractionFinished { .. } => {
                self.operating_system_window_drag_platform
                    .interaction_finished();
                self.sync_terminal_focus_blocker(window, cx);
                WindowDragRegionResponse::Continue
            }
        }
    }

    fn report_operating_system_window_drag_error(
        operation: &str,
        error: OperatingSystemWindowDragError,
    ) {
        eprintln!("failed to {operation} Operating-System Window drag: {error}");
    }

    fn synchronize_tab_manager_layout(
        &self,
        workspace_id: WorkspaceId,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let Some(workspace) = self.workspaces.workspace(workspace_id) else {
            return;
        };
        let chrome = WorkspaceChromeLayout::resolve(
            self.sidebar.read(cx).layout(),
            Some(&self.chrome_identity(workspace_id, cx)),
            window,
            cx,
        );
        workspace.payload().update(cx, |manager, cx| {
            manager.set_sidebar_layout(
                self.sidebar.read(cx).layout().visible,
                self.sidebar.read(cx).layout().width,
                chrome.width,
                cx,
            );
        });
    }

    fn synchronize_tab_manager_layouts(&self, window: &Window, cx: &mut Context<Self>) {
        for workspace_id in self.workspaces.iter().map(|workspace| workspace.id()) {
            self.synchronize_tab_manager_layout(workspace_id, window, cx);
        }
    }

    #[cfg(test)]
    fn resize_sidebar(&mut self, width: Pixels, window: &mut Window, cx: &mut Context<Self>) {
        self.sidebar
            .update(cx, |sidebar, cx| sidebar.resize(width, window, cx));
    }

    fn scroll_active_workspace_into_view(&self, cx: &mut App) {
        if let Some(workspace_id) = self.workspaces.active_workspace_id() {
            self.sidebar
                .update(cx, |sidebar, cx| sidebar.reveal_workspace(workspace_id, cx));
        }
    }

    /// Opens a chosen local directory as a Workspace the account server owns.
    fn open_pinned_local_workspace(
        &mut self,
        directory: ValidatedLocalDirectory,
        name: String,
        group: Option<spaceterm_core::hierarchy::Group>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> PinApplication {
        let Ok(directory) = self.local_filesystem.revalidate_directory(&directory) else {
            return PinApplication::Failed;
        };
        self.open_directory_workspace(directory, name, group, window, cx)
    }

    /// Opens a chosen directory as a Workspace the account server owns: the presented Workspace
    /// already pinned there, or a new one in `group` whose first Pane starts there.
    fn open_directory_workspace(
        &mut self,
        directory: ValidatedLocalDirectory,
        name: String,
        group: Option<spaceterm_core::hierarchy::Group>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> PinApplication {
        // Only a server on this machine can hold a local directory.
        let existing = self.binding.local().and_then(|binding| {
            let filesystem = binding.sessions().local_filesystem()?;
            self.workspaces.iter().find_map(|entry| {
                let pin = binding
                    .core_workspace(entry.id())?
                    .pinned_directory
                    .as_deref()?;
                filesystem
                    .validate_directory(pin)
                    .ok()
                    .filter(|pinned| pinned.identity() == directory.identity())
                    .map(|_| entry.id())
            })
        });
        let opened = match existing {
            Some(workspace_id) => self.activate_workspace(workspace_id, window, cx),
            None => {
                self.create_workspace(name, Some(directory.path().to_owned()), group, window, cx)
            }
        };
        if opened {
            self.pin_operation = self.pin_operation.wrapping_add(1);
            self.transient.end_pin();
            return PinApplication::Applied;
        }
        // The refusal was presented, so the chooser ends rather than offering a retry.
        if let Some(picker) = self.pin_picker.take() {
            picker.update(cx, |picker, cx| picker.cancel(window, cx));
        }
        self.transient.end_pin();
        PinApplication::Reported
    }

    /// Pins a validated local directory to `target`, creating the Workspace a new target names.
    fn apply_local_pin_target(
        &mut self,
        target: PinTarget,
        directory: ValidatedLocalDirectory,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> PinApplication {
        match target {
            PinTarget::Workspace(workspace_id) => PinApplication::from_applied(
                self.apply_validated_local_pin(workspace_id, directory, window, cx),
            ),
            PinTarget::NewLocalWorkspace { name, group } => {
                self.open_pinned_local_workspace(directory, name, group, window, cx)
            }
            // A paired server's Workspace never takes a directory on this computer.
            PinTarget::NewRemoteWorkspace { .. } => PinApplication::Failed,
        }
    }

    fn apply_validated_local_pin(
        &mut self,
        workspace_id: WorkspaceId,
        directory: ValidatedLocalDirectory,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Ok(directory) = self.local_filesystem.revalidate_directory(&directory) else {
            return false;
        };
        self.apply_directory_pin(workspace_id, Some(directory), window, cx)
    }

    fn apply_directory_pin(
        &mut self,
        workspace_id: WorkspaceId,
        pin: Option<ValidatedLocalDirectory>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        // The version a shared draft began at is read here, before anything ends the chooser:
        // every completion route clears that state as it finishes.
        let observed_version = self.transient.pin_version(workspace_id);
        // A Workspace's Pinned Directory belongs to the server, which decides it for every
        // client. Nothing is pinned locally first.
        self.pin_workspace(workspace_id, pin.as_ref(), observed_version, window, cx)
            .unwrap_or(false)
    }

    fn show_pin_error(window: &mut Window, cx: &mut Context<Self>) {
        let _ = Alert::new(
            ModalId::new("workspace-pin-directory-unavailable"),
            "Directory unavailable",
            "Couldn\u{2019}t Pin Directory",
            "Check that the directory exists.",
            vec![ModalAction::new(
                (),
                "OK",
                ModalActionRole::Cancel,
                "workspace-pin-error-ok",
            )],
        )
        .intent(AlertIntent::Warning)
        .present(window, cx, |_, _| {});
    }

    /// Opens the Directory Picker for the target's machine. A local target also offers System
    /// Directory Selection from the picker.
    fn open_pin_picker(
        &mut self,
        target: PinTarget,
        replacement: Option<CommandPaletteReplacementFocus>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active_directory_recovery(cx).is_some() {
            return;
        }
        let placeholder = match &target {
            PinTarget::Workspace(_) => "Pin to Directory",
            PinTarget::NewLocalWorkspace { .. } => {
                crate::keybindings::Command::NewWorkspace.label()
            }
            PinTarget::NewRemoteWorkspace { .. } => {
                crate::keybindings::Command::NewRemoteWorkspace.label()
            }
        };
        // Another computer's server Workspace browses that server's own directories. Nothing on
        // this computer reads or validates them.
        let core = match &target {
            PinTarget::Workspace(workspace_id)
                if self.has_workspace(*workspace_id)
                    && !self.is_local_core_workspace(*workspace_id) =>
            {
                let Some(source) = self.owning_directory_source(*workspace_id, cx) else {
                    Self::show_refusal(
                        "change the pinned directory",
                        super::workspaces::WorkspaceRefusalReason::Offline,
                        window,
                        cx,
                    );
                    self.transient.end_pin();
                    return;
                };
                Some(source)
            }
            PinTarget::NewRemoteWorkspace { key, .. } => {
                let Some(source) = self.core_directory_source(*key, cx) else {
                    // The Machine chooser already closed, so the keyboard returns to where it was
                    // before the alert takes it.
                    if let Some(replacement) = replacement {
                        replacement.restore(window, cx);
                    }
                    Self::show_refusal(
                        "create a Remote Workspace",
                        super::workspaces::WorkspaceRefusalReason::Offline,
                        window,
                        cx,
                    );
                    self.transient.end_pin();
                    return;
                };
                Some(source)
            }
            _ => None,
        };
        let remote = core.is_some();
        let source: Rc<dyn DirectorySource> = match core {
            Some(source) => Rc::new(source),
            None => Rc::new(LocalDirectorySource::new(
                self.local_filesystem.clone(),
                self.local_home_directory_path.clone(),
                cx.background_executor().clone(),
            )),
        };
        let system_selection = (!remote).then(|| {
            gpui::SharedString::from(
                crate::desktop_profile::DesktopPresentation::get(cx)
                    .wording()
                    .system_directory_selection,
            )
        });
        let operation = self.pin_operation;
        let picker = cx.new(|cx| {
            let picker = DirectoryPicker::new(source, placeholder, window, cx);
            match system_selection {
                Some(label) => picker.with_system_selection(label),
                None => picker,
            }
        });
        cx.subscribe_in(
            &picker,
            window,
            move |manager, picker, event: &DirectoryPickerEvent, window, cx| {
                if manager.pin_picker.as_ref() != Some(picker) {
                    return;
                }
                match event {
                    DirectoryPickerEvent::Confirmed(selection) => {
                        let current = manager.pin_operation == operation;
                        // A local selection pins only a local target, and a server path pins
                        // only that server's Workspace.
                        let application = match (current, selection.clone(), target.clone()) {
                            (true, DirectorySelection::Pin(directory), target) if !remote => {
                                manager.apply_local_pin_target(target, directory, window, cx)
                            }
                            (
                                true,
                                DirectorySelection::Core(directory),
                                PinTarget::Workspace(workspace_id),
                            ) if remote => PinApplication::from_applied(
                                manager.pin_machine_directory(workspace_id, directory, window, cx),
                            ),
                            (
                                true,
                                DirectorySelection::Core(directory),
                                PinTarget::NewRemoteWorkspace { key, name },
                            ) if remote => {
                                manager.pin_operation = manager.pin_operation.wrapping_add(1);
                                manager.transient.end_pin();
                                manager.open_core_directory(key, name, directory, window, cx);
                                PinApplication::Applied
                            }
                            _ => PinApplication::Failed,
                        };
                        // A reported failure already closed the picker.
                        if application == PinApplication::Reported {
                            return;
                        }
                        let applied = application == PinApplication::Applied;
                        let picker = picker.clone();
                        let owner = cx.entity();
                        window.defer(cx, move |window, cx| {
                            picker.update(cx, |picker, cx| {
                                if applied {
                                    picker.complete_activation(window, cx);
                                } else {
                                    picker.activation_failed(window, cx);
                                }
                            });
                            if applied {
                                owner.update(cx, |manager, cx| {
                                    manager.pin_picker = None;
                                    manager.sync_terminal_focus_blocker(window, cx);
                                    manager.focus(window, cx);
                                    // A directory still waiting for its server keeps the owner
                                    // this restoration chose, not the closing chooser.
                                    if manager
                                        .pending_core_directory
                                        .as_ref()
                                        .is_some_and(|pending| pending.keyboard.is_none())
                                    {
                                        manager.settle_core_directory_keyboard(window, cx);
                                    }
                                    cx.notify();
                                });
                            }
                        });
                    }
                    DirectoryPickerEvent::SystemSelectionRequested => {
                        manager.pin_picker = None;
                        manager.choose_local_pin_directory(target.clone(), window, cx);
                    }
                    DirectoryPickerEvent::Dismissed => {
                        if let Some(picker) = manager.pin_picker.take() {
                            manager.keep_until_activation(picker.into_any(), window);
                        }
                        manager.transient.end_pin();
                    }
                    DirectoryPickerEvent::StateChanged => {}
                }
                manager.sync_terminal_focus_blocker(window, cx);
                cx.notify();
            },
        )
        .detach();
        self.pin_picker = Some(picker.clone());
        picker.update(cx, |picker, cx| match replacement {
            Some(replacement) => picker.open_replacing(replacement, window, cx),
            None => picker.open(window, cx),
        });
        self.sync_terminal_focus_blocker(window, cx);
        cx.notify();
    }

    fn choose_pin_directory(
        &mut self,
        workspace_id: WorkspaceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.choose_directory(PinTarget::Workspace(workspace_id), None, window, cx);
    }

    /// Opens the Machine chooser for New Remote Workspace. A chosen Machine opens the Directory
    /// Picker on it, which creates a Workspace there named `name` unless blank.
    fn open_machine_chooser(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        if spaceterm_ui::window_menu_is_open(window, cx) {
            let manager = cx.entity();
            window.defer(cx, move |window, cx| {
                spaceterm_ui::dismiss_active_menu(window, cx);
                manager.update(cx, |manager, cx| {
                    manager.open_machine_chooser(name, window, cx)
                });
            });
            return;
        }
        if self.transient.local_selection_pending || self.active_directory_recovery(cx).is_some() {
            return;
        }
        if let Some(picker) = self.pin_picker.take() {
            picker.update(cx, |picker, cx| picker.cancel(window, cx));
            self.transient.end_pin();
        }
        if let Some(chooser) = self.machine_chooser.take() {
            chooser.update(cx, |chooser, cx| chooser.cancel(window, cx));
        }
        let chooser = cx.new(|cx| MachineChooser::new(window, cx));
        cx.subscribe_in(
            &chooser,
            window,
            move |manager, chooser, event: &MachineChooserEvent, window, cx| {
                if manager.machine_chooser.as_ref() != Some(chooser) {
                    return;
                }
                manager.machine_chooser = None;
                match event {
                    MachineChooserEvent::Chosen(route) => {
                        let replacement =
                            chooser.update(cx, |chooser, _| chooser.take_replacement());
                        manager.choose_remote_workspace_directory(
                            *route,
                            name.clone(),
                            replacement,
                            window,
                            cx,
                        );
                    }
                    // Settings owns adding a Machine; the chooser only opens that journey.
                    MachineChooserEvent::AddMachine => {
                        window
                            .dispatch_action(Box::new(crate::ui::settings_window::AddMachine), cx);
                    }
                    MachineChooserEvent::Dismissed => {
                        manager.keep_until_activation(chooser.clone().into_any(), window);
                    }
                }
                manager.sync_terminal_focus_blocker(window, cx);
                cx.notify();
            },
        )
        .detach();
        let choices = self.machine_choices(cx);
        chooser.update(cx, |chooser, cx| {
            chooser.set_choices(choices, cx);
            chooser.open(window, cx);
        });
        self.machine_chooser = Some(chooser);
        self.sync_terminal_focus_blocker(window, cx);
        cx.notify();
    }

    /// Keeps `chooser`, which just closed, while the window is inactive, so its palette can return
    /// the keyboard to the owner it restores when the window activates again.
    fn keep_until_activation(&mut self, chooser: gpui::AnyEntity, window: &Window) {
        if !window.is_window_active() {
            self.closed_while_inactive.push(chooser);
        }
    }

    /// Lists the saved Machines as they stand now in an open Machine chooser.
    fn refresh_machine_chooser(&self, cx: &mut App) {
        if let Some(chooser) = &self.machine_chooser {
            let choices = self.machine_choices(cx);
            chooser.update(cx, |chooser, cx| chooser.set_choices(choices, cx));
        }
    }

    /// Opens the Directory Picker on the Machine `route` reaches for New Remote Workspace, taking
    /// the Machine chooser's focus owner `replacement`. The chosen directory opens a Workspace
    /// there named `name` unless blank.
    fn choose_remote_workspace_directory(
        &mut self,
        route: crate::direct_connections::DirectRouteId,
        name: String,
        replacement: Option<CommandPaletteReplacementFocus>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(key) = self.machine_key(&super::MachineTarget::Direct(route)) else {
            if let Some(replacement) = replacement {
                replacement.restore(window, cx);
            }
            Self::show_refusal(
                "create a Remote Workspace",
                super::workspaces::WorkspaceRefusalReason::Offline,
                window,
                cx,
            );
            return;
        };
        self.choose_directory(
            PinTarget::NewRemoteWorkspace { key, name },
            replacement,
            window,
            cx,
        );
    }

    /// Opens a Workspace on the paired server at `key` pinned to `directory` there, named `name`
    /// unless blank, or activates the Workspace already pinned to that directory. Only that
    /// server compares its directories, and nothing reads this computer's.
    pub(super) fn open_core_directory(
        &mut self,
        key: MachineKey,
        name: String,
        directory: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.core_directory_match = None;
        self.pending_core_directory = Some(PendingCoreDirectory {
            key,
            name,
            directory,
            navigation: self.navigation(cx),
            keyboard: None,
            keyboard_moved: false,
        });
        self.core_directory_keyboard = None;
        // A chooser still open restores focus as it closes, which is not the person's intent, so
        // the keyboard owner settles after that.
        if self.pin_picker.is_none() {
            self.settle_core_directory_keyboard(window, cx);
        }
        self.continue_core_directory(window, cx);
    }

    /// Records what holds the keyboard for the pending New Remote Workspace, and follows the
    /// person moving it elsewhere before the server answers.
    fn settle_core_directory_keyboard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let keyboard = window.focused(cx);
        let Some(pending) = self.pending_core_directory.as_mut() else {
            return;
        };
        pending.keyboard = Some(keyboard.clone());
        pending.keyboard_moved = false;
        self.core_directory_keyboard = keyboard.map(|owner| {
            cx.on_blur(&owner, window, |manager, window, _| {
                // Leaving SpaceTerm for another application moves no keyboard owner here.
                if window.is_window_active()
                    && let Some(pending) = manager.pending_core_directory.as_mut()
                {
                    pending.keyboard_moved = true;
                }
            })
        });
    }

    /// Whether the pending New Remote Workspace still reflects the person's latest intent: no
    /// newer navigation, and the keyboard where it settled, never moved since.
    fn core_directory_intent_kept(&self, window: &Window, cx: &App) -> bool {
        let Some(pending) = &self.pending_core_directory else {
            return false;
        };
        self.navigation(cx) == pending.navigation
            && pending
                .keyboard
                .as_ref()
                .is_none_or(|keyboard| !pending.keyboard_moved && window.focused(cx) == *keyboard)
    }

    /// Asks the pending Workspace's server for it once that server's edits are ready, or
    /// activates the Workspace already pinned to the chosen directory there. Until then the
    /// request waits; a server still finishing its first reading never drops it.
    fn continue_core_directory(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use super::workspaces::{WorkspaceRefusalReason, WorkspaceSubmission};

        let Some(PendingCoreDirectory {
            key,
            name,
            directory,
            ..
        }) = self.pending_core_directory.clone()
        else {
            return;
        };
        let Some(binding) = self.binding.get(key) else {
            // The server stopped being presented, so nothing reaches it.
            self.finish_core_directory();
            Self::show_refusal(
                "create a Remote Workspace",
                WorkspaceRefusalReason::Offline,
                window,
                cx,
            );
            self.sync_terminal_focus_blocker(window, cx);
            cx.notify();
            return;
        };
        if !binding.accepts_edits() {
            return;
        }
        let machine_name = self
            .binding
            .origin(key)
            .and_then(MachineOrigin::remote_name)
            .unwrap_or_default();
        // A server path compares only with that server's own pins, and only that server can
        // tell whether two of its paths name one directory, such as through a symbolic link.
        let pins: Vec<(WorkspaceId, PathBuf)> = self
            .workspaces
            .iter()
            .filter_map(|entry| {
                let pin = binding
                    .core_workspace(entry.id())?
                    .pinned_directory
                    .clone()?;
                Some((entry.id(), pin))
            })
            .collect();
        let existing = if pins.is_empty() {
            None
        } else {
            match self.match_core_directory(key, &directory, &pins, window, cx) {
                None => return,
                Some(Ok(matched)) => matched,
                Some(Err(())) => {
                    self.finish_core_directory();
                    Self::show_unavailable_with_title(
                        "Couldn\u{2019}t Open Workspace",
                        &format!(
                            "Couldn\u{2019}t check for an existing Workspace on \u{201C}{machine_name}\u{201D}. Try again."
                        ),
                        window,
                        cx,
                    );
                    self.sync_terminal_focus_blocker(window, cx);
                    cx.notify();
                    return;
                }
            }
        };
        let intent_kept = self.core_directory_intent_kept(window, cx);
        let refusal = match existing {
            // The Workspace already exists, so nothing is created. Later navigation or keyboard
            // intent wins: a person who moved elsewhere while the server answered stays there.
            Some(workspace_id) => {
                if intent_kept && self.activate_workspace(workspace_id, window, cx) {
                    self.focus(window, cx);
                    self.scroll_active_workspace_into_view(cx);
                }
                None
            }
            None => match self.binding.get_mut(key) {
                Some(binding) => match binding.create_workspace(name, Some(directory), None) {
                    WorkspaceSubmission::Submitted => None,
                    // Readiness was just checked, so only a publication arriving between the
                    // check and the submission refuses it this way; the next reading retries.
                    WorkspaceSubmission::Refused(
                        WorkspaceRefusalReason::Offline | WorkspaceRefusalReason::Pending,
                    ) => return,
                    WorkspaceSubmission::Refused(reason) => Some(reason),
                },
                None => return,
            },
        };
        self.finish_core_directory();
        if let Some(reason) = refusal {
            Self::show_refusal("create a Workspace", reason, window, cx);
        } else if existing.is_none() {
            // The server still creates the Workspace the person asked for. After newer
            // navigation it joins the sidebar without taking the selection or the keyboard.
            if !intent_kept {
                self.quiet_creation = Some(key);
            }
            self.sync_workspaces(key, window, cx);
            self.quiet_creation = None;
        }
        self.sync_terminal_focus_blocker(window, cx);
        cx.notify();
    }

    /// Where the person's explicit navigation stands now.
    fn navigation(&self, cx: &App) -> NavigationMark {
        NavigationMark {
            activations: self.activation_epoch,
            workspace: self.workspaces.active_workspace_id(),
            within: self
                .active_tab_manager()
                .map(|manager| manager.read(cx).navigation(cx)),
        }
    }

    fn finish_core_directory(&mut self) {
        self.pending_core_directory = None;
        self.core_directory_match = None;
        self.core_directory_keyboard = None;
    }

    /// The owning server's answer to which of `pins` names `directory`, or `None` while it is
    /// asked. A new question replaces an answer to a different one; the question is always the
    /// current choice and the current pins, so a changed list is asked again.
    fn match_core_directory(
        &mut self,
        key: MachineKey,
        directory: &PathBuf,
        pins: &[(WorkspaceId, PathBuf)],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Result<Option<WorkspaceId>, ()>> {
        let Some(client) = self.core_client(key, cx) else {
            return Some(Err(()));
        };
        let core = client.core.clone();
        if let Some(pending) = self
            .core_directory_match
            .as_ref()
            .filter(|pending| pending.asks(directory, pins, &core))
        {
            return pending.answer.as_ref().map(|answer| {
                answer
                    .as_ref()
                    .map(|index| index.and_then(|index| pins.get(index)).map(|(id, _)| *id))
                    .map_err(|_| ())
            });
        }
        // The question goes to this exact presented connection and stops once it's replaced.
        let available: Rc<dyn Fn() -> bool> = Rc::new(move || client.availability().0);
        let source =
            CoreDirectorySource::browsing_through((self.core_directories)(&core), None, available);
        let question = source.match_directory(
            directory.clone(),
            pins.iter().map(|(_, pin)| pin.clone()).collect(),
        );
        let asked = (directory.clone(), pins.to_vec(), core.clone());
        let task = cx.spawn_in(window, async move |manager, cx| {
            let answer = question.await;
            drop(source);
            let _ = manager.update_in(cx, |manager, window, cx| {
                if let Some(pending) = manager.core_directory_match.as_mut()
                    && pending.asks(&asked.0, &asked.1, &asked.2)
                {
                    pending.answer = Some(answer);
                    manager.continue_core_directory(window, cx);
                }
            });
        });
        self.core_directory_match = Some(CoreDirectoryMatch {
            directory: directory.clone(),
            pins: pins.to_vec(),
            core,
            answer: None,
            _task: task,
        });
        None
    }

    /// Opens the Directory Picker on This Mac or This Computer for New Workspace, which creates a
    /// Local Workspace pinned to the chosen directory, named `name` unless blank, in `group`.
    fn choose_local_workspace_directory(
        &mut self,
        name: String,
        group: Option<spaceterm_core::hierarchy::Group>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.choose_directory(
            PinTarget::NewLocalWorkspace { name, group },
            None,
            window,
            cx,
        );
    }

    /// Chooses the directory `target` pins through the Directory Picker, which restores
    /// `replacement` when it closes, the focus owner a chooser before it handed over.
    fn choose_directory(
        &mut self,
        target: PinTarget,
        replacement: Option<CommandPaletteReplacementFocus>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if spaceterm_ui::window_menu_is_open(window, cx) {
            let manager = cx.entity();
            window.defer(cx, move |window, cx| {
                spaceterm_ui::dismiss_active_menu(window, cx);
                manager.update(cx, |manager, cx| {
                    manager.choose_directory(target, replacement, window, cx)
                });
            });
            return;
        }
        if self.transient.local_selection_pending {
            if let Some(replacement) = replacement {
                replacement.restore(window, cx);
            }
            return;
        }
        // A Workspace's draft is fenced to the pin version the chooser opened on.
        let version = match &target {
            PinTarget::Workspace(workspace_id) => self
                .workspace_pin_version(*workspace_id)
                .map(|version| (*workspace_id, version)),
            PinTarget::NewLocalWorkspace { .. } | PinTarget::NewRemoteWorkspace { .. } => None,
        };
        self.transient.begin_pin(target.clone(), version);
        self.pin_operation = self.pin_operation.wrapping_add(1);
        self.open_pin_picker(target, replacement, window, cx);
    }

    /// Selects a local directory for `target` through System Directory Selection.
    fn choose_local_pin_directory(
        &mut self,
        target: PinTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sidebar.update(cx, |sidebar, cx| {
            sidebar.dismiss_editing(window, cx);
        });
        self.transient.local_selection_pending = true;
        let operation = self.pin_operation;
        let selection = self.directory_selection.choose(cx);
        let filesystem = self.local_filesystem.clone();
        cx.spawn_in(window, async move |manager, cx| {
            let selection = match selection.await {
                Ok(Some(path)) => LocalPinSelection::Chosen(
                    cx.background_executor()
                        .spawn(async move { filesystem.validate_directory(&path) })
                        .await,
                ),
                Ok(None) => LocalPinSelection::Cancelled,
                Err(_) => LocalPinSelection::Failed,
            };
            let _ = manager.update_in(cx, |manager, window, cx| {
                manager.finish_local_pin_selection(target, operation, selection, window, cx);
            });
        })
        .detach();
    }

    fn finish_local_pin_selection(
        &mut self,
        target: PinTarget,
        operation: u64,
        selection: LocalPinSelection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.transient.local_selection_pending = false;
        if self.pin_operation != operation || self.transient.pin_target.as_ref() != Some(&target) {
            return;
        }
        // The selection is applied while the chooser's state still stands, because applying a
        // shared pin reads the version that chooser opened on. Every outcome ends it below.
        let pinned = match selection {
            LocalPinSelection::Cancelled => None,
            LocalPinSelection::Chosen(Ok(directory)) => {
                Some(self.apply_local_pin_target(target, directory, window, cx))
            }
            LocalPinSelection::Chosen(Err(_)) | LocalPinSelection::Failed => {
                Some(PinApplication::Failed)
            }
        };
        self.transient.end_pin();
        // The Directory Picker handed off without restoring focus, so focus returns to the
        // Workspace on every outcome, before an error alert that restores it on dismissal.
        self.focus(window, cx);
        if pinned == Some(PinApplication::Failed) {
            Self::show_pin_error(window, cx);
        }
        cx.notify();
    }

    /// Starts `next`'s Tab strip from the shape of `previous`'s, whose place it takes. The empty
    /// view has no Tab strip to hand over.
    fn hand_over_tab_strip(
        previous: Option<&Entity<TabManager>>,
        next: &Entity<TabManager>,
        cx: &mut App,
    ) {
        let Some(previous) = previous.filter(|previous| *previous != next) else {
            return;
        };
        if let Some(shape) = previous.read(cx).tab_strip_shape() {
            next.update(cx, |manager, cx| manager.arrive_from(shape, cx));
        }
    }

    /// Opens the Active Workspace's Active Tab and Focused Pane for the person who launched
    /// SpaceTerm, starting that Pane's shell. The Workspace, Tab and Pane this client last
    /// presented from this computer come first while this window still presents them and the
    /// person has chosen nothing in it since it opened. With no Workspace to present, it creates
    /// one Local Workspace, whose Root Pane opens once SpaceTerm Core publishes it. Workspaces
    /// the person detached stay detached.
    /// Lands the person's own launch in a shell, and returns whether it is done. It waits, and
    /// returns `false`, while this computer's server cannot take what landing asks of it: a
    /// retained copy stands in for the server, or the server cannot accept a creation yet.
    fn land(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        use super::workspaces::{
            WorkspaceEditability, WorkspaceRefusalReason, WorkspaceSubmission,
        };

        let Some(binding) = self.binding.local() else {
            return false;
        };
        // A Pane of a retained copy starts no shell, and its selection may name a Tab or Pane
        // the server no longer has.
        let editability = binding.editability();
        if binding.presents_retained_copy() || editability == WorkspaceEditability::Offline {
            return false;
        }
        let creates = self.workspaces.iter().next().is_none();
        if creates && editability != WorkspaceEditability::Available {
            return false;
        }
        // Input before the Workspaces arrived chose what the window shows, so the saved
        // selection stays away and the keyboard stays where the person put it.
        let person_chose = !self.restoration.take_landing();
        let saved = if person_chose {
            None
        } else {
            self.restore_saved_selection(window, cx)
        };
        self.follow_person_input(window, cx);
        if let Some(workspace_id) = saved.or_else(|| self.workspaces.active_workspace_id()) {
            if person_chose && !self.content_holds_keyboard(window, cx) {
                return true;
            }
            if self.activate_workspace(workspace_id, window, cx) {
                self.focus(window, cx);
            }
            return true;
        }
        if !creates {
            return true;
        }
        let Some(binding) = self.binding.local_mut() else {
            return false;
        };
        match binding.create_workspace(String::new(), None, None) {
            WorkspaceSubmission::Submitted => {
                self.launch.finish_landing();
                self.sync_workspaces(MachineKey::LOCAL, window, cx);
                cx.notify();
                true
            }
            // The server's state changed since this reading, so the next reading asks again.
            WorkspaceSubmission::Refused(
                WorkspaceRefusalReason::Offline | WorkspaceRefusalReason::Pending,
            ) => false,
            WorkspaceSubmission::Refused(reason) => {
                Self::show_refusal("create a Workspace", reason, window, cx);
                true
            }
        }
    }

    /// Selects the Tab and Focused Pane a previous launch left in the Workspace it left, and
    /// returns that Workspace, when this window presents it from this computer's own inventory.
    /// A Tab or Pane that is gone leaves the Root Tab or Root Pane.
    fn restore_saved_selection(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<WorkspaceId> {
        let binding = self.binding.get(MachineKey::LOCAL)?;
        if binding.presents_retained_copy() {
            return None;
        }
        let saved = binding.saved_selection()?;
        let workspace_id = binding.local(saved.workspace)?;
        let manager = self.workspaces.workspace(workspace_id)?.payload().clone();
        manager.update(cx, |manager, cx| {
            manager.restore_saved_selection(saved, window, cx);
        });
        Some(workspace_id)
    }

    fn activate_workspace(
        &mut self,
        workspace_id: WorkspaceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let open_pane = !self.sidebar_holds_keyboard(window, cx);
        self.activate_workspace_focusing(workspace_id, open_pane, window, cx)
    }

    /// Whether the sidebar, its rename field or its menu holds the keyboard.
    fn sidebar_holds_keyboard(&self, window: &Window, cx: &App) -> bool {
        let sidebar = self.sidebar.read(cx);
        sidebar.is_focused(window) || sidebar.rename_is_focused(window) || sidebar.menu_open()
    }

    fn activate_workspace_focusing(
        &mut self,
        workspace_id: WorkspaceId,
        open_pane: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(next_manager) = self
            .workspaces
            .workspace(workspace_id)
            .map(|workspace| workspace.payload().clone())
        else {
            eprintln!("cannot activate unknown Workspace {workspace_id}");
            return false;
        };
        let previous_workspace_id = self.workspaces.active_workspace_id();
        let previous_manager = self.active_tab_manager();
        if let Err(error) = self.workspaces.activate_workspace(workspace_id) {
            Self::report_workspace_error("activate", error);
            return false;
        }
        self.activation_epoch = self.activation_epoch.wrapping_add(1);

        self.synchronize_tab_manager_layout(workspace_id, window, cx);
        if previous_workspace_id != Some(workspace_id) {
            if let Some(previous_manager) = &previous_manager {
                previous_manager.update(cx, |manager, cx| manager.deactivate(cx));
            }
            self.sidebar.update(cx, |sidebar, cx| {
                sidebar.cancel_rename(cx);
                sidebar.active_workspace_changed(workspace_id, cx);
            });
        }
        if !open_pane {
            next_manager.update(cx, |manager, cx| manager.activate_without_focus(cx));
        } else {
            next_manager.update(cx, |manager, cx| manager.activate(window, cx));
        }
        Self::hand_over_tab_strip(previous_manager.as_ref(), &next_manager, cx);
        self.sync_terminal_focus_blocker(window, cx);
        self.scroll_active_workspace_into_view(cx);

        cx.notify();
        true
    }

    /// Activates the Workspace at `index` among the sidebar's Workspace rows, top to bottom,
    /// members of collapsed Groups included. A hidden member's Group expands to show it.
    fn activate_workspace_at(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace_id) = self.numbered_workspaces().get(index).copied() else {
            return;
        };
        if self.activate_workspace(workspace_id, window, cx) {
            self.expand_group_of(workspace_id);
        }
    }

    fn request_close(&mut self, target: CloseTarget, window: &mut Window, cx: &mut Context<Self>) {
        // A SpaceTerm Server owns every Workspace's Tabs, Panes, and Sessions, so closing one
        // asks the server to end them for every client.
        self.request_core_close(target, window, cx);
    }

    fn request_close_action(
        &mut self,
        target: CloseTarget,
        shortcut: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if shortcut
            && !spaceterm_ui::window_modal_is_open(window, cx)
            && let Some(core) = self.close_target(target, cx)
            && let Some(binding) = self.binding.owning(close_target_workspace(target))
        {
            match binding.repeat_close(core) {
                Ok(true) => return,
                Ok(false) => {}
                Err(reason) => {
                    Self::show_refusal(Self::close_operation(target), reason, window, cx);
                    return;
                }
            }
        }
        self.request_close(target, window, cx);
    }

    pub(crate) fn request_window_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.should_close_window(window, cx) {
            window.remove_window();
        }
    }

    pub(crate) fn should_close_window(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.has_pending_close_confirmation() {
            return false;
        }
        if self.batch_kill_running() {
            if !window_modal_is_open(window, cx) {
                Self::show_batch_kill_in_progress(window, cx);
            }
            return false;
        }
        self.remember_view(window, cx);
        true
    }

    #[cfg(test)]
    pub(crate) fn sidebar_visible(&self, cx: &App) -> bool {
        self.sidebar.read(cx).layout().visible
    }

    pub(crate) const fn has_pending_close_confirmation(&self) -> bool {
        self.close_confirmation.pending().is_some()
            || matches!(self.batch_kill, workspace_batch::BatchKillState::Confirming)
    }

    pub(crate) const fn holds_window_for_close(&self) -> bool {
        self.has_pending_close_confirmation() || self.batch_kill_running()
    }

    /// Closes a Workspace. `activate_next` moves the keyboard into the Workspace that takes its
    /// place; nobody chose that Workspace, so its Focused Pane is not selected either way. A close
    /// the server published passes `false`. Nothing replaces a final Workspace: the window
    /// presents its empty view instead.
    fn close_workspace_activating(
        &mut self,
        workspace_id: WorkspaceId,
        activate_next: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.end_pin_for_closing(workspace_id, window, cx);
        let was_active = self.workspaces.active_workspace_id() == Some(workspace_id);
        let held_keyboard = self
            .workspaces
            .workspace(workspace_id)
            .is_some_and(|entry| entry.payload().read(cx).holds_keyboard(window, cx));
        let closed_manager = match self.workspaces.remove_workspace(workspace_id) {
            Ok(closed_manager) => closed_manager,
            Err(error) => {
                Self::report_workspace_error("close", error);
                return;
            }
        };
        closed_manager.update(cx, |manager, cx| manager.close_all(cx));
        self.pending_final_tab_closes.remove(&workspace_id);
        if let Some(binding) = self.binding.owning_mut(workspace_id) {
            binding.forget(workspace_id);
        }
        match self.workspaces.active_workspace_id() {
            Some(active_workspace_id) => {
                self.synchronize_tab_manager_layout(active_workspace_id, window, cx);
                if was_active && let Some(active_manager) = self.active_tab_manager() {
                    if !activate_next
                        || self.sidebar.read(cx).is_focused(window)
                        || self.sidebar.read(cx).rename_is_focused(window)
                    {
                        active_manager.update(cx, |manager, cx| manager.activate_without_focus(cx));
                    } else {
                        active_manager
                            .update(cx, |manager, cx| manager.activate_in_place(window, cx));
                    }
                }
            }
            // The empty view takes the keyboard that was in the final Workspace.
            None if held_keyboard || was_active => self.empty_focus.focus(window, cx),
            None => {}
        }
        self.sidebar.update(cx, |sidebar, cx| {
            sidebar.cancel_rename_for(workspace_id, cx)
        });
        self.sync_terminal_focus_blocker(window, cx);
        // Closing another Workspace leaves the sidebar where it was scrolled.
        if was_active {
            self.scroll_active_workspace_into_view(cx);
        }

        cx.notify();
    }

    /// Closes a Workspace whose final Tab closed, as a confirmed close of the Workspace would.
    fn close_workspace_for_final_tab(
        &mut self,
        workspace_id: WorkspaceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.workspaces.workspace(workspace_id).is_none() {
            self.pending_final_tab_closes.remove(&workspace_id);
            return;
        }
        self.close_workspace_activating(workspace_id, true, window, cx);
    }

    /// Ends a directory choice for a Workspace that is closing, so it can't pin a Workspace that
    /// no longer exists.
    fn end_pin_for_closing(
        &mut self,
        workspace_id: WorkspaceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.transient.pin_target == Some(PinTarget::Workspace(workspace_id)) {
            self.pin_operation = self.pin_operation.wrapping_add(1);
            self.transient.end_pin();
            if let Some(picker) = self.pin_picker.take() {
                picker.update(cx, |picker, cx| picker.cancel(window, cx));
            }
        }
    }

    fn handle_sidebar_event(
        &mut self,
        event: SidebarEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            SidebarEvent::Activate {
                workspace_id,
                focus_pane,
            } => {
                if self.activate_workspace_focusing(workspace_id, focus_pane, window, cx)
                    && focus_pane
                {
                    self.focus(window, cx);
                }
            }
            SidebarEvent::Command {
                workspace_id,
                command,
            } => self.perform_workspace_menu_command(workspace_id, command, window, cx),
            SidebarEvent::BatchCommand {
                workspaces,
                command,
            } => match command {
                WorkspaceBatchCommand::Group => self.request_new_group(workspaces, window, cx),
                WorkspaceBatchCommand::Detach => self.detach_workspaces(workspaces, window, cx),
                WorkspaceBatchCommand::Kill => self.request_batch_kill(workspaces, window, cx),
            },
            SidebarEvent::GroupCommand { group, command } => {
                self.perform_group_command(group, command, window, cx);
            }
            SidebarEvent::SetGroupExpanded { group, expanded } => {
                self.set_group_expanded(group, expanded);
            }
            SidebarEvent::Rename {
                workspace_id,
                name,
                version,
            } => {
                // A Workspace's name belongs to its server. The sidebar keeps showing the
                // server's name until the server accepts this one, and the draft stays fenced to
                // the version it was started from.
                self.rename_workspace(workspace_id, &name, version, window, cx);
            }
            SidebarEvent::MoveItem { item, position } => self.move_sidebar_item(item, position),
            SidebarEvent::MoveMember {
                workspace_id,
                position,
            } => self.move_group_member(workspace_id, position),
            SidebarEvent::Create(creation) => {
                // The Create Workspace menu returns focus to its trigger on close, so return it to
                // the terminal before a chooser captures its cancel-restore target.
                self.focus(window, cx);
                self.start_workspace_creation(creation, String::new(), None, window, cx)
            }
            SidebarEvent::LayoutChanged => self.synchronize_tab_manager_layouts(window, cx),
            SidebarEvent::FocusPane => {
                if let Some(manager) = self.active_tab_manager() {
                    manager.update(cx, |manager, cx| manager.activate(window, cx));
                }
            }
            SidebarEvent::FocusChanged => {}
        }
        self.sync_terminal_focus_blocker(window, cx);
        cx.notify();
    }

    fn toggle_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sidebar
            .update(cx, |sidebar, cx| sidebar.toggle(window, cx));
    }
    fn toggle_sidebar_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sidebar
            .update(cx, |sidebar, cx| sidebar.toggle_focus(window, cx));
    }
    fn perform_workspace_menu_command(
        &mut self,
        workspace_id: WorkspaceId,
        command: WorkspaceMenuCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match command {
            WorkspaceMenuCommand::PinDirectory => {
                self.choose_pin_directory(workspace_id, window, cx)
            }
            // The menu was built from an earlier reading, so the pin is checked again here.
            WorkspaceMenuCommand::UnpinDirectory => {
                if self.unpins(workspace_id) {
                    self.apply_directory_pin(workspace_id, None, window, cx);
                }
            }
            WorkspaceMenuCommand::NewTab => {
                // A secondary click doesn't activate its row's Workspace, so the new Tab does.
                if self.activate_workspace(workspace_id, window, cx)
                    && let Some(workspace) = self.workspaces.workspace(workspace_id)
                {
                    workspace
                        .payload()
                        .update(cx, |manager, cx| manager.create_tab(window, cx));
                    self.focus(window, cx);
                }
                self.sync_terminal_focus_blocker(window, cx);
                cx.notify();
            }
            WorkspaceMenuCommand::NewWorktree => {
                self.new_worktree(workspace_id, window, cx);
            }
            WorkspaceMenuCommand::RemoveWorktree => {
                self.request_worktree_removal(workspace_id, window, cx);
            }
            WorkspaceMenuCommand::MoveToGroup => {
                self.request_move_to_group(workspace_id, window, cx)
            }
            WorkspaceMenuCommand::RemoveFromGroup => {
                self.remove_from_group(workspace_id, window, cx);
            }
            WorkspaceMenuCommand::StartCore => {
                self.run_launch_action(launch::LaunchAction::Start, window, cx);
            }
            // A Workspace of another computer's server reconnects by connecting to that server.
            // The person asked, so the system may ask for this device's key.
            WorkspaceMenuCommand::Reconnect => {
                let route = self
                    .binding
                    .owner(workspace_id)
                    .and_then(|key| self.binding.origin(key))
                    .and_then(|origin| match origin {
                        MachineOrigin::Local => None,
                        MachineOrigin::Direct(direct) => Some(direct.route),
                    });
                if let Some(route) = route
                    && let Some(direct) = crate::ui::direct_machines::installed(cx)
                {
                    direct.resume(&route);
                }
            }
            WorkspaceMenuCommand::Detach => self.detach_workspace(workspace_id, window, cx),
            WorkspaceMenuCommand::Close => {
                self.request_close(CloseTarget::KillWorkspace(workspace_id), window, cx)
            }
        }
    }

    fn on_choose_workspace(
        &mut self,
        _: &ChooseWorkspace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_workspace_switcher(window, cx);
    }

    fn on_new_scratch_workspace(
        &mut self,
        _: &NewScratchWorkspace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.run_workspace_creation(WorkspaceCreation::Scratch, window, cx);
    }

    fn on_new_worktree(&mut self, _: &NewWorktree, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(workspace_id) = self.workspaces.active_workspace_id() {
            self.new_worktree(workspace_id, window, cx);
        }
    }

    fn on_next_workspace_in_group(
        &mut self,
        _: &NextWorkspaceInGroup,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.step_in_group(true, window, cx);
    }

    fn on_previous_workspace_in_group(
        &mut self,
        _: &PreviousWorkspaceInGroup,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.step_in_group(false, window, cx);
    }

    fn on_new_workspace_in_group(
        &mut self,
        _: &NewWorkspaceInGroup,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(group) = self.active_group() {
            self.create_workspace_in_group(group, WorkspaceCreation::Local, window, cx);
        }
    }

    fn on_new_scratch_workspace_in_group(
        &mut self,
        _: &NewScratchWorkspaceInGroup,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(group) = self.active_group() {
            self.create_workspace_in_group(group, WorkspaceCreation::Scratch, window, cx);
        }
    }

    fn on_new_workspace(&mut self, _: &NewWorkspace, window: &mut Window, cx: &mut Context<Self>) {
        self.run_workspace_creation(WorkspaceCreation::Local, window, cx);
    }

    fn on_new_remote_workspace(
        &mut self,
        _: &NewRemoteWorkspace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.run_workspace_creation(WorkspaceCreation::Remote, window, cx);
    }

    /// Runs a creation Command. An open Workspace Switcher runs it with its query as the name.
    fn run_workspace_creation(
        &mut self,
        creation: WorkspaceCreation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if window_combo_box_is_open(window, cx) {
            self.workspace_switcher.run_command(&creation, window, cx);
            return;
        }
        if creation != WorkspaceCreation::Scratch {
            self.sidebar.update(cx, |sidebar, cx| {
                sidebar.dismiss_editing(window, cx);
            });
        }
        self.start_workspace_creation(creation, String::new(), None, window, cx);
    }

    /// Starts `creation` for a Workspace named `name` unless it is blank. The Local Workspace it
    /// creates is in `group` from the start, which only New Workspace in Group and New Scratch
    /// Workspace in Group ask for.
    fn start_workspace_creation(
        &mut self,
        creation: WorkspaceCreation,
        name: String,
        group: Option<spaceterm_core::hierarchy::Group>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The person's own creation replaces whatever their launch still owed them.
        self.launch.finish_landing();
        match creation {
            // The account server owns local work, so a new local Workspace is the server's.
            WorkspaceCreation::Scratch => {
                self.create_workspace(name, None, group, window, cx);
            }
            WorkspaceCreation::Local => {
                self.choose_local_workspace_directory(name, group, window, cx);
            }
            WorkspaceCreation::Remote => self.open_machine_chooser(name, window, cx),
        }
    }

    fn on_kill_workspace(
        &mut self,
        _: &KillWorkspace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The empty view has no Workspace to close.
        if let Some(workspace_id) = self.workspaces.active_workspace_id() {
            self.request_close(CloseTarget::KillWorkspace(workspace_id), window, cx);
        }
    }

    fn on_activate_workspace_1(
        &mut self,
        _: &ActivateWorkspace1,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.activate_workspace_at(0, window, cx);
    }

    fn on_activate_workspace_2(
        &mut self,
        _: &ActivateWorkspace2,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.activate_workspace_at(1, window, cx);
    }

    fn on_activate_workspace_3(
        &mut self,
        _: &ActivateWorkspace3,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.activate_workspace_at(2, window, cx);
    }

    fn on_activate_workspace_4(
        &mut self,
        _: &ActivateWorkspace4,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.activate_workspace_at(3, window, cx);
    }

    fn on_activate_workspace_5(
        &mut self,
        _: &ActivateWorkspace5,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.activate_workspace_at(4, window, cx);
    }

    fn on_activate_workspace_6(
        &mut self,
        _: &ActivateWorkspace6,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.activate_workspace_at(5, window, cx);
    }

    fn on_activate_workspace_7(
        &mut self,
        _: &ActivateWorkspace7,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.activate_workspace_at(6, window, cx);
    }

    fn on_activate_workspace_8(
        &mut self,
        _: &ActivateWorkspace8,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.activate_workspace_at(7, window, cx);
    }

    fn on_activate_workspace_9(
        &mut self,
        _: &ActivateWorkspace9,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.activate_workspace_at(8, window, cx);
    }

    fn on_toggle_sidebar(
        &mut self,
        _: &ToggleSidebar,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_sidebar(window, cx);
    }

    fn on_toggle_sidebar_focus(
        &mut self,
        _: &ToggleSidebarFocus,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_sidebar_focus(window, cx);
    }

    fn forward_active_terminal_action<A: Action>(
        &mut self,
        action: &A,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A missing descendant handler lets the action reach this ancestor. Forward only from
        // outside the active Tab; an unavailable operation then terminates on its second pass.
        if self
            .active_tab_manager()
            .is_none_or(|manager| manager.read(cx).holds_keyboard(window, cx))
        {
            return;
        }
        self.focus(window, cx);
        window.dispatch_action(action.boxed_clone(), cx);
    }

    /// A Workspace's collapsed title-bar identity.
    fn chrome_identity(&self, workspace_id: WorkspaceId, cx: &App) -> WorkspaceChromeIdentity {
        let Some(workspace) = self.workspaces.workspace(workspace_id) else {
            return WorkspaceChromeIdentity {
                name: String::new(),
                status: None,
            };
        };
        WorkspaceChromeIdentity {
            status: WorkspaceChromeStatus::resolve(self.machine_connection_phase(workspace_id, cx)),
            ..chrome_identity(workspace)
        }
    }

    /// How the connection to another computer's server that owns `workspace_id` stands, or
    /// `None` for a Workspace of this computer's server. Reading it reaches no computer.
    fn machine_connection_phase(
        &self,
        workspace_id: WorkspaceId,
        cx: &App,
    ) -> Option<MachineConnectionPhase> {
        use crate::direct_connections::DirectRouteStatus;

        let key = self.binding.owner(workspace_id)?;
        match self.binding.origin(key)? {
            MachineOrigin::Local => None,
            MachineOrigin::Direct(direct) => {
                let status = crate::ui::direct_machines::installed(cx)?.status(&direct.route)?;
                Some(match status {
                    DirectRouteStatus::Connected => MachineConnectionPhase::Connected,
                    DirectRouteStatus::Connecting | DirectRouteStatus::Reconnecting => {
                        MachineConnectionPhase::Reconnecting
                    }
                    DirectRouteStatus::Refused(_) | DirectRouteStatus::Unavailable(_) => {
                        MachineConnectionPhase::Failed
                    }
                    DirectRouteStatus::Disconnected | DirectRouteStatus::NeedsInteraction => {
                        MachineConnectionPhase::Disconnected
                    }
                })
            }
        }
    }

    /// The Active Workspace's chrome identity, or `None` while the window presents no Workspace.
    fn active_chrome_identity(&self, cx: &App) -> Option<WorkspaceChromeIdentity> {
        self.workspaces
            .active_workspace_id()
            .map(|workspace_id| self.chrome_identity(workspace_id, cx))
    }

    /// The Active Workspace's identity, shown in the top-left chrome only while the sidebar is
    /// hidden. The empty view has none, so the chooser shows only its glyph.
    fn workspace_chrome_identity(&self, cx: &App) -> Option<(WorkspaceChromeIdentity, Tooltip)> {
        let workspace = self.workspaces.active_workspace()?;
        let remote_status = self
            .machine_connection_phase(workspace.id(), cx)
            .and_then(remote_connection_status);
        let binding = self.workspace_row_facts(workspace.id());
        // The directory belongs to the server, so the chrome shows the server's own.
        let path = binding.as_ref().map_or_else(String::new, |binding| {
            compact_home_path(&binding.directory, &self.local_home_directory_path)
        });
        let tooltip_detail = remote_status
            .map(|status| format!("{path}: {status}"))
            .unwrap_or_else(|| path.clone());

        // A Workspace's Repository Status is what the owning server read.
        let repository = binding
            .as_ref()
            .and_then(|_| self.chip_line(workspace.id(), cx))
            .map(|line| format!("\n{line}"))
            .unwrap_or_default();
        Some((
            self.chrome_identity(workspace.id(), cx),
            Tooltip::new("workspace-switcher-tooltip", "Choose Workspace")
                .detail(format!(
                    "{}\n{tooltip_detail}{repository}",
                    workspace.name()
                ))
                .debug_selector("workspace-switcher-tooltip"),
        ))
    }

    fn render_top_left_chrome(
        &self,
        layout: WorkspaceChromeLayout,
        manager: WeakEntity<Self>,
        window: &Window,
        cx: &App,
    ) -> AnyElement {
        let appearance = super::appearance::chrome(cx);
        let frame = super::workspace_frame::WorkspaceFrame::for_appearance(appearance, cx);
        let top_chrome_height = frame.top_chrome_height(appearance.top_height());
        let chrome_icon_size = appearance.icons.metrics(IconRole::Chrome).glyph_size;
        let switcher_colors = appearance.host_colors(spaceterm_ui::ControlHost::TitleBar);
        let switcher_foreground = gpui_color(switcher_colors.text);
        let switcher_icon_foreground = gpui_color(switcher_colors.icon);
        let placeholder_color = gpui_color(
            appearance
                .host_colors(spaceterm_ui::ControlHost::Floating)
                .text_placeholder,
        );
        // The collapsed identity eases in beside the glyph as the sidebar hides, and out as it
        // shows.
        let presence = layout.identity_presence();
        let (toggle_icon, toggle_label) =
            sidebar_toggle_presentation(self.sidebar.read(cx).layout().visible);
        let drag_manager = manager.clone();
        let toggle_manager = manager.clone();
        let close_owner = manager.clone();
        let combo_lifecycle_manager = manager.clone();
        let accept_manager = manager.clone();
        let combo_lifecycle_window = window.window_handle();
        let presentation = crate::desktop_profile::DesktopPresentation::get(cx);
        let creation_rows: Vec<_> = WorkspaceCreation::ALL
            .into_iter()
            .map(|creation| (creation, creation.shortcut(presentation)))
            .collect();
        let collapsed_identity = (presence > 0.0)
            .then(|| self.workspace_chrome_identity(cx))
            .flatten()
            .map(|(identity, tooltip)| {
                let motion = layout.identity_motion(&identity, window, cx);
                (identity, tooltip, motion)
            });
        let switcher_surface =
            super::tab_manager::active_tab_surface(appearance, window.is_window_active());
        let title_bar_host =
            appearance.control_host_background(spaceterm_ui::ControlHost::TitleBar);
        let switcher_status_hosts = WorkspaceChromeStatusHosts::new(
            switcher_surface
                .fill
                .map_or(title_bar_host, |fill| fill.source_over(title_bar_host)),
            switcher_surface
                .hover_fill
                .or(switcher_surface.fill)
                .map_or(title_bar_host, |fill| fill.source_over(title_bar_host)),
        );
        let switcher_accessibility_name = collapsed_identity.as_ref().map_or_else(
            || "Choose Workspace".to_owned(),
            |(identity, _, _)| identity.accessibility_name(),
        );
        let chooser = ComboBox::with_commands(
            "workspace-switcher",
            switcher_accessibility_name,
            self.workspaces
                .active_workspace_id()
                .map(SwitcherChoice::Presented),
            "Choose Workspace",
            self.workspace_switcher_items(cx),
            move |_| {
                creation_rows
                    .iter()
                    .map(|(creation, shortcut)| {
                        let creation = *creation;
                        let command = ComboBoxCommand::new(creation, creation.label())
                            .leading_icon(move |foreground, size| creation.icon(size, foreground))
                            .debug_selector(format!("workspace-switcher-{}", creation.selector()));
                        match shortcut.clone() {
                            Some(shortcut) => command.shortcut(shortcut),
                            None => command,
                        }
                    })
                    .collect()
            },
        )
        .handle(self.workspace_switcher.clone())
        // Beside a shown sidebar, and always without a Workspace, the switcher is a Ghost icon
        // button like the sidebar toggle.
        .when(presence == 0.0, |chooser| chooser.ghost_trigger())
        .when(presence > 0.0, |chooser| {
            // The chip's surface fades with the identity it holds.
            let fade = |color: Option<Color>| {
                let color = gpui_color(color.unwrap_or(Color::rgba(0)));
                gpui::Rgba {
                    a: color.a * presence,
                    ..color
                }
            };
            let normal = spaceterm_ui::ButtonPaint::new(
                fade(switcher_surface.fill),
                switcher_foreground,
                fade(switcher_surface.rim),
            );
            let hovered = spaceterm_ui::ButtonPaint::new(
                fade(switcher_surface.hover_fill.or(switcher_surface.fill)),
                switcher_foreground,
                fade(switcher_surface.hover_rim.or(switcher_surface.rim)),
            );
            chooser.trigger_surface(spaceterm_ui::ButtonVariantStyle::new(
                normal, hovered, hovered, normal,
            ))
        })
        .input_leading(move |size| {
            Icon::custom(CustomIconName::FilterCircle, size, placeholder_color).into_any_element()
        })
        // The creation rows always remain, so the switcher never shows an empty state. Without a
        // Workspace to choose it says so above them.
        .copy(
            ComboBoxCopy::new("Workspace name", "Filter or create\u{2026}")
                .no_match("No Workspaces match")
                .commands_heading("Create")
                .no_choices("No Workspaces to attach."),
        )
        .menu_with_filter_header()
        // The chooser takes the top chrome's icon size so its glyph keeps one size across sidebar
        // states.
        .icon_trigger(move |_, _| {
            // The same selector the chip's glyph carries: they are the one chooser icon in its two
            // states, so a test can hold them to one size.
            div()
                .debug_selector(|| "workspace-switcher-icon".to_owned())
                .flex_shrink_0()
                .child(Icon::custom(
                    CustomIconName::RectangleStack,
                    chrome_icon_size,
                    switcher_icon_foreground,
                ))
                .into_any_element()
        })
        .placement(AnchoredPlacementConfig::new(
            AnchoredPlacement::Bottom,
            AnchoredAlignment::End,
        ))
        .debug_selector("workspace-switcher")
        .tooltip(
            Tooltip::new("workspace-switcher-tooltip", "Choose Workspace")
                .debug_selector("workspace-switcher-tooltip")
                .shortcut(presentation.shortcut(&ChooseWorkspace).unwrap_or_default()),
        )
        .when_some(
            collapsed_identity,
            |chooser, (identity, tooltip, motion)| {
                chooser
                    .custom_trigger(identity.render(
                        switcher_foreground,
                        appearance,
                        switcher_status_hosts,
                        motion,
                    ))
                    .custom_trigger_height(frame.top_chip_height(appearance.top_height()))
                    .full_width(motion.is_none())
                    .tooltip(
                        tooltip
                            .shortcut(presentation.shortcut(&ChooseWorkspace).unwrap_or_default()),
                    )
            },
        )
        .on_lifecycle(move |_, cx| {
            let manager = combo_lifecycle_manager.clone();
            cx.defer(move |cx| {
                let _ = cx.update_window(combo_lifecycle_window, |_, window, cx| {
                    let _ = manager.update(cx, |manager, cx| {
                        manager.sync_terminal_focus_blocker(window, cx);
                        cx.notify();
                    });
                });
            });
        })
        .on_accept(move |acceptance, window, cx| {
            let _ = accept_manager.update(cx, |manager, cx| {
                match *acceptance.item_id() {
                    SwitcherChoice::Presented(workspace_id) => {
                        manager.activate_workspace(workspace_id, window, cx);
                    }
                    SwitcherChoice::Detached((key, core)) => {
                        manager.attach_detached_workspace(key, core, window, cx);
                    }
                }
                manager.sync_terminal_focus_blocker(window, cx);
            });
        })
        .on_command(move |activation, window, cx| {
            let _ = manager.update(cx, |manager, cx| {
                let name = activation.query().trim().to_owned();
                manager.start_workspace_creation(*activation.command(), name, None, window, cx);
                manager.sync_terminal_focus_blocker(window, cx);
            });
        });
        let close: spaceterm_ui::WindowCloseHandler = Rc::new(move |window, cx| {
            let _ = close_owner.update(cx, |manager, cx| manager.request_window_close(window, cx));
        });
        let leading_controls = spaceterm_ui::ClientWindowControls::new(close)
            .side(spaceterm_ui::WindowControlSide::Left)
            .surface_color(gpui_color(appearance.colors.title_bar_background));
        let content = div().relative().size_full().child(
            layout.render_controls(
                IconButton::new("toggle-sidebar-button", toggle_label, move |foreground| {
                    Icon::custom(toggle_icon, chrome_icon_size, foreground).into_any_element()
                })
                .variant(ButtonVariant::Ghost)
                .size(TOGGLE_SIZE)
                .preserve_ancestor_hover()
                .debug_selector("toggle-sidebar-button")
                .tooltip(
                    Tooltip::new("toggle-sidebar-tooltip", toggle_label)
                        .shortcut(presentation.shortcut(&ToggleSidebar).unwrap_or_default())
                        .debug_selector("toggle-sidebar-tooltip"),
                )
                .on_activate(move |_, window, cx| {
                    let _ = toggle_manager.update(cx, |manager, cx| {
                        manager.toggle_sidebar(window, cx);
                    });
                }),
                chooser,
                leading_controls,
                cx,
            ),
        );
        let drag_region =
            WindowDragRegion::new("workspace-top-chrome-drag-region", "Move Window", content)
                .middle_activation(matches!(
                    window.window_decorations(),
                    gpui::Decorations::Client { .. }
                ))
                .status(self.window_drag_status.clone())
                .pointer_insets(Edges {
                    right: super::control_theme::resize_handle::spacious_target_half_thickness(cx),
                    ..Edges::default()
                })
                .debug_selector("workspace-top-chrome-drag-region")
                .on_event(move |event, window, cx| {
                    let event = *event;
                    drag_manager
                        .update(cx, |manager, cx| {
                            manager.handle_operating_system_window_drag_event(event, window, cx)
                        })
                        .unwrap_or_default()
                });

        spaceterm_ui::ControlHost::TitleBar
            .mount(
                div()
                    .id("workspace-top-chrome")
                    .role(gpui::accesskit::Role::Group)
                    .a11y_synthetic_children(publish_children_in_place)
                    .debug_selector(|| "workspace-top-chrome".to_owned())
                    .absolute()
                    .top_0()
                    .left_0()
                    .w(layout.width)
                    .h(top_chrome_height)
                    .child(drag_region),
            )
            .into_any_element()
    }

    /// The title-bar surface behind the top-left chrome. It paints beneath the Tab manager so it
    /// cannot hide the mark at the Tab strip's start.
    fn render_top_left_chrome_surface(
        layout: WorkspaceChromeLayout,
        window: &Window,
        cx: &App,
    ) -> AnyElement {
        let appearance = super::appearance::chrome(cx);
        let background = if window.is_window_active() {
            appearance.colors.title_bar_background
        } else {
            appearance.colors.title_bar_inactive_background
        };
        let frame = super::workspace_frame::WorkspaceFrame::for_appearance(appearance, cx);
        div()
            .debug_selector(|| "workspace-top-chrome-surface".to_owned())
            .absolute()
            .top_0()
            .left_0()
            .w(layout.width)
            .h(frame.top_chrome_height(appearance.top_height()))
            .bg(gpui_color(
                appearance.surface(crate::appearance::SurfaceRole::Base, background),
            ))
            .into_any_element()
    }

    /// Each presented Workspace's sidebar row, in this client's order.
    fn sidebar_rows(&self, cx: &App) -> Vec<WorkspaceRowViewModel> {
        let active_workspace_id = self.workspaces.active_workspace_id();
        self.workspaces
            .iter()
            .map(|workspace| {
                let mut path = gpui::SharedString::default();
                let mut tooltip = String::new();
                // A Workspace's directory, pin, Worktrees, and Repository Status all live
                // on the owning server. The row shows what the server read and published; this
                // client reads none of it.
                let binding = self.workspace_row_facts(workspace.id());
                let repository = match &binding {
                    // Another computer's directory is shown as that computer reports it: this
                    // computer's home directory says nothing about it.
                    Some(binding) if binding.machine.is_some() => {
                        path = binding.directory.display().to_string().into();
                        tooltip = format!(
                            "{CORE_WORKSPACE_BADGE} on {}: {}",
                            binding.machine.as_deref().unwrap_or_default(),
                            binding.directory.display()
                        );
                        self.sidebar_badge(workspace.id(), cx)
                    }
                    Some(binding) => {
                        path =
                            compact_home_path(&binding.directory, &self.local_home_directory_path)
                                .into();
                        tooltip =
                            format!("{CORE_WORKSPACE_BADGE}: {}", binding.directory.display());
                        self.sidebar_badge(workspace.id(), cx)
                    }
                    None => None,
                };
                let worktree = self.pinned_worktree(workspace.id());
                if binding.as_ref().is_some_and(|binding| binding.pinned) {
                    tooltip.push_str(match worktree {
                        Some(_) => "\nPinned to a Worktree",
                        None => "\nPinned Directory",
                    });
                }
                let pinned = binding.as_ref().is_some_and(|binding| binding.pinned);
                WorkspaceRowViewModel {
                    workspace_id: workspace.id(),
                    name: workspace.name().to_owned().into(),
                    path,
                    // Another computer's server Workspace names that computer.
                    machine: binding
                        .as_ref()
                        .and_then(|binding| binding.machine.clone())
                        .map(Into::into),
                    tooltip: tooltip.into(),
                    pinned,
                    remote_connection_phase: self.machine_connection_phase(workspace.id(), cx),
                    repository,
                    creates_worktrees: self.creates_worktrees(workspace.id(), cx),
                    worktree_removal: worktree
                        .as_ref()
                        .filter(|worktree| !worktree.main)
                        .map(|worktree| self.worktree_removal(workspace.id(), worktree, cx)),
                    unpins: pinned && self.unpins(workspace.id()),
                    group: None,
                    active: Some(workspace.id()) == active_workspace_id,
                    binding: binding.map(|binding| binding.row),
                }
            })
            .collect()
    }
}

/// What a Workspace's sidebar row overrides, when a SpaceTerm Server owns the Workspace.
struct WorkspaceRowFacts {
    row: super::workspace_sidebar::WorkspaceRow,
    /// The directory the server reports. It names no directory this client may read, so the row
    /// only ever displays it.
    directory: PathBuf,
    pinned: bool,
    /// The name of another computer's server, or `None` for the account-local one.
    machine: Option<String>,
}

/// Server Workspaces: adopting them, presenting what the server publishes, submitting the
/// edits a person asks for, and refusing the operations the server path does not support yet.
impl WorkspaceManager {
    /// Presents the Workspaces the account-local server's shared edit channel publishes.
    ///
    /// The server this reaches is chosen by construction, so the local SpaceTerm Server and a
    /// scripted one follow the same path through this window.
    pub(crate) fn present_workspaces(
        &mut self,
        edits: super::workspaces::WorkspaceEditSource,
        sessions: super::workspaces::WorkspacePaneSessions,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.present_core_workspaces(MachineOrigin::Local, edits, sessions, window, cx);
    }

    /// Presents the Workspaces one server's shared edit channel publishes, beside the Workspaces
    /// of every other presented server. A server already presented keeps its binding.
    pub(crate) fn present_core_workspaces(
        &mut self,
        origin: MachineOrigin,
        edits: super::workspaces::WorkspaceEditSource,
        sessions: super::workspaces::WorkspacePaneSessions,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> MachineKey {
        use super::workspaces::Workspaces;

        let first = self.binding.is_empty();
        let (key, inserted) = self
            .binding
            .insert(origin, Workspaces::new(edits, sessions));
        if !inserted {
            return key;
        }
        if first {
            self.follow_pull_requests(cx);
            if let Some(handle) = window.window_handle().downcast::<Self>() {
                cx.set_global(super::workspaces::WorkspaceHost(handle));
            }
        }
        // Reads the server's inventory and this window's edits after each change either one
        // hints, starting at once. Nothing reads on a timer: every change the window shows is
        // hinted after it is visible, so a reading never misses one.
        let reads = self
            .binding
            .get(key)
            .map(super::workspaces::Workspaces::subscribe)
            .map(|changes| {
                cx.spawn_in(window, async move |manager, cx| {
                    while changes.recv().await.is_ok() {
                        if manager
                            .update_in(cx, |manager, window, cx| {
                                manager.sync_workspaces(key, window, cx);
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                })
            });
        if let Some(reads) = reads {
            self.binding.follow(key, reads);
        }
        cx.notify();
        key
    }

    /// Stops presenting one server's Workspaces, as when the person removes its paired route. The
    /// Workspaces and their Terminal Sessions keep running on that server, and nothing is asked
    /// of it: closing the local Panes drops their subscriptions.
    pub(crate) fn withdraw_core_workspaces(
        &mut self,
        key: MachineKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if key == MachineKey::LOCAL {
            return;
        }
        self.save_arrangements(cx);
        let presented: Vec<WorkspaceId> = self
            .workspaces
            .iter()
            .map(|entry| entry.id())
            .filter(|&workspace_id| self.binding.owner(workspace_id) == Some(key))
            .collect();
        for workspace_id in presented {
            self.remove_workspace_presentation(workspace_id, window, cx);
        }
        let parked: Vec<_> = self
            .workspaces
            .parked_ids()
            .filter(|&id| self.binding.owner(id) == Some(key))
            .collect();
        for id in parked {
            if let Ok(manager) = self.workspaces.discard_parked_workspace(id) {
                manager.update(cx, |manager, cx| manager.close_all(cx));
            }
            self.pending_final_tab_closes.remove(&id);
        }
        if let Some(mut withdrawn) = self.binding.remove(key) {
            withdrawn.flush_client_views();
        }
        // A Workspace still waiting for this server says it couldn't open rather than vanishing.
        if self
            .pending_core_directory
            .as_ref()
            .is_some_and(|pending| pending.key == key)
        {
            self.continue_core_directory(window, cx);
        }
        self.present_repositories(cx);
        cx.notify();
    }

    /// Reads one server's answer and its inventory, then presents both. When that changes the
    /// Groups this client presents there, each other Machine reconciles its new Group members
    /// against them (ADR 0068).
    fn sync_workspaces(&mut self, key: MachineKey, window: &mut Window, cx: &mut Context<Self>) {
        let before = self.binding.get(key).and_then(|w| w.presented_groups());
        self.sync_machine_workspaces(key, window, cx);
        if self.binding.get(key).and_then(|w| w.presented_groups()) != before {
            for other in self.binding.keys() {
                if other != key {
                    self.sync_machine_workspaces(other, window, cx);
                }
            }
        }
    }

    fn sync_machine_workspaces(
        &mut self,
        key: MachineKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let ready = self
            .binding
            .get_mut(key)
            .map(|binding| binding.prepare_client_views());
        if !matches!(ready, Some(Ok(true))) {
            self.report_client_view_error(window, cx);
            self.reread_after_modal(window, cx);
            return;
        }
        // Binding a provisional Pane may replace its focus handle during reconciliation. Read
        // keyboard ownership first, so that replacement cannot erase the initiating close intent.
        let keyboard_before_reconciliation = window.focused(cx);
        // A Group that spans Machines shows a new member here when another Machine presents it.
        let mut elsewhere = spaceterm_core::attachments::OtherMachines::default();
        for (_, workspaces) in self.binding.iter().filter(|(other, _)| *other != key) {
            match workspaces.presented_groups() {
                Some(groups) => elsewhere.groups.extend(groups),
                None => elsewhere.complete = false,
            }
        }
        let Some(poll) = self
            .binding
            .get_mut(key)
            .map(|workspaces| workspaces.poll_with(&elsewhere))
        else {
            return;
        };
        let close_repeats = poll.close_repeats.filter(|(target, _)| {
            self.close_target_is_active(*target, cx) && self.content_holds_keyboard(window, cx)
        });
        self.reconcile_parked_workspaces(key, window, cx);
        // An accepted close can arrive alongside unrelated membership changes.
        let removal = match poll.accepted.as_ref().map(|accepted| &accepted.mutation) {
            Some(spaceterm_core::hierarchy::Mutation::Close {
                target,
                confirmation,
            }) => super::workspaces::WorkspaceRemoval::OwnClose {
                target: *target,
                confirmation,
            },
            _ => super::workspaces::WorkspaceRemoval::Published,
        };
        let inventory_applied = poll.inventory.is_some();
        if let Some(inventory) = poll.inventory {
            self.apply_inventory(key, &inventory, removal, window, cx);
            self.settle_remembered_view(key, window, cx);
        }
        // A new client's first view is the person opening SpaceTerm to work, so it opens the
        // Active Tab and its Focused Pane's shell. Later launches restore views passively, and
        // so does a window reopened with the view the last one left, which nobody chose here.
        let initial = poll
            .initial
            .filter(|_| !self.restores_remembered_view())
            .and_then(|core| self.binding.get(key)?.local(core));
        // Input before the Workspaces arrived chose what the window shows. Unless the keyboard
        // stayed with the content, the first view neither moves the view nor takes it.
        let person_chose = self.launch.landing_owed() && !self.restoration.landing_pending();
        let landed = initial.is_some_and(|workspace_id| {
            (!person_chose || self.content_holds_keyboard(window, cx))
                && self.activate_workspace(workspace_id, window, cx)
        });
        if landed {
            self.focus(window, cx);
        }
        // The person's own launch of SpaceTerm lands in a shell once this computer's server
        // presents its own Workspaces and this client's attachments are known. A landing that
        // waits for the server to accept its creation runs again at each later reading.
        if key == MachineKey::LOCAL
            && (inventory_applied || self.launch.landing_presented())
            && self.launch.landing_owed()
        {
            if landed {
                self.launch.finish_landing();
                self.restoration.take_landing();
                self.follow_person_input(window, cx);
            } else if self.land(window, cx) {
                self.launch.finish_landing();
            } else {
                self.launch.landing_waits();
            }
        }
        // The client that asked for a creation opens it, once, after the server published it.
        if let Some(accepted) = poll.accepted {
            self.open_accepted(key, &accepted, window, cx);
        }
        self.present_reveal(window, cx);
        // Members on different Machines that carry different names take the newest.
        self.repair_group_names(cx);
        // Each answer below stays with this reading until its alert is admitted, and counts as
        // presented once the person answers that alert.
        if !spaceterm_ui::window_modal_is_open(window, cx)
            && let Some((conflict, notice)) = self
                .binding
                .get(key)
                .and_then(super::workspaces::Workspaces::next_conflict)
            && self.present_conflict(conflict, &notice, window, cx)
            && let Some(binding) = self.binding.get_mut(key)
        {
            let _ = binding.take_conflict();
        }
        while let Some((refusal, notice)) = self
            .binding
            .get(key)
            .and_then(super::workspaces::Workspaces::next_refusal)
            && self.present_refusal(refusal, Some(&notice), window, cx)
            && let Some(binding) = self.binding.get_mut(key)
        {
            let _ = binding.take_refusal();
        }
        if let Some(notice) = self
            .binding
            .get(key)
            .and_then(super::workspaces::Workspaces::next_forgotten)
            && self.present_forgotten_outcomes(&notice, window, cx)
            && let Some(binding) = self.binding.get_mut(key)
        {
            let _ = binding.take_forgotten();
        }
        while let Some((machine_target, local, notice, working)) = self
            .binding
            .get(key)
            .and_then(super::workspaces::Workspaces::next_stale_close)
            && self.present_stale_close(machine_target, local, Some(&notice), working, window, cx)
            && let Some(binding) = self.binding.get_mut(key)
        {
            let _ = binding.take_stale_close();
        }
        self.revalidate_close(key, window, cx);
        if !spaceterm_ui::window_modal_is_open(window, cx)
            && !self.has_pending_close_confirmation()
            && let Some(intent) = self.binding.get(key).and_then(|binding| binding.take_close_intent())
            // The local presentation must still name the exact creation this intent followed.
            && self.close_target(intent.local, cx) == Some(intent.core)
        {
            // Navigation since the person asked wins over the keyboard intent the close kept.
            // A close that recorded no keyboard owner, as a retry after a Core restart, takes
            // the keyboard only when its target is the active Pane and its Workspace holds the
            // keyboard now.
            let held_keyboard = self.close_target_is_active(intent.local, cx)
                && match &intent.keyboard {
                    super::workspaces::CloseKeyboard::Unknown => self
                        .workspaces
                        .workspace(close_target_workspace(intent.local))
                        .is_some_and(|entry| entry.payload().read(cx).holds_keyboard(window, cx)),
                    super::workspaces::CloseKeyboard::Elsewhere => false,
                    super::workspaces::CloseKeyboard::Held(handle) => {
                        keyboard_before_reconciliation.as_ref() == Some(handle)
                    }
                };
            self.request_core_close_as(
                intent.local,
                CloseRequest {
                    review: intent.review,
                    keyboard: Some(held_keyboard),
                },
                window,
                cx,
            );
        }
        // A Review that waited for another confirmation asks about what its close ends now.
        if !spaceterm_ui::window_modal_is_open(window, cx)
            && !self.has_pending_close_confirmation()
            && let Some((target, keyboard)) = self.close_reviews.next()
        {
            self.resume_close(
                target,
                CloseRequest {
                    review: true,
                    keyboard,
                },
                window,
                cx,
            );
        }
        // Each server's reading may change the Worktree under review.
        self.revalidate_machine_removal(window, cx);
        // A Remote Workspace New Remote Workspace is opening may be asked for now.
        self.continue_core_directory(window, cx);
        // New Scratch Workspace chosen with no Workspace Window open waits for this reading.
        self.create_pending_workspace(key, window, cx);
        // A form presents its own Create's answer, so a failure reaches here only when no
        // surface that asked for it presents it.
        while let Some((failure, notice)) = self
            .binding
            .get(key)
            .and_then(super::workspaces::Workspaces::next_worktree_failure)
            && self.core_worktree_operation_failure(
                key,
                &failure.operation,
                failure.error,
                &notice,
                window,
                cx,
            )
            && let Some(binding) = self.binding.get_mut(key)
        {
            let _ = binding.take_worktree_failure();
        }
        self.save_arrangements(cx);
        self.report_client_view_error(window, cx);
        self.follow_refusal(cx);
        self.read_background_item(window, cx);
        // Membership, connection, and Git facts all decide what each view presents, including
        // Workspaces nobody is looking at.
        if poll.changed {
            self.present_repositories(cx);
            // Metadata alone can change without a membership revision.
            if let Some(inventory) = self.binding.get(key).and_then(|s| s.latest_inventory()) {
                self.present_metadata(key, inventory, cx);
            }
        }
        if self.close_empty_workspace_window(window, cx) {
            return;
        }
        self.reread_after_modal(window, cx);
        if let Some((closed, repeats)) = close_repeats
            && !self.close_target_is_active(closed, cx)
        {
            self.follow_close_shortcuts(closed, repeats, window, cx);
        }
    }

    fn close_empty_workspace_window(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !matches!(self.batch_kill, workspace_batch::BatchKillState::Idle)
            || !std::mem::take(&mut self.close_empty_after_removal)
            || self.workspaces.active_workspace_id().is_some()
            || self.workspaces.parked_ids().next().is_some()
        {
            return false;
        }
        for (_, binding) in self.binding.iter() {
            binding.edits().retain_until_settled(cx);
        }
        if cx.windows().len() == 1 {
            crate::status_menu::show_in_dock(cx, false);
        }
        self.close_window(window, cx);
        true
    }

    /// Each waiting shortcut takes the same path as a new press after the accepted close.
    fn follow_close_shortcuts(
        &mut self,
        closed: CloseTarget,
        repeats: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let workspace_id = close_target_workspace(closed);
        for _ in 0..repeats {
            if self.workspaces.active_workspace_id() != Some(workspace_id)
                || spaceterm_ui::window_modal_is_open(window, cx)
            {
                break;
            }
            let Some(manager) = self.active_tab_manager() else {
                break;
            };
            let (tab_id, pane_id) = manager.read(cx).active_terminal_identity(cx);
            let target = match closed {
                CloseTarget::Pane { .. } => CloseTarget::Pane {
                    workspace_id,
                    tab_id,
                    pane_id,
                },
                CloseTarget::Tab { .. } => CloseTarget::Tab {
                    workspace_id,
                    tab_id,
                },
                _ => break,
            };
            self.request_close_action(target, true, window, cx);
        }
    }

    /// Presents the Terminal Metadata `inventory` publishes for every Pane of its server's
    /// Workspaces this window shows, active or not, painted or not. The inventory names each
    /// Pane's Session run, so metadata from a run that ended never replaces the current one's.
    fn present_metadata(
        &self,
        key: MachineKey,
        inventory: &spaceterm_core::hierarchy::Inventory,
        cx: &mut Context<Self>,
    ) {
        use crate::ui::terminal_pane::CoreSessionRun;

        let runs = inventory.close.as_ref().map(|close| {
            close
                .sessions
                .iter()
                .filter_map(|pane| {
                    let session = pane.session?;
                    Some((
                        pane.id,
                        CoreSessionRun {
                            boot: close.boot,
                            session,
                        },
                    ))
                })
                .collect::<std::collections::BTreeMap<_, _>>()
        });
        let published = inventory
            .workspaces
            .iter()
            .flat_map(|workspace| &workspace.tabs)
            .flat_map(|tab| &tab.panes)
            .filter_map(|pane| {
                let run = *runs.as_ref()?.get(&pane.id)?;
                Some((pane.id, (run, pane.presentation.as_deref()?)))
            })
            .collect::<std::collections::BTreeMap<_, _>>();
        let lookup = |pane| published.get(&pane).copied();
        for entry in self.workspaces.iter() {
            if self.binding.owner(entry.id()) != Some(key) {
                continue;
            }
            entry.payload().clone().update(cx, |manager, cx| {
                manager.present_metadata(&lookup, cx);
            });
        }
    }

    fn save_arrangements(&mut self, cx: &App) {
        for key in self.binding.keys() {
            let workspaces = self
                .workspaces
                .iter()
                .filter(|entry| self.binding.owner(entry.id()) == Some(key))
                .filter_map(|entry| entry.payload().read(cx).arrangement(cx))
                .collect();
            if let Some(binding) = self.binding.get_mut(key) {
                binding.save_arrangements(spaceterm_core::client_view::ClientView { workspaces });
            }
        }
        // Only the person's launch reads a selection, and it opens this computer's. Another
        // Machine's Active Workspace leaves this computer's last selection as it was, and so
        // does a view nobody chose: a passive launch's default, or a landing still owed.
        if let Some(active) = self.workspaces.active_workspace_id()
            && self.binding.owner(active) == Some(MachineKey::LOCAL)
            && !self.launch.landing_owed()
            && self
                .binding
                .local()
                .is_some_and(super::workspaces::Workspaces::selected_explicitly)
            && let Some(selection) = self
                .workspaces
                .workspace(active)
                .and_then(|entry| entry.payload().read(cx).selection(cx))
            && let Some(binding) = self.binding.get_mut(MachineKey::LOCAL)
        {
            binding.save_selection(selection);
        }
    }

    /// Gives the opened Workspace's Focused Pane the keyboard, as any explicit opening does. A
    /// creation answered while a modal is open, as New Worktree's form waits for its Create,
    /// focuses once the modal closes, so the modal returns no focus to where it opened. A later
    /// Workspace selection wins.
    fn focus_opened_workspace(
        &mut self,
        workspace_id: WorkspaceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !spaceterm_ui::window_modal_is_open(window, cx) {
            self.opened_focus = None;
            self.focus(window, cx);
            return;
        }
        self.opened_focus =
            spaceterm_ui::when_window_modal_closes(window, cx, |manager, window, cx| {
                let Some((opened, _)) = manager.opened_focus.take() else {
                    return;
                };
                if manager.workspaces.active_workspace_id() == Some(opened) {
                    manager.focus(window, cx);
                }
            })
            .map(|subscription| (workspace_id, subscription));
    }

    /// A reading defers what an open modal would cover, and an error notice is itself a modal.
    /// While one is open, every presented server is read again once it closes.
    fn reread_after_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal_reread.is_some() || !spaceterm_ui::window_modal_is_open(window, cx) {
            return;
        }
        self.modal_reread =
            spaceterm_ui::when_window_modal_closes(window, cx, |manager, window, cx| {
                manager.modal_reread = None;
                for key in manager.binding.keys() {
                    manager.sync_workspaces(key, window, cx);
                }
            });
    }

    fn report_client_view_error(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let notice = self
            .binding
            .iter_mut()
            .find_map(|binding| binding.take_view_error());
        // The retained Workspace order says it couldn't be read or saved the same way.
        let notice = notice.or_else(|| self.take_display_order_error());
        if let Some(notice) = notice
            && !super::settings_window::present_over_active_settings(cx, move |window, cx| {
                notice.present(window, cx)
            })
        {
            notice.present(window, cx);
        }
    }

    /// Applies one published inventory. Every membership change the server made reaches this
    /// window here, including the answer to this client's own accepted edit.
    fn apply_inventory(
        &mut self,
        key: MachineKey,
        inventory: &spaceterm_core::hierarchy::Inventory,
        removal: super::workspaces::WorkspaceRemoval<'_>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use super::workspaces::WorkspacePlan;

        let Some(plan) = self.binding.get(key).map(|binding| binding.plan(inventory)) else {
            return;
        };
        for step in plan {
            match step {
                WorkspacePlan::Hide { local } => {
                    self.save_arrangements(cx);
                    self.remove_workspace_presentation(local, window, cx);
                }
                WorkspacePlan::Create { facts } => {
                    let Some(workspace) = inventory
                        .workspaces
                        .iter()
                        .find(|workspace| workspace.id == facts.core)
                    else {
                        continue;
                    };
                    self.present_workspace(key, &facts, workspace, window, cx);
                }
                WorkspacePlan::Update { local, facts } => {
                    let Some(workspace) = inventory
                        .workspaces
                        .iter()
                        .find(|workspace| workspace.id == facts.core)
                    else {
                        continue;
                    };
                    // The server's name is authoritative, including when it rejected this
                    // client's own draft.
                    if self
                        .workspaces
                        .workspace(local)
                        .is_some_and(|entry| entry.name() != facts.name)
                        && let Err(error) =
                            self.workspaces.rename_workspace(local, facts.name.clone())
                    {
                        Self::report_workspace_error("rename the Workspace", error);
                    }
                    if let Some(binding) = self.binding.get_mut(key) {
                        binding.register(local, facts);
                    }
                    if let Some(manager) = self
                        .workspaces
                        .workspace(local)
                        .map(|entry| entry.payload().clone())
                    {
                        manager.update(cx, |manager, cx| {
                            manager.reconcile(workspace, removal, window, cx);
                        });
                    }
                }
                // The server no longer has the Workspace, so neither does this window. Leaving
                // it behind would turn server data into desktop-owned work, and an inactive
                // Pane's connection may never report its own end.
                WorkspacePlan::Removed { local } => {
                    self.remove_workspace(local, removal, window, cx);
                }
            }
        }
        // Workspaces this inventory just presented take their places in this client's order.
        self.reconcile_display_order(key);
        // Views this inventory just created, including a reattached Workspace's, present its
        // metadata now. A later poll may carry the same inventory and report no change.
        self.present_metadata(key, inventory, cx);
        self.synchronize_tab_manager_layouts(window, cx);
        cx.notify();
    }

    /// Presents one server Workspace this window has not seen before. It joins the sidebar and
    /// never becomes the Active Workspace, because another client's creation is membership here.
    fn present_workspace(
        &mut self,
        key: MachineKey,
        facts: &super::workspaces::WorkspaceFacts,
        workspace: &spaceterm_core::hierarchy::Workspace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use super::workspaces::WorkspaceTabs;

        let Some(binding) = self.binding.get(key) else {
            return;
        };
        let sessions = binding.sessions().clone();
        let edits = binding.edits();
        let Some(root_tab) = workspace
            .tabs
            .iter()
            .find(|tab| tab.id == workspace.root_tab)
        else {
            return;
        };
        let Some((session_factory, root_state)) = sessions.open(root_tab.root_pane) else {
            return;
        };
        let active_workspace_id = self.workspaces.active_workspace_id();
        // The empty view or launch screen held the keyboard, which moves to the Workspace that
        // takes its place, without asking the server for its Pane.
        let empty_held_keyboard =
            active_workspace_id.is_none() && self.empty_focus.is_focused(window);
        let active_manager = self.active_tab_manager();
        let window_drag_platform = Rc::clone(&self.operating_system_window_drag_platform);
        let sidebar_visible = self.sidebar.read(cx).layout().visible;
        let sidebar_width = self.sidebar.read(cx).layout().width;
        let root = crate::ui::tab_manager::WorkspaceRoot {
            tab: root_tab.id,
            pane: root_tab.root_pane,
            state: root_state,
        };
        let created = self
            .workspaces
            .create_workspace(facts.name.clone(), |workspace_id| {
                Self::create_tab_manager(
                    WorkspaceTabs::new(edits, sessions, facts.core),
                    root,
                    session_factory,
                    TabManagerCreation {
                        workspace_id,
                        sidebar_visible,
                        sidebar_width,
                        operating_system_window_drag_platform: window_drag_platform,
                    },
                    window,
                    cx,
                )
            });
        let workspace_id = match created {
            Ok(workspace_id) => workspace_id,
            Err(error) => {
                Self::report_workspace_error("present the Workspace", error);
                return;
            }
        };
        // Creating a Workspace activates it. The Active Workspace is this client's own view
        // state, so it returns to where a person left it and nothing they type moves. The empty
        // view had none, so the new Workspace stays active there.
        if let Some(active_workspace_id) = active_workspace_id
            && let Err(error) = self.workspaces.activate_workspace(active_workspace_id)
        {
            Self::report_workspace_error("restore the Active", error);
        }
        let Some(manager) = self
            .workspaces
            .workspace(workspace_id)
            .map(|entry| entry.payload().clone())
        else {
            return;
        };
        manager.update(cx, |manager, cx| manager.deactivate(cx));
        // The Active Workspace keeps the Tab strip, because it never changed. Leaving the empty
        // view presents the new Workspace without selecting a Pane, which would ask the server
        // for control nobody requested.
        active_manager
            .as_ref()
            .unwrap_or(&manager)
            .update(cx, |manager, cx| manager.activate_without_focus(cx));
        if empty_held_keyboard {
            manager.update(cx, |manager, cx| manager.focus(window, cx));
        }
        if let Some(binding) = self.binding.get_mut(key) {
            binding.register(workspace_id, facts.clone());
        }
        self.synchronize_tab_manager_layout(workspace_id, window, cx);
        if let Some(manager) = self
            .workspaces
            .workspace(workspace_id)
            .map(|entry| entry.payload().clone())
        {
            manager.update(cx, |manager, cx| {
                manager.reconcile(
                    workspace,
                    super::workspaces::WorkspaceRemoval::Published,
                    window,
                    cx,
                );
            });
        }
        cx.notify();
        if let Some(saved) = self
            .binding
            .get(key)
            .and_then(|binding| binding.saved_arrangement(workspace))
        {
            manager.update(cx, |manager, cx| {
                manager.restore_arrangement(&saved, workspace, cx)
            });
        }
        self.restore_remembered_workspace(key, workspace_id, workspace.id, window, cx);
    }

    /// Asks the server for a Workspace it owns and every connected client presents.
    /// Returns whether the request reached the server. A refusal is presented here.
    fn create_workspace(
        &mut self,
        name: String,
        directory: Option<PathBuf>,
        group: Option<spaceterm_core::hierarchy::Group>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        use super::workspaces::{WorkspaceRefusalReason, WorkspaceSubmission};

        // A Group chosen before a directory picker opened is read again: it may have ended or
        // been renamed meanwhile.
        let group = match group.map(|group| self.current_group(&group)).transpose() {
            Ok(group) => group,
            Err(reason) => {
                Self::show_unavailable_with_title(
                    "Couldn\u{2019}t Create Workspace",
                    &reason,
                    window,
                    cx,
                );
                return false;
            }
        };
        let Some(binding) = self.binding.local_mut() else {
            // The launch screen already says why the server is not ready, and offers its step.
            if self.workspaces.active_workspace_id().is_none() {
                self.focus(window, cx);
            } else {
                Self::show_refusal(
                    "create a Workspace",
                    WorkspaceRefusalReason::Offline,
                    window,
                    cx,
                );
            }
            return false;
        };
        let submission = binding.create_workspace(name, directory, group);
        if let WorkspaceSubmission::Refused(reason) = submission {
            Self::show_refusal("create a Workspace", reason, window, cx);
        } else {
            self.sync_workspaces(MachineKey::LOCAL, window, cx);
        }
        cx.notify();
        submission == WorkspaceSubmission::Submitted
    }

    /// Asks the server to rename a Workspace, and reports whether the Workspace was one.
    fn rename_workspace(
        &mut self,
        workspace_id: WorkspaceId,
        name: &str,
        observed_version: Option<u64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        use super::workspaces::WorkspaceSubmission;

        let Some(binding) = self.binding.owning_mut(workspace_id) else {
            return false;
        };
        let submission = binding.rename(workspace_id, name.to_owned(), observed_version);
        if let WorkspaceSubmission::Refused(reason) = submission {
            Self::show_refusal("rename the Workspace", reason, window, cx);
        } else if let Some(key) = self.binding.owner(workspace_id) {
            self.sync_workspaces(key, window, cx);
        }
        cx.notify();
        true
    }

    /// Asks the server to pin or unpin a Workspace's directory. It reports `None` when the
    /// Workspace is this window's own, so the local pin applies instead.
    ///
    /// The chosen directory is a local choice a person made with local authority, and it reaches
    /// the server as the value it should hold. The server's own answer is never read back as local
    /// authority.
    fn pin_workspace(
        &mut self,
        workspace_id: WorkspaceId,
        pin: Option<&ValidatedLocalDirectory>,
        observed_version: Option<u64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<bool> {
        use super::workspaces::WorkspaceSubmission;

        let owner = self.binding.owner(workspace_id)?;
        let directory = match pin {
            // A local directory names a directory on this machine, which only the account-local
            // server shares. Another server's Workspace never receives one.
            Some(_) if owner != MachineKey::LOCAL => {
                self.transient.end_pin();
                Self::show_unavailable(REMOTE_LOCAL_PIN_REFUSED, window, cx);
                return Some(false);
            }
            Some(directory) => Some(directory.path().to_owned()),
            None => None,
        };
        self.pin_operation = self.pin_operation.wrapping_add(1);
        self.transient.end_pin();
        // `observed_version` is the pin version the chooser opened on. An immediate Unpin has no
        // chooser, so it carries none and is fenced to the version its row showed.
        let binding = self.binding.get_mut(owner)?;
        let submission = binding.pin(workspace_id, directory, observed_version);
        if let WorkspaceSubmission::Refused(reason) = submission {
            Self::show_refusal("change the pinned directory", reason, window, cx);
        } else {
            self.sync_workspaces(owner, window, cx);
        }
        cx.notify();
        Some(submission == WorkspaceSubmission::Submitted)
    }

    /// Asks another computer's server to pin its Workspace to `directory`, a path that server
    /// validated on its own filesystem. Returns whether the request reached the server.
    fn pin_machine_directory(
        &mut self,
        workspace_id: WorkspaceId,
        directory: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        use super::workspaces::WorkspaceSubmission;

        let observed_version = self.transient.pin_version(workspace_id);
        let Some(owner) = self
            .binding
            .owner(workspace_id)
            .filter(|owner| *owner != MachineKey::LOCAL)
        else {
            return false;
        };
        self.pin_operation = self.pin_operation.wrapping_add(1);
        self.transient.end_pin();
        let Some(binding) = self.binding.get_mut(owner) else {
            return false;
        };
        let submission = binding.pin(workspace_id, Some(directory), observed_version);
        if let WorkspaceSubmission::Refused(reason) = submission {
            Self::show_refusal("change the pinned directory", reason, window, cx);
        } else {
            self.sync_workspaces(owner, window, cx);
        }
        self.sync_terminal_focus_blocker(window, cx);
        cx.notify();
        submission == WorkspaceSubmission::Submitted
    }

    /// The edit writer of the server that owns a Workspace. It reaches that server, and
    /// only it, over the route this client admitted for it.
    pub(super) fn owning_client(
        &self,
        workspace_id: WorkspaceId,
        cx: &mut App,
    ) -> Option<crate::ui::core_worktrees::Client> {
        self.core_client(self.binding.owner(workspace_id)?, cx)
    }

    /// The edit writer of the server presented at `key`.
    fn core_client(
        &self,
        key: MachineKey,
        cx: &mut App,
    ) -> Option<crate::ui::core_worktrees::Client> {
        use crate::ui::core_worktrees::Client;

        match self.binding.origin(key)? {
            MachineOrigin::Local => Client::get(cx),
            MachineOrigin::Direct(direct) => Client::direct(&direct.route, cx),
        }
    }

    /// Browses the directories of the server on another computer that owns `workspace_id`, or
    /// `None` while that server is unreachable.
    fn owning_directory_source(
        &self,
        workspace_id: WorkspaceId,
        cx: &mut App,
    ) -> Option<CoreDirectorySource> {
        self.core_directory_source(self.binding.owner(workspace_id)?, cx)
    }

    /// Browses the directories of the server on another computer presented at `key`, or `None`
    /// while that server is unreachable.
    fn core_directory_source(&self, key: MachineKey, cx: &mut App) -> Option<CoreDirectorySource> {
        let machine = self
            .binding
            .origin(key)
            .and_then(MachineOrigin::remote_name)?;
        let client = self.core_client(key, cx)?;
        if !client.availability().0 {
            return None;
        }
        let core = client.core.clone();
        let available: Rc<dyn Fn() -> bool> = Rc::new(move || client.availability().0);
        Some(CoreDirectorySource::browsing(
            core,
            Some(machine),
            available,
        ))
    }

    /// Asks the owning server to close a Pane, Tab, or Workspace, returning whether this client
    /// has a server binding for the target.
    ///
    /// Captures the exact server targets before applying contextual confirmation. Idle own work
    /// closes directly; other clients' work and Workspace removal always require review.
    fn request_core_close(
        &mut self,
        target: CloseTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.request_core_close_as(target, CloseRequest::default(), window, cx)
    }

    /// Asks to close `target` as `request` says. Every path that waits keeps the request whole:
    /// a Core restart or a pending creation, a starting shell and an open confirmation each
    /// resume it later. A Review never closes directly; it opens a fresh
    /// confirmation of what the close ends when it resumes, or reports why it cannot.
    fn request_core_close_as(
        &mut self,
        target: CloseTarget,
        request: CloseRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        use super::workspaces::{
            WorkspaceCloseIntent, WorkspaceCloseReview, WorkspaceCloseUnavailable,
        };

        let workspace_id = close_target_workspace(target);
        if !self.has_workspace(workspace_id) {
            return false;
        }
        // One confirmation holds the window at a time. A Review waits for it to close, then asks
        // about what its close ends at that moment, never with that confirmation's approval.
        if self.has_pending_close_confirmation() {
            if request.review {
                self.close_reviews.hold(target, request.keyboard);
                self.reread_after_modal(window, cx);
            }
            return true;
        }
        let Some(machine_target) = self.close_target(target, cx) else {
            // A target this window can no longer name closes nothing.
            return true;
        };
        // A close of this target that still waits is the person's same request. It answers
        // before anything reads whether a shell started or whether the close could be direct.
        match self.join_waiting_close(target, machine_target, request, window, cx) {
            WaitingClose::None => {}
            WaitingClose::Waits => return true,
            WaitingClose::Resumes(joined) => {
                self.resume_close(target, joined, window, cx);
                return true;
            }
        }
        // A Review hands over what the person's first request held; any other request reads it
        // now, before a confirmation takes the keyboard.
        let held_keyboard = request.keyboard.unwrap_or_else(|| {
            self.workspaces
                .workspace(workspace_id)
                .is_some_and(|entry| entry.payload().read(cx).holds_keyboard(window, cx))
        });
        let Some(binding) = self.binding.owning(workspace_id) else {
            return true;
        };
        match binding.defer_close(WorkspaceCloseIntent {
            core: machine_target,
            local: target,
            keyboard: held_keyboard
                .then(|| window.focused(cx))
                .flatten()
                .map_or(super::workspaces::CloseKeyboard::Elsewhere, |handle| {
                    super::workspaces::CloseKeyboard::Held(handle)
                }),
            review: request.review,
        }) {
            Ok(true) => return true,
            Ok(false) => {}
            Err(reason) => {
                Self::show_refusal(Self::close_operation(target), reason, window, cx);
                return true;
            }
        }
        let approval = match binding.close_approval(machine_target) {
            Ok(approval) => approval,
            Err(WorkspaceCloseUnavailable::Edits(reason)) => {
                Self::show_refusal(Self::close_operation(target), reason, window, cx);
                return true;
            }
            Err(WorkspaceCloseUnavailable::Missing) => {
                self.present_refusal(
                    super::workspaces::WorkspaceRefusal::Missing,
                    None,
                    window,
                    cx,
                );
                return true;
            }
            Err(WorkspaceCloseUnavailable::Unreported) => {
                Self::show_unavailable_with_title(
                    "Couldn\u{2019}t Close Yet",
                    "Wait for SpaceTerm to check the affected Terminal Sessions, then try again.",
                    window,
                    cx,
                );
                return true;
            }
        };
        // A refusal's review covers only what the refusal proved the close would end. A new
        // Terminal Session in the same Pane, a Pane that joined, or a changed removal is work
        // the person never asked to close, so the refusal ends as a stale close whose Review
        // asks again from the person's own request.
        if let Some(review) = self
            .close_review
            .take_if(|review| !approval.ends_exactly(&review.observed))
        {
            // The refusal's own scope changed, perhaps by this client, so the notice names no
            // other client.
            self.present_close_changed(
                approval.scope_changed_title(),
                Some(target),
                held_keyboard,
                review.notice.as_ref(),
                window,
                cx,
            );
            return true;
        }
        // A Pane whose shell is still starting has no Terminal Session to review yet, and will
        // have one in a moment, which would make any review stale before the person answers.
        // The close waits for the shell to start, fail or end, and then reviews what it ends.
        let starting = approval.panes_without_session().any(|pane| {
            self.workspaces
                .workspace(workspace_id)
                .is_some_and(|entry| entry.payload().read(cx).pane_shell_starting(pane, cx))
        });
        if starting && self.close_start.waits(target) {
            self.wait_for_starting_shell(target, request, window, cx);
            return true;
        }
        // A close the server refused for work in this client's own Panes asks the person, and so
        // does a Review.
        let direct = (self.close_review.is_none() && !request.review)
            .then(|| {
                approval.direct_close(|pane, live_session| {
                    self.workspaces
                        .workspace(workspace_id)
                        .is_some_and(|entry| {
                            entry
                                .payload()
                                .read(cx)
                                .pane_closes_directly(pane, live_session, cx)
                        })
                })
            })
            .flatten();
        if let Some(approval) = direct {
            use super::workspaces::WorkspaceSubmission;

            let submitting_lines: Vec<_> = self
                .workspaces
                .workspace(workspace_id)
                .map(|entry| {
                    let tabs = entry.payload().read(cx);
                    approval
                        .live_panes()
                        .filter_map(|pane| tabs.submitting_line(pane, cx))
                        .collect()
                })
                .unwrap_or_default();
            let has_live_panes = approval.live_panes().next().is_some();
            let key = self.binding.owner(workspace_id);
            let submission = self.binding.owning_mut(workspace_id).map(|binding| {
                binding.close_after_input(
                    approval,
                    target,
                    CloseConsent::Direct,
                    submitting_lines.clone(),
                )
            });
            if let Some(WorkspaceSubmission::Refused(reason)) = submission {
                Self::show_refusal(Self::close_operation(target), reason, window, cx);
            }
            let submitted = submission == Some(WorkspaceSubmission::Submitted);
            if submitted && !has_live_panes {
                self.prepare_close_keyboard(target, held_keyboard, cx);
            }
            if let Some(key) = key {
                if submitted && !submitting_lines.is_empty() {
                    cx.spawn_in(window, async move |manager, cx| {
                        for line in submitting_lines {
                            let _ = line.recv().await;
                        }
                        let _ = manager.update_in(cx, |manager, window, cx| {
                            manager.sync_workspaces(key, window, cx);
                        });
                    })
                    .detach();
                }
                self.sync_workspaces(key, window, cx);
            }
            // A reviewed close that needs no confirmation now still moves the keyboard the
            // person's first request held.
            if held_keyboard && submitted && !has_live_panes {
                self.focus(window, cx);
            }
            return true;
        }
        let Some(window_handle) = window.window_handle().downcast::<Self>() else {
            return true;
        };
        let Some(generation) = self.close_confirmation.begin(target) else {
            return true;
        };
        self.close_keyboard.pending = Some((
            generation,
            held_keyboard,
            held_keyboard.then(|| window.focused(cx)).flatten(),
        ));
        let mut alert = Alert::new(
            ModalId::new("close-confirmation"),
            approval.title(),
            approval.title(),
            approval.message(),
            vec![
                ModalAction::new(
                    CloseConfirmationAction::Confirm,
                    approval.confirm_label(),
                    ModalActionRole::Affirmative,
                    CLOSE_CONFIRM_SELECTOR,
                )
                .with_intent(ModalActionIntent::Destructive)
                .with_emphasis(ModalActionEmphasis::Prominent),
                ModalAction::new(
                    CloseConfirmationAction::Cancel,
                    "Cancel",
                    ModalActionRole::Cancel,
                    CLOSE_CANCEL_SELECTOR,
                ),
            ],
        )
        .intent(AlertIntent::Critical);
        if let Some(detail) = approval.detail() {
            alert = alert.detail(detail);
        }
        // The refused close's outcome counts as seen once the person answers this confirmation,
        // or the notice that replaces it.
        let notice = self.close_review.take().and_then(|review| review.notice);
        let lifecycle = notice
            .as_ref()
            .map(super::workspaces::OutcomeNotice::lifecycle);
        // A Review opens this beneath the notice's held sidebar rename, which it keeps holding.
        let presented = self.present_keeping_sidebar_rename(
            alert,
            move |outcome, cx| {
                let confirmed = matches!(
                    outcome,
                    AlertOutcome::Activated {
                        action_id: CloseConfirmationAction::Confirm,
                        ..
                    }
                );
                let _ = window_handle.update(cx, |manager, window, cx| {
                    manager.settle_close(generation, target, confirmed, window, cx);
                });
            },
            move |event, cx| {
                if let Some(lifecycle) = &lifecycle {
                    lifecycle(event, cx);
                }
            },
            window,
            cx,
        );
        match presented {
            Ok(presentation) => {
                if let Some(binding) = self.binding.owning_mut(workspace_id) {
                    binding.begin_review(WorkspaceCloseReview {
                        generation,
                        target,
                        approval,
                        presentation: Some(presentation),
                        notice,
                    });
                }
            }
            Err(error) => {
                self.close_confirmation.presentation_failed(generation);
                self.close_keyboard.take(generation);
                eprintln!("failed to present the close confirmation: {error}");
            }
        }
        true
    }

    fn prepare_close_keyboard(&self, target: CloseTarget, held_keyboard: bool, cx: &mut App) {
        if let Some(entry) = self.workspaces.workspace(close_target_workspace(target)) {
            entry.payload().update(cx, |manager, cx| {
                manager.prepare_close_keyboard(held_keyboard, cx);
            });
        }
    }

    /// Later navigation wins over the keyboard intent of a deferred close.
    fn close_target_is_active(&self, target: CloseTarget, cx: &App) -> bool {
        let workspace_id = close_target_workspace(target);
        if self.workspaces.active_workspace_id() != Some(workspace_id) {
            return false;
        }
        let Some(entry) = self.workspaces.workspace(workspace_id) else {
            return false;
        };
        let active = entry.payload().read(cx).active_terminal_identity(cx);
        match target {
            CloseTarget::Tab { tab_id, .. } => active.0 == tab_id,
            CloseTarget::Pane {
                tab_id, pane_id, ..
            } => active == (tab_id, pane_id),
            _ => true,
        }
    }

    /// Whether closing `target` removes the control `focus` names: one of the closing Tab's
    /// controls, or the closing Pane, or the strip item of the Tab whose last Pane it is.
    fn close_removes_focus(
        &self,
        target: CloseTarget,
        focus: &gpui::FocusHandle,
        window: &Window,
        cx: &App,
    ) -> bool {
        let (tab_id, pane_id) = match target {
            CloseTarget::Tab { tab_id, .. } => (tab_id, None),
            CloseTarget::Pane {
                tab_id, pane_id, ..
            } => (tab_id, Some(pane_id)),
            CloseTarget::KillWorkspace(_) => return false,
        };
        self.workspaces
            .workspace(close_target_workspace(target))
            .is_some_and(|entry| {
                entry
                    .payload()
                    .read(cx)
                    .close_removes_focus(tab_id, pane_id, focus, window, cx)
            })
    }

    /// What a refused shared close says it did not do.
    const fn close_operation(target: CloseTarget) -> &'static str {
        match target {
            CloseTarget::Pane { .. } => "close the Pane",
            CloseTarget::Tab { .. } => "close the Tab",
            _ => "kill the Workspace",
        }
    }

    /// The server identities a local close target names, read from this window's own map.
    fn close_target(
        &self,
        target: CloseTarget,
        cx: &App,
    ) -> Option<spaceterm_core::hierarchy::CloseTarget> {
        use spaceterm_core::hierarchy::CloseTarget as MachineCloseTarget;

        let workspace_id = close_target_workspace(target);
        let binding = self.binding.owning(workspace_id)?;
        let tab_manager = |workspace_id| {
            self.workspaces
                .workspace(workspace_id)
                .map(|entry| entry.payload().read(cx))
        };
        match target {
            CloseTarget::KillWorkspace(workspace_id) => Some(MachineCloseTarget::KillWorkspace {
                workspace: binding.facts(workspace_id)?.core,
            }),
            CloseTarget::Tab {
                workspace_id,
                tab_id,
            } => Some(MachineCloseTarget::Tab {
                workspace: binding.facts(workspace_id)?.core,
                tab: tab_manager(workspace_id)?.core_tab(tab_id)?,
            }),
            CloseTarget::Pane {
                workspace_id,
                tab_id,
                pane_id,
            } => {
                let manager = tab_manager(workspace_id)?;
                Some(MachineCloseTarget::Pane {
                    workspace: binding.facts(workspace_id)?.core,
                    tab: manager.core_tab(tab_id)?,
                    pane: manager.core_pane(tab_id, pane_id, cx)?,
                })
            }
        }
    }

    /// Settles a shared close confirmation. A confirmed close asks the server to end exactly what
    /// the confirmation showed, and only while that is still what this client last read.
    ///
    /// An approved close hides what it ends at once. When the closing Workspace held the keyboard
    /// before the confirmation took it, the keyboard moves to what remains, as a close that needs
    /// no confirmation does. The confirmation would otherwise return it to a Pane that is gone.
    /// A sidebar rename held beneath the confirmation gets the keyboard back unless the close
    /// removed its Workspace, which ends the rename and moves the keyboard to what remains.
    fn settle_close(
        &mut self,
        generation: u64,
        target: CloseTarget,
        confirmed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use super::workspaces::{WorkspaceCloseState, WorkspaceSubmission};

        // Navigation since the confirmation opened wins over the keyboard intent it kept, unless
        // the close removes the control the confirmation took the keyboard from, as an inactive
        // Tab's strip item. The confirmation could return the keyboard to nothing else.
        let held_keyboard = self
            .close_keyboard
            .take_owner(generation)
            .is_some_and(|owner| {
                self.close_target_is_active(target, cx)
                    || owner
                        .is_some_and(|owner| self.close_removes_focus(target, &owner, window, cx))
            });

        // The review lives with the server that owns what it would close.
        let review = self.binding.keys().into_iter().find_map(|key| {
            let review = self.binding.get_mut(key)?.end_review(generation)?;
            Some((key, review))
        });
        if !self
            .close_confirmation
            .settle_approval(generation, target, confirmed)
        {
            return;
        }
        let Some((key, review)) = review else {
            return;
        };
        let Some(binding) = self.binding.get_mut(key) else {
            return;
        };
        match binding.close_state(&review.approval) {
            WorkspaceCloseState::Current => {
                let renaming = self.sidebar.read(cx).is_renaming();
                let submission =
                    binding.close(review.approval, review.target, CloseConsent::Confirmed);
                if let WorkspaceSubmission::Refused(reason) = submission {
                    Self::show_refusal(Self::close_operation(target), reason, window, cx);
                }
                if submission == WorkspaceSubmission::Submitted {
                    self.prepare_close_keyboard(target, held_keyboard, cx);
                }
                self.sync_workspaces(key, window, cx);
                let rename_removed = renaming && !self.sidebar.read(cx).is_renaming();
                if (held_keyboard || rename_removed) && submission == WorkspaceSubmission::Submitted
                {
                    self.focus(window, cx);
                }
            }
            WorkspaceCloseState::Changed => {
                let title = binding.changed_close_title(&review.approval);
                self.present_close_changed(title, Some(target), held_keyboard, None, window, cx);
            }
            WorkspaceCloseState::Missing => {
                self.present_close_missing(&review.approval, None, window, cx);
            }
        }
        cx.notify();
    }

    /// Withdraws a shared close confirmation that another client's change made stale, and says
    /// why. The person never approves Sessions or Panes they were not shown.
    fn revalidate_close(&mut self, key: MachineKey, window: &mut Window, cx: &mut Context<Self>) {
        use super::workspaces::WorkspaceCloseState;

        let Some(binding) = self.binding.get_mut(key) else {
            return;
        };
        let Some((generation, state)) = binding
            .review()
            .map(|review| (review.generation, binding.close_state(&review.approval)))
            .filter(|(_, state)| *state != WorkspaceCloseState::Current)
        else {
            return;
        };
        let Some(review) = binding.end_review(generation) else {
            return;
        };
        let title = binding.changed_close_title(&review.approval);
        // The notice that replaces this confirmation presents the refused close's outcome, so
        // the person's answer to it records that outcome as seen. Dismissing the confirmation
        // leaves the outcome alone, so no later reading presents it again as another notice.
        let notice = review
            .notice
            .as_ref()
            .map(super::workspaces::OutcomeNotice::hand_over);
        // The pending confirmation ends here, so its own deferred answer settles nothing.
        self.close_confirmation.presentation_failed(generation);
        let held_keyboard = self.close_keyboard.take(generation);
        if let Some(presentation) = review.presentation.as_ref() {
            let _ = presentation.dismiss(window, cx);
        }
        match state {
            WorkspaceCloseState::Missing => {
                self.present_close_missing(&review.approval, notice.as_ref(), window, cx);
            }
            _ => {
                self.present_close_changed(
                    title,
                    Some(review.target),
                    held_keyboard,
                    notice.as_ref(),
                    window,
                    cx,
                );
            }
        }
    }

    /// Explains that what a close would end changed after it was approved or shown, so nothing
    /// was closed. Review opens a fresh confirmation of what the server holds now; nothing asks
    /// again on its own. Review keeps `held_keyboard`, whether the closing Workspace held the
    /// keyboard when the person asked, so the approved fresh close moves it as the first would.
    /// Returns whether the alert was admitted. `notice` records the presentation of an unseen
    /// outcome.
    fn present_close_changed(
        &mut self,
        title: &'static str,
        target: Option<CloseTarget>,
        held_keyboard: bool,
        notice: Option<&super::workspaces::OutcomeNotice>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let message = if target.is_some() {
            "Nothing was closed. Review the updated Terminal Sessions before closing."
        } else {
            "Nothing was closed. Check the Workspace before closing it again."
        };
        let mut actions = Vec::new();
        if target.is_some() {
            actions.push(
                ModalAction::new(
                    true,
                    "Review",
                    ModalActionRole::Affirmative,
                    CLOSE_REVIEW_SELECTOR,
                )
                .with_emphasis(ModalActionEmphasis::Prominent),
            );
        }
        actions.push(ModalAction::new(
            false,
            if target.is_some() { "Cancel" } else { "OK" },
            ModalActionRole::Cancel,
            CLOSE_DISMISS_SELECTOR,
        ));
        let manager = cx.weak_entity();
        let window_handle = window.window_handle();
        let lifecycle = notice.map(|notice| notice.lifecycle());
        let alert = Alert::new(
            ModalId::new("close-changed"),
            title,
            title,
            message,
            actions,
        )
        .intent(AlertIntent::Warning);
        let result = self.present_keeping_sidebar_rename(
            alert,
            move |outcome, cx| {
                let reviewed = matches!(
                    outcome,
                    AlertOutcome::Activated {
                        action_id: true,
                        ..
                    }
                );
                let Some(target) = target.filter(|_| reviewed) else {
                    return;
                };
                let _ = window_handle.update(cx, |_, window, cx| {
                    let _ = manager.update(cx, |manager, cx| {
                        manager.request_core_close_as(
                            target,
                            CloseRequest::review(held_keyboard),
                            window,
                            cx,
                        );
                    });
                });
            },
            move |event, cx| {
                if let Some(lifecycle) = &lifecycle {
                    lifecycle(event, cx);
                }
            },
            window,
            cx,
        );
        if let Err(error) = &result {
            eprintln!("failed to present the changed close: {error}");
        }
        result.is_ok()
    }

    /// Presents a notice about an earlier operation's outcome, or the confirmation its Review
    /// opens. A person may be typing in the sidebar by the time it arrives, so the modal returns
    /// the keyboard to that draft when it closes rather than ending it.
    fn present_keeping_sidebar_rename<A: Clone + Eq + 'static>(
        &mut self,
        alert: Alert<A>,
        on_result: impl FnOnce(AlertOutcome<A>, &mut App) + 'static,
        on_lifecycle: impl Fn(&spaceterm_ui::ModalLifecycleEvent, &mut App) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<spaceterm_ui::ModalPresentationHandle, spaceterm_ui::ModalPresentationError> {
        self.with_sidebar_rename_held(window, cx, on_result, |window, cx, on_result| {
            alert.present_with_lifecycle(window, cx, on_result, on_lifecycle)
        })
    }

    fn with_sidebar_rename_held<O, R>(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        on_result: impl FnOnce(O, &mut App) + 'static,
        present: impl FnOnce(
            &mut Window,
            &mut Context<Self>,
            Box<dyn FnOnce(O, &mut App)>,
        ) -> Result<R, spaceterm_ui::ModalPresentationError>,
    ) -> Result<R, spaceterm_ui::ModalPresentationError> {
        let sidebar = self.sidebar.clone();
        let held = sidebar.update(cx, |sidebar, _| sidebar.hold_rename_for_modal(window));
        let release = sidebar.downgrade();
        let window_handle = window.window_handle();
        let result = present(
            window,
            cx,
            Box::new(move |outcome, cx| {
                if held {
                    let _ = window_handle.update(cx, |_, window, _| {
                        // The modal returns focus as it next draws, so the hold ends after that
                        // frame.
                        window.on_next_frame(move |window, _| {
                            window.on_next_frame(move |window, cx| {
                                let _ = release.update(cx, |sidebar, cx| {
                                    sidebar.release_rename_hold(window, cx);
                                });
                            });
                        });
                    });
                }
                on_result(outcome, cx);
            }),
        );
        if held && result.is_err() {
            sidebar.update(cx, |sidebar, cx| sidebar.release_rename_hold(window, cx));
        }
        result
    }

    /// Presents a close the server refused because what it would end changed first. Review is
    /// offered only to the process that asked, and only while its target is still here.
    /// Returns whether the alert was admitted.
    fn present_stale_close(
        &mut self,
        machine_target: spaceterm_core::hierarchy::CloseTarget,
        local: Option<CloseTarget>,
        notice: Option<&super::workspaces::OutcomeNotice>,
        working: Option<spaceterm_core::hierarchy::CloseConfirmation>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let local = local.filter(|local| self.close_target(*local, cx) == Some(machine_target));
        // The server found work in this client's own unchanged Panes, which is not another
        // client's change. It may be a command it verified running, or a submitted line nothing
        // proved finished, as a shell without shell integration leaves every line. The client
        // cannot tell which, so it claims neither and asks the neutral confirmation, which
        // presents this outcome's notice. While another confirmation, perhaps another
        // Machine's, holds the window, the refusal stays queued with its exact target, and the
        // reading that follows that modal's close reviews it.
        if working.is_some()
            && local.is_some()
            && (self.has_pending_close_confirmation()
                || spaceterm_ui::window_modal_is_open(window, cx))
        {
            return false;
        }
        spaceterm_ui::restore_window_modal_focus(window, cx);
        // A modal that held the keyboard as the refusal returned its Tab or Pane still owes the
        // keyboard to that Tab or Pane.
        let returned = local.is_some_and(|local| {
            let (tab_id, pane_id) = match local {
                CloseTarget::Tab { tab_id, .. } => (tab_id, None),
                CloseTarget::Pane {
                    tab_id, pane_id, ..
                } => (tab_id, Some(pane_id)),
                _ => return false,
            };
            self.workspaces
                .workspace(close_target_workspace(local))
                .is_some_and(|entry| {
                    entry.payload().update(cx, |manager, cx| {
                        manager.take_returned_keyboard(tab_id, pane_id, cx)
                    })
                })
        });
        // The refused close returns the keyboard with its Tab or Pane, so a Review keeps what
        // holds it now.
        let held_keyboard = returned
            || local
                .and_then(|local| self.workspaces.workspace(close_target_workspace(local)))
                .is_some_and(|entry| entry.payload().read(cx).holds_keyboard(window, cx));
        if let Some(observed) = working
            && let Some(local) = local
        {
            // The review opens over the Pane the person asked to close, so its Cancel returns
            // the keyboard there rather than where a modal opened meanwhile left it.
            if held_keyboard && self.close_target_is_active(local, cx) {
                self.focus(window, cx);
            }
            self.close_review = Some(RefusedCloseReview {
                notice: notice.cloned(),
                observed,
            });
            // A review the request defers or holds for a starting shell outlives this refusal's
            // record, and still asks rather than closing directly when it resumes.
            self.request_core_close_as(local, CloseRequest::review(held_keyboard), window, cx);
            // A request that opened no confirmation leaves the outcome unseen.
            if let Some(notice) = self.close_review.take().and_then(|review| review.notice) {
                notice.release();
            }
            return true;
        }
        let title = super::workspaces::close_changed_title(machine_target);
        self.present_close_changed(title, local, held_keyboard, notice, window, cx)
    }

    /// Explains that another client already removed what a close confirmation named.
    /// `notice` records the presentation of an unseen outcome.
    fn present_close_missing(
        &mut self,
        approval: &super::workspaces::WorkspaceCloseApproval,
        notice: Option<&super::workspaces::OutcomeNotice>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let lifecycle = notice.map(super::workspaces::OutcomeNotice::lifecycle);
        let alert = Alert::new(
            ModalId::new("close-missing"),
            approval.missing_title(),
            approval.missing_title(),
            "Another client already closed it.",
            vec![ModalAction::new(
                (),
                "OK",
                ModalActionRole::Cancel,
                CLOSE_DISMISS_SELECTOR,
            )],
        )
        .intent(AlertIntent::Informational);
        let _ = self.present_keeping_sidebar_rename(
            alert,
            |_, _| {},
            move |event, cx| {
                if let Some(lifecycle) = &lifecycle {
                    lifecycle(event, cx);
                }
            },
            window,
            cx,
        );
    }

    /// Presents a refused same-field edit: the server's value, the draft it rejected, and the
    /// choice to ask again with that draft. Nothing retries on its own.
    fn present_conflict(
        &mut self,
        conflict: super::workspaces::WorkspaceConflict,
        notice: &super::workspaces::OutcomeNotice,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let name = self.workspaces.workspace(conflict.workspace).map_or_else(
            || "this Workspace".to_owned(),
            |entry| entry.name().to_owned(),
        );
        let detail = format!(
            "Another client changed the {} of {name}. Current value: {}\nYour change: {}",
            conflict.field.label(),
            conflict.authoritative,
            conflict.draft.display(),
        );
        let owner = cx.weak_entity();
        let window_handle = window.window_handle();
        let alert = Alert::new(
            ModalId::new("workspace-conflict"),
            "Change not applied",
            conflict.field.title(),
            detail,
            vec![
                ModalAction::new(
                    true,
                    conflict.field.retry_label(),
                    ModalActionRole::Affirmative,
                    CONFLICT_RETRY_SELECTOR,
                )
                .with_emphasis(ModalActionEmphasis::Prominent),
                ModalAction::new(
                    false,
                    "Keep Current Value",
                    ModalActionRole::Cancel,
                    CONFLICT_KEEP_SELECTOR,
                ),
            ],
        )
        .intent(AlertIntent::Warning);
        let result = self.present_keeping_sidebar_rename(
            alert,
            move |outcome, cx| {
                if !matches!(
                    outcome,
                    AlertOutcome::Activated {
                        action_id: true,
                        ..
                    }
                ) {
                    return;
                }
                let _ = window_handle.update(cx, |_, window, cx| {
                    let _ = owner.update(cx, |manager, cx| {
                        manager.retry_edit(&conflict, window, cx);
                    });
                });
            },
            notice.lifecycle(),
            window,
            cx,
        );
        if let Err(error) = result {
            eprintln!("failed to present the change conflict: {error}");
            return false;
        }
        true
    }

    /// Asks the server again with the preserved draft and the version shown in the conflict.
    fn retry_edit(
        &mut self,
        conflict: &super::workspaces::WorkspaceConflict,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use super::workspaces::WorkspaceSubmission;

        let Some(binding) = self.binding.owning_mut(conflict.workspace) else {
            return;
        };
        if let WorkspaceSubmission::Refused(reason) = binding.ask_again(conflict) {
            Self::show_refusal("apply the change", reason, window, cx);
        }
        cx.notify();
    }

    /// Presents a shared edit the server refused for a reason no retry repairs.
    /// Returns whether the alert was admitted.
    fn present_refusal(
        &mut self,
        refusal: super::workspaces::WorkspaceRefusal,
        notice: Option<&super::workspaces::OutcomeNotice>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let alert = Alert::new(
            ModalId::new("workspace-refused"),
            "Change not applied",
            refusal.title(),
            refusal.detail(),
            vec![ModalAction::new(
                (),
                "OK",
                ModalActionRole::Cancel,
                "workspace-refused-ok",
            )],
        )
        .intent(AlertIntent::Warning);
        let lifecycle = notice.map(|notice| notice.lifecycle());
        self.present_keeping_sidebar_rename(
            alert,
            |_, _| {},
            move |event, cx| {
                if let Some(lifecycle) = &lifecycle {
                    lifecycle(event, cx);
                }
            },
            window,
            cx,
        )
        .is_ok()
    }

    /// Says that more refused changes and failed Worktree operations went unseen than this client
    /// keeps. Returns whether the alert was admitted.
    fn present_forgotten_outcomes(
        &mut self,
        notice: &super::workspaces::OutcomeNotice,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let alert = Alert::new(
            ModalId::new("workspace-outcomes-forgotten"),
            "Some Results Weren\u{2019}t Shown",
            "Some Results Weren\u{2019}t Shown",
            format!(
                "More than {} changes or Worktree operations failed before SpaceTerm could show \
                 them, and the earliest are no longer available. Review your Workspaces and \
                 Worktrees.",
                spaceterm_core::hierarchy::UNSEEN_OUTCOMES
            ),
            vec![ModalAction::new(
                (),
                "OK",
                ModalActionRole::Cancel,
                "workspace-outcomes-forgotten-ok",
            )],
        )
        .intent(AlertIntent::Warning);
        self.present_keeping_sidebar_rename(alert, |_, _| {}, notice.lifecycle(), window, cx)
            .is_ok()
    }

    /// Explains a shared edit this client could not submit. Nothing was sent, and nothing waits.
    fn show_refusal(
        _operation: &str,
        reason: super::workspaces::WorkspaceRefusalReason,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let detail = match reason {
            super::workspaces::WorkspaceRefusalReason::Offline => "Reconnect, then try again.",
            super::workspaces::WorkspaceRefusalReason::Pending => {
                "Wait for the current changes to finish, then try again."
            }
            super::workspaces::WorkspaceRefusalReason::Value => {
                "Enter a shorter name or directory, then try again."
            }
        };
        Self::show_unavailable_with_title("Couldn\u{2019}t Make Change", detail, window, cx);
    }

    /// Returns whether the alert was presented over the active Settings Window.
    fn show_unavailable(detail: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        Self::show_unavailable_with_title("Workspace Change Unavailable", detail, window, cx)
    }

    fn show_unavailable_with_title(
        title: &'static str,
        detail: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let detail = detail.to_owned();
        let alert = move || {
            Alert::new(
                ModalId::new("workspace-unavailable"),
                "Workspace change unavailable",
                title,
                detail.clone(),
                vec![ModalAction::new(
                    (),
                    "OK",
                    ModalActionRole::Cancel,
                    "workspace-unavailable-ok",
                )],
            )
            .intent(AlertIntent::Warning)
        };
        let over_settings = alert.clone();
        let answered =
            super::settings_window::present_over_active_settings(cx, move |window, cx| {
                let _ = over_settings().present(window, cx, |_, _| {});
            });
        if !answered {
            let _ = alert().present(window, cx, |_, _| {});
        }
        answered
    }

    /// Whether this client has a server binding for the Workspace.
    pub(super) fn has_workspace(&self, workspace_id: WorkspaceId) -> bool {
        self.binding.owner(workspace_id).is_some()
    }

    /// Whether the account-local server owns the Workspace. Only that server shares this
    /// computer's filesystem, so only its Workspaces take local directories and Worktree writes.
    pub(super) fn is_local_core_workspace(&self, workspace_id: WorkspaceId) -> bool {
        self.binding.owner(workspace_id) == Some(MachineKey::LOCAL)
    }

    /// Opens what one accepted edit of this client's own created, once the server published it.
    ///
    /// Only the client that asked for the creation does this. A Workspace, Tab, or Pane another
    /// client created joins the presentation without moving anything here.
    fn open_accepted(
        &mut self,
        key: MachineKey,
        accepted: &super::workspaces::WorkspaceAcceptance,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use spaceterm_core::hierarchy::Mutation;

        match &accepted.mutation {
            // New Worktree's Workspace opens as a new Workspace does.
            Mutation::CreateWorkspace { .. }
            | Mutation::Worktree(spaceterm_core::worktree::Operation::Create { .. }) => {
                let Some(workspace_id) = self
                    .binding
                    .get(key)
                    .and_then(|binding| binding.local(accepted.target))
                else {
                    return;
                };
                if self.quiet_creation != Some(key)
                    && self.activate_workspace(workspace_id, window, cx)
                {
                    self.focus_opened_workspace(workspace_id, window, cx);
                    self.scroll_active_workspace_into_view(cx);
                }
            }
            Mutation::CreateTab { workspace, .. }
            | Mutation::SplitPane { workspace, .. }
            | Mutation::MovePane { workspace, .. }
            | Mutation::MergeTab { workspace, .. } => {
                let Some(manager) = self
                    .binding
                    .get(key)
                    .and_then(|binding| binding.local(*workspace))
                    .and_then(|workspace_id| self.workspaces.workspace(workspace_id))
                    .map(|entry| entry.payload().clone())
                else {
                    return;
                };
                let target = accepted.target;
                manager.update(cx, |manager, cx| {
                    manager.open_accepted(target, window, cx);
                });
            }
            // These edits change no membership or selection.
            Mutation::RenameWorkspace { .. }
            | Mutation::PinWorkspace { .. }
            | Mutation::SetWorkspaceGroup { .. }
            | Mutation::RenameGroup { .. }
            | Mutation::Ungroup { .. }
            | Mutation::ReorderTab { .. } => {}
            // The published removal already moved the keyboard to what remains.
            Mutation::Close { .. } | Mutation::Worktree(_) => {}
            // Ended Panes stay where they are. Each one presents Session Ended until someone
            // starts it, so nothing here moves the keyboard or starts a shell.
            Mutation::EndAllSessions { .. } => {}
        }
    }

    /// Records a Reveal from the Focused Pane `origin` of the Active Workspace, and shows it once
    /// its server publishes the target. A Reveal from any other Pane is dropped.
    fn request_reveal(
        &mut self,
        workspace_id: WorkspaceId,
        origin: (TabId, PaneId),
        target: spaceterm_core::hierarchy::Placement,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(workspace) = self
            .workspaces
            .active_workspace()
            .filter(|workspace| workspace.id() == workspace_id)
        else {
            return;
        };
        let manager = workspace.payload().read(cx);
        if manager.active_terminal_identity(cx) != origin {
            return;
        }
        let navigation = manager.navigation(cx);
        let Some(key) = self.binding.owner(workspace_id) else {
            return;
        };
        self.pending_reveal = Some(PendingReveal {
            key,
            workspace_id,
            navigation,
            target,
            deadline: std::time::Instant::now() + REVEAL_LIFETIME,
        });
        self.present_reveal(window, cx);
    }

    /// Shows the pending Reveal's Pane once it is presented here. Any newer selection in the
    /// origin's Workspace, or leaving that Workspace, drops it instead.
    fn present_reveal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(reveal) = self.pending_reveal else {
            return;
        };
        let navigation = self
            .workspaces
            .active_workspace()
            .filter(|workspace| workspace.id() == reveal.workspace_id)
            .map(|workspace| workspace.payload().read(cx).navigation(cx));
        if navigation != Some(reveal.navigation) || std::time::Instant::now() >= reveal.deadline {
            self.pending_reveal = None;
            return;
        }
        let Some(workspace_id) = self
            .binding
            .get(reveal.key)
            .and_then(|binding| binding.local(reveal.target.workspace))
        else {
            return;
        };
        let Some(manager) = self
            .workspaces
            .workspace(workspace_id)
            .map(|entry| entry.payload().clone())
        else {
            return;
        };
        if !manager.read(cx).presents_pane(reveal.target.pane, cx) {
            return;
        }
        self.pending_reveal = None;
        if workspace_id != reveal.workspace_id {
            if !self.activate_workspace(workspace_id, window, cx) {
                return;
            }
            self.focus(window, cx);
            self.scroll_active_workspace_into_view(cx);
        }
        manager.update(cx, |manager, cx| {
            manager.open_accepted(reveal.target.pane, window, cx);
        });
    }

    /// Removes a Workspace the server no longer has.
    ///
    /// The server already removed it, so this needs no confirmation here. It ends nothing on the
    /// server. An optimistic removal parks its presentation and keeps the edit owner alive until
    /// the Original Operation settles, so a refused close can restore the same views.
    fn remove_workspace(
        &mut self,
        workspace_id: WorkspaceId,
        removal: super::workspaces::WorkspaceRemoval<'_>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .binding
            .owning(workspace_id)
            .is_some_and(|binding| binding.optimistically_closing(workspace_id))
        {
            if self.workspaces.parked_ids().any(|id| id == workspace_id) {
                return;
            }
            let held_keyboard = self
                .workspaces
                .workspace(workspace_id)
                .is_some_and(|entry| entry.payload().read(cx).holds_keyboard(window, cx));
            if let Some(entry) = self.workspaces.workspace(workspace_id) {
                entry
                    .payload()
                    .update(cx, |manager, cx| manager.deactivate(cx));
            }
            if self.workspaces.park_workspace(workspace_id).is_err() {
                return;
            }
            // The person's close removed this Workspace from view, so its rename ends unsent.
            self.sidebar.update(cx, |sidebar, cx| {
                sidebar.cancel_rename_for(workspace_id, cx)
            });
            if let Some(manager) = self.active_tab_manager() {
                manager.update(cx, |manager, cx| {
                    if held_keyboard {
                        manager.activate_in_place(window, cx);
                    } else {
                        manager.activate_without_focus(cx);
                    }
                });
            } else if held_keyboard {
                self.empty_focus.focus(window, cx);
            }
            self.sync_terminal_focus_blocker(window, cx);
            cx.notify();
            return;
        }
        let facts = self
            .binding
            .owning(workspace_id)
            .and_then(|binding| binding.facts(workspace_id));
        let confirmed = facts.is_some_and(|facts| facts.confirmed);
        let own = facts.is_some_and(|facts| removal.closes_workspace(facts.core));
        if let Some(binding) = self.binding.owning_mut(workspace_id) {
            binding.forget(workspace_id);
        }
        self.pending_final_tab_closes.remove(&workspace_id);
        let held_keyboard = self
            .workspaces
            .workspace(workspace_id)
            .is_some_and(|entry| entry.payload().read(cx).holds_keyboard(window, cx));
        // Opening whatever takes its place selects that Workspace's Focused Pane. Another
        // client's publication is nobody's request for a Pane; this client's own Kill Workspace
        // is, as a local close is.
        self.close_workspace_activating(workspace_id, own, window, cx);
        self.close_empty_after_removal |= confirmed;
        // The keyboard that was in the removed Workspace rests in the Workspace that takes its
        // place, without asking the server for a Pane there. Typing anywhere else, such as in
        // the sidebar, stays where it is.
        if !own && held_keyboard {
            self.focus(window, cx);
        }
    }

    fn reconcile_parked_workspaces(
        &mut self,
        key: MachineKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let parked: Vec<_> = self
            .workspaces
            .parked_ids()
            .filter(|id| self.binding.owner(*id) == Some(key))
            .collect();
        for id in parked {
            let Some(binding) = self.binding.get(key) else {
                continue;
            };
            let Some(inventory) = binding.latest_inventory() else {
                continue;
            };
            let exists = binding
                .facts(id)
                .is_some_and(|facts| inventory.workspaces.iter().any(|w| w.id == facts.core));
            if exists && binding.optimistically_closing(id) {
                continue;
            }
            if exists {
                let was_empty = self.workspaces.active_workspace_id().is_none();
                let restore_keyboard = was_empty && self.empty_focus.is_focused(window);
                if self.workspaces.restore_workspace(id).is_ok() && was_empty {
                    if let Some(manager) = self.active_tab_manager() {
                        manager.update(cx, |manager, cx| manager.activate_without_focus(cx));
                    }
                    if restore_keyboard {
                        self.focus(window, cx);
                    }
                }
            } else {
                if let Ok(manager) = self.workspaces.discard_parked_workspace(id) {
                    manager.update(cx, |manager, cx| manager.close_all(cx));
                }
                if let Some(binding) = self.binding.get_mut(key) {
                    binding.forget(id);
                }
                self.pending_final_tab_closes.remove(&id);
                self.close_empty_after_removal = true;
            }
        }
    }

    /// The pin version a Workspace shows now, which its chooser keeps while it is open.
    fn workspace_pin_version(&self, workspace_id: WorkspaceId) -> Option<u64> {
        self.binding.owning(workspace_id)?.pin_version(workspace_id)
    }

    fn workspace_row_facts(&self, workspace_id: WorkspaceId) -> Option<WorkspaceRowFacts> {
        let key = self.binding.owner(workspace_id)?;
        let binding = self.binding.get(key)?;
        let facts = binding.facts(workspace_id)?;
        let editability = binding.editability();
        // A Pane's confirmed directory changes without a membership revision, so the row reads
        // the latest inventory.
        let directory = binding
            .core_workspace(workspace_id)
            .and_then(super::workspaces::workspace_directory)
            .unwrap_or_else(|| facts.displayed_directory());
        Some(WorkspaceRowFacts {
            row: super::workspace_sidebar::WorkspaceRow {
                name_version: facts.name_version,
                edits: editability.available(),
                edits_reason: editability.explanation(),
                batch_kill_blocked: binding.batch_kill_blocker(facts),
                status: binding.row_status(
                    facts.core,
                    self.workspace_inventory(workspace_id)
                        .map(|inventory| inventory.main_root.as_path()),
                ),
                detaches: binding.attachments_changeable(),
                stopped: key == MachineKey::LOCAL
                    && binding.connection_error() == Some(spaceterm_core::CoreError::Stopped),
            },
            directory: directory.to_owned(),
            pinned: facts.pinned(),
            machine: self
                .binding
                .origin(key)
                .and_then(MachineOrigin::remote_name),
        })
    }

    /// Whether the account-local server, which creates this window's new Workspaces, is
    /// reachable.
    fn local_core_reachable(&self) -> bool {
        self.binding.local().is_none_or(|binding| {
            super::workspaces::WorkspaceRefusalReason::from(binding.editability())
                != super::workspaces::WorkspaceRefusalReason::Offline
        })
    }

    /// The detached server Workspaces the Workspace Switcher offers after the presented ones.
    ///
    /// Only a connected server's detached Workspaces are offered, and each one attaches when
    /// chosen. None takes an activation Shortcut, because those follow the sidebar's order.
    fn detached_switcher_items(&self) -> Vec<ComboBoxItem<SwitcherChoice>> {
        self.binding
            .iter()
            .flat_map(|(key, binding)| self.detached_core_items(key, binding))
            .collect()
    }

    /// One server's detached Workspaces. Another computer's carry its server name, so two
    /// servers' Workspaces with one name stay distinguishable.
    fn detached_core_items(
        &self,
        key: MachineKey,
        binding: &super::workspaces::Workspaces,
    ) -> Vec<ComboBoxItem<SwitcherChoice>> {
        let changeable = binding.attachments_changeable();
        let destination = self
            .binding
            .origin(key)
            .and_then(MachineOrigin::remote_name);
        binding
            .available_workspaces()
            .into_iter()
            .filter(|available| available.local.is_none())
            .map(|available| {
                let state = match (available.hidden_checkout, changeable) {
                    (true, _) => crate::repository_status::presentation::WORKTREE_MISSING,
                    (false, true) => DETACHED_DESCRIPTION,
                    (false, false) => DETACHED_UNAVAILABLE_DESCRIPTION,
                };
                let description = match &destination {
                    Some(destination) => format!("{state} \u{b7} {destination}"),
                    None => state.to_owned(),
                };
                let keywords: Vec<String> = std::iter::once(state.to_owned())
                    .chain(destination.clone())
                    .collect();
                let icon = if available.pinned {
                    CustomIconName::LayersWorkspace
                } else {
                    CustomIconName::LayersScratch
                };
                ComboBoxItem::new(
                    SwitcherChoice::Detached((key, available.core)),
                    available.name,
                )
                .description(description)
                .keywords(keywords)
                .disabled(!changeable)
                .leading_icon(move |foreground, size| {
                    div()
                        .child(Icon::custom(icon, size, foreground))
                        .into_any_element()
                })
                .debug_selector(detached_switcher_selector(available.core))
            })
            .collect()
    }

    /// Attaches a detached server Workspace and activates it, as choosing a presented Workspace
    /// activates that one.
    ///
    /// Attaching presents what the server holds now. It reinstates no Pane control this client
    /// released when it detached; selecting a Pane asks for control afresh, as it does anywhere.
    fn attach_detached_workspace(
        &mut self,
        key: MachineKey,
        core: spaceterm_core::hierarchy::Id,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(binding) = self.binding.get_mut(key) else {
            return;
        };
        if let Err(failure) = binding.attach(core) {
            Self::present_attachment_failure(AttachmentChange::Attach, failure, window, cx);
            return;
        }
        // The inventory revision did not change, so this window presents the attachment now
        // rather than waiting for the server's next publication.
        if let Some(inventory) = self
            .binding
            .get(key)
            .and_then(|binding| binding.latest_inventory())
            .cloned()
        {
            self.apply_inventory(
                key,
                &inventory,
                super::workspaces::WorkspaceRemoval::Published,
                window,
                cx,
            );
            // The Repository Status the server already read reaches the attached Workspace too.
            self.present_repositories(cx);
        }
        let Some(workspace_id) = self
            .binding
            .get(key)
            .and_then(|binding| binding.local(core))
        else {
            return;
        };
        if self.activate_workspace(workspace_id, window, cx) {
            self.focus(window, cx);
        }
    }

    /// Stops presenting a Workspace in this window.
    ///
    /// Detach Workspace removes only this client's Workspace Attachment. The Workspace and its
    /// Terminal Sessions keep running on the server for every client, and this client gives up
    /// control of its Panes. It needs no server, so it works offline, and it confirms nothing
    /// because nothing ends. Detaching the final Workspace leaves the empty view: nothing
    /// replaces it here, and nothing is created on the server.
    fn detach_workspace(
        &mut self,
        workspace_id: WorkspaceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use super::workspaces::WorkspaceAttachmentFailure;

        if !self.has_workspace(workspace_id) {
            return;
        }
        // The person's arrangement is saved first, so attaching the Workspace again restores it.
        self.save_arrangements(cx);
        let Some(binding) = self.binding.owning_mut(workspace_id) else {
            return;
        };
        let outcome = binding.detach(workspace_id);
        if outcome == Err(WorkspaceAttachmentFailure::Unchanged) {
            Self::present_attachment_failure(
                AttachmentChange::Detach,
                WorkspaceAttachmentFailure::Unchanged,
                window,
                cx,
            );
            return;
        }
        // A write SpaceTerm cannot confirm still stops this presentation: the person asked for
        // that, and the Panes' control may already be released.
        self.remove_workspace_presentation(workspace_id, window, cx);
        if let Err(failure) = outcome {
            Self::present_attachment_failure(AttachmentChange::Detach, failure, window, cx);
        }
    }

    /// Removes one Workspace's presentation without replacing it. Closing a Workspace's
    /// local Panes drops their subscriptions and ends nothing on the server.
    fn remove_workspace_presentation(
        &mut self,
        workspace_id: WorkspaceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(binding) = self.binding.owning_mut(workspace_id) {
            binding.forget(workspace_id);
        }
        self.pending_final_tab_closes.remove(&workspace_id);
        // Ends a pin chooser open for the Workspace; a Workspace has no remote runtime.
        self.end_pin_for_closing(workspace_id, window, cx);
        let was_active = self.workspaces.active_workspace_id() == Some(workspace_id);
        let held_keyboard = self
            .workspaces
            .workspace(workspace_id)
            .is_some_and(|entry| entry.payload().read(cx).holds_keyboard(window, cx));
        let removed = match self.workspaces.remove_workspace(workspace_id) {
            Ok(removed) => removed,
            Err(error) => {
                Self::report_workspace_error("detach", error);
                return;
            }
        };
        removed.update(cx, |manager, cx| manager.close_all(cx));
        self.sidebar.update(cx, |sidebar, cx| {
            sidebar.cancel_rename_for(workspace_id, cx)
        });
        match self.workspaces.active_workspace_id() {
            // The Workspace that takes the detached one's place opens as a closed Workspace's
            // neighbor does. The keyboard stays in the sidebar when it is there.
            Some(active_workspace_id) if was_active => {
                self.synchronize_tab_manager_layout(active_workspace_id, window, cx);
                if let Some(active_manager) = self.active_tab_manager() {
                    if self.sidebar.read(cx).is_focused(window)
                        || self.sidebar.read(cx).rename_is_focused(window)
                    {
                        active_manager.update(cx, |manager, cx| manager.activate_without_focus(cx));
                    } else {
                        active_manager
                            .update(cx, |manager, cx| manager.activate_in_place(window, cx));
                    }
                }
                self.scroll_active_workspace_into_view(cx);
            }
            Some(_) => {
                if held_keyboard {
                    self.focus(window, cx);
                }
            }
            // The empty view takes the keyboard, so its explanation and action are next.
            None => self.empty_focus.focus(window, cx),
        }
        self.sync_terminal_focus_blocker(window, cx);
        cx.notify();
    }

    /// Says that an attachment change failed or could not be confirmed. Every Workspace keeps
    /// running on its server whatever this client saved.
    fn present_attachment_failure(
        change: AttachmentChange,
        failure: super::workspaces::WorkspaceAttachmentFailure,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (label, title, detail) = change.failure(failure);
        let _ = Alert::new(
            ModalId::new("workspace-attachment-failed"),
            label,
            title,
            detail.to_owned(),
            vec![ModalAction::new(
                (),
                "OK",
                ModalActionRole::Cancel,
                "workspace-attachment-failed-ok",
            )],
        )
        .intent(AlertIntent::Warning)
        .present(window, cx, |_, _| {});
    }
}

/// What a detached Workspace's Workspace Switcher result says beneath its name.
const DETACHED_DESCRIPTION: &str = "Detached";
/// The same result while this client cannot change its attachments.
const DETACHED_UNAVAILABLE_DESCRIPTION: &str = "Detached. Reopen SpaceTerm to attach.";

/// A detached Workspace's Workspace Switcher result, named by its server identity's leading bytes.
fn detached_switcher_selector(core: spaceterm_core::hierarchy::Id) -> String {
    let prefix: String = core[..4].iter().map(|byte| format!("{byte:02x}")).collect();
    format!("workspace-switcher-detached-{prefix}")
}

/// Which attachment change a person asked for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum AttachmentChange {
    Attach,
    Detach,
}

impl AttachmentChange {
    /// The accessibility label, title, and detail of a failed or unconfirmed change.
    const fn failure(
        self,
        failure: super::workspaces::WorkspaceAttachmentFailure,
    ) -> (&'static str, &'static str, &'static str) {
        use super::workspaces::WorkspaceAttachmentFailure::{Uncertain, Unchanged};

        match (self, failure) {
            (Self::Attach, Unchanged) => (
                "Workspace not attached",
                "Couldn\u{2019}t Attach Workspace",
                "The Workspace keeps running.",
            ),
            (Self::Attach, Uncertain) => (
                "Attachment not confirmed",
                "Couldn\u{2019}t Confirm Attachment",
                "Quit and reopen SpaceTerm before you attach or detach more Workspaces. This Workspace keeps running.",
            ),
            (Self::Detach, Unchanged) => (
                "Workspace not detached",
                "Couldn\u{2019}t Detach Workspace",
                "The Workspace stays here.",
            ),
            (Self::Detach, Uncertain) => (
                "Detach not confirmed",
                "Couldn\u{2019}t Confirm Detach",
                "This Workspace might return when SpaceTerm reopens. Quit and reopen SpaceTerm before you attach or detach more Workspaces.",
            ),
        }
    }
}

const CLOSE_CONFIRM_SELECTOR: &str = "close-confirm";
const CLOSE_CANCEL_SELECTOR: &str = "close-cancel";
const CLOSE_REVIEW_SELECTOR: &str = "close-review";
const CLOSE_DISMISS_SELECTOR: &str = "close-dismiss";
const CONFLICT_RETRY_SELECTOR: &str = "workspace-conflict-retry";
const CONFLICT_KEEP_SELECTOR: &str = "workspace-conflict-keep";

/// Why a directory on this computer never becomes another computer's server Workspace pin.
const REMOTE_LOCAL_PIN_REFUSED: &str =
    "Choose a directory on the computer where this Workspace runs.";

impl Render for WorkspaceManager {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let activity = super::appearance::window_activity(window);
        activity.mount(activity.with_scope(|| self.render_chrome(window, cx)))
    }
}

impl WorkspaceManager {
    fn render_chrome(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_terminal_focus_blocker(window, cx);
        let manager = cx.entity().downgrade();
        // A Workspace whose server the person stopped or turned off in Login Items has no running
        // Tab to show, so the stage presents the empty Pane that says how to run it again, with
        // no Tab and no New Tab.
        let active_tab_manager = self
            .active_tab_manager()
            .filter(|_| !self.active_core_stopped());
        let sidebar_layout = self.sidebar.read(cx).layout();
        let sidebar_frame = self.sidebar.update(cx, |sidebar, cx| sidebar.present(cx));
        if sidebar_frame.moving {
            window.request_animation_frame();
        }
        // Without usable server state the launch screen takes the window, and nothing offers to
        // create or arrange Workspaces that cannot exist yet.
        let recovery = self.startup_recovery();
        let identity = self.active_chrome_identity(cx);
        let resting_chrome =
            WorkspaceChromeLayout::resolve(sidebar_layout, identity.as_ref(), window, cx);
        let chrome = WorkspaceChromeLayout::presented(
            sidebar_layout,
            sidebar_frame,
            identity.as_ref(),
            window,
            cx,
        );
        let update_control = gpui::AnyView::from(self.update_control.clone());
        let close_owner = cx.weak_entity();
        let close: spaceterm_ui::WindowCloseHandler = Rc::new(move |window, cx| {
            let _ = close_owner.update(cx, |manager, cx| manager.request_window_close(window, cx));
        });
        let stage = match active_tab_manager {
            Some(active_tab_manager) => {
                active_tab_manager.update(cx, |manager, cx| {
                    manager.set_sidebar_layout(
                        sidebar_layout.visible,
                        sidebar_layout.width,
                        chrome.width,
                        cx,
                    );
                    manager.present_sidebar(sidebar_frame.reveal, cx);
                    manager.set_trailing_accessory(Some(update_control), cx);
                    manager.set_window_close_handler(close);
                });
                active_tab_manager.into_any_element()
            }
            None => self.render_empty_workspace(
                (!recovery).then_some(empty::EmptySidebar {
                    reveal: sidebar_frame.reveal,
                    // As the sidebar is drawn, from its leading edge.
                    edge: sidebar_frame.between(-sidebar_layout.width, gpui::px(0.0))
                        + sidebar_layout.width,
                    top_chrome_width: chrome.width,
                    controls_width: chrome.controls_width(),
                    controls_bottom: WorkspaceChromeLayout::controls_bottom(cx),
                }),
                update_control,
                close,
                window,
                cx,
            ),
        };
        let items = self.sidebar_items(cx);
        // A Machine's connection can change while the chooser lists it.
        self.refresh_machine_chooser(cx);

        let rows_changed = self
            .sidebar
            .update(cx, |sidebar, cx| sidebar.set_items(items, cx));
        // The New Worktree Command is available only where it can act, so its menu item disables
        // elsewhere.
        let actions = WorkspaceActions {
            new_worktree: self
                .workspaces
                .active_workspace_id()
                .is_some_and(|workspace_id| self.creates_worktrees(workspace_id, cx)),
            step_in_group: self.steps_in_group(),
            create_in_group: self.active_group().is_some(),
            workspaces: !recovery,
        };
        let content = Self::workspace_action_scope(actions, cx)
            .id("workspace-manager")
            .bg(gpui_color(super::appearance::chrome(cx).surface(
                crate::appearance::SurfaceRole::Sheet,
                super::appearance::chrome(cx).colors.background,
            )))
            .debug_selector(|| "workspace-manager".to_owned())
            .relative()
            .size_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .chrome_text(
                super::appearance::chrome(cx)
                    .typography
                    .style(TextRole::Body),
            )
            .role(gpui::accesskit::Role::Group)
            .a11y_synthetic_children(publish_in_layout_order)
            .when(!recovery, |root| {
                root.child(Self::render_top_left_chrome_surface(chrome, window, cx))
            })
            .child(
                div()
                    .id("workspace-tab-manager")
                    .role(gpui::accesskit::Role::Group)
                    .a11y_synthetic_children(publish_children_in_place)
                    .relative()
                    .size_full()
                    .min_w_0()
                    .min_h_0()
                    .child(stage),
            )
            .when(!recovery && sidebar_frame.reveal > 0.0, |root| {
                root.child(self.render_sidebar(
                    sidebar_layout.width,
                    sidebar_frame,
                    rows_changed,
                    window,
                    cx,
                ))
            })
            .when(!recovery, |root| {
                root.child(
                    self.sidebar.read(cx).render_resize_handle(
                        self.sidebar.downgrade(),
                        resting_chrome.width,
                        chrome.width,
                        !sidebar_frame.moving,
                        super::workspace_frame::WorkspaceFrame::for_appearance(
                            super::appearance::chrome(cx),
                            cx,
                        )
                        .top_chrome_height(super::appearance::chrome(cx).top_height()),
                    ),
                )
                .child(self.render_top_left_chrome(
                    chrome,
                    manager.clone(),
                    window,
                    cx,
                ))
            });
        let transients = Self::workspace_action_scope(actions, cx)
            .absolute()
            .inset_0()
            .children(self.pin_picker.iter().cloned())
            .children(self.machine_chooser.iter().cloned())
            .children(self.active_directory_recovery(cx))
            .children(super::application_commands::overlay(window, cx));
        let presentation = ModalLayer::new(super::window_shell::render(content, window, cx))
            .transient(transients)
            .into_any_element();
        self.person_input_scope(presentation, cx)
    }
}

impl WorkspaceManager {
    /// The sidebar below the top chrome, sliding in from the window's leading edge as it shows.
    ///
    /// It is a cached view, so a Pane update does not redraw it. It draws uncached while
    /// assistive technology reads the window, because GPUI republishes no accessibility nodes
    /// from a reused view. It also draws uncached in a frame that changed its rows, because GPUI
    /// applies a notification issued while a frame renders only to the next frame.
    fn render_sidebar(
        &self,
        width: Pixels,
        frame: super::sidebar_motion::SidebarFrame,
        rows_changed: bool,
        window: &Window,
        cx: &App,
    ) -> impl IntoElement {
        let appearance = super::appearance::chrome(cx);
        let sidebar = if rows_changed || window.is_a11y_active() {
            self.sidebar.clone().into_any_element()
        } else {
            gpui::AnyView::from(self.sidebar.clone())
                .cached(gpui::StyleRefinement::default().size_full())
                .into_any_element()
        };
        div()
            .absolute()
            .top(
                super::workspace_frame::WorkspaceFrame::for_appearance(appearance, cx)
                    .top_chrome_height(appearance.top_height()),
            )
            .bottom_0()
            .left(frame.between(-width, gpui::px(0.0)))
            .w(width)
            .child(sidebar)
    }
}

/// The Workspace Commands the window can act on this frame. An unavailable Command has no route,
/// so its menu item disables.
#[derive(Clone, Copy)]
struct WorkspaceActions {
    new_worktree: bool,
    /// The Active Workspace has another member in its Group.
    step_in_group: bool,
    /// The Active Workspace is in a Group, which a new Workspace can join.
    create_in_group: bool,
    /// Switching, creating, and closing Workspaces, and the sidebar that lists them.
    workspaces: bool,
}

impl WorkspaceManager {
    /// Keeps ordinary content and complete transient owners on the same action routes while leaving
    /// the active modal outside those routes.
    fn workspace_action_scope(actions: WorkspaceActions, cx: &Context<Self>) -> gpui::Div {
        div()
            .key_context(TERMINAL_KEY_CONTEXT)
            .when(actions.new_worktree, |scope| {
                scope.on_action(cx.listener(Self::on_new_worktree))
            })
            .when(actions.step_in_group, |scope| {
                scope
                    .on_action(cx.listener(Self::on_next_workspace_in_group))
                    .on_action(cx.listener(Self::on_previous_workspace_in_group))
            })
            .when(actions.create_in_group, |scope| {
                scope
                    .on_action(cx.listener(Self::on_new_workspace_in_group))
                    .on_action(cx.listener(Self::on_new_scratch_workspace_in_group))
            })
            .when(actions.workspaces, |scope| {
                scope
                    .on_action(cx.listener(Self::on_choose_workspace))
                    .on_action(cx.listener(Self::on_new_scratch_workspace))
                    .on_action(cx.listener(Self::on_new_workspace))
                    .on_action(cx.listener(Self::on_new_remote_workspace))
                    .on_action(cx.listener(Self::on_kill_workspace))
                    .on_action(cx.listener(Self::on_activate_workspace_1))
                    .on_action(cx.listener(Self::on_activate_workspace_2))
                    .on_action(cx.listener(Self::on_activate_workspace_3))
                    .on_action(cx.listener(Self::on_activate_workspace_4))
                    .on_action(cx.listener(Self::on_activate_workspace_5))
                    .on_action(cx.listener(Self::on_activate_workspace_6))
                    .on_action(cx.listener(Self::on_activate_workspace_7))
                    .on_action(cx.listener(Self::on_activate_workspace_8))
                    .on_action(cx.listener(Self::on_activate_workspace_9))
                    .on_action(cx.listener(Self::on_toggle_sidebar))
                    .on_action(cx.listener(Self::on_toggle_sidebar_focus))
            })
            .on_action(cx.listener(Self::forward_active_terminal_action::<CopySelection>))
            .on_action(cx.listener(Self::forward_active_terminal_action::<NewTab>))
            .on_action(cx.listener(Self::forward_active_terminal_action::<ActivateTab1>))
            .on_action(cx.listener(Self::forward_active_terminal_action::<ActivateTab2>))
            .on_action(cx.listener(Self::forward_active_terminal_action::<ActivateTab3>))
            .on_action(cx.listener(Self::forward_active_terminal_action::<ActivateTab4>))
            .on_action(cx.listener(Self::forward_active_terminal_action::<ActivateTab5>))
            .on_action(cx.listener(Self::forward_active_terminal_action::<ActivateTab6>))
            .on_action(cx.listener(Self::forward_active_terminal_action::<ActivateTab7>))
            .on_action(cx.listener(Self::forward_active_terminal_action::<ActivateTab8>))
            .on_action(cx.listener(Self::forward_active_terminal_action::<ActivateTab9>))
            .on_action(cx.listener(Self::forward_active_terminal_action::<NextTab>))
            .on_action(cx.listener(Self::forward_active_terminal_action::<PreviousTab>))
            .on_action(cx.listener(Self::forward_active_terminal_action::<MoveTabRight>))
            .on_action(cx.listener(Self::forward_active_terminal_action::<MoveTabLeft>))
            .on_action(cx.listener(Self::forward_active_terminal_action::<ScrollPageUp>))
            .on_action(cx.listener(Self::forward_active_terminal_action::<ScrollPageDown>))
            .on_action(cx.listener(Self::forward_active_terminal_action::<ScrollToTop>))
            .on_action(cx.listener(Self::forward_active_terminal_action::<ScrollToBottom>))
            .on_action(cx.listener(Self::forward_active_terminal_action::<ClosePane>))
            .on_action(cx.listener(Self::forward_active_terminal_action::<CloseTab>))
            .on_action(cx.listener(Self::forward_active_terminal_action::<SplitRight>))
            .on_action(cx.listener(Self::forward_active_terminal_action::<SplitDown>))
            .on_action(cx.listener(Self::forward_active_terminal_action::<FocusPaneLeft>))
            .on_action(cx.listener(Self::forward_active_terminal_action::<FocusPaneRight>))
            .on_action(cx.listener(Self::forward_active_terminal_action::<FocusPaneUp>))
            .on_action(cx.listener(Self::forward_active_terminal_action::<FocusPaneDown>))
            .on_action(cx.listener(Self::forward_active_terminal_action::<FocusPreviousPane>))
            .on_action(cx.listener(Self::forward_active_terminal_action::<FocusNextPane>))
            .on_action(cx.listener(Self::forward_active_terminal_action::<TogglePaneZoom>))
            .on_action(cx.listener(Self::forward_active_terminal_action::<ShowRepositoryStatus>))
            .on_action(cx.listener(Self::forward_active_terminal_action::<OpenTerminalFind>))
            .on_action(cx.listener(Self::forward_active_terminal_action::<FindNext>))
            .on_action(cx.listener(Self::forward_active_terminal_action::<FindPrevious>))
            .on_action(cx.listener(Self::forward_active_terminal_action::<CloseTerminalFind>))
    }
}

/// Reads the main window in its presented layout: the top-left chrome, the sidebar and its resize
/// handle, then the Tab manager. Paint order differs so the handle stays above the Tab manager and
/// below the top-left chrome for pointer input.
fn publish_in_layout_order(builder: &mut gpui::A11ySubtreeBuilder) {
    let node = builder.parent_node();
    let mut children = node.children().to_vec();
    if let [tab_manager, .., top_left_chrome] = children.as_mut_slice() {
        std::mem::swap(tab_manager, top_left_chrome);
    }
    node.set_children(children);
    publish_children_in_place(builder);
}

/// Withdraws a layout container from the platform tree, which then presents its children in the
/// container's place.
fn publish_children_in_place(builder: &mut gpui::A11ySubtreeBuilder) {
    builder
        .parent_node()
        .set_role(gpui::accesskit::Role::GenericContainer);
}

fn workspace_activation_shortcut(
    index: usize,
    presentation: &crate::desktop_profile::DesktopPresentation,
) -> Option<gpui::SharedString> {
    match index {
        0 => presentation.shortcut(&ActivateWorkspace1),
        1 => presentation.shortcut(&ActivateWorkspace2),
        2 => presentation.shortcut(&ActivateWorkspace3),
        3 => presentation.shortcut(&ActivateWorkspace4),
        4 => presentation.shortcut(&ActivateWorkspace5),
        5 => presentation.shortcut(&ActivateWorkspace6),
        6 => presentation.shortcut(&ActivateWorkspace7),
        7 => presentation.shortcut(&ActivateWorkspace8),
        8 => presentation.shortcut(&ActivateWorkspace9),
        _ => None,
    }
}

/// The collapsed title-bar identity a Workspace presents.
fn chrome_identity<T>(workspace: &WorkspaceEntry<T>) -> WorkspaceChromeIdentity {
    WorkspaceChromeIdentity {
        name: workspace.name().to_owned(),
        status: None,
    }
}

fn compact_home_path(path: &std::path::Path, home: &std::path::Path) -> String {
    if path == home {
        return "~".to_owned();
    }
    path.strip_prefix(home)
        .ok()
        .map(|relative| format!("~/{}", relative.display()))
        .unwrap_or_else(|| path.display().to_string())
}

#[cfg(test)]
impl WorkspaceManager {
    pub(crate) fn workspace_count(&self) -> usize {
        self.workspaces.len()
    }

    pub(crate) fn assert_application_capabilities(
        &self,
        expected: &crate::app::ApplicationCapabilities,
        _: &App,
    ) {
        assert!(
            self.local_filesystem
                .same_source(&expected.local_filesystem)
        );
        self.pane_construction
            .assert_application_capabilities(expected);
    }
}

/// How often a close waiting for a starting shell looks again.
const CLOSE_START_POLL: std::time::Duration = std::time::Duration::from_millis(50);
/// The longest a close waits for a starting shell before it reviews what it ends as it stands.
const CLOSE_START_LIMIT: std::time::Duration = std::time::Duration::from_secs(2);

/// A close that waits for a shell its target is still starting.
#[derive(Default)]
struct CloseStartWait {
    /// The waiting close.
    waiting: Option<StartingShellClose>,
    /// A close whose wait ran out, which reviews without waiting again.
    expired: Option<CloseTarget>,
}

/// A close that waits for a starting shell, and what looks again.
struct StartingShellClose {
    target: CloseTarget,
    /// The request that resumes.
    request: CloseRequest,
    _task: gpui::Task<()>,
}

/// What a close request carries from the person's earlier answer.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct CloseRequest {
    /// The request follows a Review. Only a fresh confirmation of what the close ends when it
    /// is captured answers it, so it never closes directly.
    review: bool,
    /// Whether the closing Workspace held the keyboard when the person first asked. `None`
    /// reads it when the request captures its approval.
    keyboard: Option<bool>,
}

impl CloseRequest {
    /// The request a Review makes, keeping what the person's first request held.
    const fn review(keyboard: bool) -> Self {
        Self {
            review: true,
            keyboard: Some(keyboard),
        }
    }

    /// One request standing for both, as a second request for the same close while the first
    /// waits does. A Review in either keeps asking; the first request's keyboard answer wins.
    const fn join(self, other: Self) -> Self {
        Self {
            review: self.review || other.review,
            keyboard: match self.keyboard {
                Some(keyboard) => Some(keyboard),
                None => other.keyboard,
            },
        }
    }
}

/// Reviews waiting for the open confirmation to close, oldest first, one per target, each with
/// whether its Workspace held the keyboard when the person first asked.
#[derive(Default)]
struct WaitingReviews(std::collections::VecDeque<(CloseTarget, Option<bool>)>);

impl WaitingReviews {
    /// Keeps a Review of `target` until the window's confirmation closes. A Review of a target
    /// that already waits joins it.
    fn hold(&mut self, target: CloseTarget, keyboard: Option<bool>) {
        match self.0.iter_mut().find(|(waiting, _)| *waiting == target) {
            Some((_, held)) => *held = held.or(keyboard),
            None => self.0.push_back((target, keyboard)),
        }
    }

    fn next(&mut self) -> Option<(CloseTarget, Option<bool>)> {
        self.0.pop_front()
    }

    /// Takes the Review of `target` that waits, with its keyboard answer.
    fn take(&mut self, target: CloseTarget) -> Option<Option<bool>> {
        let index = self.0.iter().position(|(waiting, _)| *waiting == target)?;
        self.0.remove(index).map(|(_, keyboard)| keyboard)
    }
}

/// What a request for a close finds waiting for the same target.
enum WaitingClose {
    /// Nothing waits.
    None,
    /// A close still waits for its starting shell and now stands for the request too.
    Waits,
    /// The request and the close that waited resume together as this one request.
    Resumes(CloseRequest),
}

impl CloseStartWait {
    /// Whether a close of `target` waits for its starting shell now. A close whose wait ran out
    /// does not wait again.
    fn waits(&mut self, target: CloseTarget) -> bool {
        self.expired.take() != Some(target)
    }
}

impl WorkspaceManager {
    /// Holds the close of `target` until the shells it would end have started, failed or ended,
    /// or [`CLOSE_START_LIMIT`] passed, then asks for it again. Asking again while it waits
    /// changes nothing, except that a Review makes the resumed request a Review.
    fn wait_for_starting_shell(
        &mut self,
        target: CloseTarget,
        request: CloseRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(waiting) = self
            .close_start
            .waiting
            .as_mut()
            .filter(|waiting| waiting.target == target)
        {
            waiting.request = waiting.request.join(request);
            return;
        }
        let task = cx.spawn_in(window, async move |manager, cx| {
            let mut waited = std::time::Duration::ZERO;
            loop {
                cx.background_executor().timer(CLOSE_START_POLL).await;
                waited += CLOSE_START_POLL;
                let settled = manager.update_in(cx, |manager, window, cx| {
                    let starting = manager.close_shell_starting(target, cx);
                    if starting && waited < CLOSE_START_LIMIT {
                        return false;
                    }
                    let request = manager
                        .close_start
                        .waiting
                        .take()
                        .map(|waiting| waiting.request)
                        .unwrap_or_default();
                    if starting {
                        manager.close_start.expired = Some(target);
                    }
                    manager.resume_close(target, request, window, cx);
                    true
                });
                if !matches!(settled, Ok(false)) {
                    break;
                }
            }
        });
        self.close_start.waiting = Some(StartingShellClose {
            target,
            request,
            _task: task,
        });
    }

    /// Asks again for a close that waited. Navigation since the person asked wins over the
    /// keyboard intent the request kept. A Review whose Workspace held the keyboard opens over
    /// the Pane the person asked to close, so its Cancel returns the keyboard there rather than
    /// where a modal that closed meanwhile left it.
    fn resume_close(
        &mut self,
        target: CloseTarget,
        request: CloseRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let active = self.close_target_is_active(target, cx);
        let keyboard = request.keyboard.map(|held| held && active);
        let window_free = !spaceterm_ui::window_modal_is_open(window, cx);
        if request.review && keyboard == Some(true) && window_free {
            self.focus(window, cx);
        }
        self.request_core_close_as(
            target,
            CloseRequest {
                keyboard,
                ..request
            },
            window,
            cx,
        );
    }

    /// Joins `request` to the close of `target` that still waits: a Review held for an open
    /// confirmation, a close waiting for a starting shell, or an unapproved close its server
    /// queued. That close owns the person's intent, so a repeat request never asks or closes
    /// apart from it. A close whose shell still starts keeps waiting with the joined request;
    /// any other resumes once, now, and leaves nothing waiting to resume again.
    fn join_waiting_close(
        &mut self,
        target: CloseTarget,
        machine_target: spaceterm_core::hierarchy::CloseTarget,
        request: CloseRequest,
        window: &Window,
        cx: &App,
    ) -> WaitingClose {
        use super::workspaces::CloseKeyboard;

        // The earliest request's keyboard answer wins as each joins.
        let mut waiting = self
            .close_reviews
            .take(target)
            .map(|keyboard| CloseRequest {
                review: true,
                keyboard,
            });
        if self
            .close_start
            .waiting
            .as_ref()
            .is_some_and(|starting| starting.target == target)
        {
            let shell_starting = self.close_shell_starting(target, cx);
            if let Some(starting) = self.close_start.waiting.as_mut()
                && shell_starting
            {
                if let Some(held) = waiting {
                    starting.request = starting.request.join(held);
                }
                starting.request = starting.request.join(request);
                return WaitingClose::Waits;
            }
            if let Some(starting) = self.close_start.waiting.take() {
                waiting =
                    Some(waiting.map_or(starting.request, |held| held.join(starting.request)));
            }
        }
        if let Some(intent) = self
            .binding
            .owning(close_target_workspace(target))
            .and_then(|binding| binding.take_close_intent_for(machine_target, target))
        {
            let queued = CloseRequest {
                review: intent.review,
                keyboard: match intent.keyboard {
                    CloseKeyboard::Unknown => None,
                    CloseKeyboard::Elsewhere => Some(false),
                    CloseKeyboard::Held(handle) => Some(window.focused(cx) == Some(handle)),
                },
            };
            waiting = Some(waiting.map_or(queued, |held| held.join(queued)));
        }
        waiting.map_or(WaitingClose::None, |waiting| {
            WaitingClose::Resumes(waiting.join(request))
        })
    }

    /// Whether a Pane the close of `target` would end is still starting its shell.
    fn close_shell_starting(&self, target: CloseTarget, cx: &App) -> bool {
        let workspace_id = close_target_workspace(target);
        let Some(approval) = self
            .close_target(target, cx)
            .zip(self.binding.owning(workspace_id))
            .and_then(|(machine_target, binding)| binding.close_approval(machine_target).ok())
        else {
            return false;
        };
        approval.panes_without_session().any(|pane| {
            self.workspaces
                .workspace(workspace_id)
                .is_some_and(|entry| entry.payload().read(cx).pane_shell_starting(pane, cx))
        })
    }
}

/// Whether a shared close's Workspace held the keyboard when the person asked for the close.
#[derive(Default)]
struct WorkspaceCloseKeyboard {
    /// The open confirmation's generation, its answer, and the focus the confirmation took the
    /// keyboard from.
    pending: Option<(u64, bool, Option<gpui::FocusHandle>)>,
}

impl WorkspaceCloseKeyboard {
    /// Takes the answer for confirmation `generation`. Another generation's answer is false.
    fn take(&mut self, generation: u64) -> bool {
        self.take_owner(generation).is_some()
    }

    /// Takes the answer for confirmation `generation` with the focus it took the keyboard from.
    /// `None` when the close held no keyboard, or for another generation.
    fn take_owner(&mut self, generation: u64) -> Option<Option<gpui::FocusHandle>> {
        match self
            .pending
            .take_if(|(pending, _, _)| *pending == generation)
        {
            Some((_, true, owner)) => Some(owner),
            _ => None,
        }
    }
}

/// The Workspace a close target belongs to.
const fn close_target_workspace(target: CloseTarget) -> WorkspaceId {
    match target {
        CloseTarget::KillWorkspace(workspace_id)
        | CloseTarget::Tab { workspace_id, .. }
        | CloseTarget::Pane { workspace_id, .. } => workspace_id,
    }
}

mod empty;
mod launch;
mod workspace_groups;
#[cfg(test)]
pub(crate) use launch::testing as launch_testing;
pub(crate) use launch::{
    LaunchIntent, LocalCoreAdapters, follow_local_core_runs, resume_waiting_launches,
    start_local_core,
};
mod core_bindings;
use core_bindings::CoreBindings;
pub(crate) use core_bindings::{MachineKey, MachineOrigin};
mod desktop_requests;
pub(crate) use desktop_requests::serve as serve_desktop_requests;
mod direct_machines;
mod display_order;
mod remembered;
mod workspace_batch;
mod workspace_repositories;
mod worktrees;

#[cfg(test)]
#[path = "workspace_manager/tests.rs"]
pub(crate) mod tests;
