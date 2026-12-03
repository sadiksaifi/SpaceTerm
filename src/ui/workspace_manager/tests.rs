use crate::directory_selection::GpuiDirectorySelection;
use crate::domain::MachineConnectionPhase;
use crate::terminal::GpuiTerminalKeyInputAdapterFactory;
use crate::terminal::TerminalSessionFactory;
use crate::ui::drag_and_drop::finish_slides;
use crate::ui::workspace_frame::WorkspaceFrame;
use crate::ui::workspace_sidebar::SIDEBAR_ROW_SELECTION_INSET_Y;
use crate::ui::{
    TOP_CHROME_HEIGHT, WORKSPACE_SIDEBAR_DEFAULT_WIDTH, WORKSPACE_SIDEBAR_MINIMUM_WIDTH,
};
use gpui::MouseButton;
use gpui::px;
use std::cell::RefCell;
use std::fs;
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use gpui::{
    DivInspectorState, KeyDownEvent, KeyUpEvent, Keystroke, Modifiers, MouseDownEvent,
    MouseUpEvent, ScrollDelta, ScrollWheelEvent, TestAppContext, TouchPhase, VisualTestContext,
    point,
};
use spaceterm_ui::{
    Alert, Dialog, DialogCloseDecision, DialogInitialFocus, ModalAction, ModalActionRole, ModalId,
    ModalPresentationHandle, TextDirection,
};

use super::*;
#[path = "interaction_tests.rs"]
mod interaction_tests;
use crate::domain::PresentedWorkspace;
use crate::domain::{PaneId, TabId};

fn workspace_frame(cx: &mut VisualTestContext) -> WorkspaceFrame {
    cx.update(|_, cx| WorkspaceFrame::for_appearance(crate::ui::appearance::chrome(cx), cx))
}

fn frame_space(cx: &mut VisualTestContext) -> Pixels {
    workspace_frame(cx).space()
}

/// The height of the top chrome, which carries the frame's top space in its own height.
fn top_chrome_height(cx: &mut VisualTestContext) -> Pixels {
    cx.update(|_, cx| {
        let appearance = crate::ui::appearance::chrome(cx);
        WorkspaceFrame::for_appearance(appearance, cx).top_chrome_height(appearance.top_height())
    })
}

/// The air between a row's content and the row's trailing edge.
fn row_trailing_padding(cx: &mut VisualTestContext) -> Pixels {
    cx.update(|_, cx| {
        let appearance = crate::ui::appearance::chrome(cx);
        WorkspaceFrame::for_appearance(appearance, cx).sidebar_chip_trailing_inset()
            + appearance.spacing(crate::ui::workspace_sidebar::SIDEBAR_ROW_CHIP_PADDING)
    })
}

/// A row's Pull Request ends its second line, after the directory, and opens in the browser
/// without changing the Active Workspace.
#[gpui::test]
fn a_pull_request_should_end_its_row_and_open_in_the_browser(cx: &mut TestAppContext) {
    use crate::repository_status::testing::{FakeRunner, exit};
    use crate::repository_status::{
        RepositoryStatusPreferences, RepositoryToolDiscovery, ToolInventory,
    };
    use crate::ui::repository_status_store::{
        InstalledRepositoryStatus, RepositoryStatusAdapters, RepositoryStatusStore,
    };
    use spaceterm_core::repository::{
        ChangeSummary, DirectoryFacts, GitHubRepository, GitToolStatus, PullRequestQuery,
        Repository, RepositoryHead, Snapshot, ToolVersion,
    };

    struct Tools;
    impl RepositoryToolDiscovery for Tools {
        fn discover(&self) -> ToolInventory {
            ToolInventory {
                git: None,
                github_cli: Some("/usr/local/bin/gh".into()),
            }
        }
    }

    // Git facts come from the server; the client's GitHub CLI finds the draft Pull Request.
    let runner = FakeRunner::new([
        exit(
            0,
            r#"{"hosts":{"example.invalid":[{"state":"success","active":true}]}}"#,
        ),
        exit(0, ""),
        exit(
            0,
            r#"[{"number":478,"title":"Sidebar Pull Request","isDraft":true,"url":"https://example.invalid/pull/478","headRefName":"feature","baseRefName":"main","headRepositoryOwner":{"login":"owner"},"isCrossRepository":false}]"#,
        ),
    ]);
    let store = cx.new(|cx| {
        RepositoryStatusStore::new(
            RepositoryStatusPreferences::default(),
            RepositoryStatusAdapters {
                runner,
                discovery: Arc::new(Tools),
                physical_home: "/home/person".into(),
                github_cli_environment: Vec::new(),
            },
            Arc::new(|work| {
                work();
                true
            }),
            cx,
        )
    });
    cx.update(|cx| cx.set_global(InstalledRepositoryStatus(store)));
    cx.run_until_parked();

    let (manager, _records, cx) = workspace_manager(cx);
    let core = local_core(cx);
    let mut inventory = core.edits.applied_inventory();
    let directory = inventory.workspaces[0].tabs[0].panes[0]
        .starting_directory
        .clone();
    inventory.repositories = Some(Snapshot {
        boot: [1; 32],
        revision: 1,
        git: GitToolStatus::Ready(ToolVersion {
            major: 2,
            minor: 47,
            patch: 0,
        }),
        directories: vec![DirectoryFacts {
            inside_git_directory: false,
            directory: directory.clone(),
            repository: Some(Repository {
                root: directory,
                head: RepositoryHead::Branch("feature".into()),
                commit: Some("a1b2c3d".into()),
                upstream: None,
                operation: None,
                changes: Ok(ChangeSummary::default()),
                counting: None,
                pull_request: Some(PullRequestQuery {
                    repository: GitHubRepository {
                        host: "example.invalid".into(),
                        owner: "owner".into(),
                        name: "app".into(),
                    },
                    head_branch: "feature".into(),
                    head_owner: None,
                }),
            }),
            worktrees: None,
            failure: None,
        }],
        pinned_worktrees: Vec::new(),
        pin_check: Default::default(),
    });
    core.edits.set_inventory(inventory);
    cx.update(|window, cx| {
        manager.update(cx, |manager, cx| {
            manager.sync_workspaces(MachineKey::LOCAL, window, cx);
        });
    });
    cx.run_until_parked();

    let row = cx.debug_bounds("workspace-row-1-active").unwrap();
    let number = cx
        .debug_bounds("workspace-row-pull-request-1")
        .expect("the Pull Request number replaces the branch");
    let path = cx.debug_bounds("workspace-row-path-1").unwrap();
    assert!(path.right() <= number.left());
    assert_eq!(number.right(), row.right() - row_trailing_padding(cx));
    let active = manager.read_with(cx, |manager, _| manager.workspaces.active_id());
    cx.simulate_click(number.center(), Modifiers::none());
    cx.run_until_parked();
    assert_eq!(
        cx.opened_url().as_deref(),
        Some("https://example.invalid/pull/478")
    );
    assert_eq!(
        manager.read_with(cx, |manager, _| manager.workspaces.active_id()),
        active
    );
}

#[gpui::test]
fn sidebar_rows_contain_semantic_text_in_both_densities(cx: &mut TestAppContext) {
    let (_manager, _records, cx) = workspace_manager(cx);
    publish_workspace(cx);

    for density in [
        crate::appearance::ChromeDensity::Compact,
        crate::appearance::ChromeDensity::Comfortable,
    ] {
        let mut preferences = crate::appearance::AppearancePreferences::default();

        preferences.window.density = density;
        let resolved = crate::appearance::ThemeCatalog::default()
            .resolve(
                crate::appearance::AppearanceGeneration::INITIAL,
                &preferences,
                crate::appearance::SystemAppearance::unavailable()
                    .with_composition(crate::appearance::CompositionCapabilities::new(true, true)),
                &crate::appearance::AvailableFonts::default(),
            )
            .expect("built-in appearance should resolve");
        let (active, inactive) =
            crate::ui::appearance::ChromeAppearance::prepare_variants(&resolved.chrome);
        cx.update(|window, cx| {
            cx.set_global(crate::ui::appearance::InstalledChrome {
                active: Arc::new(active),
                inactive: Arc::new(inactive),
            });
            window.refresh();
        });
        cx.run_until_parked();

        for id in [1, 2] {
            let row_selector: &'static str = format!(
                "workspace-row-{id}-{}",
                if id == 2 { "active" } else { "inactive" }
            )
            .leak();
            let name_selector: &'static str = format!("workspace-row-name-{id}").leak();
            let detail_selector: &'static str = format!("workspace-row-path-{id}").leak();
            let row = cx.debug_bounds(row_selector).expect("Workspace row");
            let name = cx.debug_bounds(name_selector).expect("Workspace name");
            let detail = cx.debug_bounds(detail_selector).expect("Workspace detail");
            assert!(
                name.top() >= row.top() && detail.bottom() <= row.bottom(),
                "{density:?} row {id} must contain its semantic line boxes: row={row:?}, name={name:?}, detail={detail:?}"
            );
        }
        let first = cx
            .debug_bounds("workspace-row-1-inactive")
            .expect("first Workspace row");
        let second = cx
            .debug_bounds("workspace-row-2-active")
            .expect("second Workspace row");
        assert!(
            first.bottom() <= second.top(),
            "{density:?} adjacent Workspace targets must not overlap: first={first:?}, second={second:?}"
        );
    }
}

#[test]
fn sidebar_toggle_should_describe_the_action_for_each_visibility_state() {
    let (visible_icon, visible_label) = sidebar_toggle_presentation(true);
    assert_eq!(
        (visible_icon, visible_label),
        (CustomIconName::PanelLeft, "Hide Sidebar")
    );
    let (hidden_icon, hidden_label) = sidebar_toggle_presentation(false);
    assert_eq!(
        (hidden_icon, hidden_label),
        (CustomIconName::PanelRight, "Show Sidebar")
    );
}

#[test]
fn remote_connection_phases_have_expected_status_labels() {
    assert_eq!(
        remote_connection_status(MachineConnectionPhase::Connected),
        None
    );
    assert_eq!(
        remote_connection_status(MachineConnectionPhase::Reconnecting),
        Some("Reconnecting…")
    );
    assert_eq!(
        remote_connection_status(MachineConnectionPhase::Disconnected),
        Some("Not connected")
    );
    assert_eq!(
        remote_connection_status(MachineConnectionPhase::Failed),
        Some("Connection failed")
    );
}

use crate::directory_selection::ScriptedDirectorySelection;
use crate::platform::window_movement::RecordingOperatingSystemWindowDragPlatform;
use crate::terminal::testing::{
    RecordedCommand, TestTerminalSessionFactory, TestTerminalSessionRecords,
};

#[gpui::test]
fn native_service_factory_reaches_initial_and_new_hierarchy(cx: &mut TestAppContext) {
    use crate::terminal::native_services::file_preview::{FilePreviewFactory, FilePreviewPanel};

    struct CountingFilePreviewFactory {
        created: Rc<std::cell::Cell<usize>>,
        delegate: Rc<dyn FilePreviewFactory>,
    }

    impl FilePreviewFactory for CountingFilePreviewFactory {
        fn create(&self) -> Box<dyn FilePreviewPanel> {
            self.created.set(self.created.get() + 1);
            self.delegate.create()
        }
    }

    cx.update(crate::ui::init).unwrap();
    let created = Rc::new(std::cell::Cell::new(0));
    let mut native_services = crate::terminal::native_services::testing::adapters();
    native_services.file_preview = Rc::new(CountingFilePreviewFactory {
        created: Rc::clone(&created),
        delegate: Rc::clone(&native_services.file_preview),
    });
    let session_factory: Rc<dyn TerminalSessionFactory> =
        Rc::new(core_sessions(TestTerminalSessionRecords::default()));
    let (manager, cx) = cx.add_window_view(|window, cx| {
        local_core_manager(
            session_factory,
            std::env::temp_dir(),
            WorkspaceManagerAdapters {
                native_services,
                ..workspace_adapters()
            },
            SidebarState::Expanded,
            window,
            cx,
        )
    });
    cx.update(|window, cx| manager.update(cx, |manager, cx| manager.focus(window, cx)));
    cx.run_until_parked();
    assert_eq!(created.get(), 1);
    for (shortcut, expected) in [("cmd-d", 2), ("cmd-t", 3)] {
        cx.simulate_keystrokes(shortcut);
        cx.run_until_parked();
        assert_eq!(created.get(), expected, "{shortcut}");
    }
    publish_workspace(cx);
    assert_eq!(created.get(), 4, "new Workspace");
    cx.update(|window, cx| {
        manager.update(cx, |manager, cx| {
            let workspace_id = manager.workspaces.active_id();
            manager.close_workspace_activating(workspace_id, true, window, cx);
            let final_workspace_id = manager.workspaces.active_id();
            manager.close_workspace_activating(final_workspace_id, true, window, cx);
        });
    });
    cx.run_until_parked();
    assert_eq!(created.get(), 4, "nothing replaces the final Workspace");
}

#[gpui::test]
fn accessibility_factory_reaches_initial_and_new_workspaces_tabs_and_split_panes(
    cx: &mut TestAppContext,
) {
    cx.update(crate::ui::init).unwrap();
    let factory = Rc::new(
        crate::platform::terminal_accessibility::testing::RecordingAccessibilityFactory::default(),
    );
    let session_factory: Rc<dyn TerminalSessionFactory> =
        Rc::new(core_sessions(TestTerminalSessionRecords::default()));
    let (manager, cx) = cx.add_window_view(|window, cx| {
        local_core_manager(
            session_factory,
            std::env::temp_dir(),
            WorkspaceManagerAdapters {
                accessibility: factory.clone(),
                ..workspace_adapters()
            },
            SidebarState::Expanded,
            window,
            cx,
        )
    });
    cx.update(|window, cx| manager.update(cx, |manager, cx| manager.focus(window, cx)));
    cx.run_until_parked();
    assert_eq!(factory.records.borrow().len(), 1);
    for (shortcut, expected) in [("cmd-d", 2), ("cmd-t", 3)] {
        cx.simulate_keystrokes(shortcut);
        cx.run_until_parked();
        assert_eq!(factory.records.borrow().len(), expected, "{shortcut}");
    }
    publish_workspace(cx);
    assert_eq!(factory.records.borrow().len(), 4, "new Workspace");
    let records = factory.records.borrow();
    assert!(
        records[0]
            .borrow()
            .hierarchy
            .iter()
            .any(|presented| !presented)
    );
    assert!(
        records[3]
            .borrow()
            .hierarchy
            .iter()
            .any(|presented| *presented)
    );
}

pub(crate) fn workspace_adapters() -> WorkspaceManagerAdapters {
    WorkspaceManagerAdapters {
        local_filesystem: LocalFilesystemAuthority::testing(),
        key_input: Rc::new(GpuiTerminalKeyInputAdapterFactory::default()),
        accessibility: Rc::new(
            crate::platform::terminal_accessibility::testing::RecordingAccessibilityFactory::default(),
        ),
        native_services: crate::terminal::native_services::testing::adapters(),
        lifecycle: PaneLifecycleDependencies::testing(),
        directory_selection: Rc::new(GpuiDirectorySelection),
        window_drag: Rc::new(RecordingOperatingSystemWindowDragPlatform::default()),
        local_core: crate::ui::launch_testing::unanswered(),
        // A presented server here matches only directories spelled the same, unless a test says
        // otherwise.
        core_directories: crate::ui::directory_picker::core_directory_testing::matching(),
    }
}

/// Asks this window's server for one more Workspace and opens it, as a person creating another
/// Workspace does.
fn publish_workspace(cx: &mut VisualTestContext) {
    cx.update(|window, cx| {
        let manager = window
            .root::<WorkspaceManager>()
            .flatten()
            .expect("the window presents a Workspace manager");
        manager.update(cx, |manager, cx| {
            manager.create_workspace(String::new(), None, window, cx);
        });
    });
    cx.run_until_parked();
}

/// The scripted account-local server the Workspace Window under test presents. It applies each
/// edit as the server does, and its Panes run their Terminal Sessions in a test factory.
#[derive(Clone)]
pub(crate) struct LocalCore {
    pub(crate) edits: Rc<crate::ui::workspaces::testing::ScriptedEdits>,
    pub(crate) panes: Rc<crate::ui::workspaces::testing::ScriptedPanes>,
}

impl gpui::Global for LocalCore {}

impl LocalCore {
    /// A server with one Workspace in `home_directory`, whose Panes run in `session_factory`.
    pub(crate) fn new(
        session_factory: Rc<dyn TerminalSessionFactory>,
        home_directory: PathBuf,
    ) -> Self {
        let panes = crate::ui::workspaces::testing::ScriptedPanes::connected(
            WorkspaceTerminalSessionFactory::new_core(session_factory),
        );
        Self {
            edits: Rc::new(crate::ui::workspaces::testing::ScriptedEdits::applying(
                home_directory,
            )),
            panes,
        }
    }

    /// Presents this server in `manager`'s window, and reads its first inventory.
    pub(crate) fn present(
        &self,
        manager: &mut WorkspaceManager,
        window: &mut Window,
        cx: &mut Context<WorkspaceManager>,
    ) {
        use crate::ui::workspaces::{WorkspaceEditSource, WorkspacePaneSessions};

        cx.set_global(self.clone());
        let sessions = WorkspacePaneSessions::with_opener(
            Rc::clone(&self.panes) as Rc<_>,
            &manager.pane_construction,
        );
        manager.present_workspaces(
            WorkspaceEditSource::new(Rc::clone(&self.edits) as Rc<_>),
            sessions,
            window,
            cx,
        );
        manager.sync_workspaces(MachineKey::LOCAL, window, cx);
    }
}

/// The scripted account-local server of the window under test.
fn local_core(cx: &mut VisualTestContext) -> LocalCore {
    cx.update(|_, cx| cx.global::<LocalCore>().clone())
}

/// Asks the server to pin `workspace` at `directory`, which it accepts, and reads its answer.
fn pin_on_the_machine(
    manager: &Entity<WorkspaceManager>,
    workspace: u64,
    directory: &str,
    cx: &mut VisualTestContext,
) {
    let directory = ValidatedLocalDirectory::new(
        PathBuf::from(directory),
        crate::domain::LocalDirectoryIdentity::for_test(0),
    );
    cx.update(|window, cx| {
        manager.update(cx, |manager, cx| {
            assert!(manager.apply_directory_pin(
                WorkspaceId::new(workspace),
                Some(directory),
                window,
                cx
            ));
        })
    });
    cx.run_until_parked();
}

/// How many closes this window asked its account-local server for.
fn core_closes(cx: &mut VisualTestContext) -> usize {
    local_core(cx)
        .edits
        .submitted()
        .iter()
        .filter(|mutation| matches!(mutation, spaceterm_core::hierarchy::Mutation::Close { .. }))
        .count()
}

/// Terminal Sessions that run in the account-local server, recorded in `records`.
pub(crate) fn core_sessions(records: TestTerminalSessionRecords) -> TestTerminalSessionFactory {
    TestTerminalSessionFactory::new(records).with_reading_available(true)
}

/// Presentations of Terminal Sessions that run in a server, recorded nowhere.
fn core_session_factory() -> WorkspaceTerminalSessionFactory {
    WorkspaceTerminalSessionFactory::new_core(Rc::new(core_sessions(
        TestTerminalSessionRecords::default(),
    )))
}

/// A Workspace Window presenting the account-local server's one Workspace at `home_directory`,
/// whose Panes run in `session_factory`.
pub(crate) fn local_core_manager(
    session_factory: Rc<dyn TerminalSessionFactory>,
    home_directory: PathBuf,
    adapters: WorkspaceManagerAdapters,
    sidebar: SidebarState,
    window: &mut Window,
    cx: &mut Context<WorkspaceManager>,
) -> WorkspaceManager {
    // Every Workspace Window's update control reads this computer's server update state.
    let mut manager =
        WorkspaceManager::new_with_adapters(home_directory.clone(), adapters, sidebar, window, cx);
    LocalCore::new(session_factory, home_directory).present(&mut manager, window, cx);
    manager
}

fn workspace_manager(
    cx: &mut TestAppContext,
) -> (
    Entity<WorkspaceManager>,
    TestTerminalSessionRecords,
    &mut VisualTestContext,
) {
    workspace_manager_using(workspace_adapters(), cx)
}

/// A Workspace Window as [`workspace_manager`] opens it, over `adapters`.
fn workspace_manager_using(
    adapters: WorkspaceManagerAdapters,
    cx: &mut TestAppContext,
) -> (
    Entity<WorkspaceManager>,
    TestTerminalSessionRecords,
    &mut VisualTestContext,
) {
    open_workspace_window(adapters, true, cx)
}

/// A Workspace Window that presents no server yet, for a test that presents its own.
fn serverless_workspace_manager(
    cx: &mut TestAppContext,
) -> (
    Entity<WorkspaceManager>,
    TestTerminalSessionRecords,
    &mut VisualTestContext,
) {
    open_workspace_window(workspace_adapters(), false, cx)
}

fn open_workspace_window(
    adapters: WorkspaceManagerAdapters,
    present_core: bool,
    cx: &mut TestAppContext,
) -> (
    Entity<WorkspaceManager>,
    TestTerminalSessionRecords,
    &mut VisualTestContext,
) {
    cx.update(crate::ui::init)
        .expect("UI initialization should succeed");
    let records = TestTerminalSessionRecords::default();
    let session_factory: Rc<dyn TerminalSessionFactory> =
        Rc::new(core_sessions(records.clone()).with_fallback_title("zsh"));
    let (manager, cx) = cx.add_window_view(|window, cx| {
        if present_core {
            return local_core_manager(
                session_factory,
                std::env::temp_dir(),
                adapters,
                SidebarState::Expanded,
                window,
                cx,
            );
        }
        WorkspaceManager::new_with_adapters(
            std::env::temp_dir(),
            adapters,
            SidebarState::Expanded,
            window,
            cx,
        )
    });
    cx.update(|window, cx| {
        manager.update(cx, |manager, cx| manager.focus(window, cx));
        let close_manager = manager.downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            close_manager
                .update(cx, |manager, cx| manager.should_close_window(window, cx))
                .unwrap_or(true)
        });
    });
    cx.run_until_parked();
    (manager, records, cx)
}

fn workspace_manager_with_application_actions(
    cx: &mut TestAppContext,
) -> (
    Entity<WorkspaceManager>,
    TestTerminalSessionRecords,
    Rc<crate::platform::application_quit::testing::RecordingApplicationQuitAdapter>,
    &mut VisualTestContext,
) {
    cx.update(crate::ui::init)
        .expect("UI initialization should succeed");
    let application_quit = Rc::new(
        crate::platform::application_quit::testing::RecordingApplicationQuitAdapter::default(),
    );
    cx.update(|cx| {
        crate::app::init(
            cx,
            Rc::new(
                crate::platform::application_menu::testing::RecordingApplicationMenuAdapter::default(),
            ),
            application_quit.clone(),
        )
        .unwrap();
    });
    let records = TestTerminalSessionRecords::default();
    let session_factory: Rc<dyn TerminalSessionFactory> =
        Rc::new(core_sessions(records.clone()).with_fallback_title("zsh"));
    let (manager, cx) = cx.add_window_view(|window, cx| {
        local_core_manager(
            session_factory,
            std::env::temp_dir(),
            workspace_adapters(),
            SidebarState::Expanded,
            window,
            cx,
        )
    });
    cx.update(|window, cx| {
        window.activate_window();
        manager.update(cx, |manager, cx| manager.focus(window, cx));
    });
    cx.run_until_parked();
    (manager, records, application_quit, cx)
}
fn workspace_manager_with_operating_system_window_drag_platform(
    cx: &mut TestAppContext,
) -> (
    Entity<WorkspaceManager>,
    Rc<RecordingOperatingSystemWindowDragPlatform>,
    &mut VisualTestContext,
) {
    let platform = Rc::new(RecordingOperatingSystemWindowDragPlatform::default());
    let (manager, _records, cx) = workspace_manager_using(
        WorkspaceManagerAdapters {
            window_drag: Rc::clone(&platform) as Rc<_>,
            ..workspace_adapters()
        },
        cx,
    );
    (manager, platform, cx)
}

fn workspace_manager_with_directory_selection(
    selections: impl IntoIterator<
        Item = Result<Option<PathBuf>, crate::directory_selection::DirectoryChooserError>,
    >,
    cx: &mut TestAppContext,
) -> (
    Entity<WorkspaceManager>,
    TestTerminalSessionRecords,
    &mut VisualTestContext,
) {
    workspace_manager_using(directory_selection_adapters(selections), cx)
}

/// Adapters whose System Directory Selection answers `selections` in order.
fn directory_selection_adapters(
    selections: impl IntoIterator<
        Item = Result<Option<PathBuf>, crate::directory_selection::DirectoryChooserError>,
    >,
) -> WorkspaceManagerAdapters {
    WorkspaceManagerAdapters {
        directory_selection: Rc::new(ScriptedDirectorySelection::new(selections)),
        ..workspace_adapters()
    }
}

fn temporary_directory(name: &str) -> PathBuf {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!("spaceterm-workspace-manager-{name}-{nonce}"))
}

fn test_alert(id: &'static str) -> Alert<&'static str> {
    Alert::new(
        ModalId::new(id),
        "Application integration alert",
        "Application Integration",
        "Confirm the modal integration behavior.",
        vec![
            ModalAction::new(
                "acknowledge",
                "OK",
                ModalActionRole::Affirmative,
                "acknowledge",
            )
            .default_action(true),
        ],
    )
}

fn present_test_alert(
    manager: &Entity<WorkspaceManager>,
    id: &'static str,
    cx: &mut VisualTestContext,
) -> ModalPresentationHandle {
    cx.update(|window, cx| {
        manager
            .update(cx, |_, cx| test_alert(id).present(window, cx, |_, _| {}))
            .expect("test alert should present")
    })
}

/// Pins the active Local Workspace through the Directory Picker's hand-off to System Directory
/// Selection.
fn choose_pin_directory(manager: &Entity<WorkspaceManager>, cx: &mut VisualTestContext) {
    cx.update(|window, cx| {
        manager.update(cx, |manager, cx| {
            manager.choose_pin_directory(manager.workspaces.active_id(), window, cx);
        })
    });
    cx.run_until_parked();
    click("directory-picker-confirm-menu", cx);
    click(
        "command-palette-primary-menu-directory-picker-system-selection",
        cx,
    );
}

fn open_workspace_switcher(cx: &mut VisualTestContext) {
    cx.simulate_keystrokes("cmd-shift-k");
    cx.run_until_parked();
}

fn open_workspace_switcher_for_creation(cx: &mut VisualTestContext) {
    open_workspace_switcher(cx);
    cx.simulate_keystrokes("f r e s h space w o r k s p a c e");
    cx.run_until_parked();
}
#[gpui::test]
fn application_rtl_locale_installation_should_mirror_production_modal_footer(
    cx: &mut TestAppContext,
) {
    cx.update(|cx| crate::ui::init_with_text_direction(cx, TextDirection::RightToLeft))
        .expect("UI initialization should succeed");
    let records = TestTerminalSessionRecords::default();
    let session_factory: Rc<dyn TerminalSessionFactory> =
        Rc::new(core_sessions(records).with_fallback_title("zsh"));
    let (manager, cx) = cx.add_window_view(|window, cx| {
        local_core_manager(
            session_factory,
            std::env::temp_dir(),
            workspace_adapters(),
            SidebarState::Expanded,
            window,
            cx,
        )
    });
    let dialog = Dialog::new(
        ModalId::new("rtl-application-modal"),
        "RTL application modal",
        "RTL Application Modal",
        vec![
            ModalAction::new(
                "save",
                "Save",
                ModalActionRole::Affirmative,
                "rtl-application-save",
            )
            .default_action(true),
            ModalAction::new(
                "cancel",
                "Cancel",
                ModalActionRole::Cancel,
                "rtl-application-cancel",
            ),
        ],
        DialogInitialFocus::Action("save"),
    )
    .description("Verify installed locale behavior.");
    let _completion = cx.update(|window, cx| {
        manager.update(cx, |manager, cx| {
            manager.focus(window, cx);
            dialog
                .present(
                    window,
                    cx,
                    |_, _, _| DialogCloseDecision::Deny {
                        first_invalid: None,
                    },
                    |_, _| {},
                )
                .expect("application integration Dialog should present")
        })
    });
    cx.run_until_parked();

    let save = cx
        .debug_bounds("modal-action-rtl-application-save")
        .expect("Save should render");
    let cancel = cx
        .debug_bounds("modal-action-rtl-application-cancel")
        .expect("Cancel should render");
    let policy_is_rtl = cx.update(|_, cx| {
        *cx.global::<spaceterm_ui::ModalDesktopPolicy>()
            == spaceterm_ui::ModalDesktopPolicy::mac_os()
                .with_text_direction(TextDirection::RightToLeft)
    });

    assert!(
        policy_is_rtl && save.left() < cancel.left(),
        "RTL production bounds were save={save:?}, cancel={cancel:?}"
    );
}

#[gpui::test]
fn workspace_modal_mount_blocks_and_restores_terminal_input(cx: &mut TestAppContext) {
    let (manager, _, cx) = workspace_manager(cx);
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    let view = manager.read_with(cx, |manager, cx| {
        manager
            .workspaces
            .active()
            .payload()
            .read(cx)
            .active_tab_view()
    });
    let focused_pane = view.read_with(cx, |view, _| view.focused_pane_id());
    let focused_before =
        cx.update(|window, cx| view.read(cx).focused_terminal_has_input_focus(window, cx));

    let presentation = present_test_alert(&manager, "root-layer-alert", cx);
    cx.run_until_parked();
    let modal_state = cx.update(|window, cx| {
        let view = view.read(cx);
        (
            view.focused_pane_id(),
            view.focused_terminal_has_input_focus(window, cx),
        )
    });

    assert!(cx.debug_bounds("spaceterm-modal-root").is_some());
    let selector: &'static str =
        format!("modal-surface-{}", presentation.presentation_id().value()).leak();
    assert!(cx.debug_bounds(selector).is_some());
    assert_eq!((focused_before, modal_state), (true, (focused_pane, false)));

    cx.update(|window, cx| {
        presentation
            .dismiss(window, cx)
            .expect("root integration modal should dismiss")
    });
    cx.run_until_parked();
    let restored = cx.update(|window, cx| {
        let view = view.read(cx);
        (
            view.focused_pane_id(),
            view.focused_terminal_has_input_focus(window, cx),
        )
    });

    assert_eq!(restored, (focused_pane, true));
}

#[gpui::test]
fn workspace_switcher_reentry_should_not_steal_focus_from_an_active_modal(cx: &mut TestAppContext) {
    let (manager, _, cx) = workspace_manager(cx);
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    open_workspace_switcher(cx);
    let presentation = present_test_alert(&manager, "workspace-switcher-modal-priority", cx);
    cx.run_until_parked();
    cx.update(|window, cx| {
        manager.update(cx, |manager, cx| {
            manager.open_workspace_switcher(window, cx);
            manager.open_workspace_switcher(window, cx);
        });
    });
    cx.run_until_parked();
    assert!(cx.update(|window, cx| window_modal_is_open(window, cx)));
    assert!(!cx.update(|window, cx| window_combo_box_is_open(window, cx)));
    assert!(
        cx.debug_bounds("modal-action-acknowledge-keyboard-focus")
            .is_some()
    );
    cx.update(|window, cx| presentation.dismiss(window, cx).unwrap());
    cx.run_until_parked();
    assert!(!cx.update(|window, cx| window_modal_is_open(window, cx)));
}

#[gpui::test]
fn queued_modals_should_preserve_focused_pane_and_restore_terminal_input_focus(
    cx: &mut TestAppContext,
) {
    let (manager, records, cx) = workspace_manager(cx);
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    let view = manager.read_with(cx, |manager, cx| {
        manager
            .workspaces
            .active()
            .payload()
            .read(cx)
            .active_tab_view()
    });
    let focused_pane = view.read_with(cx, |view, _| view.focused_pane_id());
    let before = cx.update(|window, cx| {
        (
            view.read(cx).focused_pane_id(),
            view.read(cx).focused_terminal_has_input_focus(window, cx),
        )
    });
    let command_count = records.commands().len();

    let first = present_test_alert(&manager, "queued-modal-first", cx);
    cx.run_until_parked();
    let active = cx.update(|window, cx| {
        (
            view.read(cx).focused_pane_id(),
            view.read(cx).focused_terminal_has_input_focus(window, cx),
        )
    });
    let second = present_test_alert(&manager, "queued-modal-second", cx);
    cx.run_until_parked();
    let queued = cx.update(|window, cx| {
        (
            view.read(cx).focused_pane_id(),
            view.read(cx).focused_terminal_has_input_focus(window, cx),
        )
    });

    cx.update(|window, cx| {
        first
            .dismiss(window, cx)
            .expect("first queued modal should dismiss")
    });
    cx.run_until_parked();
    let promoted = cx.update(|window, cx| {
        (
            view.read(cx).focused_pane_id(),
            view.read(cx).focused_terminal_has_input_focus(window, cx),
        )
    });

    cx.update(|window, cx| {
        second
            .dismiss(window, cx)
            .expect("promoted modal should dismiss")
    });
    cx.run_until_parked();
    let restored = cx.update(|window, cx| {
        (
            view.read(cx).focused_pane_id(),
            view.read(cx).focused_terminal_has_input_focus(window, cx),
        )
    });
    let focus_reports = records
        .commands()
        .into_iter()
        .skip(command_count)
        .filter_map(|call| match call.command {
            RecordedCommand::Focus(focused) => Some(focused),
            _ => None,
        })
        .collect::<Vec<_>>();

    assert_eq!(
        (before, active, queued, promoted, restored, focus_reports),
        (
            (focused_pane, true),
            (focused_pane, false),
            (focused_pane, false),
            (focused_pane, false),
            (focused_pane, true),
            vec![false, true],
        )
    );
}

#[gpui::test]
fn simultaneous_modals_should_block_and_restore_terminal_input_focus_per_operating_system_window(
    cx: &mut TestAppContext,
) {
    cx.update(crate::ui::init)
        .expect("UI initialization should succeed");
    let first_records = TestTerminalSessionRecords::default();
    let second_records = TestTerminalSessionRecords::default();
    let first_factory: Rc<dyn TerminalSessionFactory> =
        Rc::new(core_sessions(first_records.clone()).with_fallback_title("zsh"));
    let second_factory: Rc<dyn TerminalSessionFactory> =
        Rc::new(core_sessions(second_records.clone()).with_fallback_title("zsh"));
    let first = cx.add_window(|window, cx| {
        local_core_manager(
            first_factory,
            PathBuf::from("/Users/first"),
            workspace_adapters(),
            SidebarState::Expanded,
            window,
            cx,
        )
    });
    let second = cx.add_window(|window, cx| {
        local_core_manager(
            second_factory,
            PathBuf::from("/Users/second"),
            workspace_adapters(),
            SidebarState::Expanded,
            window,
            cx,
        )
    });

    let first_view = first
        .update(cx, |manager, window, cx| {
            window.activate_window();
            manager.focus(window, cx);
            manager
                .workspaces
                .active()
                .payload()
                .read(cx)
                .active_tab_view()
        })
        .expect("first Operating-System Window should remain available");
    cx.run_until_parked();
    let first_focused_pane = first_view.read_with(cx, |view, _| view.focused_pane_id());
    let first_before = first
        .update(cx, |_, window, cx| {
            first_view
                .read(cx)
                .focused_terminal_has_input_focus(window, cx)
        })
        .expect("first Operating-System Window should remain available");
    let first_command_count = first_records.commands().len();
    let first_presentation = first
        .update(cx, |_, window, cx| {
            test_alert("first-window-modal").present(window, cx, |_, _| {})
        })
        .expect("first Operating-System Window should remain available")
        .expect("first Operating-System Window should present its modal");
    cx.run_until_parked();

    let second_view = second
        .update(cx, |manager, window, cx| {
            window.activate_window();
            manager.focus(window, cx);
            manager
                .workspaces
                .active()
                .payload()
                .read(cx)
                .active_tab_view()
        })
        .expect("second Operating-System Window should remain available");
    cx.run_until_parked();
    let second_focused_pane = second_view.read_with(cx, |view, _| view.focused_pane_id());
    let second_before = second
        .update(cx, |_, window, cx| {
            second_view
                .read(cx)
                .focused_terminal_has_input_focus(window, cx)
        })
        .expect("second Operating-System Window should remain available");
    let second_command_count = second_records.commands().len();
    let second_presentation = second
        .update(cx, |_, window, cx| {
            test_alert("second-window-modal").present(window, cx, |_, _| {})
        })
        .expect("second Operating-System Window should remain available")
        .expect("second Operating-System Window should present its modal");
    cx.run_until_parked();

    let first_blocked = first
        .update(cx, |_, window, cx| {
            let view = first_view.read(cx);
            (
                view.focused_pane_id(),
                view.focused_terminal_has_input_focus(window, cx),
            )
        })
        .expect("first Operating-System Window should remain available");
    let second_blocked = second
        .update(cx, |_, window, cx| {
            let view = second_view.read(cx);
            (
                view.focused_pane_id(),
                view.focused_terminal_has_input_focus(window, cx),
            )
        })
        .expect("second Operating-System Window should remain available");

    first
        .update(cx, |_, window, cx| {
            window.activate_window();
            first_presentation.dismiss(window, cx)
        })
        .expect("first Operating-System Window should remain available")
        .expect("first Operating-System Window modal should dismiss");
    cx.run_until_parked();
    let first_restored = first
        .update(cx, |_, window, cx| {
            let view = first_view.read(cx);
            (
                view.focused_pane_id(),
                view.focused_terminal_has_input_focus(window, cx),
            )
        })
        .expect("first Operating-System Window should remain available");
    let second_still_blocked = second
        .update(cx, |_, window, cx| {
            let view = second_view.read(cx);
            (
                view.focused_pane_id(),
                view.focused_terminal_has_input_focus(window, cx),
            )
        })
        .expect("second Operating-System Window should remain available");
    let first_focus_reports = first_records
        .commands()
        .into_iter()
        .skip(first_command_count)
        .filter_map(|call| match call.command {
            RecordedCommand::Focus(focused) => Some(focused),
            _ => None,
        })
        .collect::<Vec<_>>();
    let second_focus_reports_while_blocked = second_records
        .commands()
        .into_iter()
        .skip(second_command_count)
        .filter_map(|call| match call.command {
            RecordedCommand::Focus(focused) => Some(focused),
            _ => None,
        })
        .collect::<Vec<_>>();

    assert_eq!(
        (
            first_before,
            second_before,
            first_blocked,
            second_blocked,
            first_restored,
            second_still_blocked,
            first_focus_reports,
            second_focus_reports_while_blocked,
        ),
        (
            true,
            true,
            (first_focused_pane, false),
            (second_focused_pane, false),
            (first_focused_pane, true),
            (second_focused_pane, false),
            vec![false, true],
            vec![false],
        )
    );

    second
        .update(cx, |_, window, cx| {
            window.activate_window();
            second_presentation.dismiss(window, cx)
        })
        .expect("second Operating-System Window should remain available")
        .expect("second Operating-System Window modal should dismiss");
    cx.run_until_parked();
    let second_restored = second
        .update(cx, |_, window, cx| {
            let view = second_view.read(cx);
            (
                view.focused_pane_id(),
                view.focused_terminal_has_input_focus(window, cx),
            )
        })
        .expect("second Operating-System Window should remain available");
    let second_focus_reports = second_records
        .commands()
        .into_iter()
        .skip(second_command_count)
        .filter_map(|call| match call.command {
            RecordedCommand::Focus(focused) => Some(focused),
            _ => None,
        })
        .collect::<Vec<_>>();

    assert_eq!(
        (second_restored, second_focus_reports),
        ((second_focused_pane, true), vec![false, true])
    );
}

#[gpui::test]
fn cancelled_directory_selection_fallback_should_leave_hierarchy_unchanged(
    cx: &mut TestAppContext,
) {
    let (manager, records, cx) = workspace_manager_with_directory_selection([Ok(None)], cx);
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    let view = manager.read_with(cx, |manager, cx| {
        manager
            .workspaces
            .active()
            .payload()
            .read(cx)
            .active_tab_view()
    });
    let terminal_focused = |cx: &mut VisualTestContext| {
        cx.update(|window, cx| view.read(cx).focused_terminal_has_input_focus(window, cx))
    };
    assert!(terminal_focused(cx));

    choose_pin_directory(&manager, cx);

    assert_eq!(
        manager.read_with(cx, |manager, _| manager.workspaces.len()),
        1
    );
    assert_eq!(records.starts().len(), 1);
    assert!(
        terminal_focused(cx),
        "cancelling System Directory Selection left the terminal without focus"
    );
}

#[gpui::test]
fn hiding_the_sidebar_should_keep_the_top_combo_box_and_its_focus_blocker(cx: &mut TestAppContext) {
    let (manager, _, cx) = workspace_manager(cx);
    click("workspace-switcher", cx);

    cx.simulate_keystrokes("cmd-b");
    cx.run_until_parked();

    assert_eq!(
        cx.update(|window, cx| {
            (
                manager.read(cx).sidebar.read(cx).layout().visible,
                window_combo_box_is_open(window, cx),
                manager.read(cx).terminal_focus_blocker(window, cx),
            )
        }),
        (false, true, Some(TerminalFocusBlocker::CommandPalette))
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(
        cx.update(|window, cx| manager.read(cx).terminal_focus_blocker(window, cx)),
        None
    );
}

#[gpui::test]
fn failed_pin_activation_should_report_the_error_without_changing_the_hierarchy(
    cx: &mut TestAppContext,
) {
    let project = temporary_directory("activation-failure");
    fs::create_dir_all(&project).unwrap();
    let (manager, records, cx) =
        workspace_manager_with_directory_selection([Ok(Some(project.clone()))], cx);
    cx.update(|window, cx| {
        manager.update(cx, |manager, cx| {
            let workspace_id = manager.workspaces.active_id();
            manager.transient.pin_target = Some(PinTarget::Workspace(workspace_id));
            manager.choose_local_pin_directory(PinTarget::Workspace(workspace_id), window, cx);
            // Selection validation retains its valid authority; activation independently fails.
            manager.local_filesystem = LocalFilesystemAuthority::testing_with_failure(
                crate::platform::local_filesystem::LocalFilesystemError::Capacity,
            );
        })
    });
    cx.run_until_parked();

    assert_eq!(records.starts().len(), 1);
    assert_eq!(
        local_core(cx).edits.applied_inventory().workspaces[0].pinned_directory,
        None,
        "the server pins nothing"
    );
    assert!(
        cx.debug_bounds("modal-action-workspace-pin-error-ok")
            .is_some()
    );
    click("modal-action-workspace-pin-error-ok", cx);
    cx.run_until_parked();
    assert_eq!(
        cx.update(|window, cx| manager.read(cx).terminal_focus_blocker(window, cx)),
        None
    );
    fs::remove_dir_all(project).unwrap();
}

#[gpui::test]
fn a_local_workspace_should_pin_the_directory_typed_in_the_directory_picker(
    cx: &mut TestAppContext,
) {
    let project = temporary_directory("local-picker");
    fs::create_dir_all(&project).unwrap();
    let (manager, _, cx) = workspace_manager_with_directory_selection([], cx);
    cx.update(|window, cx| {
        manager.update(cx, |manager, cx| {
            manager.choose_pin_directory(manager.workspaces.active_id(), window, cx);
        })
    });
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("command-palette-query-prefix").is_none(),
        "a local path should not name a machine"
    );

    cx.simulate_keystrokes("cmd-a");
    cx.simulate_input(&format!("{}/", project.to_str().unwrap()));
    cx.run_until_parked();
    cx.simulate_keystrokes("cmd-enter");
    cx.run_until_parked();

    let pinned = local_core(cx).edits.applied_inventory().workspaces[0]
        .pinned_directory
        .clone();
    assert_eq!(
        pinned,
        Some(project.clone()),
        "the server pins the directory"
    );
    assert!(manager.read_with(cx, |manager, _| manager.pin_picker.is_none()));
    fs::remove_dir_all(project).unwrap();
}

fn confirm_directory_picker_path(path: &str, cx: &mut VisualTestContext) {
    cx.simulate_keystrokes("cmd-a");
    cx.simulate_input(path);
    cx.run_until_parked();
    cx.simulate_keystrokes("cmd-enter");
    cx.run_until_parked();
}

#[gpui::test]
fn unusable_directory_selection_should_not_pin_the_workspace(cx: &mut TestAppContext) {
    let missing = temporary_directory("missing");
    let (manager, records, cx) =
        workspace_manager_with_directory_selection([Ok(Some(missing))], cx);

    choose_pin_directory(&manager, cx);

    assert_eq!(
        manager.read_with(cx, |manager, _| manager.workspaces.len()),
        1
    );
    assert_eq!(records.starts().len(), 1);
    assert_eq!(
        local_core(cx).edits.applied_inventory().workspaces[0].pinned_directory,
        None,
        "the server pins nothing"
    );
    assert!(
        cx.debug_bounds("modal-action-workspace-pin-error-ok")
            .is_some()
    );
}

#[gpui::test]
fn workspace_switcher_should_open_and_block_terminal_input_focus(cx: &mut TestAppContext) {
    let (manager, _, cx) = workspace_manager(cx);

    click("workspace-switcher", cx);

    let state = cx.update(|window, cx| {
        let manager = manager.read(cx);
        (
            window_combo_box_is_open(window, cx),
            manager.terminal_focus_blocker(window, cx),
            manager
                .workspaces
                .active()
                .payload()
                .read(cx)
                .focused_terminal_is_focused(window, cx),
        )
    });
    assert_eq!(
        state,
        (true, Some(TerminalFocusBlocker::CommandPalette), false)
    );
    assert!(cx.debug_bounds("combo-box-panel").is_some());

    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    open_workspace_switcher(cx);
    assert_eq!(
        cx.update(|window, cx| manager.read(cx).terminal_focus_blocker(window, cx)),
        Some(TerminalFocusBlocker::CommandPalette)
    );
}

#[gpui::test]
fn workspace_switcher_should_replace_an_open_workspace_context_menu(cx: &mut TestAppContext) {
    let (manager, _, cx) = workspace_manager(cx);
    right_click("workspace-row-1-active", cx);
    assert!(cx.debug_bounds("menu-panel-0").is_some());

    cx.update(|window, cx| {
        manager.update(cx, |manager, cx| {
            manager.open_workspace_switcher(window, cx);
        });
    });
    cx.run_until_parked();

    redraw(cx);
    assert!(cx.debug_bounds("menu-panel-0").is_none());
    assert!(cx.debug_bounds("combo-box-panel").is_some());
    assert!(manager.read_with(cx, |manager, cx| { !manager.sidebar.read(cx).menu_open() }));

    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    let restored = cx.update(|window, cx| {
        let manager = manager.read(cx);
        (
            manager.sidebar.read(cx).is_focused(window),
            manager.terminal_focus_blocker(window, cx),
        )
    });
    assert_eq!(
        restored,
        (false, None),
        "closing the replacement palette returns focus to the Pane the menu displaced"
    );
}

#[gpui::test]
fn workspace_switcher_from_inline_rename_should_restore_sidebar_focus(cx: &mut TestAppContext) {
    let (manager, _, cx) = workspace_manager(cx);
    right_click("workspace-row-1-active", cx);
    click("workspace-menu-row-rename", cx);
    assert!(cx.update(|window, cx| manager.read(cx).sidebar.read(cx).rename_is_focused(window)));

    cx.update(|window, cx| {
        manager.update(cx, |manager, cx| {
            manager.open_workspace_switcher(window, cx);
        });
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    let restored = cx.update(|window, cx| {
        let manager = manager.read(cx);
        (
            !manager.sidebar.read(cx).is_renaming(),
            manager.sidebar.read(cx).is_focused(window),
            manager.terminal_focus_blocker(window, cx),
        )
    });
    assert_eq!(restored, (true, true, Some(TerminalFocusBlocker::Sidebar)));
}

#[gpui::test]
fn workspace_switcher_escape_should_restore_terminal_focus(cx: &mut TestAppContext) {
    let (manager, _, cx) = workspace_manager(cx);
    let terminal_was_focused = cx.update(|window, cx| {
        manager
            .read(cx)
            .workspaces
            .active()
            .payload()
            .read(cx)
            .focused_terminal_is_focused(window, cx)
    });

    click("workspace-switcher", cx);
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    let restored = cx.update(|window, cx| {
        let manager = manager.read(cx);
        (
            window_combo_box_is_open(window, cx),
            manager.terminal_focus_blocker(window, cx),
            manager
                .workspaces
                .active()
                .payload()
                .read(cx)
                .focused_terminal_is_focused(window, cx),
        )
    });
    assert_eq!(
        (terminal_was_focused, restored),
        (true, (false, None, true))
    );
    assert!(!cx.update(|window, cx| window_combo_box_is_open(window, cx)));
}

#[gpui::test]
fn open_workspace_switcher_should_remove_a_workspace_after_its_final_terminal_session_exits(
    cx: &mut TestAppContext,
) {
    let (manager, _records, cx) = workspace_manager(cx);
    let core = local_core(cx);
    let inactive_pane = core.edits.applied_inventory().workspaces[0].tabs[0].root_pane;
    publish_workspace(cx);
    cx.run_until_parked();
    manager.update(cx, |manager, cx| {
        manager
            .workspaces
            .rename_workspace(WorkspaceId::new(1), "Alpha Workspace".to_owned())
            .expect("the inactive Workspace must remain owned");
        cx.notify();
    });

    click("workspace-switcher", cx);
    cx.simulate_keystrokes("a l p h a");
    cx.run_until_parked();
    assert!(cx.debug_bounds("workspace-switcher-result-1").is_some());

    core.edits.exit_pane(inactive_pane);
    cx.run_until_parked();

    let state = manager.read_with(cx, |manager, _| {
        (
            manager.workspaces.workspace(WorkspaceId::new(1)).is_none(),
            manager.workspaces.active_id(),
        )
    });
    assert_eq!(state, (true, WorkspaceId::new(2)));
    assert!(
        cx.update(|window, cx| window_combo_box_is_open(window, cx)),
        "the open switcher stays open without the removed Workspace"
    );
}

#[gpui::test]
fn workspace_switcher_selection_should_activate_the_matching_workspace(cx: &mut TestAppContext) {
    let (manager, _, cx) = workspace_manager(cx);
    publish_workspace(cx);
    cx.run_until_parked();
    manager.update(cx, |manager, cx| {
        manager
            .workspaces
            .rename_workspace(WorkspaceId::new(1), "Alpha Workspace".to_owned())
            .unwrap();
        manager
            .workspaces
            .rename_workspace(WorkspaceId::new(2), "Beta Workspace".to_owned())
            .unwrap();
        cx.notify();
    });

    click("workspace-switcher", cx);
    cx.simulate_keystrokes("a l p h a enter");
    cx.run_until_parked();

    let state = cx.update(|window, cx| {
        let manager = manager.read(cx);
        (
            manager.workspaces.active_id(),
            window_combo_box_is_open(window, cx),
            manager.terminal_focus_blocker(window, cx),
            manager
                .workspaces
                .active()
                .payload()
                .read(cx)
                .focused_terminal_is_focused(window, cx),
        )
    });
    assert_eq!(state, (WorkspaceId::new(1), false, None, true));
}

#[gpui::test]
fn sidebar_should_keep_creation_actions_at_the_bottom_without_a_header(cx: &mut TestAppContext) {
    let (_, _, cx) = workspace_manager(cx);
    assert!(cx.debug_bounds("workspace-sidebar-header").is_none());
    assert!(cx.debug_bounds("search-workspaces-button").is_none());
    let sidebar = cx.debug_bounds("workspace-sidebar").unwrap();
    let row = cx.debug_bounds("workspace-row-1-active").unwrap();
    let list = cx.debug_bounds("workspace-list").unwrap();
    let button = cx.debug_bounds("workspace-sidebar-footer").unwrap();
    assert_eq!(row.top(), sidebar.top());
    assert!(row.bottom() < list.bottom());
    assert_eq!(button.top(), list.bottom());
    assert_eq!(button.bottom(), sidebar.bottom());
    let settings = cx.debug_bounds("open-settings-button").unwrap();
    let create = cx.debug_bounds("create-workspace-button").unwrap();
    assert_eq!(settings.center().y, create.center().y);
    assert!(create.right() <= button.right());
    // Settings is application scoped and the menu opposite it adds a Workspace, so the odd one
    // out stands alone at the leading end and the Create Workspace menu sits at the other.
    assert!(settings.left() >= button.left());
    assert!(settings.right() < create.left());
    assert!(
        settings.right() - button.left() < create.left() - settings.right(),
        "settings should stand apart from the Create Workspace menu, got {settings:?} beside \
         {create:?}"
    );
    // Both footer glyphs share one visual extent while their buttons keep the same hit target.
    for (icon_selector, target) in [
        ("open-settings-icon", settings),
        ("create-workspace-icon", create),
    ] {
        let icon = cx.debug_bounds(icon_selector).unwrap();
        assert_eq!(icon.size, gpui::size(px(15.0), px(15.0)));
        assert_eq!(target.size, gpui::size(px(28.0), px(28.0)));
        assert_eq!(icon.center(), target.center());
    }
}

#[gpui::test]
fn the_workspace_chooser_glyph_should_keep_one_size_across_sidebar_states(cx: &mut TestAppContext) {
    let (manager, _, cx) = workspace_manager(cx);
    assert!(manager.read_with(cx, |manager, cx| manager.sidebar.read(cx).layout().visible));

    let expected = cx.update(|_, cx| {
        crate::ui::appearance::chrome(cx)
            .icons
            .metrics(crate::ui::chrome_icons::IconRole::Chrome)
            .glyph_size
    });
    let opened = cx.debug_bounds("workspace-switcher-icon").unwrap();
    assert_eq!(
        opened.size,
        gpui::size(expected, expected),
        "the chooser should take the top chrome's icon size, got {opened:?}"
    );

    click("toggle-sidebar-button", cx);
    let closed = cx.debug_bounds("workspace-switcher-icon").unwrap();

    assert_eq!(
        closed.size, opened.size,
        "the chooser's glyph should not resize with the sidebar, got {closed:?} then {opened:?}"
    );
}

#[gpui::test]
fn sidebar_settings_button_should_request_the_application_settings_action(cx: &mut TestAppContext) {
    let (_, _, cx) = workspace_manager(cx);
    let requests = std::rc::Rc::new(std::cell::Cell::new(0usize));
    cx.update(|_, cx| {
        let requests = requests.clone();
        cx.on_action(
            move |_: &crate::ui::settings_window::OpenSettings, _: &mut gpui::App| {
                requests.set(requests.get() + 1);
            },
        );
    });

    click("open-settings-button", cx);
    cx.run_until_parked();

    assert_eq!(requests.get(), 1, "the cog should ask for Settings");
}

fn click(selector: &'static str, cx: &mut VisualTestContext) {
    let position = cx
        .debug_bounds(selector)
        .map(|bounds| bounds.center())
        .unwrap_or_else(|| panic!("{selector} was not rendered"));
    cx.simulate_mouse_move(position, None, Modifiers::none());
    cx.simulate_click(position, Modifiers::none());
    cx.run_until_parked();
}

fn click_create_workspace_menu(entry: &'static str, cx: &mut VisualTestContext) {
    click("create-workspace-button", cx);
    click(entry, cx);
}

fn press_return(cx: &mut VisualTestContext) {
    let keystroke = Keystroke::parse("enter").unwrap_or_default();
    cx.simulate_event(KeyDownEvent {
        keystroke: keystroke.clone(),
        prefer_character_input: false,
        is_held: false,
    });
    cx.simulate_event(KeyUpEvent { keystroke });
    cx.run_until_parked();
}

fn redraw(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
}

fn active_tab_manager(
    manager: &Entity<WorkspaceManager>,
    cx: &VisualTestContext,
) -> (WorkspaceId, Entity<TabManager>) {
    manager.read_with(cx, |manager, _| {
        let workspace = manager.workspaces.active();
        (workspace.id(), workspace.payload().clone())
    })
}

#[gpui::test]
fn native_application_quit_should_not_compete_with_an_in_app_close_confirmation(
    cx: &mut TestAppContext,
) {
    let (manager, _, application_quit, cx) = workspace_manager_with_application_actions(cx);
    redraw(cx);
    let pending = |cx: &mut VisualTestContext| {
        manager.read_with(cx, |manager, _| {
            manager
                .close_confirmation
                .pending()
                .map(|pending| pending.target)
        })
    };

    cx.simulate_keystrokes("ctrl-cmd-w");
    cx.run_until_parked();
    let workspace = Some(CloseTarget::KillWorkspace(WorkspaceId::new(1)));
    assert_eq!(pending(cx), workspace);
    cx.simulate_keystrokes("cmd-q");
    cx.run_until_parked();
    assert_eq!(pending(cx), workspace);
    assert!(!cx.has_pending_prompt());
    // Command-Q leaves the window's own confirmation to answer first.
    assert_eq!(application_quit.requests(), 0);
    click("modal-action-close-cancel", cx);
}

#[gpui::test]
fn command_q_without_a_status_area_confirms_actual_exit(cx: &mut TestAppContext) {
    let (_, records, application_quit, cx) = workspace_manager_with_application_actions(cx);
    redraw(cx);
    cx.simulate_keystrokes("cmd-q");
    cx.run_until_parked();
    let name = crate::application_identity::ApplicationIdentity::current().display_name();
    let (title, detail) = cx.pending_prompt().expect("actual exit always asks");
    assert_eq!(title, format!("Quit {name}?"));
    assert_eq!(
        detail, "Your Terminal Sessions keep running, so everything is where you left it.",
        "with no status area, the quit prompt names only what keeps running"
    );
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();
    assert_eq!(cx.update(|_, cx| cx.windows().len()), 1);
    assert!(records.dropped_session_ids().is_empty());
    assert_eq!(application_quit.confirmations(), 0);
    cx.simulate_keystrokes("cmd-q");
    cx.run_until_parked();
    cx.simulate_prompt_answer("Quit");
    cx.run_until_parked();
    assert_eq!(application_quit.confirmations(), 1);
}

#[gpui::test]
fn quit_action_should_cancel_safely_and_confirm_once(cx: &mut TestAppContext) {
    let (manager, records, application_quit, cx) = workspace_manager_with_application_actions(cx);
    redraw(cx);
    cx.dispatch_action(crate::app::QuitApplication);
    cx.run_until_parked();
    assert!(cx.has_pending_prompt());
    assert_eq!(application_quit.requests(), 1);
    assert_eq!(
        application_quit.simulate_native_request(
            crate::platform::application_quit::ApplicationQuitRequest::Exit
        ),
        crate::platform::application_quit::ApplicationQuitDecision::Cancel
    );
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();
    assert!(!cx.has_pending_prompt());
    assert!(records.dropped_session_ids().is_empty());

    cx.dispatch_action(crate::app::QuitApplication);
    cx.run_until_parked();
    assert!(cx.has_pending_prompt());
    cx.simulate_prompt_answer("Cancel");
    cx.run_until_parked();
    assert!(records.dropped_session_ids().is_empty());

    assert_eq!(
        application_quit.simulate_native_request(
            crate::platform::application_quit::ApplicationQuitRequest::Exit
        ),
        crate::platform::application_quit::ApplicationQuitDecision::Cancel
    );
    cx.run_until_parked();
    assert!(cx.has_pending_prompt());
    cx.simulate_prompt_answer("Quit");
    cx.run_until_parked();

    assert_eq!(application_quit.requests(), 4);
    assert_eq!(application_quit.confirmations(), 1);
    assert!(manager.read_with(cx, |manager, _| {
        manager.close_confirmation.pending().is_none()
    }));
}

fn right_click(selector: &'static str, cx: &mut VisualTestContext) {
    let position = cx
        .debug_bounds(selector)
        .map(|bounds| bounds.center())
        .unwrap_or_else(|| panic!("{selector} was not rendered"));
    cx.simulate_mouse_move(position, None, Modifiers::none());
    cx.simulate_mouse_down(position, MouseButton::Right, Modifiers::none());
    cx.simulate_mouse_up(position, MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
}

#[gpui::test]
fn chrome_mouse_down_handoff_should_restore_terminal_focus_without_a_pointer_release(
    cx: &mut TestAppContext,
) {
    let (manager, platform, cx) = workspace_manager_with_operating_system_window_drag_platform(cx);
    platform.handoff_on_press();
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();

    // Both Chrome owners use the same native adapter but retain their own interaction status.
    for selector in ["workspace-top-chrome-drag-region", "tab-bar-drag-region"] {
        let bounds = cx
            .debug_bounds(selector)
            .expect("Chrome drag region must be rendered");
        let press = bounds.center();
        cx.simulate_mouse_down(press, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        assert!(
            cx.update(|window, cx| {
                manager
                    .read(cx)
                    .workspaces
                    .active()
                    .payload()
                    .read(cx)
                    .focused_terminal_has_input_focus(window, cx)
            }),
            "Terminal Input Focus did not recover after {selector}; native counts: {:?}",
            platform.counts()
        );
        assert!(cx.update(|window, cx| {
            manager
                .update(cx, |manager, cx| manager.native_service_status(window, cx))
                .capabilities
                .return_text
        }));
    }

    assert_eq!(platform.counts(), (2, 2, 2));
}

#[gpui::test]
fn workspace_chrome_should_forward_threshold_crossing_and_double_activation_to_platform_policy(
    cx: &mut TestAppContext,
) {
    let (_manager, platform, cx) = workspace_manager_with_operating_system_window_drag_platform(cx);
    let chrome = cx
        .debug_bounds("workspace-top-chrome-drag-region")
        .expect("Workspace drag region must be rendered")
        .center();

    cx.simulate_mouse_down(chrome, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        point(chrome.x + px(2.0), chrome.y),
        MouseButton::Left,
        Modifiers::none(),
    );
    cx.simulate_mouse_move(
        point(chrome.x + px(8.0), chrome.y),
        MouseButton::Left,
        Modifiers::none(),
    );
    cx.simulate_mouse_move(
        point(chrome.x + px(16.0), chrome.y),
        MouseButton::Left,
        Modifiers::none(),
    );
    cx.simulate_mouse_up(chrome, MouseButton::Left, Modifiers::none());
    cx.simulate_event(MouseDownEvent {
        button: MouseButton::Left,
        position: chrome,
        modifiers: Modifiers::none(),
        click_count: 2,
        first_mouse: false,
    });
    cx.simulate_event(MouseUpEvent {
        button: MouseButton::Left,
        position: chrome,
        modifiers: Modifiers::none(),
        click_count: 2,
    });

    assert_eq!(platform.counts(), (1, 1, 1));
    assert_eq!(
        cx.window_requests(),
        vec![gpui::TestWindowRequest::TitlebarDoubleClick {
            is_resizable: true,
            is_minimizable: true
        }]
    );
}

#[gpui::test]
fn workspace_top_chrome_should_restore_after_release_outside_its_hitbox(cx: &mut TestAppContext) {
    let (manager, records, cx) = workspace_manager(cx);
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    let command_count = records.commands().len();
    let chrome = cx
        .debug_bounds("workspace-top-chrome")
        .expect("Workspace top chrome must be rendered")
        .center();
    let outside = cx
        .debug_bounds("tab-manager-content")
        .expect("Tab content must be rendered")
        .center();

    cx.simulate_mouse_down(chrome, MouseButton::Left, Modifiers::none());
    let services_blocked = cx.update(|window, cx| {
        manager.update(cx, |manager, cx| manager.native_service_status(window, cx))
    });
    manager.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();
    assert!(!services_blocked.capabilities.return_text);
    assert!(cx.update(|window, cx| {
        !manager
            .read(cx)
            .workspaces
            .active()
            .payload()
            .read(cx)
            .focused_terminal_has_input_focus(window, cx)
    }));

    cx.simulate_mouse_up(outside, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();

    let focus_edges = records
        .commands()
        .into_iter()
        .skip(command_count)
        .filter_map(|call| match call.command {
            RecordedCommand::Focus(focused) => Some((call.session_id, focused)),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(focus_edges, [(1, false), (1, true)]);
}

fn drag_to(selector: &'static str, destination_x: Pixels, cx: &mut VisualTestContext) {
    let start = cx
        .debug_bounds(selector)
        .map(|bounds| bounds.center())
        .unwrap_or_else(|| panic!("{selector} was not rendered"));
    let destination = point(destination_x, start.y);
    let drag_start = if destination_x >= start.x {
        point(start.x + px(12.0), start.y)
    } else {
        point(start.x - px(12.0), start.y)
    };
    cx.simulate_mouse_move(start, None, Modifiers::none());
    cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(drag_start, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(destination, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(destination, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
}

#[gpui::test]
fn sidebar_should_share_one_resize_edge_across_top_chrome_and_body(cx: &mut TestAppContext) {
    let (_manager, _records, cx) = workspace_manager(cx);
    let chrome_height = top_chrome_height(cx);

    let root = cx
        .debug_bounds("workspace-manager")
        .expect("the Workspace manager was not rendered");
    let chrome = cx
        .debug_bounds("workspace-top-chrome")
        .expect("the fixed top-left chrome was not rendered");
    let sidebar = cx
        .debug_bounds("workspace-sidebar")
        .expect("the Workspace sidebar was not rendered");
    let active_row = cx
        .debug_bounds("workspace-row-1-active")
        .expect("the Active Workspace row was not rendered");
    let divider = cx
        .debug_bounds("workspace-sidebar-resize-handle-divider")
        .expect("the unified sidebar divider was not rendered");
    let content = cx
        .debug_bounds("tab-manager-content")
        .expect("the active Tab content was not rendered");

    assert_eq!(
        (
            chrome.size,
            sidebar.origin.x,
            sidebar.origin.y,
            sidebar.size.width,
            active_row.origin.x,
            active_row.size.width,
            divider.center().x,
            divider.origin.y,
            divider.size,
            content.origin.x,
        ),
        (
            gpui::size(px(WORKSPACE_SIDEBAR_DEFAULT_WIDTH), chrome_height),
            px(0.0),
            chrome_height,
            px(WORKSPACE_SIDEBAR_DEFAULT_WIDTH),
            px(0.0),
            px(WORKSPACE_SIDEBAR_DEFAULT_WIDTH),
            sidebar.origin.x + sidebar.size.width,
            root.origin.y,
            gpui::size(px(CHROME_DIVIDER_SIZE), root.size.height),
            px(WORKSPACE_SIDEBAR_DEFAULT_WIDTH),
        )
    );
}

#[gpui::test]
fn sidebar_divider_hover_should_preserve_full_height_hairline_geometry(cx: &mut TestAppContext) {
    let (_manager, _records, cx) = workspace_manager(cx);
    let root = cx
        .debug_bounds("workspace-manager")
        .expect("the Workspace manager was not rendered");
    let hitbox = cx
        .debug_bounds("workspace-sidebar-resize-handle-hitbox")
        .expect("the regular sidebar divider hitbox was not rendered");
    let spacious_hitbox = cx
        .debug_bounds("workspace-sidebar-resize-handle-spacious-hitbox")
        .expect("the spacious top-chrome hitbox was not rendered");
    assert_eq!(hitbox.size.width, px(8.0));
    assert_eq!(
        spacious_hitbox.size,
        gpui::size(px(16.0), top_chrome_height(cx))
    );
    let workspace_drag_target = cx
        .debug_bounds("workspace-top-chrome-drag-region-hitbox")
        .expect("the Workspace chrome drag target was not rendered");
    let window_drag_target = cx
        .debug_bounds("tab-bar-drag-region-hitbox")
        .expect("the Tab chrome drag target was not rendered");
    assert_eq!(
        (workspace_drag_target.right(), window_drag_target.left()),
        (spacious_hitbox.left(), spacious_hitbox.right())
    );
    let expected = gpui::size(px(CHROME_DIVIDER_SIZE), root.size.height);
    let top = spacious_hitbox.center();
    let body = point(hitbox.center().x, root.origin.y + root.size.height / 2.0);

    cx.simulate_mouse_move(top, None, Modifiers::none());
    cx.run_until_parked();
    let top_geometry = cx
        .debug_bounds("workspace-sidebar-resize-handle-divider")
        .expect("the hovered sidebar divider was not rendered")
        .size;
    cx.simulate_mouse_move(body, None, Modifiers::none());
    cx.run_until_parked();
    let body_geometry = cx
        .debug_bounds("workspace-sidebar-resize-handle-divider")
        .expect("the hovered sidebar divider was not rendered")
        .size;

    assert_eq!((top_geometry, body_geometry), (expected, expected));
}

#[gpui::test]
fn sidebar_resize_should_reveal_its_paintless_handle_to_keyboard_focus(cx: &mut TestAppContext) {
    let (_manager, _records, cx) = workspace_manager(cx);
    assert!(
        cx.debug_bounds("workspace-sidebar-resize-handle-keyboard-focus-indicator")
            .is_none(),
        "the idle sidebar edge should stay paintless"
    );

    let mut indicator = None;
    for _ in 0..64 {
        cx.update(|window, cx| window.focus_next(cx));
        cx.run_until_parked();
        indicator = cx.debug_bounds("workspace-sidebar-resize-handle-keyboard-focus-indicator");
        if indicator.is_some() {
            break;
        }
    }
    let indicator = indicator.expect("the sidebar resize tab stop should reveal its indicator");
    let root = cx
        .debug_bounds("workspace-manager")
        .expect("the Workspace manager was rendered");
    assert_eq!(indicator.size.width, px(CHROME_DIVIDER_SIZE));
    assert!(
        indicator.top() >= root.top() && indicator.bottom() <= root.bottom(),
        "the keyboard focus indicator escaped the Workspace frame"
    );
}

#[gpui::test]
fn content_stage_paints_the_sidebar_base_surface_beside_the_resize_target(cx: &mut TestAppContext) {
    let (_manager, _records, cx) = workspace_manager(cx);

    // The sidebar edge keeps its resize layout and target, while the sidebar and the content stage
    // paint one continuous base surface instead of a separator.
    let base = cx.update(|_, cx| crate::ui::appearance::chrome(cx).colors.panel_background);
    let stage: &'static str = format!("tab-manager-stage-surface-{:08x}", base.rgba_hex()).leak();
    assert!(
        cx.debug_bounds(stage).is_some(),
        "the content stage should paint the sidebar's base surface"
    );
    assert!(
        cx.debug_bounds("workspace-sidebar-resize-handle-hitbox")
            .is_some()
    );
}

/// The distances are taken between painted bounds, not between layout properties.
#[gpui::test]
fn content_stage_should_space_the_active_pane_with_one_measurement(cx: &mut TestAppContext) {
    let (manager, _records, cx) = workspace_manager(cx);
    let space = frame_space(cx);
    let window_edge_inset = workspace_frame(cx).window_edge_inset();
    let chrome_height = top_chrome_height(cx);

    for sidebar_visible in [true, false] {
        cx.update(|window, cx| {
            manager.update(cx, |manager, cx| {
                if manager.sidebar.read(cx).layout().visible != sidebar_visible {
                    manager.toggle_sidebar(window, cx);
                }
            });
        });
        cx.run_until_parked();

        let root = cx
            .debug_bounds("workspace-manager")
            .expect("the Workspace manager was rendered");
        let content = cx
            .debug_bounds("tab-manager-content")
            .expect("the active Tab content was rendered");
        let pane = cx
            .debug_bounds("pane-surface-1")
            .expect("the floating Pane surface was rendered");
        let content_left = if sidebar_visible {
            root.origin.x + px(WORKSPACE_SIDEBAR_DEFAULT_WIDTH)
        } else {
            root.origin.x
        };

        let (leading_neighbour, leading_inset) = if sidebar_visible {
            (
                cx.debug_bounds("workspace-row-selection-1")
                    .expect("the Active Workspace chip was rendered")
                    .right(),
                space,
            )
        } else {
            (root.left(), window_edge_inset)
        };
        assert_eq!(
            (
                content.origin.x,
                content.origin.y,
                pane.left() - leading_neighbour,
                pane.top() - content.top(),
                root.right() - pane.right(),
                root.bottom() - pane.bottom(),
            ),
            (
                content_left,
                root.origin.y + chrome_height,
                leading_inset,
                px(0.0),
                window_edge_inset,
                window_edge_inset,
            ),
            "sidebar visible: {sidebar_visible}"
        );
    }
}

#[gpui::test]
fn first_tab_chip_should_keep_one_space_from_the_workspace_identity(cx: &mut TestAppContext) {
    let (manager, _records, cx) = workspace_manager(cx);
    let space = frame_space(cx);

    for sidebar_visible in [true, false] {
        cx.update(|window, cx| {
            manager.update(cx, |manager, cx| {
                if manager.sidebar.read(cx).layout().visible != sidebar_visible {
                    manager.toggle_sidebar(window, cx);
                }
            });
        });
        cx.run_until_parked();

        let switcher = cx
            .debug_bounds("workspace-switcher")
            .expect("the Workspace chooser was rendered");
        let chip = cx
            .debug_bounds("tab-item-1-chip")
            .expect("the Active Tab chip was rendered");
        assert_eq!(
            chip.left() - switcher.right(),
            space,
            "the identity and the first Tab should leave one visible space \
             (sidebar visible: {sidebar_visible})"
        );

        if sidebar_visible {
            let pane = cx
                .debug_bounds("pane-surface-1")
                .expect("the floating Pane surface was rendered");
            assert_eq!(
                chip.left(),
                pane.left(),
                "the first Tab and the Pane beneath it should share one leading vertical"
            );
            // The identity area above the sidebar stops where a selected row's chip stops.
            let row_chip = cx
                .debug_bounds("workspace-row-selection-1")
                .expect("the Active Workspace chip was rendered");
            assert_eq!(switcher.right(), row_chip.right());
        }
    }
}

#[gpui::test]
fn workspace_switcher_uses_ghost_then_active_tab_surface(cx: &mut TestAppContext) {
    let (_, _, cx) = workspace_manager(cx);
    let surface = |selector: &'static str, cx: &mut VisualTestContext| {
        let bounds = cx.debug_bounds(selector).unwrap();
        cx.update(|window, _| {
            let bounds = bounds.scale(window.scale_factor());
            window
                .painted_quads()
                .into_iter()
                .find(|quad| quad.bounds.intersect(&quad.content_mask.bounds) == bounds)
                .map(|quad| quad.background)
        })
    };
    let resting = surface("workspace-switcher", cx);
    let switcher = cx.debug_bounds("workspace-switcher").unwrap();
    cx.simulate_mouse_move(switcher.center(), None, Modifiers::none());
    crate::ui::settle_hover(cx);
    assert_ne!(
        surface("workspace-switcher", cx),
        resting,
        "expanded switcher needs Ghost hover feedback"
    );

    click("toggle-sidebar-button", cx);
    cx.simulate_mouse_move(point(px(0.0), px(200.0)), None, Modifiers::none());
    crate::ui::settle_hover(cx);
    let tab = surface("tab-item-1-chip", cx).expect("active Tab surface");
    assert_eq!(
        surface("workspace-switcher", cx),
        Some(tab),
        "collapsed switcher must share active Tab material"
    );
}

/// The collapsed switcher matches the Tab surface height across densities.
#[gpui::test]
fn collapsed_workspace_switcher_should_match_tab_height(cx: &mut TestAppContext) {
    let (_manager, _records, cx) = workspace_manager(cx);
    click("toggle-sidebar-button", cx);
    assert!(cx.debug_bounds("workspace-switcher-chip").is_none());

    for spacing_scale in [1.0, 1.25] {
        cx.update(|window, cx| {
            let appearance = crate::ui::appearance::ChromeAppearance {
                spacing_scale,
                ..crate::ui::appearance::ChromeAppearance::default()
            };
            cx.set_global(crate::ui::appearance::InstalledChrome::single(Arc::new(
                appearance,
            )));
            window.refresh();
        });
        cx.run_until_parked();
        let workspace = cx.debug_bounds("workspace-chip").unwrap();
        let tab = cx.debug_bounds("tab-item-1-chip").unwrap();
        let switcher = cx.debug_bounds("workspace-switcher").unwrap();
        assert_eq!(
            (switcher.top(), switcher.bottom()),
            (tab.top(), tab.bottom()),
            "switcher and Tab surface edges must align at spacing scale {spacing_scale}"
        );
        assert_eq!(workspace.center().y, tab.center().y);
        assert!(workspace.top() >= tab.top() && workspace.bottom() <= tab.bottom());
    }
}

#[gpui::test]
fn collapsed_workspace_name_should_fit_at_fractional_scales(cx: &mut TestAppContext) {
    let name = "Measured Workspace";
    let (mut text_context, _) = RecordingRenderedText::context_with_measurement(cx, name, px(27.0));
    let (manager, _records, cx) = workspace_manager(&mut text_context);
    manager.update(cx, |manager, cx| {
        manager
            .workspaces
            .rename_workspace(WorkspaceId::new(1), name.to_owned())
            .unwrap();
        cx.notify();
    });
    cx.update(|window, cx| {
        window.toggle_fullscreen();
        manager.update(cx, |manager, cx| manager.toggle_sidebar(window, cx));
    });
    let mut failures = Vec::new();
    for scale in [1.25, 1.5, 1.75] {
        cx.simulate_scale_factor_change(scale);
        cx.run_until_parked();
        let measured = cx.update(|window, cx| {
            crate::ui::appearance::chrome(cx).typography.measure(
                TextRole::BodyEmphasis,
                name,
                window,
            )
        });
        assert_eq!(measured, px(27.0));
        let label = cx
            .debug_bounds("workspace-chip-label")
            .expect("collapsed name");
        if label.size.width < measured {
            failures.push((scale, name, measured, label));
        }
    }
    assert!(
        failures.is_empty(),
        "complete collapsed switcher must fit its name: {failures:?}"
    );
}

#[gpui::test]
fn workspace_popup_name_should_fit_at_fractional_scales(cx: &mut TestAppContext) {
    let name = "Widest Workspace without a shortcut";
    let (mut text_context, _) =
        RecordingRenderedText::context_with_measurement(cx, name, px(266.9));
    let (manager, _records, cx) = workspace_manager(&mut text_context);
    for _ in 0..9 {
        publish_workspace(cx);
    }
    manager.update(cx, |manager, cx| {
        manager
            .workspaces
            .rename_workspace(WorkspaceId::new(10), name.to_owned())
            .unwrap();
        cx.notify();
    });
    cx.run_until_parked();
    click("workspace-switcher", cx);
    let mut failures = Vec::new();
    for scale in [1.25, 1.5, 1.75] {
        cx.simulate_scale_factor_change(scale);
        cx.run_until_parked();
        let measured = cx.update(|window, cx| {
            crate::ui::appearance::chrome(cx)
                .typography
                .measure(TextRole::Body, name, window)
        });
        assert_eq!(measured, px(266.9));
        assert!(cx.debug_bounds("combo-box-row-9-shortcut").is_none());
        let label = cx
            .debug_bounds("combo-box-row-9-label")
            .expect("tenth Workspace label");
        if label.size.width < measured {
            failures.push((scale, measured, label));
        }
    }
    assert!(
        failures.is_empty(),
        "complete Workspace popup must fit its widest row below the width limit: {failures:?}"
    );
}

/// Draws the frame 30ms into a sidebar motion and reports the sidebar, the stage, the Pane, and
/// whether the collapsed Workspace identity shows.
fn sidebar_motion_frame(
    cx: &mut VisualTestContext,
) -> (
    Option<gpui::Bounds<Pixels>>,
    gpui::Bounds<Pixels>,
    gpui::Bounds<Pixels>,
    bool,
) {
    cx.run_until_parked();
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(30));
    cx.update(|window, cx| window.simulate_next_frame(cx));
    cx.run_until_parked();
    sidebar_presentation(cx)
}

fn sidebar_presentation(
    cx: &mut VisualTestContext,
) -> (
    Option<gpui::Bounds<Pixels>>,
    gpui::Bounds<Pixels>,
    gpui::Bounds<Pixels>,
    bool,
) {
    (
        cx.debug_bounds("workspace-sidebar"),
        // A moving stage is laid out where it rests and drawn where the sidebar leaves it.
        cx.debug_bounds("tab-manager-moving-stage")
            .or_else(|| cx.debug_bounds("tab-manager-content"))
            .unwrap(),
        cx.debug_bounds("pane-surface-1").unwrap(),
        cx.debug_bounds("workspace-chip-label").is_some(),
    )
}

#[gpui::test]
fn toggling_the_sidebar_should_slide_it_while_the_terminal_resizes_once(cx: &mut TestAppContext) {
    use crate::ui::drag_and_drop::AnimatePresence;

    let (manager, records, cx) = workspace_manager(cx);
    let resizes = || {
        records
            .commands()
            .iter()
            .filter(|call| matches!(call.command, RecordedCommand::Resize(_)))
            .count()
    };
    let (Some(sidebar), stage, pane, false) = sidebar_presentation(cx) else {
        panic!("the sidebar must start shown");
    };
    let before = resizes();
    cx.update(|_, cx| cx.set_global(AnimatePresence));

    cx.update(|window, cx| manager.update(cx, |manager, cx| manager.toggle_sidebar(window, cx)));
    let hiding = sidebar_motion_frame(cx);
    let hiding_resizes = resizes();
    finish_slides(cx);
    let hidden = sidebar_presentation(cx);
    let hidden_resizes = resizes();
    cx.update(|window, cx| manager.update(cx, |manager, cx| manager.toggle_sidebar(window, cx)));
    let showing = sidebar_motion_frame(cx);
    finish_slides(cx);
    let shown = sidebar_presentation(cx);

    // The collapsed Workspace name eases in as the sidebar slides out, and out as it slides in.
    let (Some(hiding_sidebar), hiding_stage, hiding_pane, true) = hiding else {
        panic!("the sidebar must still show beside the easing Workspace name: {hiding:?}");
    };
    assert!(
        hiding_sidebar.left() < sidebar.left() && hiding_sidebar.right() > px(0.0),
        "the sidebar must be sliding out: {hiding_sidebar:?} from {sidebar:?}"
    );
    assert!(
        hiding_stage.left() < stage.left() && hiding_stage.left() > hidden.1.left(),
        "the stage must follow the sidebar: {hiding_stage:?} between {stage:?} and {:?}",
        hidden.1
    );
    assert_eq!(
        (hiding_pane.right(), hiding_resizes),
        (hidden.2.right(), hidden_resizes),
        "the Pane must keep its trailing edge while the Terminal takes its final size when the \
         motion starts"
    );
    assert_eq!((hidden.0, hidden.3), (None, true));
    assert_eq!(hidden_resizes, before + 1, "the Terminal must resize once");

    let (Some(showing_sidebar), showing_stage, showing_pane, true) = showing else {
        panic!("the sidebar must slide in beside the easing Workspace name: {showing:?}");
    };
    assert!(
        showing_sidebar.left() < sidebar.left() && showing_stage.left() < stage.left(),
        "the sidebar and stage must be sliding in: {showing:?}"
    );
    assert_eq!(
        showing_pane.right(),
        pane.right(),
        "the Pane must keep its trailing edge while the sidebar slides in"
    );
    assert_eq!(shown, (Some(sidebar), stage, pane, false));
    assert_eq!(resizes(), before + 2);
}

/// Where this frame paints the stage's base surface inside `region`, in scaled pixels: each fill
/// and each side of each border, clipped as drawn.
fn stage_paint(
    region: gpui::Bounds<Pixels>,
    cx: &mut VisualTestContext,
) -> Vec<gpui::Bounds<gpui::ScaledPixels>> {
    let color = cx.update(|_, cx| {
        let appearance = crate::ui::appearance::chrome(cx);
        let surface = crate::ui::workspace_frame::base_surface(&appearance.colors);
        gpui_color(appearance.surface(crate::appearance::SurfaceRole::Base, surface))
    });
    surface_paint(region, &[color], cx)
}

/// Where this frame paints any of `colors` inside `region`, in scaled pixels: each fill and each
/// side of each border, clipped as drawn.
fn surface_paint(
    region: gpui::Bounds<Pixels>,
    colors: &[gpui::Rgba],
    cx: &mut VisualTestContext,
) -> Vec<gpui::Bounds<gpui::ScaledPixels>> {
    use gpui::{Bounds, point};

    cx.update(|window, _| {
        let region = region.scale(window.scale_factor());
        let mut painted = Vec::new();
        for quad in window.painted_quads() {
            let bounds = quad.bounds;
            let mut parts = Vec::new();
            if colors
                .iter()
                .any(|&color| quad.background == gpui::Background::from(color))
            {
                parts.push(bounds);
            }
            if colors
                .iter()
                .any(|&color| quad.border_color == gpui::Hsla::from(color))
            {
                let widths = quad.border_widths;
                let (left, right) = (bounds.left() + widths.left, bounds.right() - widths.right);
                parts.extend([
                    Bounds::from_corners(bounds.origin, point(left, bounds.bottom())),
                    Bounds::from_corners(point(right, bounds.top()), bounds.bottom_right()),
                    Bounds::from_corners(
                        point(left, bounds.top()),
                        point(right, bounds.top() + widths.top),
                    ),
                    Bounds::from_corners(
                        point(left, bounds.bottom() - widths.bottom),
                        point(right, bounds.bottom()),
                    ),
                ]);
            }
            let clip = quad.content_mask.bounds.intersect(&region);
            painted.extend(
                parts
                    .into_iter()
                    .map(|part| part.intersect(&clip))
                    .filter(|part| !part.is_empty()),
            );
        }
        painted
    })
}

/// Asserts that the stage paints its base surface somewhere, never over the Pane, and never twice
/// over the same pixels, so a translucent Pane shows the same backdrop in every frame.
fn assert_stage_paints_only_its_frame(
    state: &str,
    stage: gpui::Bounds<Pixels>,
    pane: gpui::Bounds<Pixels>,
    cx: &mut VisualTestContext,
) {
    let painted = stage_paint(stage, cx);
    let pane = pane.scale(cx.update(|window, _| window.scale_factor()));
    assert!(
        !painted.is_empty(),
        "{state}: the stage must paint its edges"
    );
    for (index, part) in painted.iter().enumerate() {
        assert!(
            !part.intersects(&pane),
            "{state}: the stage paints its surface over the Pane: {part:?} {pane:?}"
        );
        for other in &painted[index + 1..] {
            assert!(
                !part.intersects(other),
                "{state}: the stage paints its surface twice: {part:?} {other:?}"
            );
        }
    }
}

/// The stage paints its base surface only as a frame around the Panes, while the sidebar slides
/// as at rest, so a translucent Pane keeps its color.
#[gpui::test]
fn a_sliding_stage_should_paint_only_its_frame_around_the_panes(cx: &mut TestAppContext) {
    use crate::ui::drag_and_drop::AnimatePresence;

    let (manager, _records, cx) = workspace_manager(cx);
    let window_edge_inset = workspace_frame(cx).window_edge_inset();
    cx.update(|_, cx| cx.set_global(AnimatePresence));

    for (motion, rest) in [("hiding", "hidden"), ("showing", "shown")] {
        cx.update(|window, cx| {
            manager.update(cx, |manager, cx| manager.toggle_sidebar(window, cx))
        });
        let (_, stage, pane, _) = sidebar_motion_frame(cx);
        assert_stage_paints_only_its_frame(motion, stage, pane, cx);

        // The frame is drawn where the stage is, from its leading edge to the window's edges.
        let mut edge = |side: &'static str| {
            cx.debug_bounds(side)
                .unwrap_or_else(|| panic!("{motion}: the sliding stage must paint {side}"))
        };
        let leading = edge("tab-manager-moving-stage-leading-edge");
        let bottom = edge("tab-manager-moving-stage-bottom-edge");
        let trailing = edge("tab-manager-moving-stage-trailing-edge");
        assert!(
            leading.left() == stage.left() && leading.size.width > px(0.0),
            "{motion}: the leading edge must start the stage: {leading:?} {stage:?}"
        );
        assert!(
            bottom.size.height == window_edge_inset && bottom.bottom() == stage.bottom(),
            "{motion}: the bottom edge must reach the window's edge: {bottom:?} {stage:?}"
        );
        assert!(
            trailing.size.width == window_edge_inset && trailing.right() == stage.right(),
            "{motion}: the trailing edge must reach the window's edge: {trailing:?} {stage:?}"
        );

        finish_slides(cx);
        let (_, stage, pane, _) = sidebar_presentation(cx);
        assert_stage_paints_only_its_frame(rest, stage, pane, cx);
    }
}

#[gpui::test]
fn every_frame_of_a_sidebar_toggle_should_keep_the_terminal_size(cx: &mut TestAppContext) {
    toggle_the_sidebar_frame_by_frame(None, None, false, cx);
}

#[gpui::test]
fn every_frame_of_a_sidebar_toggle_should_keep_the_terminal_size_beside_a_fractional_width(
    cx: &mut TestAppContext,
) {
    toggle_the_sidebar_frame_by_frame(None, Some(px(251.3)), false, cx);
}

#[gpui::test]
fn every_frame_of_a_sidebar_toggle_should_keep_the_terminal_size_at_a_fractional_scale(
    cx: &mut TestAppContext,
) {
    toggle_the_sidebar_frame_by_frame(Some(1.25), Some(px(251.3)), false, cx);
}

#[gpui::test]
fn every_frame_of_a_sidebar_toggle_should_keep_split_terminal_sizes_at_a_fractional_scale(
    cx: &mut TestAppContext,
) {
    toggle_the_sidebar_frame_by_frame(Some(1.75), Some(px(251.3)), true, cx);
}

/// Toggles the sidebar twice, drawing every frame, and asserts each Terminal resizes once per
/// toggle.
fn toggle_the_sidebar_frame_by_frame(
    scale: Option<f32>,
    sidebar_width: Option<Pixels>,
    split: bool,
    cx: &mut TestAppContext,
) {
    use crate::ui::drag_and_drop::AnimatePresence;

    let (manager, records, cx) = workspace_manager(cx);
    if let Some(scale) = scale {
        cx.simulate_scale_factor_change(scale);
    }
    // A width where the stage's fractional edges round across a Terminal cell boundary.
    cx.simulate_resize(gpui::size(px(804.0), px(600.0)));
    if let Some(width) = sidebar_width {
        cx.update(|window, cx| {
            manager.update(cx, |manager, cx| {
                manager.sidebar.update(cx, |sidebar, cx| {
                    sidebar.set_layout(true, width, window, cx)
                })
            })
        });
    }
    if split {
        cx.simulate_keystrokes("cmd-d");
    }
    cx.run_until_parked();
    let resizes = || {
        records
            .commands()
            .into_iter()
            .filter_map(|call| match call.command {
                RecordedCommand::Resize(geometry) => Some(geometry),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let before = resizes().len();
    cx.update(|_, cx| cx.set_global(AnimatePresence));

    for _ in 0..2 {
        cx.update(|window, cx| {
            manager.update(cx, |manager, cx| manager.toggle_sidebar(window, cx))
        });
        cx.run_until_parked();
        for _ in 0..60 {
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(8));
            cx.update(|window, cx| window.simulate_next_frame(cx));
            cx.run_until_parked();
        }
    }

    let after = resizes();
    let terminals = if split { 2 } else { 1 };
    assert_eq!(
        after.len(),
        before + 2 * terminals,
        "each Terminal must resize once per toggle at scale {scale:?} beside a {sidebar_width:?} \
         sidebar: {:?}",
        &after[before..]
    );
}

#[gpui::test]
fn a_closing_sidebar_should_not_take_input(cx: &mut TestAppContext) {
    use crate::ui::drag_and_drop::AnimatePresence;

    let (manager, _records, cx) = workspace_manager(cx);
    cx.update(|_, cx| cx.set_global(AnimatePresence));
    cx.update(|window, cx| manager.update(cx, |manager, cx| manager.toggle_sidebar(window, cx)));
    sidebar_motion_frame(cx);
    let row = cx
        .debug_bounds("workspace-row-1-active")
        .expect("the closing sidebar still draws its rows");
    let position = point(row.right() - px(12.0), row.center().y);
    assert!(
        position.x > px(0.0),
        "the row must still be on screen: {row:?}"
    );

    cx.simulate_mouse_down(position, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(position, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_down(position, MouseButton::Right, Modifiers::none());
    cx.simulate_mouse_up(position, MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
    let menu = cx.debug_bounds("workspace-menu-row-rename");
    finish_slides(cx);

    let focus = cx.update(|window, cx| {
        let manager = manager.read(cx);
        (
            manager.sidebar.read(cx).is_focused(window),
            manager
                .workspaces
                .active()
                .payload()
                .read(cx)
                .focused_terminal_is_focused(window, cx),
        )
    });
    assert_eq!(
        (menu, focus),
        (None, (false, true)),
        "a press on a closing sidebar must reach neither its rows nor its menu"
    );
}

#[gpui::test]
fn a_toggle_during_a_resize_drag_should_end_the_drag(cx: &mut TestAppContext) {
    use crate::ui::drag_and_drop::AnimatePresence;

    let (manager, _records, cx) = workspace_manager(cx);
    cx.update(|_, cx| cx.set_global(AnimatePresence));
    let start = cx
        .debug_bounds("workspace-sidebar-resize-handle-hitbox")
        .expect("the shown sidebar has a resize handle")
        .center();
    cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    cx.update(|window, cx| manager.update(cx, |manager, cx| manager.toggle_sidebar(window, cx)));
    sidebar_motion_frame(cx);

    cx.simulate_mouse_move(
        point(start.x + px(30.0), start.y),
        MouseButton::Left,
        Modifiers::none(),
    );
    finish_slides(cx);
    let during = manager.read_with(cx, |manager, cx| manager.sidebar.read(cx).layout().visible);
    cx.simulate_mouse_up(
        point(start.x + px(30.0), start.y),
        MouseButton::Left,
        Modifiers::none(),
    );
    cx.run_until_parked();
    let after = manager.read_with(cx, |manager, cx| {
        let sidebar = manager.sidebar.read(cx);
        (sidebar.layout().visible, sidebar.is_resizing())
    });

    assert_eq!(
        (during, after),
        (false, (false, false)),
        "moving the held pointer must not undo the toggle"
    );
}

#[gpui::test]
fn split_panes_should_stretch_across_the_stage_while_the_sidebar_slides(cx: &mut TestAppContext) {
    use crate::ui::drag_and_drop::AnimatePresence;

    let (manager, records, cx) = workspace_manager(cx);
    cx.simulate_keystrokes("cmd-d");
    cx.run_until_parked();
    let resizes = || {
        records
            .commands()
            .iter()
            .filter(|call| matches!(call.command, RecordedCommand::Resize(_)))
            .count()
    };
    let panes = |cx: &mut VisualTestContext| {
        ["pane-surface-1", "pane-surface-2"].map(|selector| cx.debug_bounds(selector).unwrap())
    };
    let shown = panes(cx);
    let before = resizes();
    cx.update(|_, cx| cx.set_global(AnimatePresence));

    cx.update(|window, cx| manager.update(cx, |manager, cx| manager.toggle_sidebar(window, cx)));
    let (_, hiding_stage, _, _) = sidebar_motion_frame(cx);
    let hiding = panes(cx);
    finish_slides(cx);
    let hidden = panes(cx);

    assert!(
        hiding[0].left() < shown[0].left() && hiding[0].left() > hidden[0].left(),
        "the leading Pane must move with the stage {hiding_stage:?}: {hiding:?}"
    );
    assert!(
        hiding[0].size.width > shown[0].size.width && hiding[0].size.width < hidden[0].size.width,
        "the leading Pane must widen toward its final width: {hiding:?} from {shown:?} to \
         {hidden:?}"
    );
    assert_eq!(
        hiding[1].right(),
        hidden[1].right(),
        "the trailing Pane must keep its trailing edge"
    );
    assert_eq!(resizes(), before + 2, "each Terminal must resize once");
}

#[gpui::test]
fn an_unzoom_while_the_sidebar_slides_should_not_clip_the_stretched_panes(cx: &mut TestAppContext) {
    use crate::ui::drag_and_drop::AnimatePresence;

    let (manager, _records, cx) = workspace_manager(cx);
    cx.update(|window, cx| manager.update(cx, |manager, cx| manager.toggle_sidebar(window, cx)));
    cx.simulate_keystrokes("cmd-d cmd-shift-enter");
    cx.run_until_parked();
    cx.update(|_, cx| cx.set_global(AnimatePresence));

    let frame = |cx: &mut VisualTestContext| {
        cx.run_until_parked();
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(30));
        cx.update(|window, cx| window.simulate_next_frame(cx));
        cx.run_until_parked();
    };
    cx.update(|window, cx| manager.update(cx, |manager, cx| manager.toggle_sidebar(window, cx)));
    frame(cx);
    cx.simulate_keystrokes("cmd-shift-enter");
    frame(cx);

    for selector in ["pane-surface-1", "pane-surface-2"] {
        let surface = cx.debug_bounds(selector).unwrap();
        cx.update(|window, _| {
            let surface = surface.scale(window.scale_factor());
            // The surface's fill and rim are quads at its bounds, each clipped to the part it
            // draws. Together they reach both sides unless something else clips them.
            let shown = window
                .painted_quads()
                .into_iter()
                .filter(|quad| quad.bounds == surface)
                .map(|quad| quad.bounds.intersect(&quad.content_mask.bounds))
                .filter(|shown| shown.size.width.0 > 0.0 && shown.size.height.0 > 0.0)
                .map(|shown| (shown.left(), shown.right()))
                .reduce(|(left, right), (l, r)| (left.min(l), right.max(r)))
                .expect("the Pane surface should be painted");
            assert_eq!(
                shown,
                (surface.left(), surface.right()),
                "{selector} must not be clipped to its place while the stage stretches"
            );
        });
    }
}

#[gpui::test]
fn the_workspace_glyph_should_glide_while_the_sidebar_slides(cx: &mut TestAppContext) {
    use crate::ui::drag_and_drop::AnimatePresence;

    let (manager, _records, cx) = workspace_manager(cx);
    let glyph = |cx: &mut VisualTestContext| {
        cx.debug_bounds("workspace-switcher-icon")
            .expect("the Workspace glyph shows in every frame")
            .left()
    };
    let expanded = glyph(cx);
    cx.update(|_, cx| cx.set_global(AnimatePresence));

    for hidden in [true, false] {
        let from = glyph(cx);
        cx.update(|window, cx| {
            manager.update(cx, |manager, cx| manager.toggle_sidebar(window, cx))
        });
        cx.run_until_parked();
        let mut frames = vec![from];
        let mut labelled = Vec::new();
        for _ in 0..60 {
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(8));
            cx.update(|window, cx| window.simulate_next_frame(cx));
            cx.run_until_parked();
            frames.push(glyph(cx));
            labelled.push(cx.debug_bounds("workspace-chip-label").is_some());
        }
        let to = *frames.last().unwrap();
        let travel = (to - from).abs();
        let largest_step = frames
            .windows(2)
            .map(|pair| (pair[1] - pair[0]).abs())
            .fold(px(0.0), Pixels::max);
        assert!(
            travel > px(0.0) && largest_step < travel / 4.0,
            "the glyph must glide from {from:?} to {to:?}, not jump: {frames:?}"
        );
        assert_eq!(
            (labelled[0], *labelled.last().unwrap()),
            (true, hidden),
            "the Workspace name must ease in or out as the sidebar moves: {labelled:?}"
        );
    }
    assert_eq!(glyph(cx), expanded);
}

/// The Workspace identity keeps its glyph in both sidebar states.
#[gpui::test]
fn workspace_identity_should_keep_its_icon_when_the_sidebar_is_hidden(cx: &mut TestAppContext) {
    let (manager, _records, cx) = workspace_manager(cx);
    let expanded_strip = cx
        .debug_bounds("tab-items")
        .expect("the Tab strip was rendered");
    assert!(cx.debug_bounds("workspace-switcher-icon").is_some());

    cx.update(|window, cx| {
        manager.update(cx, |manager, cx| manager.toggle_sidebar(window, cx));
    });
    cx.run_until_parked();

    let icon = cx
        .debug_bounds("workspace-switcher-icon")
        .expect("the collapsed Workspace chip should keep the Workspace glyph");
    let label = cx
        .debug_bounds("workspace-chip-label")
        .expect("the collapsed Workspace name was rendered");
    let strip = cx
        .debug_bounds("tab-items")
        .expect("the Tab strip was rendered");
    assert!(icon.size.width > px(0.0));
    assert!(
        icon.right() <= label.left(),
        "the glyph should lead the Workspace name, got {icon:?} and {label:?}"
    );
    assert_eq!(
        strip.size.height, expanded_strip.size.height,
        "collapsing the sidebar should not move the Tab row"
    );
    assert_eq!(strip.top(), expanded_strip.top());
}

#[gpui::test]
fn sidebar_resize_target_should_track_scaled_top_chrome_in_both_layout_states(
    cx: &mut TestAppContext,
) {
    let (_manager, _records, cx) = workspace_manager(cx);
    let appearance = crate::ui::appearance::ChromeAppearance {
        spacing_scale: 1.25,
        ..crate::ui::appearance::ChromeAppearance::default()
    };
    cx.update(|window, cx| {
        cx.set_global(crate::ui::appearance::InstalledChrome::single(Arc::new(
            appearance,
        )));
        window.refresh();
    });
    cx.run_until_parked();

    let expanded_chrome = cx
        .debug_bounds("workspace-top-chrome")
        .expect("the expanded top-left Chrome was not rendered");
    let expanded_target = cx
        .debug_bounds("workspace-sidebar-resize-handle-spacious-hitbox")
        .expect("the expanded spacious resize target was not rendered");

    click("toggle-sidebar-button", cx);

    let collapsed_chrome = cx
        .debug_bounds("workspace-top-chrome")
        .expect("the collapsed top-left Chrome was not rendered");
    let collapsed_target = cx
        .debug_bounds("workspace-sidebar-resize-handle-spacious-hitbox")
        .expect("the collapsed spacious resize target was not rendered");

    assert_eq!(
        (expanded_target.size.height, collapsed_target.size.height,),
        (expanded_chrome.size.height, collapsed_chrome.size.height,)
    );
    assert!(expanded_chrome.size.height > px(TOP_CHROME_HEIGHT));
}

#[gpui::test]
fn dragging_sidebar_divider_at_top_chrome_edges_should_not_move_window(cx: &mut TestAppContext) {
    let (manager, platform, cx) = workspace_manager_with_operating_system_window_drag_platform(cx);

    for leading_edge in [true, false] {
        for top_edge in [true, false] {
            let hitbox = cx
                .debug_bounds("workspace-sidebar-resize-handle-spacious-hitbox")
                .expect("the spacious top-chrome hitbox was not rendered");
            let start_x = if leading_edge {
                hitbox.left() + px(0.5)
            } else {
                hitbox.right() - px(0.5)
            };
            let start_y = if top_edge {
                hitbox.top() + px(0.5)
            } else {
                hitbox.bottom() - px(0.5)
            };
            let start = point(start_x, start_y);
            let destination = point(start.x + px(20.0), start.y);

            cx.simulate_mouse_move(start, None, Modifiers::none());
            cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
            cx.simulate_mouse_move(
                point(start.x + px(12.0), start.y),
                MouseButton::Left,
                Modifiers::none(),
            );
            cx.simulate_mouse_move(destination, MouseButton::Left, Modifiers::none());
            cx.simulate_mouse_up(destination, MouseButton::Left, Modifiers::none());
            cx.run_until_parked();
        }
    }

    assert_eq!(
        (
            manager.read_with(cx, |manager, cx| manager.sidebar.read(cx).layout().width),
            platform.counts(),
        ),
        (px(WORKSPACE_SIDEBAR_DEFAULT_WIDTH + 80.0), (0, 0, 0),)
    );
}

#[gpui::test]
fn dragging_sidebar_divider_should_resize_sidebar_chrome_and_content(cx: &mut TestAppContext) {
    let (manager, _records, cx) = workspace_manager(cx);
    let root = cx
        .debug_bounds("workspace-manager")
        .expect("the Workspace manager was not rendered");
    let resized_width = px(300.0);

    drag_to(
        "workspace-sidebar-resize-handle",
        root.origin.x + resized_width,
        cx,
    );

    let layout = manager.read_with(cx, |manager, cx| {
        (
            manager.sidebar.read(cx).layout().visible,
            manager.sidebar.read(cx).layout().width,
        )
    });
    let chrome = cx
        .debug_bounds("workspace-top-chrome")
        .expect("the persistent top-left chrome was not rendered");
    let sidebar = cx
        .debug_bounds("workspace-sidebar")
        .expect("the resized Workspace sidebar was not rendered");
    let content = cx
        .debug_bounds("tab-manager-content")
        .expect("the active Tab content was not rendered");
    let tab_bar = cx
        .debug_bounds("tab-bar")
        .expect("the Tab bar was not rendered");
    assert_eq!(
        (
            layout,
            chrome.size.width,
            sidebar.size.width,
            content.origin.x,
            tab_bar.origin.x,
        ),
        (
            (true, resized_width),
            resized_width,
            resized_width,
            root.origin.x + resized_width,
            root.origin.x + resized_width,
        )
    );
}

#[gpui::test]
fn sidebar_handle_should_clamp_to_the_application_maximum(cx: &mut TestAppContext) {
    let (manager, _records, cx) = workspace_manager(cx);
    let root = cx
        .debug_bounds("workspace-manager")
        .expect("the Workspace manager was not rendered");
    let maximum = cx.update(|window, _| {
        (window.bounds().size.width - px(TERMINAL_CONTENT_MINIMUM_WIDTH))
            .min(px(SIDEBAR_MAXIMUM_WIDTH))
            .max(px(WORKSPACE_SIDEBAR_MINIMUM_WIDTH))
    });

    drag_to(
        "workspace-sidebar-resize-handle",
        root.origin.x + px(10_000.0),
        cx,
    );

    assert_eq!(
        manager.read_with(cx, |manager, cx| manager.sidebar.read(cx).layout().width),
        maximum
    );
}

#[gpui::test]
fn sidebar_resize_interaction_should_block_then_restore_terminal_focus(cx: &mut TestAppContext) {
    let (manager, _records, cx) = workspace_manager(cx);
    let start = cx
        .debug_bounds("workspace-sidebar-resize-handle-hitbox")
        .expect("the sidebar handle was rendered")
        .center();

    cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    let active = cx.update(|window, cx| {
        let manager = manager.read(cx);
        (
            manager.sidebar.read(cx).is_resizing(),
            manager.terminal_focus_blocker(window, cx),
            manager
                .workspaces
                .active()
                .payload()
                .read(cx)
                .focused_terminal_is_focused(window, cx),
        )
    });
    assert_eq!(
        active,
        (true, Some(TerminalFocusBlocker::SidebarResize), false)
    );

    cx.simulate_mouse_up(start, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    let finished = cx.update(|window, cx| {
        let manager = manager.read(cx);
        (
            manager.sidebar.read(cx).is_resizing(),
            manager.terminal_focus_blocker(window, cx),
            manager
                .workspaces
                .active()
                .payload()
                .read(cx)
                .focused_terminal_is_focused(window, cx),
        )
    });
    assert_eq!(finished, (false, None, true));
}

#[gpui::test]
fn double_clicking_sidebar_handle_should_request_default_width(cx: &mut TestAppContext) {
    let (manager, _records, cx) = workspace_manager(cx);
    cx.update(|window, cx| {
        manager.update(cx, |manager, cx| {
            manager.resize_sidebar(px(320.0), window, cx);
        });
    });
    cx.run_until_parked();
    let position = cx
        .debug_bounds("workspace-sidebar-resize-handle-hitbox")
        .expect("the unified sidebar handle was rendered")
        .center();

    cx.simulate_event(gpui::MouseDownEvent {
        button: MouseButton::Left,
        position,
        modifiers: Modifiers::none(),
        click_count: 2,
        first_mouse: false,
    });
    cx.simulate_event(gpui::MouseUpEvent {
        button: MouseButton::Left,
        position,
        modifiers: Modifiers::none(),
        click_count: 2,
    });
    cx.run_until_parked();

    let state = cx.update(|window, cx| {
        let manager = manager.read(cx);
        (
            manager.sidebar.read(cx).layout().width,
            manager
                .workspaces
                .active()
                .payload()
                .read(cx)
                .focused_terminal_is_focused(window, cx),
        )
    });
    assert_eq!(state, (px(WORKSPACE_SIDEBAR_DEFAULT_WIDTH), true));
}

#[gpui::test]
fn dragging_sidebar_below_minimum_should_collapse_it_at_the_minimum_width(cx: &mut TestAppContext) {
    let (manager, _records, cx) = workspace_manager(cx);
    let collapsed_width = cx.update(|window, cx| {
        WorkspaceChromeLayout::collapsed_width(
            &chrome_identity(manager.read(cx).workspaces.active()),
            window,
            cx,
        )
    });
    let root = cx
        .debug_bounds("workspace-manager")
        .expect("the Workspace manager was not rendered");

    drag_to(
        "workspace-sidebar-resize-handle",
        root.origin.x + px(WORKSPACE_SIDEBAR_MINIMUM_WIDTH - 20.0),
        cx,
    );

    let layout = manager.read_with(cx, |manager, cx| {
        (
            manager.sidebar.read(cx).layout().visible,
            manager.sidebar.read(cx).layout().width,
        )
    });
    let chrome = cx
        .debug_bounds("workspace-top-chrome")
        .expect("the persistent top-left chrome was not rendered");
    let content = cx
        .debug_bounds("tab-manager-content")
        .expect("the active Tab content was not rendered");
    let tab_bar = cx
        .debug_bounds("tab-bar")
        .expect("the Tab bar was not rendered");
    assert_eq!(
        (
            layout,
            chrome.size.width,
            content.origin.x,
            tab_bar.origin.x,
        ),
        (
            (false, px(WORKSPACE_SIDEBAR_MINIMUM_WIDTH)),
            collapsed_width,
            root.origin.x,
            root.origin.x + collapsed_width,
        )
    );
}

#[gpui::test]
fn dragging_the_collapsed_handle_should_reopen_from_the_top_chrome_edge(cx: &mut TestAppContext) {
    let (manager, _records, cx) = workspace_manager(cx);
    click("toggle-sidebar-button", cx);
    let root = cx
        .debug_bounds("workspace-manager")
        .expect("the Workspace manager was not rendered");
    let chrome = cx
        .debug_bounds("workspace-top-chrome")
        .expect("the collapsed top-left chrome was not rendered");
    let requested_width = (chrome.size.width + px(40.0)).max(px(WORKSPACE_SIDEBAR_MINIMUM_WIDTH));

    drag_to(
        "workspace-sidebar-resize-handle",
        root.origin.x + requested_width,
        cx,
    );

    assert_eq!(
        manager.read_with(cx, |manager, cx| {
            (
                manager.sidebar.read(cx).layout().visible,
                manager.sidebar.read(cx).layout().width,
            )
        }),
        (true, requested_width)
    );
}

#[gpui::test]
fn collapsed_handle_should_preserve_the_remembered_width_when_dragged_left(
    cx: &mut TestAppContext,
) {
    let (manager, _records, cx) = workspace_manager(cx);
    cx.update(|window, cx| {
        manager.update(cx, |manager, cx| {
            manager.resize_sidebar(px(320.0), window, cx);
        });
    });
    click("toggle-sidebar-button", cx);
    let root = cx
        .debug_bounds("workspace-manager")
        .expect("the Workspace manager was not rendered");
    let chrome = cx
        .debug_bounds("workspace-top-chrome")
        .expect("the collapsed top-left chrome was not rendered");

    drag_to(
        "workspace-sidebar-resize-handle",
        root.origin.x + chrome.size.width - px(20.0),
        cx,
    );
    assert_eq!(
        manager.read_with(cx, |manager, cx| {
            (
                manager.sidebar.read(cx).layout().visible,
                manager.sidebar.read(cx).layout().width,
            )
        }),
        (false, px(320.0)),
        "dragging the collapsed edge inward must retain its remembered expanded width"
    );
    click("toggle-sidebar-button", cx);

    assert_eq!(
        manager.read_with(cx, |manager, cx| {
            (
                manager.sidebar.read(cx).layout().visible,
                manager.sidebar.read(cx).layout().width,
            )
        }),
        (true, px(320.0))
    );
}

#[gpui::test]
fn escape_should_restore_the_collapsed_sidebar_and_its_remembered_width(cx: &mut TestAppContext) {
    let (manager, _records, cx) = workspace_manager(cx);
    cx.update(|window, cx| {
        manager.update(cx, |manager, cx| {
            manager.resize_sidebar(px(320.0), window, cx);
        });
    });
    click("toggle-sidebar-button", cx);
    let root = cx
        .debug_bounds("workspace-manager")
        .expect("the Workspace manager was not rendered");
    let handle = cx
        .debug_bounds("workspace-sidebar-resize-handle-hitbox")
        .expect("the collapsed sidebar handle was rendered");

    cx.simulate_mouse_down(handle.center(), MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        point(root.origin.x + px(240.0), handle.center().y),
        MouseButton::Left,
        Modifiers::none(),
    );
    cx.simulate_keystrokes("escape");
    cx.simulate_mouse_up(handle.center(), MouseButton::Left, Modifiers::none());
    cx.run_until_parked();

    assert_eq!(
        manager.read_with(cx, |manager, cx| {
            (
                manager.sidebar.read(cx).layout().visible,
                manager.sidebar.read(cx).layout().width,
            )
        }),
        (false, px(320.0))
    );
}

#[gpui::test]
fn collapsed_sidebar_resize_should_not_leak_held_pointer_events_to_terminal_session(
    cx: &mut TestAppContext,
) {
    let (manager, records, cx) = workspace_manager(cx);
    let root = cx
        .debug_bounds("workspace-manager")
        .expect("the Workspace manager was rendered");
    let handle = cx
        .debug_bounds("workspace-sidebar-resize-handle-hitbox")
        .expect("the sidebar resize handle was rendered");
    let start = handle.center();
    let collapse = point(
        root.origin.x + px(WORKSPACE_SIDEBAR_MINIMUM_WIDTH - 20.0),
        start.y,
    );

    cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        point(start.x - px(12.0), start.y),
        MouseButton::Left,
        Modifiers::none(),
    );
    cx.simulate_mouse_move(collapse, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    let sidebar_visible =
        manager.read_with(cx, |manager, cx| manager.sidebar.read(cx).layout().visible);
    assert!(
        !sidebar_visible,
        "the sidebar resize did not collapse the body"
    );
    let terminal = cx
        .debug_bounds("tab-manager-content")
        .expect("the Terminal Session content was rendered")
        .center();
    cx.simulate_mouse_move(terminal, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(terminal, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();

    assert_eq!(records.pointer_count(), 0);
}

#[gpui::test]
fn selected_workspace_should_use_an_inset_chip_without_row_separators(cx: &mut TestAppContext) {
    let (_manager, _records, cx) = workspace_manager(cx);
    publish_workspace(cx);
    publish_workspace(cx);
    cx.run_until_parked();

    let first_row = cx
        .debug_bounds("workspace-row-1-inactive")
        .expect("the inactive Workspace row was not rendered");
    let second_row = cx
        .debug_bounds("workspace-row-2-inactive")
        .expect("the second inactive Workspace row was not rendered");
    let third_row = cx
        .debug_bounds("workspace-row-3-active")
        .expect("the Active Workspace row was not rendered");
    let selection = cx
        .debug_bounds("workspace-row-selection-3")
        .expect("the Active Workspace selection was not rendered");

    let space = frame_space(cx);
    let window_edge = workspace_frame(cx).window_edge();
    assert_eq!(
        selection,
        gpui::bounds(
            point(
                third_row.origin.x + window_edge + space,
                third_row.origin.y + px(SIDEBAR_ROW_SELECTION_INSET_Y),
            ),
            gpui::size(
                third_row.size.width - window_edge - space - space,
                third_row.size.height - px(SIDEBAR_ROW_SELECTION_INSET_Y * 2.0),
            ),
        ),
        "the selected Workspace material should float inside its row"
    );
    let pane = cx
        .debug_bounds("pane-surface-1")
        .expect("the floating Pane surface was rendered");
    let root = cx
        .debug_bounds("workspace-manager")
        .expect("the Workspace manager was rendered");
    assert_eq!(
        (
            selection.left() - root.left() - window_edge,
            pane.left() - selection.right(),
        ),
        (space, space),
        "the selected Workspace chip should rest on equal visible air"
    );
    for row in 1..=3 {
        let selector: &'static str = format!("workspace-row-divider-{row}").leak();
        assert!(
            cx.debug_bounds(selector).is_none(),
            "Workspace row {row} should rest on the base surface without a separator"
        );
    }
    assert_eq!(
        (first_row.size, second_row.size),
        (third_row.size, third_row.size)
    );
}

#[gpui::test]
fn top_workspace_chooser_should_open_below_its_icon_without_dragging_the_window(
    cx: &mut TestAppContext,
) {
    let (manager, platform, cx) = workspace_manager_with_operating_system_window_drag_platform(cx);
    let chooser = cx
        .debug_bounds("workspace-switcher")
        .expect("the Workspace chooser should be in the top chrome");
    let toggle = cx
        .debug_bounds("toggle-sidebar-button")
        .expect("sidebar toggle");
    assert_eq!(chooser.size, toggle.size);
    let chrome = cx.debug_bounds("workspace-top-chrome").unwrap();
    assert_eq!(toggle.left(), chrome.left() + frame_space(cx));
    assert!(toggle.right() < chooser.left());
    let tabs = cx.debug_bounds("tab-bar").unwrap();
    assert_eq!(tabs.left() - chooser.right(), frame_space(cx));

    click("workspace-switcher", cx);

    let panel = cx
        .debug_bounds("combo-box-panel")
        .expect("Workspace chooser popup");
    assert_eq!(panel.top(), chooser.bottom() + px(4.0));
    assert_eq!(
        manager.read_with(cx, |manager, _| manager.workspaces.len()),
        1
    );
    assert!(cx.update(|window, cx| window_combo_box_is_open(window, cx)));
    assert_eq!(platform.counts(), (0, 0, 0));
}

#[gpui::test]
fn top_workspace_chooser_should_remain_available_with_the_sidebar_collapsed(
    cx: &mut TestAppContext,
) {
    let (manager, _, cx) = workspace_manager(cx);
    click("toggle-sidebar-button", cx);
    let chooser = cx.debug_bounds("workspace-switcher").expect("top chooser");
    let chip = cx
        .debug_bounds("workspace-chip")
        .expect("collapsed Workspace chip");
    assert!(chooser.left() <= chip.left() && chip.right() <= chooser.right());

    click("workspace-switcher", cx);

    assert!(!manager.read_with(cx, |manager, cx| manager.sidebar.read(cx).layout().visible));
    assert!(cx.update(|window, cx| window_combo_box_is_open(window, cx)));
    let panel = cx
        .debug_bounds("combo-box-panel")
        .expect("Workspace chooser popup");
    assert_eq!(panel.top(), chooser.bottom() + px(4.0));
}

#[gpui::test]
fn the_sidebar_offers_application_commands_when_the_desktop_has_no_menu_bar(
    cx: &mut TestAppContext,
) {
    use crate::desktop_profile::{DesktopPresentation, HostFeature, testing_presentation};

    let (_, _, cx) = workspace_manager(cx);
    assert!(cx.debug_bounds("application-menu").is_none());
    cx.update(|window, cx| {
        cx.set_global(testing_presentation().without_features(&[HostFeature::ApplicationMenuBar]));
        window.refresh();
    });
    cx.run_until_parked();
    click("application-menu", cx);
    for selector in [
        "application-menu-command-palette",
        "application-menu-add-server",
        "application-menu-keyboard-shortcuts",
        "application-menu-about",
    ] {
        assert!(
            cx.debug_bounds(selector).is_some(),
            "{selector} must remain reachable"
        );
    }
    cx.simulate_keystrokes("escape");
    cx.update(|window, cx| {
        cx.set_global::<DesktopPresentation>(testing_presentation());
        window.refresh();
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("application-menu").is_none());
}

#[gpui::test]
fn top_chrome_buttons_should_toggle_sidebar_and_present_the_new_workspace_combo_box(
    cx: &mut TestAppContext,
) {
    let (manager, _records, cx) = workspace_manager(cx);

    click("toggle-sidebar-button", cx);
    assert!(!manager.read_with(cx, |manager, cx| manager.sidebar.read(cx).layout().visible));

    cx.simulate_keystrokes("cmd-b");
    cx.run_until_parked();
    click("workspace-switcher", cx);

    assert_eq!(
        cx.update(|window, cx| {
            (
                manager.read(cx).workspaces.len(),
                window_combo_box_is_open(window, cx),
            )
        }),
        (1, true)
    );

    let panel = cx
        .debug_bounds("combo-box-panel")
        .expect("the Workspace Switcher panel should render");
    let workspace = cx
        .debug_bounds("workspace-manager")
        .expect("the Workspace root should render");
    assert!(panel.left() >= workspace.left() && panel.right() <= workspace.right());
    assert!(panel.size.width > px(240.0) && panel.size.width <= px(420.0));
    let open_label = cx
        .debug_bounds("combo-box-row-2-label")
        .expect("the New Workspace label should render");
    let open_shortcut = cx
        .debug_bounds("combo-box-row-2-shortcut")
        .expect("the New Workspace shortcut should render");
    assert!(open_shortcut.left() - open_label.right() >= px(24.0));
    let chooser = cx
        .debug_bounds("workspace-switcher")
        .expect("the top chooser should render");
    assert_eq!(panel.top(), chooser.bottom() + px(4.0));
    assert_eq!(
        cx.debug_bounds("combo-box-input-row")
            .expect("the compact ComboBox input row should render")
            .size
            .height,
        px(28.0)
    );
    cx.simulate_keystrokes("f r e s h");
    cx.run_until_parked();
    for selector in [
        "workspace-switcher-new-scratch-workspace",
        "workspace-switcher-new-workspace",
    ] {
        let row = cx
            .debug_bounds(selector)
            .expect("the compact Workspace source row should render");
        // Selector rows share the chrome control height with the trigger and the filter above them.
        assert_eq!(row.size.height, px(28.0));
        assert_eq!(
            row.left() - panel.left(),
            panel.right() - row.right(),
            "{selector} should have equal left and right insets"
        );
    }
}

#[gpui::test]
fn workspace_pin_indicator_should_track_explicit_pin_state(cx: &mut TestAppContext) {
    let directory = temporary_directory("pinned-directory");
    fs::create_dir_all(&directory).unwrap();
    let (manager, records, cx) =
        workspace_manager_with_directory_selection([Ok(Some(directory.clone()))], cx);
    assert!(cx.debug_bounds("workspace-row-pin-1").is_none());
    choose_pin_directory(&manager, cx);
    assert!(cx.debug_bounds("workspace-row-pin-1").is_some());
    assert_eq!(records.starts().len(), 1);
    assert_eq!(
        manager.read_with(cx, |manager, _| manager.workspaces.len()),
        1
    );
    cx.update(|window, cx| {
        manager.update(cx, |manager, cx| {
            manager.apply_directory_pin(WorkspaceId::new(1), None, window, cx);
        })
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("workspace-row-pin-1").is_none());
    assert_eq!(records.starts().len(), 1);
    fs::remove_dir_all(directory).unwrap();
}

#[gpui::test]
fn the_workspace_chip_should_appear_only_while_the_sidebar_is_hidden(cx: &mut TestAppContext) {
    let (manager, _, cx) = workspace_manager(cx);

    assert!(
        cx.debug_bounds("workspace-chip").is_none(),
        "the sidebar already answers which Workspace is active"
    );

    click("toggle-sidebar-button", cx);

    assert!(!manager.read_with(cx, |manager, cx| manager.sidebar.read(cx).layout().visible));
    assert!(
        cx.debug_bounds("workspace-chip").is_some(),
        "nothing named the Active Workspace once the sidebar closed"
    );

    cx.simulate_keystrokes("cmd-b");
    redraw(cx);
    // The unified keyed ResizeHandle persists across visibility changes, so the GPUI test
    // inspector needs one more refresh to retire selectors from the preceding frame.
    redraw(cx);

    assert!(
        cx.debug_bounds("workspace-chip").is_none(),
        "the chip outlived the sidebar it stands in for"
    );
}

#[gpui::test]
fn the_workspace_chip_should_follow_the_active_workspace(cx: &mut TestAppContext) {
    let (mut text_context, rendered_text) = RecordingRenderedText::context(cx);
    let cx = &mut text_context;
    let (manager, _, cx) = workspace_manager(cx);

    click("toggle-sidebar-button", cx);
    publish_workspace(cx);
    manager.update(cx, |manager, cx| {
        manager
            .workspaces
            .rename_workspace(WorkspaceId::new(2), "New Active Workspace".into())
            .unwrap();
        cx.notify();
    });
    redraw(cx);

    let chip = cx
        .debug_bounds("workspace-chip")
        .expect("the chip was not rendered for the new Active Workspace");
    let chooser = cx
        .debug_bounds("workspace-switcher")
        .expect("the Workspace chooser was not rendered");

    assert_eq!(
        manager.read_with(cx, |manager, _| manager.workspaces.len()),
        2
    );
    assert!(
        chooser.left() <= chip.left() && chip.right() <= chooser.right(),
        "the chip escaped the Workspace chooser: {chip:?} {chooser:?}"
    );
    assert_rendered_text(
        "workspace-chip-label",
        "New Active Workspace",
        &rendered_text,
        cx,
    );
}

#[gpui::test]
fn collapsed_top_chrome_should_ignore_a_larger_resized_sidebar_width(cx: &mut TestAppContext) {
    let (manager, _, cx) = workspace_manager(cx);
    manager.update(cx, |manager, cx| {
        manager
            .workspaces
            .rename_workspace(
                WorkspaceId::new(1),
                "A Workspace Name That Must Be Truncated".to_owned(),
            )
            .expect("the Active Workspace should be renamed");
        cx.notify();
    });
    let root = cx
        .debug_bounds("workspace-manager")
        .expect("the Workspace manager was not rendered");
    drag_to(
        "workspace-sidebar-resize-handle",
        root.origin.x + px(320.0),
        cx,
    );

    click("toggle-sidebar-button", cx);

    let chrome = cx
        .debug_bounds("workspace-top-chrome")
        .expect("the collapsed top-left chrome was not rendered");
    let spacer = cx
        .debug_bounds("tab-manager-top-spacer")
        .expect("the collapsed top-left spacer was not rendered");
    let tab_bar = cx
        .debug_bounds("tab-bar")
        .expect("the Tab bar was not rendered");
    let divider = cx
        .debug_bounds("workspace-sidebar-resize-handle-divider")
        .expect("the collapsed sidebar divider was not rendered");
    let collapsed_width = cx.update(|window, cx| {
        WorkspaceChromeLayout::collapsed_width(
            &WorkspaceChromeIdentity {
                name: "A Workspace Name That Must Be Truncated".to_owned(),
                worktree: None,
                pinned: false,
                status: None,
            },
            window,
            cx,
        )
    });
    assert_eq!(
        (
            chrome.size.width,
            spacer.size.width,
            tab_bar.origin.x,
            divider.center().x,
        ),
        (
            collapsed_width,
            collapsed_width,
            root.origin.x + collapsed_width,
            root.origin.x + collapsed_width,
        )
    );
}

#[gpui::test]
fn collapsed_top_chrome_should_fit_a_short_workspace_name(cx: &mut TestAppContext) {
    let (manager, _, cx) = workspace_manager(cx);
    manager.update(cx, |manager, cx| {
        manager
            .workspaces
            .rename_workspace(WorkspaceId::new(1), "A".to_owned())
            .expect("the Active Workspace should be renamed");
        cx.notify();
    });

    click("toggle-sidebar-button", cx);

    let root = cx
        .debug_bounds("workspace-manager")
        .expect("the Workspace manager was not rendered");
    let chrome = cx
        .debug_bounds("workspace-top-chrome")
        .expect("the collapsed top-left chrome was not rendered");
    let spacer = cx
        .debug_bounds("tab-manager-top-spacer")
        .expect("the collapsed top-left spacer was not rendered");
    let tab_bar = cx
        .debug_bounds("tab-bar")
        .expect("the Tab bar was not rendered");
    assert!(chrome.size.width < px(212.0));
    assert_eq!(
        (spacer.size.width, tab_bar.origin.x),
        (chrome.size.width, root.origin.x + chrome.size.width)
    );
}

#[gpui::test]
fn collapsed_workspace_switcher_should_stop_at_the_tab_item_maximum(cx: &mut TestAppContext) {
    let (manager, _, cx) = workspace_manager(cx);
    manager.update(cx, |manager, cx| {
        manager
            .workspaces
            .rename_workspace(
                WorkspaceId::new(1),
                "A Workspace Name That Must Be Truncated".to_owned(),
            )
            .expect("the Active Workspace should be renamed");
        cx.notify();
    });

    click("toggle-sidebar-button", cx);

    let switcher = cx
        .debug_bounds("workspace-switcher")
        .expect("the collapsed Workspace switcher was not rendered");
    let expected = cx.update(|_, cx| {
        let appearance = crate::ui::appearance::chrome(cx);
        appearance.spacing(super::super::tab_manager::TAB_ITEM_MAXIMUM_WIDTH)
    });
    assert_eq!(switcher.size.width, expected);
}

#[gpui::test]
fn collapsed_top_chrome_should_fit_a_short_name_with_its_pin_indicator(cx: &mut TestAppContext) {
    let directory = temporary_directory("collapsed-pin");
    fs::create_dir_all(&directory).unwrap();
    let (manager, _, cx) =
        workspace_manager_with_directory_selection([Ok(Some(directory.clone()))], cx);
    choose_pin_directory(&manager, cx);
    cx.update(|window, cx| {
        manager.update(cx, |manager, cx| {
            assert!(manager.rename_workspace(WorkspaceId::new(1), "A", None, window, cx));
        })
    });
    cx.run_until_parked();
    click("toggle-sidebar-button", cx);
    let pinned_chrome = cx.debug_bounds("workspace-top-chrome").unwrap();
    let label = cx.debug_bounds("workspace-chip-label").unwrap();
    let pin = cx.debug_bounds("workspace-chip-pin").unwrap();
    let switcher_icon = cx.debug_bounds("workspace-switcher-icon").unwrap();
    assert_eq!(pin.left() - switcher_icon.right(), px(8.0));
    assert_eq!(label.left() - pin.right(), px(5.0));
    let chooser = cx.debug_bounds("workspace-switcher").unwrap();
    assert!(label.size.width > px(0.0));
    assert!(pin.right() <= label.left() && label.right() <= chooser.right());
    assert_eq!(
        cx.debug_bounds("tab-manager-top-spacer")
            .unwrap()
            .size
            .width,
        pinned_chrome.size.width
    );
    assert_eq!(
        cx.debug_bounds("workspace-sidebar-resize-handle-divider")
            .unwrap()
            .center()
            .x,
        pinned_chrome.right()
    );

    cx.update(|window, cx| {
        manager.update(cx, |manager, cx| {
            manager.apply_directory_pin(WorkspaceId::new(1), None, window, cx);
        });
    });
    redraw(cx);
    let unpinned_chrome = cx.debug_bounds("workspace-top-chrome").unwrap();
    assert_eq!(
        pinned_chrome.size.width - unpinned_chrome.size.width,
        px(17.0)
    );
    assert!(cx.debug_bounds("workspace-chip-label").unwrap().size.width >= label.size.width);
    fs::remove_dir_all(directory).unwrap();
}

#[gpui::test]
fn collapsed_top_chrome_should_preserve_the_default_label_beside_both_actions(
    cx: &mut TestAppContext,
) {
    let (manager, _, cx) = workspace_manager(cx);
    manager.update(cx, |manager, cx| {
        manager
            .workspaces
            .rename_workspace(WorkspaceId::new(1), "Default".to_owned())
            .expect("the Active Workspace should be renamed");
        cx.notify();
    });
    let name_width = cx.update(|window, _| {
        let run = window.text_style().to_run("Default".len());
        window
            .text_system()
            .shape_line("Default".into(), px(12.0), &[run], None)
            .width
    });

    click("toggle-sidebar-button", cx);

    let label = cx
        .debug_bounds("workspace-chip-label")
        .expect("collapsed Workspace label");
    let chooser = cx
        .debug_bounds("workspace-switcher")
        .expect("Workspace chooser");
    let toggle = cx
        .debug_bounds("toggle-sidebar-button")
        .expect("sidebar toggle");
    let chrome = cx
        .debug_bounds("workspace-top-chrome")
        .expect("collapsed top chrome");
    assert!(
        label.size.width >= name_width,
        "Default needs {name_width:?}, but the collapsed label received {:?}",
        label.size.width
    );
    assert!(chooser.left() <= label.left() && label.right() <= chooser.right());
    assert!(toggle.right() <= chooser.left() && chooser.right() <= chrome.right());
}

#[gpui::test]
fn collapsed_workspace_switcher_should_open_from_each_part_without_dragging(
    cx: &mut TestAppContext,
) {
    let (manager, platform, cx) = workspace_manager_with_operating_system_window_drag_platform(cx);
    let expanded_toggle = cx.debug_bounds("toggle-sidebar-button").unwrap();
    click("toggle-sidebar-button", cx);
    assert_eq!(
        cx.debug_bounds("toggle-sidebar-button").unwrap(),
        expanded_toggle
    );

    let chooser = cx.debug_bounds("workspace-switcher").unwrap();
    let switcher_icon = cx.debug_bounds("workspace-switcher-icon").unwrap();
    assert!(cx.debug_bounds("workspace-chip-icon").is_none());
    let label = cx.debug_bounds("workspace-chip-label").unwrap();
    let tabs = cx.debug_bounds("tab-bar").unwrap();
    assert_eq!(expanded_toggle.left(), frame_space(cx));
    assert_eq!(expanded_toggle.size, gpui::size(px(28.0), px(28.0)));
    assert_eq!(chooser.left(), expanded_toggle.right() + frame_space(cx));
    // Ten pixels of content padding inside the one-pixel trigger border.
    assert_eq!(switcher_icon.left() - chooser.left(), px(11.0));
    let trailing_inset = chooser.right() - label.right();
    assert!(trailing_inset >= px(11.0) && trailing_inset < px(12.0));
    assert_eq!(label.left() - switcher_icon.right(), px(8.0));
    assert_eq!(tabs.left() - chooser.right(), frame_space(cx));

    for position in [
        switcher_icon.center(),
        label.center(),
        point(chooser.left() + px(2.0), chooser.center().y),
        point(chooser.right() - px(2.0), chooser.center().y),
        point(chooser.center().x, chooser.top() + px(2.0)),
    ] {
        cx.simulate_mouse_move(position, None, Modifiers::none());
        cx.simulate_click(position, Modifiers::none());
        cx.run_until_parked();
        assert!(
            cx.update(|window, cx| window_combo_box_is_open(window, cx)),
            "click at {position:?} did not open chooser {chooser:?}"
        );
        assert!(
            cx.debug_bounds("workspace-switcher-new-scratch-workspace")
                .is_some()
        );
        assert!(
            cx.debug_bounds("workspace-switcher-new-workspace")
                .is_some()
        );
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(cx.update(|window, cx| {
            manager
                .read(cx)
                .workspaces
                .active()
                .payload()
                .read(cx)
                .focused_terminal_is_focused(window, cx)
        }));
    }
    assert_eq!(platform.counts(), (0, 0, 0));
}

#[gpui::test]
fn collapsed_chrome_geometry_survives_combo_box_theme_replacement(cx: &mut TestAppContext) {
    use spaceterm_ui::{ComboBoxMetrics, ComboBoxPaint, ComboBoxTheme};

    let (manager, _, cx) = workspace_manager(cx);
    manager.update(cx, |manager, cx| {
        manager
            .workspaces
            .rename_workspace(WorkspaceId::new(1), "A".into())
            .unwrap();
        cx.notify();
    });
    click("toggle-sidebar-button", cx);
    let original_chrome = cx.debug_bounds("workspace-top-chrome").unwrap();
    let original_label = cx.debug_bounds("workspace-chip-label").unwrap();
    cx.update(|window, cx| {
        let color = gpui::rgb(0x222222);
        cx.set_global(ComboBoxTheme::new(
            ComboBoxPaint::new(
                color, color, color, color, color, color, color, color, color,
            ),
            ComboBoxMetrics::new(px(240.0), px(40.0)).trigger_shape(px(7.0)),
        ));
        window.refresh();
    });
    redraw(cx);

    let chrome = cx.debug_bounds("workspace-top-chrome").unwrap();
    assert_eq!(chrome.size.width, original_chrome.size.width);
    assert_eq!(
        cx.debug_bounds("workspace-chip-label").unwrap().size.width,
        original_label.size.width
    );
    assert_eq!(
        cx.debug_bounds("tab-manager-top-spacer")
            .unwrap()
            .size
            .width,
        chrome.size.width
    );
    assert_eq!(
        cx.debug_bounds("workspace-sidebar-resize-handle-divider")
            .unwrap()
            .center()
            .x,
        chrome.right()
    );
}

#[gpui::test]
fn workspace_created_while_collapsed_should_share_the_active_top_chrome_width(
    cx: &mut TestAppContext,
) {
    let (_, _, cx) = workspace_manager(cx);
    click("toggle-sidebar-button", cx);

    publish_workspace(cx);
    cx.run_until_parked();

    let chrome = cx
        .debug_bounds("workspace-top-chrome")
        .expect("the collapsed top-left chrome was not rendered");
    let spacer = cx
        .debug_bounds("tab-manager-top-spacer")
        .expect("the new Workspace top-left spacer was not rendered");
    assert_eq!(spacer.size.width, chrome.size.width);
}

#[gpui::test]
fn collapsed_top_chrome_should_fit_after_pinning_changes_name(cx: &mut TestAppContext) {
    let directory = temporary_directory("pinned-directory-with-a-long-name");
    fs::create_dir_all(&directory).unwrap();
    let (manager, _, cx) = workspace_manager(cx);
    click("toggle-sidebar-button", cx);
    let name = directory
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    cx.update(|window, cx| {
        manager.update(cx, |manager, cx| {
            let directory = manager
                .local_filesystem
                .validate_directory(&directory)
                .unwrap();
            manager.apply_directory_pin(WorkspaceId::new(1), Some(directory), window, cx);
        })
    });
    cx.run_until_parked();
    assert_eq!(
        manager.read_with(cx, |manager, _| manager
            .workspaces
            .active()
            .name()
            .to_owned()),
        name
    );
    let chrome = cx.debug_bounds("workspace-top-chrome").unwrap();
    let spacer = cx.debug_bounds("tab-manager-top-spacer").unwrap();
    assert_eq!(spacer.size.width, chrome.size.width);
    fs::remove_dir_all(directory).unwrap();
}

#[gpui::test]
fn collapsed_top_chrome_should_preserve_name_after_inactive_shell_exit(cx: &mut TestAppContext) {
    let (mut text_context, rendered_text) = RecordingRenderedText::context(cx);
    let cx = &mut text_context;
    let (manager, _records, cx) = workspace_manager(cx);
    let core = local_core(cx);
    let inactive_pane = core.edits.applied_inventory().workspaces[0].tabs[0].root_pane;
    publish_workspace(cx);
    cx.update(|window, cx| {
        manager.update(cx, |manager, cx| {
            let name = "Surviving Active Workspace";
            assert!(manager.rename_workspace(WorkspaceId::new(2), name, None, window, cx));
        })
    });
    cx.run_until_parked();
    click("toggle-sidebar-button", cx);

    core.edits.exit_pane(inactive_pane);
    cx.run_until_parked();

    let chrome = cx
        .debug_bounds("workspace-top-chrome")
        .expect("the collapsed top-left chrome was not rendered");
    let spacer = cx
        .debug_bounds("tab-manager-top-spacer")
        .expect("the active Tab manager spacer was not rendered");
    assert_eq!(
        (
            manager.read_with(cx, |manager, _| manager.workspaces.active_id()),
            spacer.size.width,
        ),
        (WorkspaceId::new(2), chrome.size.width)
    );
    assert_rendered_text(
        "workspace-chip-label",
        "Surviving Active Workspace",
        &rendered_text,
        cx,
    );
}

#[gpui::test]
fn workspace_scrollbar_should_reveal_when_the_list_scrolls(cx: &mut TestAppContext) {
    let (manager, _records, cx) = workspace_manager(cx);
    for _ in 0..24 {
        publish_workspace(cx);
    }
    manager.read_with(cx, |manager, cx| {
        manager
            .sidebar
            .read(cx)
            .scroll_handle()
            .set_offset(point(px(0.0), px(0.0)));
    });
    manager.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();

    let list = cx
        .debug_bounds("workspace-list")
        .expect("the Workspace list was not rendered");
    cx.simulate_event(ScrollWheelEvent {
        position: list.center(),
        delta: ScrollDelta::Pixels(point(px(0.0), px(-120.0))),
        modifiers: Modifiers::none(),
        touch_phase: TouchPhase::Moved,
    });
    cx.run_until_parked();

    let offset = manager.read_with(cx, |manager, cx| {
        manager.sidebar.read(cx).scroll_handle().offset().y
    });
    assert!(
        offset < px(0.0),
        "the Workspace list did not scroll; offset was {offset:?}"
    );
    let thumb = cx
        .debug_bounds("workspace-scrollbar-thumb")
        .expect("the Workspace scrollbar thumb was not rendered");
    assert!(
        thumb.size.width > px(0.0)
            && thumb.size.height > px(0.0)
            && thumb.size.height < list.size.height,
        "the revealed Workspace scrollbar had unexpected bounds: {thumb:?}"
    );
}

#[gpui::test]
fn workspace_list_publishes_a_named_scroll_bar_before_it_is_revealed(cx: &mut TestAppContext) {
    use spaceterm_ui::a11y_testing::A11yTree;

    let (_manager, _records, cx) = workspace_manager(cx);
    for _ in 0..24 {
        publish_workspace(cx);
    }
    let tree = A11yTree::read(cx);
    assert_eq!(tree.node("Workspace list")["aria"]["role"], "ScrollBar");
    assert_eq!(tree.with_role("ScrollBar").len(), 1);
}

fn workspace_order(manager: &Entity<WorkspaceManager>, cx: &mut VisualTestContext) -> Vec<u64> {
    manager.read_with(cx, |manager, _| {
        manager
            .workspaces
            .iter()
            .map(|workspace| workspace.id().get())
            .collect()
    })
}

#[gpui::test]
fn a_workspace_row_drag_released_on_its_first_move_should_land(cx: &mut TestAppContext) {
    let (manager, _records, cx) = workspace_manager(cx);
    publish_workspace(cx);
    publish_workspace(cx);
    cx.run_until_parked();
    let first = cx.debug_bounds("workspace-row-1-inactive").unwrap();
    let release =
        cx.debug_bounds("workspace-row-3-active").unwrap().center() + point(px(0.0), px(4.0));

    cx.simulate_mouse_move(first.center(), None, Modifiers::none());
    cx.simulate_mouse_down(first.center(), MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(release, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    cx.simulate_mouse_up(release, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();

    assert_eq!(workspace_order(&manager, cx), vec![2, 3, 1]);
}

#[gpui::test]
fn a_workspace_row_released_just_below_the_list_should_land_at_its_end(cx: &mut TestAppContext) {
    let (manager, _records, cx) = workspace_manager(cx);
    publish_workspace(cx);
    publish_workspace(cx);
    cx.run_until_parked();
    let first = cx.debug_bounds("workspace-row-1-inactive").unwrap();
    let list = cx.debug_bounds("workspace-list").unwrap();
    let footer = cx.debug_bounds("workspace-sidebar-footer").unwrap();
    assert!(footer.top() >= list.bottom());
    // In line with the rows, but over the footer below the list.
    let below = point(first.center().x, footer.center().y);

    cx.simulate_mouse_move(first.center(), None, Modifiers::none());
    cx.simulate_mouse_down(first.center(), MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        first.center() + point(px(0.0), px(8.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    cx.run_until_parked();
    cx.simulate_mouse_move(below, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    cx.simulate_mouse_up(below, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();

    assert_eq!(workspace_order(&manager, cx), vec![2, 3, 1]);
}

#[gpui::test]
fn dragging_a_workspace_row_should_open_a_gap_and_settle_there_on_release(cx: &mut TestAppContext) {
    let (manager, _records, cx) = workspace_manager(cx);
    publish_workspace(cx);
    publish_workspace(cx);
    cx.run_until_parked();
    let first = cx.debug_bounds("workspace-row-1-inactive").unwrap();
    let second = cx.debug_bounds("workspace-row-2-inactive").unwrap();
    let third = cx.debug_bounds("workspace-row-3-active").unwrap();
    let origin = |selector: &'static str, cx: &mut VisualTestContext| {
        cx.debug_bounds(selector).map(|row| row.origin)
    };

    cx.simulate_mouse_move(first.center(), None, Modifiers::none());
    cx.simulate_mouse_down(first.center(), MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        first.center() + point(px(0.0), px(8.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    cx.run_until_parked();
    cx.simulate_mouse_move(
        second.center() + point(px(0.0), px(4.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    finish_slides(cx);
    let between = origin("workspace-row-2-inactive", cx);
    // Beside the rows, where the lifted copy stays in line with them.
    let beside = point(px(0.0), px(4.0));
    let release = third.center() + point(px(30.0), px(4.0));
    cx.simulate_mouse_move(release, MouseButton::Left, Modifiers::none());
    finish_slides(cx);
    let landing = gpui::Bounds::new(third.origin, first.size);
    let dashed = cx
        .debug_bounds("workspace-row-selection-1-landing")
        .is_some();
    let during = (
        workspace_order(&manager, cx),
        cx.debug_bounds("workspace-row-1-inactive"),
        origin("workspace-row-3-active", cx),
        cx.debug_bounds("workspace-row-preview-1-inactive"),
    );
    cx.simulate_mouse_up(release, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();

    assert_eq!(between, Some(first.origin));
    assert_eq!(
        during,
        (
            vec![1, 2, 3],
            Some(landing),
            Some(second.origin),
            Some(gpui::Bounds::new(third.origin + beside, first.size)),
        ),
        "a dragged row must show its faded face where it lands, open a gap there, and hold its \
         lifted copy in line with the rows"
    );
    assert!(
        dashed,
        "a dragged row's faded face must edge its chip with a dashed line"
    );
    assert_eq!(
        (
            workspace_order(&manager, cx),
            manager.read_with(cx, |manager, _| manager.workspaces.active_id()),
        ),
        (vec![2, 3, 1], WorkspaceId::new(3))
    );
    assert!(cx.debug_bounds("drag-preview").is_none());
    // The moved row starts where its copy was released and settles into its new place.
    assert_eq!(
        origin("workspace-row-1-inactive", cx),
        Some(third.origin + beside)
    );
    finish_slides(cx);
    assert_eq!(
        [
            origin("workspace-row-2-inactive", cx),
            origin("workspace-row-3-active", cx),
            origin("workspace-row-1-inactive", cx),
        ],
        [Some(first.origin), Some(second.origin), Some(third.origin)]
    );

    // Position shortcuts follow the presented order.
    cx.simulate_keystrokes("ctrl-1");
    cx.run_until_parked();
    assert_eq!(
        manager.read_with(cx, |manager, _| manager.workspaces.active_id()),
        WorkspaceId::new(2)
    );
}

#[gpui::test]
fn a_closed_workspace_row_should_leave_a_gap_that_closes(cx: &mut TestAppContext) {
    let (_manager, _records, cx) = workspace_manager(cx);
    publish_workspace(cx);
    cx.run_until_parked();
    cx.update(|_, cx| cx.set_global(crate::ui::drag_and_drop::AnimatePresence));
    let first = cx.debug_bounds("workspace-row-1-inactive").unwrap();
    let second = cx.debug_bounds("workspace-row-2-active").unwrap();

    right_click("workspace-row-1-inactive", cx);
    click("workspace-menu-row-close", cx);
    click("modal-action-close-confirm", cx);
    let closing = cx
        .debug_bounds("workspace-row-2-active")
        .map(|row| row.origin);
    crate::ui::drag_and_drop::finish_slides(cx);
    let closed = cx
        .debug_bounds("workspace-row-2-active")
        .map(|row| row.origin);

    assert_eq!(
        (closing, closed),
        (Some(second.origin), Some(first.origin)),
        "the row after a closed one must start in its own place and close the gap"
    );
}

#[gpui::test]
fn selecting_another_workspace_should_move_the_selection_from_the_old_row(cx: &mut TestAppContext) {
    let (_manager, _records, cx) = workspace_manager(cx);
    publish_workspace(cx);
    finish_slides(cx);
    cx.update(|_, cx| cx.set_global(crate::ui::drag_and_drop::AnimatePresence));
    let first = cx.debug_bounds("workspace-row-1-inactive").unwrap();
    let second = cx.debug_bounds("workspace-row-2-active").unwrap();
    let selection = cx.debug_bounds("workspace-row-selection-2").unwrap().origin;
    let chip = |cx: &mut VisualTestContext| {
        cx.debug_bounds("workspace-row-selection-1")
            .expect("the selected row's chip was not rendered")
            .origin
    };

    click("workspace-row-1-inactive", cx);
    let leaving = chip(cx);
    finish_slides(cx);
    let landed = chip(cx);

    assert_eq!(
        (leaving, landed),
        (selection, selection + (first.origin - second.origin)),
        "the selection must leave from the old row and land on the new one"
    );
}

#[gpui::test]
fn switching_to_a_workspace_with_fewer_tabs_should_start_its_tab_strip_from_the_old_one(
    cx: &mut TestAppContext,
) {
    let (_manager, _records, cx) = workspace_manager(cx);
    cx.simulate_keystrokes("cmd-t cmd-t");
    publish_workspace(cx);
    finish_slides(cx);
    click("workspace-row-1-inactive", cx);
    finish_slides(cx);
    cx.update(|_, cx| cx.set_global(crate::ui::drag_and_drop::AnimatePresence));
    let first = cx.debug_bounds("tab-item-1-inactive").unwrap().origin;
    let third = cx.debug_bounds("tab-item-3-active").unwrap().origin;
    let selection = cx.debug_bounds("tab-item-3-chip").unwrap().origin;
    let create = cx.debug_bounds("create-tab-button").unwrap().origin;
    let strip = |cx: &mut VisualTestContext| {
        (
            cx.debug_bounds("tab-item-1-chip")
                .expect("the arriving Tab's chip was not rendered")
                .origin,
            cx.debug_bounds("create-tab-button").unwrap().origin,
        )
    };

    click("workspace-row-2-inactive", cx);
    let (leaving, closing) = strip(cx);
    finish_slides(cx);
    let (landed, closed) = strip(cx);

    assert_eq!(
        (leaving, closing, landed),
        (selection, create, selection + (first - third)),
        "the selection must leave from the old active Tab, and the strip's end from the old end"
    );
    assert!(
        closed.x < create.x,
        "the strip must close the place of the Tabs it lacks, got {closed:?} from {create:?}"
    );
}

#[gpui::test]
fn switching_to_a_workspace_with_an_overflowing_tab_strip_should_keep_its_tabs_in_place(
    cx: &mut TestAppContext,
) {
    let (_manager, _records, cx) = workspace_manager(cx);
    // A narrow window leaves the Tab bar too little room for fourteen Tabs at their readable
    // minimum.
    cx.simulate_resize(gpui::size(px(1200.0), px(800.0)));
    cx.run_until_parked();
    for _ in 0..13 {
        cx.simulate_keystrokes("cmd-t");
    }
    publish_workspace(cx);
    finish_slides(cx);
    click("workspace-row-1-inactive", cx);
    finish_slides(cx);
    let strip = cx.debug_bounds("tab-items").unwrap();
    let rest = ["tab-item-13-inactive", "tab-item-14-active"]
        .map(|selector| cx.debug_bounds(selector).map(|tab| tab.origin));
    click("workspace-row-2-inactive", cx);
    finish_slides(cx);
    cx.update(|_, cx| cx.set_global(crate::ui::drag_and_drop::AnimatePresence));
    let selection = cx.debug_bounds("tab-item-1-chip").unwrap().origin;
    let tabs = |cx: &mut VisualTestContext| {
        ["tab-item-13-inactive", "tab-item-14-active"]
            .map(|selector| cx.debug_bounds(selector).map(|tab| tab.origin))
    };

    click("workspace-row-1-inactive", cx);
    let arriving = tabs(cx);
    let leaving = cx.debug_bounds("tab-item-14-chip").unwrap().origin;
    finish_slides(cx);

    assert!(
        rest[1].is_some_and(|last| strip.right() < last.x + strip.size.width),
        "the strip must overflow for this test, got {rest:?} in {strip:?}"
    );
    assert_eq!(
        (arriving, leaving, tabs(cx)),
        (rest, selection, rest),
        "an overflowing strip's Tabs must keep their places while the selection leaves from the \
         old one"
    );
}

#[gpui::test]
fn a_new_workspace_should_start_its_tab_strip_from_a_scrolled_old_one(cx: &mut TestAppContext) {
    let (_manager, _records, cx) = workspace_manager(cx);
    for _ in 0..13 {
        cx.simulate_keystrokes("cmd-t");
    }
    finish_slides(cx);
    cx.update(|_, cx| cx.set_global(crate::ui::drag_and_drop::AnimatePresence));
    let selection = cx.debug_bounds("tab-item-14-chip").unwrap().origin;
    let create = cx.debug_bounds("create-tab-button").unwrap().origin;

    publish_workspace(cx);
    cx.run_until_parked();
    let leaving = (
        cx.debug_bounds("tab-item-1-chip")
            .expect("the new Workspace's Tab chip was not rendered")
            .origin,
        cx.debug_bounds("create-tab-button").unwrap().origin,
    );

    assert_eq!(
        leaving,
        (selection, create),
        "the selection and the strip's end must leave from where a scrolled strip drew them"
    );
}

#[gpui::test]
fn switching_workspaces_while_a_dropped_tab_settles_should_move_the_selection_from_where_it_is_drawn(
    cx: &mut TestAppContext,
) {
    let (_manager, _records, cx) = workspace_manager(cx);
    cx.simulate_keystrokes("cmd-t cmd-t");
    finish_slides(cx);
    cx.update(|_, cx| cx.set_global(crate::ui::drag_and_drop::AnimatePresence));
    let first = cx.debug_bounds("tab-item-1-inactive").unwrap();
    let third = cx.debug_bounds("tab-item-3-active").unwrap();
    cx.simulate_mouse_move(third.center(), None, Modifiers::none());
    cx.simulate_mouse_down(third.center(), MouseButton::Left, Modifiers::none());
    // Past the middle of Tab 1, where a release lands beside it rather than joining it.
    for position in [
        third.center() - point(px(8.0), px(0.0)),
        first.center() + point(px(60.0), px(0.0)),
    ] {
        cx.simulate_mouse_move(position, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
    }
    finish_slides(cx);
    let release = first.center() + point(px(60.0), px(0.0));
    cx.simulate_mouse_up(release, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    let drawn = cx.debug_bounds("tab-item-3-chip").unwrap().origin;

    publish_workspace(cx);
    cx.run_until_parked();
    let leaving = cx
        .debug_bounds("tab-item-1-chip")
        .expect("the new Workspace's Tab chip was not rendered")
        .origin;

    assert_eq!(
        leaving, drawn,
        "the selection must leave from where the settling Tab drew it"
    );
}

#[gpui::test]
fn a_new_workspace_should_start_its_tab_strip_from_the_old_one(cx: &mut TestAppContext) {
    let (_manager, _records, cx) = workspace_manager(cx);
    cx.simulate_keystrokes("cmd-t cmd-t");
    finish_slides(cx);
    cx.update(|_, cx| cx.set_global(crate::ui::drag_and_drop::AnimatePresence));
    let first = cx.debug_bounds("tab-item-1-inactive").unwrap().origin;
    let third = cx.debug_bounds("tab-item-3-active").unwrap().origin;
    let selection = cx.debug_bounds("tab-item-3-chip").unwrap().origin;
    let chip = |cx: &mut VisualTestContext| {
        cx.debug_bounds("tab-item-1-chip")
            .expect("the new Workspace's Tab chip was not rendered")
            .origin
    };

    publish_workspace(cx);
    cx.run_until_parked();
    let leaving = chip(cx);
    finish_slides(cx);
    let landed = chip(cx);

    assert_eq!(
        (leaving, landed),
        (selection, selection + (first - third)),
        "the selection must leave from the old Workspace's active Tab"
    );
}

#[gpui::test]
fn switching_to_a_workspace_with_more_tabs_should_grow_the_tabs_the_old_strip_lacked(
    cx: &mut TestAppContext,
) {
    let (_manager, _records, cx) = workspace_manager(cx);
    cx.simulate_keystrokes("cmd-t cmd-t");
    publish_workspace(cx);
    finish_slides(cx);
    cx.update(|_, cx| cx.set_global(crate::ui::drag_and_drop::AnimatePresence));
    let selection = cx.debug_bounds("tab-item-1-chip").unwrap().origin;
    let create = cx.debug_bounds("create-tab-button").unwrap().origin;
    let end = |cx: &mut VisualTestContext| cx.debug_bounds("create-tab-button").unwrap().origin;

    click("workspace-row-1-inactive", cx);
    let leaving = cx.debug_bounds("tab-item-3-chip").unwrap().origin;
    let growing = end(cx);
    finish_slides(cx);
    let grown = end(cx);

    assert_eq!(
        (leaving, growing),
        (selection, create),
        "the selection must leave from the old active Tab, and the strip's end from the old end"
    );
    assert!(
        create.x < grown.x,
        "the Tabs the old strip lacked must grow in, got {grown:?} from {create:?}"
    );
}

#[gpui::test]
fn switching_back_and_forth_quickly_should_start_each_tab_strip_from_the_old_end(
    cx: &mut TestAppContext,
) {
    let (_manager, _records, cx) = workspace_manager(cx);
    cx.simulate_keystrokes("cmd-t cmd-t");
    publish_workspace(cx);
    finish_slides(cx);
    cx.update(|_, cx| cx.set_global(crate::ui::drag_and_drop::AnimatePresence));
    let end = |cx: &mut VisualTestContext| cx.debug_bounds("create-tab-button").unwrap().origin.x;
    let later = |cx: &mut VisualTestContext| {
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(60));
        cx.update(|window, cx| window.simulate_next_frame(cx));
        cx.run_until_parked();
    };

    click("workspace-row-1-inactive", cx);
    later(cx);
    click("workspace-row-2-inactive", cx);
    later(cx);
    let left = end(cx);
    click("workspace-row-1-inactive", cx);
    let arrived = end(cx);

    assert!(
        (arrived - left).abs() <= px(1.0),
        "the Tab strip must start from the old strip's end at {left:?}, got {arrived:?}"
    );
}

#[gpui::test]
fn escape_should_cancel_a_workspace_row_drag_and_return_every_row_to_its_place(
    cx: &mut TestAppContext,
) {
    let (manager, _records, cx) = workspace_manager(cx);
    publish_workspace(cx);
    publish_workspace(cx);
    cx.run_until_parked();
    let first = cx.debug_bounds("workspace-row-1-inactive").unwrap();
    let third = cx.debug_bounds("workspace-row-3-active").unwrap();
    let release = third.center() + point(px(0.0), px(4.0));

    cx.simulate_mouse_move(first.center(), None, Modifiers::none());
    cx.simulate_mouse_down(first.center(), MouseButton::Left, Modifiers::none());
    for position in [first.center() + point(px(0.0), px(8.0)), release] {
        cx.simulate_mouse_move(position, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
    }
    finish_slides(cx);
    let opened = cx.debug_bounds("workspace-row-3-active").unwrap().origin != third.origin;
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    let cancelled = cx.debug_bounds("drag-preview").is_some();
    cx.simulate_mouse_up(release, MouseButton::Left, Modifiers::none());
    finish_slides(cx);

    assert_eq!(
        (
            opened,
            cancelled,
            workspace_order(&manager, cx),
            ["workspace-row-1-inactive", "workspace-row-3-active"]
                .map(|selector| cx.debug_bounds(selector).map(|row| row.origin)),
        ),
        (
            true,
            false,
            vec![1, 2, 3],
            [Some(first.origin), Some(third.origin)]
        )
    );
}

#[gpui::test]
fn a_single_motion_should_move_a_workspace_row_on_release(cx: &mut TestAppContext) {
    let (manager, _records, cx) = workspace_manager(cx);
    publish_workspace(cx);
    publish_workspace(cx);
    cx.run_until_parked();
    let first = cx.debug_bounds("workspace-row-1-inactive").unwrap();
    let third = cx.debug_bounds("workspace-row-3-active").unwrap();
    let release = third.center() + point(px(0.0), px(4.0));

    cx.simulate_mouse_move(first.center(), None, Modifiers::none());
    cx.simulate_mouse_down(first.center(), MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(release, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(release, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();

    assert_eq!(workspace_order(&manager, cx), vec![2, 3, 1]);
}

#[gpui::test]
fn escape_should_cancel_only_the_drag_in_progress(cx: &mut TestAppContext) {
    let (manager, _records, cx) = workspace_manager(cx);
    cx.simulate_keystrokes("cmd-t");
    publish_workspace(cx);
    cx.simulate_keystrokes("cmd-t");
    cx.simulate_keystrokes("ctrl-1");
    cx.run_until_parked();
    let (_, hidden_tabs) = active_tab_manager(&manager, cx);
    let first = cx.debug_bounds("tab-item-1-inactive").unwrap();
    let second = cx.debug_bounds("tab-item-2-active").unwrap();
    let past_second = second.center() + point(px(4.0), px(0.0));

    // A Tab drag in the first Workspace ends while that Workspace is hidden.
    cx.simulate_mouse_move(first.center(), None, Modifiers::none());
    cx.simulate_mouse_down(first.center(), MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(past_second, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-2");
    cx.run_until_parked();
    cx.simulate_mouse_up(past_second, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    let (_, visible_tabs) = active_tab_manager(&manager, cx);

    // Escape during a drag in the second Workspace cancels that drag alone.
    cx.simulate_mouse_move(first.center(), None, Modifiers::none());
    cx.simulate_mouse_down(first.center(), MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(past_second, MouseButton::Left, Modifiers::none());
    finish_slides(cx);
    let opened = cx.debug_bounds("tab-item-2-active").unwrap().origin != second.origin;
    cx.simulate_keystrokes("escape");
    finish_slides(cx);
    let cancelled = (
        visible_tabs.read_with(cx, |tabs, _| tabs.dragged_tab()),
        cx.debug_bounds("tab-item-2-active").unwrap().origin != second.origin,
    );
    cx.simulate_mouse_up(past_second, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();

    // The hidden Tab bar never saw its release, so its drag landed nowhere.
    assert_eq!(
        (
            opened,
            cancelled,
            visible_tabs.read_with(cx, |tabs, _| tabs.tab_ids()),
            hidden_tabs.read_with(cx, |tabs, _| tabs.tab_ids()),
        ),
        (
            true,
            (None, false),
            vec![TabId::new(1), TabId::new(2)],
            vec![TabId::new(1), TabId::new(2)],
        )
    );
}

#[gpui::test]
fn workspace_scrollbar_thumb_should_drag_the_list(cx: &mut TestAppContext) {
    let (manager, _records, cx) = workspace_manager(cx);
    for _ in 0..24 {
        publish_workspace(cx);
    }
    manager.update(cx, |manager, cx| {
        manager
            .sidebar
            .read(cx)
            .scroll_handle()
            .set_offset(point(px(0.0), px(0.0)));
        manager
            .sidebar
            .update(cx, |sidebar, cx| sidebar.reveal_scrollbar(cx));
    });
    cx.run_until_parked();

    let thumb = cx
        .debug_bounds("workspace-scrollbar-thumb-hitbox")
        .expect("the Workspace scrollbar hitbox was not rendered");
    let list = cx
        .debug_bounds("workspace-list")
        .expect("the Workspace list was not rendered");
    let before = manager.read_with(cx, |manager, cx| {
        manager.sidebar.read(cx).scroll_handle().offset().y
    });
    let start = thumb.center();
    let destination = point(start.x, list.bottom() - thumb.size.height / 2.0);
    cx.simulate_mouse_move(start, None, Modifiers::none());
    cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        point(start.x, start.y + px(12.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    cx.simulate_mouse_move(destination, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(destination, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();

    let state = manager.read_with(cx, |manager, cx| {
        manager.sidebar.read(cx).scroll_handle().offset().y
    });
    assert!(
        state < before,
        "the Workspace list did not finish a scrollbar drag: {state:?}"
    );
}

#[gpui::test]
fn closing_an_inactive_workspace_should_keep_the_sidebar_where_it_was_scrolled(
    cx: &mut TestAppContext,
) {
    let (manager, _records, cx) = workspace_manager(cx);
    for _ in 0..24 {
        publish_workspace(cx);
    }
    finish_slides(cx);
    manager.update(cx, |manager, cx| {
        manager
            .sidebar
            .read(cx)
            .scroll_handle()
            .set_offset(point(px(0.0), px(0.0)));
    });
    cx.update(|window, cx| window.simulate_next_frame(cx));
    cx.run_until_parked();

    right_click("workspace-row-2-inactive", cx);
    click("workspace-menu-row-close", cx);
    click("modal-action-close-confirm", cx);
    finish_slides(cx);

    let state = manager.read_with(cx, |manager, cx| {
        (
            manager.workspaces.len(),
            manager.sidebar.read(cx).scroll_handle().offset().y,
        )
    });
    assert_eq!(
        state,
        (24, px(0.0)),
        "closing an inactive Workspace must not scroll the sidebar back to the active one"
    );
}

#[gpui::test]
fn creating_workspaces_should_scroll_the_active_workspace_into_view(cx: &mut TestAppContext) {
    let (manager, _records, cx) = workspace_manager(cx);
    for _ in 0..24 {
        publish_workspace(cx);
    }

    let state = manager.read_with(cx, |manager, cx| {
        (
            manager.workspaces.len(),
            manager.workspaces.active_id(),
            manager.sidebar.read(cx).scroll_handle().offset().y,
        )
    });
    assert!(
        state.0 == 25 && state.1 == WorkspaceId::new(25) && state.2 < px(0.0),
        "the Active Workspace was not revealed; state was {state:?}"
    );
    redraw(cx);
    let viewport = cx.debug_bounds("workspace-list").unwrap();
    let active = cx
        .debug_bounds("workspace-row-25-active")
        .expect("the new active row must be mounted");
    assert!(active.top() >= viewport.top() && active.bottom() <= viewport.bottom());
    assert!(active.left() >= viewport.left() && active.right() <= viewport.right());
}

#[gpui::test]
fn overflowing_workspace_list_should_not_cover_the_creation_footer(cx: &mut TestAppContext) {
    let (_manager, _records, cx) = workspace_manager(cx);
    for _ in 0..24 {
        publish_workspace(cx);
    }

    let sidebar = cx
        .debug_bounds("workspace-sidebar")
        .expect("the Workspace sidebar was not rendered");
    let list = cx
        .debug_bounds("workspace-list")
        .expect("the overflowing Workspace list was not rendered");
    let button = cx
        .debug_bounds("workspace-sidebar-footer")
        .expect("the sidebar footer was not rendered");
    assert_eq!(
        (
            list.origin.y + list.size.height,
            button.origin.y + button.size.height,
        ),
        (button.origin.y, sidebar.origin.y + sidebar.size.height)
    );
}

#[gpui::test]
fn command_b_should_collapse_the_top_chrome_and_expand_terminal_content(cx: &mut TestAppContext) {
    let (manager, _records, cx) = workspace_manager(cx);
    let collapsed_width = cx.update(|window, cx| {
        WorkspaceChromeLayout::collapsed_width(
            &chrome_identity(manager.read(cx).workspaces.active()),
            window,
            cx,
        )
    });
    let expanded_chrome = cx
        .debug_bounds("workspace-top-chrome")
        .expect("the fixed top-left chrome was not rendered");

    cx.simulate_keystrokes("cmd-b");
    cx.run_until_parked();

    let hidden_state =
        manager.read_with(cx, |manager, cx| manager.sidebar.read(cx).layout().visible);
    let collapsed_chrome = cx
        .debug_bounds("workspace-top-chrome")
        .expect("the fixed top-left chrome must remain rendered");
    let content = cx
        .debug_bounds("tab-manager-content")
        .expect("the active Tab content was not rendered");
    assert_eq!(
        (
            hidden_state,
            expanded_chrome.size.width,
            collapsed_chrome.size.width,
            content.origin.x,
        ),
        (
            false,
            px(WORKSPACE_SIDEBAR_DEFAULT_WIDTH),
            collapsed_width,
            px(0.0),
        )
    );
}

#[gpui::test]
fn command_shift_e_should_toggle_focus_and_reveal_a_hidden_sidebar(cx: &mut TestAppContext) {
    let (manager, _records, cx) = workspace_manager(cx);

    cx.simulate_keystrokes("cmd-shift-e");
    cx.run_until_parked();
    let sidebar_focused =
        cx.update(|window, cx| manager.read(cx).sidebar.read(cx).is_focused(window));

    cx.simulate_keystrokes("cmd-b");
    cx.run_until_parked();
    let hidden_state = cx.update(|window, cx| {
        let workspace_manager = manager.read(cx);
        (
            workspace_manager.sidebar.read(cx).layout().visible,
            workspace_manager.sidebar.read(cx).is_focused(window),
            workspace_manager
                .workspaces
                .active()
                .payload()
                .read(cx)
                .focused_terminal_is_focused(window, cx),
        )
    });

    cx.simulate_keystrokes("cmd-shift-e");
    cx.run_until_parked();
    let revealed_state = cx.update(|window, cx| {
        let manager = manager.read(cx);
        (
            manager.sidebar.read(cx).layout().visible,
            manager.sidebar.read(cx).is_focused(window),
        )
    });

    assert_eq!(
        (sidebar_focused, hidden_state, revealed_state),
        (true, (false, false, true), (true, true))
    );
}

/// Whether the Active Workspace chip paints the accent fill that marks a focused sidebar.
fn active_row_is_emphasized(cx: &mut VisualTestContext) -> bool {
    let chip = cx
        .debug_bounds("workspace-row-selection-1")
        .expect("the Active Workspace chip was rendered");
    cx.update(|window, cx| {
        let accent = crate::ui::appearance::chrome(cx)
            .host_colors(spaceterm_ui::ControlHost::Panel)
            .primary_background;
        let fill = gpui::Background::from(crate::ui::appearance::gpui_color(accent));
        let bounds = chip.scale(window.scale_factor());
        window
            .painted_quads()
            .iter()
            .any(|quad| quad.bounds == bounds && quad.background == fill)
    })
}

#[gpui::test]
fn a_focused_sidebar_emphasizes_the_active_workspace(cx: &mut TestAppContext) {
    let (manager, _records, cx) = workspace_manager(cx);
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    assert!(!active_row_is_emphasized(cx), "the Pane has focus");

    cx.simulate_keystrokes("cmd-shift-e");
    cx.run_until_parked();
    assert!(cx.update(|window, cx| manager.read(cx).sidebar.read(cx).is_focused(window)));
    assert!(
        active_row_is_emphasized(cx),
        "a focused sidebar paints its selection in the accent color"
    );

    cx.simulate_keystrokes("cmd-shift-e");
    cx.run_until_parked();
    assert!(!active_row_is_emphasized(cx), "focus returned to the Pane");
}

#[gpui::test]
fn control_number_should_activate_workspaces_by_position(cx: &mut TestAppContext) {
    let (manager, _records, cx) = workspace_manager(cx);
    publish_workspace(cx);
    publish_workspace(cx);
    cx.run_until_parked();

    cx.simulate_keystrokes("ctrl-1");
    cx.run_until_parked();
    let first_state = cx.update(|window, cx| {
        let manager = manager.read(cx);
        (
            manager.workspaces.active_id(),
            manager
                .workspaces
                .active()
                .payload()
                .read(cx)
                .focused_terminal_is_focused(window, cx),
        )
    });

    cx.simulate_keystrokes("cmd-shift-e ctrl-2");
    cx.run_until_parked();
    let second_state = cx.update(|window, cx| {
        let manager = manager.read(cx);
        (
            manager.workspaces.active_id(),
            manager.sidebar.read(cx).is_focused(window),
            manager
                .workspaces
                .active()
                .payload()
                .read(cx)
                .focused_terminal_is_focused(window, cx),
        )
    });

    cx.simulate_keystrokes("ctrl-9");
    cx.run_until_parked();
    let unavailable_state = manager.read_with(cx, |manager, _| manager.workspaces.active_id());

    assert_eq!(first_state, (WorkspaceId::new(1), true));
    assert_eq!(second_state, (WorkspaceId::new(2), true, false));
    assert_eq!(unavailable_state, WorkspaceId::new(2));
}

#[gpui::test]
fn clicking_an_inactive_workspace_should_restore_its_focused_pane(cx: &mut TestAppContext) {
    let (manager, _records, cx) = workspace_manager(cx);
    cx.simulate_keystrokes("cmd-d");
    publish_workspace(cx);
    cx.run_until_parked();

    click("workspace-row-1-inactive", cx);

    let state = cx.update(|window, cx| {
        let manager = manager.read(cx);
        let active_workspace = manager.workspaces.active().payload().read(cx);
        (
            manager.workspaces.active_id(),
            manager.sidebar.read(cx).is_focused(window),
            manager.terminal_focus_blocker(window, cx),
            active_workspace.aggregate_counts(cx),
            active_workspace.focused_terminal_is_focused(window, cx),
        )
    });
    assert_eq!(state, (WorkspaceId::new(1), false, None, (1, 2), true,));
}

#[gpui::test]
fn clicking_the_active_workspace_should_restore_terminal_focus_from_the_sidebar(
    cx: &mut TestAppContext,
) {
    let (manager, _records, cx) = workspace_manager(cx);
    cx.simulate_keystrokes("cmd-shift-e");
    cx.run_until_parked();

    click("workspace-row-1-active", cx);

    let state = cx.update(|window, cx| {
        let manager = manager.read(cx);
        (
            manager.sidebar.read(cx).is_focused(window),
            manager.terminal_focus_blocker(window, cx),
            manager
                .workspaces
                .active()
                .payload()
                .read(cx)
                .focused_terminal_is_focused(window, cx),
        )
    });
    assert_eq!(state, (false, None, true));
}

#[gpui::test]
fn right_clicking_an_inactive_workspace_should_open_its_menu_without_activating_it(
    cx: &mut TestAppContext,
) {
    let (manager, _records, cx) = workspace_manager(cx);
    cx.update(|window, _| window.activate_window());
    publish_workspace(cx);
    cx.run_until_parked();

    right_click("workspace-row-1-inactive", cx);

    // The menu acts on the first Workspace without activating it.
    let state = cx.update(|window, cx| {
        let manager = manager.read(cx);
        (
            manager.workspaces.active_id(),
            manager.sidebar.read(cx).is_focused(window),
            manager.sidebar.read(cx).menu_open(),
            manager
                .workspaces
                .active()
                .payload()
                .read(cx)
                .focused_terminal_is_focused(window, cx),
        )
    });
    assert_eq!(state, (WorkspaceId::new(2), false, true, false));
    assert!(cx.debug_bounds("menu-panel-0").is_some());

    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    let dismissed = cx.update(|window, cx| {
        let manager = manager.read(cx);
        (
            manager.sidebar.read(cx).menu_open(),
            manager.sidebar.read(cx).is_focused(window),
            manager.terminal_focus_blocker(window, cx),
        )
    });
    assert_eq!(dismissed, (false, false, None));
    assert!(active_terminal_has_input_focus(&manager, cx));
}

#[gpui::test]
fn workspace_menu_closure_recomputes_remaining_focus_owners(cx: &mut TestAppContext) {
    let (manager, _records, cx) = workspace_manager(cx);
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    right_click("workspace-row-1-active", cx);
    assert_eq!(
        sidebar_chip_accent("workspace-row-selection-1", cx),
        (true, false)
    );
    assert!(manager.read_with(cx, |manager, cx| manager.sidebar.read(cx).menu_open()));
    assert!(!active_terminal_has_input_focus(&manager, cx));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(!manager.read_with(cx, |manager, cx| manager.sidebar.read(cx).menu_open()));
    assert_eq!(
        cx.update(|window, cx| {
            let manager = manager.read(cx);
            (
                manager.sidebar.read(cx).is_focused(window),
                manager.terminal_focus_blocker(window, cx),
                manager.workspaces.active_id(),
            )
        }),
        (false, None, WorkspaceId::new(1))
    );
    assert!(active_terminal_has_input_focus(&manager, cx));
    assert!(
        !active_row_is_emphasized(cx),
        "only the keyboard emphasizes the sidebar selection"
    );
}

#[gpui::test]
fn tab_shortcuts_should_create_and_activate_tabs_while_sidebar_is_focused(cx: &mut TestAppContext) {
    let (manager, _records, cx) = workspace_manager(cx);

    cx.simulate_keystrokes("cmd-shift-e");
    cx.run_until_parked();
    cx.simulate_keystrokes("cmd-t");
    cx.run_until_parked();

    let created_state = cx.update(|window, cx| {
        let manager = manager.read(cx);
        (
            manager.sidebar.read(cx).is_focused(window),
            manager
                .workspaces
                .active()
                .payload()
                .read(cx)
                .aggregate_counts(cx),
        )
    });

    cx.simulate_keystrokes("cmd-shift-e");
    cx.run_until_parked();
    cx.simulate_keystrokes("cmd-1");
    cx.run_until_parked();

    assert_eq!((created_state.0, created_state.1), (false, (2, 2)));
    assert!(cx.debug_bounds("tab-item-1-active").is_some());
    assert!(cx.debug_bounds("tab-item-2-inactive").is_some());
}

#[gpui::test]
fn scroll_shortcuts_from_sidebar_focus_use_the_active_tabs_focused_pane(cx: &mut TestAppContext) {
    let profile = crate::desktop_profile::default_keymap::profile(
        crate::platform::keyboard_layout::testing::us(),
        vec![],
    )
    .unwrap();
    crate::ui::assert_scroll_shortcuts_from_sidebar_focus(profile, cx);
}

pub(crate) fn assert_scroll_shortcuts_from_sidebar_focus(
    profile: crate::keybindings::KeymapProfile,
    cx: &mut TestAppContext,
) {
    use crate::keybindings::{Command, KeybindingPreferences};
    use crate::terminal::ScrollbackMovement;
    let (manager, records, cx) = workspace_manager(cx);
    let keymap = profile.resolve(&KeybindingPreferences::default());
    cx.update(|_, cx| {
        cx.clear_key_bindings();
        cx.bind_keys(
            keymap
                .key_bindings()
                .into_iter()
                .chain(profile.control_bindings().iter().cloned())
                .chain(profile.fixed_bindings().iter().cloned()),
        );
        crate::keybindings::runtime::install(profile, cx);
    });
    let shortcut = |command| keymap.shortcut(command).unwrap().to_string();
    cx.simulate_keystrokes(&shortcut(Command::NewTab));
    cx.run_until_parked();
    cx.simulate_keystrokes(&shortcut(Command::SplitRight));
    cx.run_until_parked();
    assert_eq!(records.starts().len(), 3);
    for (command, movement) in [
        (Command::ScrollPageUp, ScrollbackMovement::PageUp),
        (Command::ScrollPageDown, ScrollbackMovement::PageDown),
        (Command::ScrollToTop, ScrollbackMovement::Top),
        (Command::ScrollToBottom, ScrollbackMovement::Bottom),
    ] {
        cx.simulate_keystrokes(&shortcut(Command::ToggleSidebarFocus));
        cx.run_until_parked();
        assert!(cx.update(|window, cx| manager.read(cx).sidebar.read(cx).is_focused(window)));
        let before = records.commands().len();
        cx.simulate_keystrokes(&shortcut(command));
        cx.run_until_parked();
        let calls = records.commands();
        let calls = calls[before..]
            .iter()
            // Focus restoration also refreshes readiness demand for hidden Panes.
            .filter(|call| {
                !matches!(
                    call.command,
                    RecordedCommand::Focus(_) | RecordedCommand::SetPreparationDemand(_)
                )
            })
            .map(|call| (call.session_id, &call.command))
            .collect::<Vec<_>>();
        assert_eq!(
            calls,
            vec![(3, &RecordedCommand::ScrollScrollback(movement))],
            "{command:?} must move only the Active Tab's Focused Pane and send no terminal input"
        );
        assert!(cx.update(|window, cx| !manager.read(cx).sidebar.read(cx).is_focused(window)));
    }
}

#[gpui::test]
fn pane_shortcuts_should_operate_on_the_active_tab_while_sidebar_is_focused(
    cx: &mut TestAppContext,
) {
    let (manager, records, cx) = workspace_manager(cx);

    cx.simulate_keystrokes("cmd-shift-e");
    cx.run_until_parked();
    cx.simulate_keystrokes("cmd-d");
    cx.run_until_parked();

    let state = cx.update(|window, cx| {
        let manager = manager.read(cx);
        (
            manager.sidebar.read(cx).is_focused(window),
            manager
                .workspaces
                .active()
                .payload()
                .read(cx)
                .aggregate_counts(cx),
            records.dropped_session_ids(),
        )
    });
    assert_eq!((state.0, state.1, state.2), (false, (1, 2), Vec::new()));
}

#[gpui::test]
fn inline_rename_contains_fixed_chrome_line_height_in_both_densities(cx: &mut TestAppContext) {
    let (_manager, _records, cx) = workspace_manager(cx);
    right_click("workspace-row-1-active", cx);
    click("workspace-menu-row-rename", cx);

    for density in [
        crate::appearance::ChromeDensity::Compact,
        crate::appearance::ChromeDensity::Comfortable,
    ] {
        let line_height = cx.update(|window, cx| {
            let mut preferences = crate::appearance::AppearancePreferences::default();

            preferences.window.density = density;
            let resolved = crate::appearance::ThemeCatalog::default()
                .resolve(
                    crate::appearance::AppearanceGeneration::INITIAL,
                    &preferences,
                    crate::appearance::SystemAppearance::unavailable().with_composition(
                        crate::appearance::CompositionCapabilities::new(true, true),
                    ),
                    &crate::appearance::AvailableFonts::default(),
                )
                .expect("built-in appearance should resolve");
            let (active, inactive) =
                crate::ui::appearance::ChromeAppearance::prepare_variants(&resolved.chrome);
            let line_height = active
                .typography
                .style(crate::ui::chrome_typography::TextRole::Navigation)
                .line_height;
            cx.set_global(crate::ui::appearance::InstalledChrome {
                active: Arc::new(active),
                inactive: Arc::new(inactive),
            });
            window.refresh();
            line_height
        });
        cx.run_until_parked();

        let frame = cx
            .debug_bounds("workspace-rename-input-1")
            .expect("inline rename frame");
        let input = cx
            .debug_bounds("workspace-rename-input")
            .expect("inline rename input");
        assert!(
            frame.size.height >= line_height
                && input.top() >= frame.top()
                && input.bottom() <= frame.bottom(),
            "{density:?} inline rename must contain its {line_height:?} Navigation line: frame={frame:?}, input={input:?}"
        );
    }
}

#[gpui::test]
fn workspace_context_menu_should_target_new_tab_and_rename_commands(cx: &mut TestAppContext) {
    let (manager, _records, cx) = workspace_manager(cx);

    right_click("workspace-row-1-active", cx);
    click("workspace-menu-row-new-tab", cx);
    let workspace_detail = manager.read_with(cx, |manager, cx| {
        manager
            .workspaces
            .active()
            .payload()
            .read(cx)
            .aggregate_counts(cx)
    });

    right_click("workspace-row-1-active", cx);
    click("workspace-menu-row-rename", cx);
    cx.simulate_keystrokes("cmd-a D e v enter");
    cx.run_until_parked();
    let name = manager.read_with(cx, |manager, _| {
        manager.workspaces.active().name().to_owned()
    });

    assert_eq!((workspace_detail, name), ((2, 2), "Dev".to_owned()));
}

#[gpui::test]
fn clicking_the_active_inline_rename_should_keep_it_editable(cx: &mut TestAppContext) {
    let (manager, _records, cx) = workspace_manager(cx);
    right_click("workspace-row-1-active", cx);
    click("workspace-menu-row-rename", cx);

    let input_bounds = cx
        .debug_bounds("workspace-rename-input")
        .expect("the rename input should be rendered");
    assert!(
        input_bounds.size.width > px(0.0) && input_bounds.size.height > px(0.0),
        "the rename input collapsed inside its context-menu decorator: {input_bounds:?}"
    );
    click("workspace-rename-input-1", cx);
    let focus_state = cx.update(|window, cx| {
        let manager = manager.read(cx);
        (
            manager.sidebar.read(cx).rename_is_focused(window),
            manager.sidebar.read(cx).is_focused(window),
            manager.sidebar.read(cx).is_renaming(),
        )
    });
    cx.simulate_keystrokes("cmd-a D e v enter");
    cx.run_until_parked();

    let rename_state = manager.read_with(cx, |manager, cx| {
        (
            manager.workspaces.active_id(),
            manager.workspaces.active().name().to_owned(),
            !manager.sidebar.read(cx).is_renaming(),
        )
    });
    assert_eq!(focus_state, (true, false, true));
    assert_eq!(rename_state, (WorkspaceId::new(1), "Dev".to_owned(), true));
}

#[gpui::test]
fn sidebar_redraws_for_a_new_appearance_without_a_window_refresh(cx: &mut TestAppContext) {
    let (manager, _records, cx) = workspace_manager(cx);
    cx.run_until_parked();
    let mut appearance = cx.update(|_, cx| crate::ui::appearance::chrome(cx).clone());
    appearance.colors.panel_background = Color::rgb(0x55_11_77);
    let surface = gpui_color(appearance.surface(
        crate::appearance::SurfaceRole::Base,
        crate::ui::workspace_frame::base_surface(&appearance.colors),
    ));
    let sidebar_paints = |cx: &mut VisualTestContext| {
        let sidebar = cx.debug_bounds("workspace-sidebar").unwrap();
        cx.update(|window, _| {
            let sidebar = sidebar.scale(window.scale_factor());
            window
                .painted_quads()
                .iter()
                .any(|quad| quad.background == surface.into() && quad.bounds.intersects(&sidebar))
        })
    };
    assert!(
        !sidebar_paints(cx),
        "the fixture must change the sidebar surface"
    );

    // An appearance change redraws the Workspace Manager, which observes it, and refreshes no
    // window.
    cx.update(|_, cx| {
        cx.set_global(crate::ui::appearance::InstalledChrome::single(Arc::new(
            appearance,
        )));
        manager.update(cx, |_, cx| cx.notify());
    });
    cx.run_until_parked();
    assert!(sidebar_paints(cx), "the sidebar must draw the new Chrome");
}

#[gpui::test]
fn inline_rename_frame_should_resolve_inside_the_sidebar_control_host(cx: &mut TestAppContext) {
    let (_manager, _records, cx) = workspace_manager(cx);
    let mut appearance = cx.update(|_, cx| crate::ui::appearance::chrome(cx).clone());
    appearance.control_colors.input_background = Color::rgb(0xcc2233);
    appearance.panel_controls.colors.input_background = Color::rgb(0x228844);
    let window_background = gpui_color(appearance.control_colors.input_background);
    let panel_background = gpui_color(appearance.panel_controls.colors.input_background);
    assert_ne!(window_background, panel_background);
    cx.update(|window, cx| {
        assert_eq!(
            crate::ui::control_theme::replace_uniform_control_catalog(cx, &appearance),
            Ok(spaceterm_ui::ControlThemeReplacement::Applied)
        );
        cx.set_global(crate::ui::appearance::InstalledChrome::single(Arc::new(
            appearance,
        )));
        window.refresh();
    });
    cx.run_until_parked();
    right_click("workspace-row-1-active", cx);
    click("workspace-menu-row-rename", cx);

    let observed = Rc::new(RefCell::new(Vec::<DivInspectorState>::new()));
    let styles = Rc::clone(&observed);
    cx.update(|window, cx| {
        cx.register_inspector_element(move |_, _| {
            let styles = Rc::clone(&styles);
            move |_, state: &DivInspectorState, _, _| {
                styles.borrow_mut().push(state.clone());
                gpui::Empty
            }
        });
        cx.set_inspector_renderer(Box::new(|inspector, window, cx| {
            div()
                .children(inspector.render_inspector_states(window, cx))
                .into_any_element()
        }));
        window.toggle_inspector(cx);
    });
    cx.run_until_parked();
    let bounds = cx
        .debug_bounds("workspace-rename-input-1")
        .expect("inline rename frame must render");
    cx.simulate_mouse_move(bounds.center(), None, Modifiers::none());
    cx.run_until_parked();
    for _ in 0..16 {
        if let Some(background) = observed
            .borrow()
            .iter()
            .rev()
            .find(|style| style.bounds == bounds)
            .map(|style| style.base_style.background.clone())
        {
            assert_eq!(
                background,
                Some(panel_background.into()),
                "inline rename frame must use Panel input paint, not Window input paint"
            );
            return;
        }
        cx.simulate_event(ScrollWheelEvent {
            position: bounds.center(),
            delta: ScrollDelta::Pixels(point(px(0.0), px(36.0))),
            modifiers: Modifiers::none(),
            touch_phase: TouchPhase::Moved,
        });
        cx.run_until_parked();
    }
    panic!("inspector did not expose the inline rename frame");
}

#[gpui::test]
fn dismissing_inline_rename_context_menu_should_preserve_editor_until_submission(
    cx: &mut TestAppContext,
) {
    let (manager, _records, cx) = workspace_manager(cx);
    right_click("workspace-row-1-active", cx);
    click("workspace-menu-row-rename", cx);
    cx.simulate_keystrokes("cmd-a D e v");
    cx.run_until_parked();
    assert_eq!(
        manager.read_with(cx, |manager, cx| manager
            .sidebar
            .read(cx)
            .rename_input()
            .expect("rename editor should remain active")
            .read(cx)
            .value()
            .to_owned()),
        "Dev"
    );
    right_click("workspace-rename-input", cx);
    assert!(manager.read_with(cx, |manager, cx| manager.sidebar.read(cx).is_renaming()));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    let state_before_submit = cx.update(|window, cx| {
        let manager = manager.read(cx);
        (
            manager.sidebar.read(cx).is_renaming(),
            manager.sidebar.read(cx).rename_is_focused(window),
            manager.workspaces.active().name().to_owned(),
        )
    });
    assert_eq!(
        state_before_submit,
        (true, true, "Default".to_owned()),
        "dismissing the owned menu must not commit or destroy the editor"
    );

    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    let state_after_submit = manager.read_with(cx, |manager, cx| {
        (
            !manager.sidebar.read(cx).is_renaming(),
            manager.workspaces.active().name().to_owned(),
        )
    });
    assert_eq!(state_after_submit, (true, "Dev".to_owned()));
}

#[gpui::test]
fn activating_inline_rename_context_menu_should_preserve_editor_until_submission(
    cx: &mut TestAppContext,
) {
    let (manager, _records, cx) = workspace_manager(cx);
    right_click("workspace-row-1-active", cx);
    click("workspace-menu-row-rename", cx);
    cx.simulate_keystrokes("cmd-a D e v");
    cx.run_until_parked();
    assert_eq!(
        manager.read_with(cx, |manager, cx| manager
            .sidebar
            .read(cx)
            .rename_input()
            .expect("rename editor should remain active")
            .read(cx)
            .value()
            .to_owned()),
        "Dev"
    );
    right_click("workspace-rename-input", cx);
    cx.simulate_keystrokes("end enter");
    cx.run_until_parked();

    let state_before_submit = cx.update(|window, cx| {
        let manager = manager.read(cx);
        (
            manager.sidebar.read(cx).is_renaming(),
            manager.sidebar.read(cx).rename_is_focused(window),
            manager.workspaces.active().name().to_owned(),
        )
    });
    assert_eq!(
        state_before_submit,
        (true, true, "Default".to_owned()),
        "activating the owned menu must not commit or destroy the editor"
    );

    cx.simulate_keystrokes("O p s enter");
    cx.run_until_parked();
    let state_after_submit = manager.read_with(cx, |manager, cx| {
        (
            !manager.sidebar.read(cx).is_renaming(),
            manager.workspaces.active().name().to_owned(),
        )
    });
    assert_eq!(state_after_submit, (true, "Ops".to_owned()));
}

#[gpui::test]
fn blurring_inline_rename_should_commit_the_edited_name(cx: &mut TestAppContext) {
    let (manager, _records, cx) = workspace_manager(cx);
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    right_click("workspace-row-1-active", cx);
    click("workspace-menu-row-rename", cx);
    cx.simulate_keystrokes("cmd-a D e v");

    let sidebar_focus =
        manager.read_with(cx, |manager, cx| manager.sidebar.read(cx).focus_handle());
    cx.update(|window, cx| sidebar_focus.focus(window, cx));
    cx.run_until_parked();

    let rename_state = manager.read_with(cx, |manager, cx| {
        (
            manager.workspaces.active().name().to_owned(),
            !manager.sidebar.read(cx).is_renaming(),
        )
    });
    assert_eq!(rename_state, ("Dev".to_owned(), true));
}

#[gpui::test]
fn activating_another_workspace_should_cancel_the_previous_inline_rename(cx: &mut TestAppContext) {
    let (manager, records, cx) = workspace_manager(cx);
    publish_workspace(cx);
    cx.run_until_parked();
    click("workspace-row-1-inactive", cx);
    right_click("workspace-row-1-active", cx);
    click("workspace-menu-row-rename", cx);

    assert!(manager.read_with(cx, |manager, cx| manager.sidebar.read(cx).is_renaming()));
    click("workspace-row-2-inactive", cx);
    cx.simulate_keystrokes("x enter");
    cx.run_until_parked();
    cx.simulate_keystrokes("cmd-t");
    cx.run_until_parked();

    let state = manager.read_with(cx, |manager, cx| {
        let first = manager
            .workspaces
            .workspace(WorkspaceId::new(1))
            .expect("Workspace 1 must remain owned");
        let second = manager
            .workspaces
            .workspace(WorkspaceId::new(2))
            .expect("Workspace 2 must remain owned");
        (
            manager.workspaces.active_id(),
            !manager.sidebar.read(cx).is_renaming(),
            first.name().to_owned(),
            first.payload().read(cx).aggregate_counts(cx),
            second.payload().read(cx).aggregate_counts(cx),
            records.dropped_session_ids(),
        )
    });
    assert_eq!(
        (state.0, state.1, state.2, state.3, state.4, state.5,),
        (
            WorkspaceId::new(2),
            true,
            "Default".to_owned(),
            (1, 1),
            (2, 2),
            Vec::new(),
        )
    );
}

#[cfg(all(
    test,
    any(target_os = "macos", target_os = "linux"),
    feature = "native-tests"
))]
mod unix_adapter_tests {
    include!("../../platform/unix_adapter_tests/workspace_manager.rs");
}

#[gpui::test]
fn workspace_switcher_should_not_expose_the_workspace_path_as_a_description(
    cx: &mut TestAppContext,
) {
    let (manager, _, cx) = workspace_manager(cx);
    pin_on_the_machine(&manager, 1, "/project/Ångström", cx);
    manager.update(cx, |manager, _| {
        manager
            .workspaces
            .rename_workspace(WorkspaceId::new(1), "Alpha".to_owned())
            .unwrap();
    });

    let item = manager.read_with(cx, |manager, cx| {
        manager.workspace_switcher_items(cx).remove(0)
    });

    assert_eq!(item.label(), "Alpha");
    assert_eq!(item.description_text(), None);
}

#[gpui::test]
fn workspace_switcher_should_not_match_workspace_paths(cx: &mut TestAppContext) {
    let (manager, _, cx) = workspace_manager(cx);
    publish_workspace(cx);
    cx.run_until_parked();
    pin_on_the_machine(&manager, 1, "/project/Ångström", cx);
    manager.update(cx, |manager, _| {
        manager
            .workspaces
            .rename_workspace(WorkspaceId::new(1), "Alpha".to_owned())
            .unwrap();
        manager
            .workspaces
            .rename_workspace(WorkspaceId::new(2), "Beta".to_owned())
            .unwrap();
    });
    open_workspace_switcher(cx);

    cx.simulate_input("project");
    cx.run_until_parked();

    assert!(cx.debug_bounds("workspace-switcher-result-1").is_none());
    assert!(cx.debug_bounds("workspace-switcher-result-2").is_none());
}

#[gpui::test]
fn workspace_switcher_should_preserve_empty_order_and_show_fuzzy_ranking(cx: &mut TestAppContext) {
    let (manager, _, cx) = workspace_manager(cx);
    publish_workspace(cx);
    cx.run_until_parked();
    manager.update(cx, |manager, _| {
        manager
            .workspaces
            .rename_workspace(WorkspaceId::new(1), "remote operation".to_owned())
            .unwrap();
        manager
            .workspaces
            .rename_workspace(WorkspaceId::new(2), "projects".to_owned())
            .unwrap();
    });
    open_workspace_switcher(cx);
    let first = cx.debug_bounds("workspace-switcher-result-1").unwrap();
    let second = cx.debug_bounds("workspace-switcher-result-2").unwrap();
    assert!(first.top() < second.top());

    cx.simulate_input("ro");
    cx.run_until_parked();

    let first = cx.debug_bounds("workspace-switcher-result-1").unwrap();
    let second = cx.debug_bounds("workspace-switcher-result-2").unwrap();
    assert!(second.top() < first.top());
}

#[gpui::test]
fn workspace_switcher_should_append_creation_actions_for_empty_and_matching_queries(
    cx: &mut TestAppContext,
) {
    let (manager, _, cx) = workspace_manager(cx);
    manager.update(cx, |manager, _| {
        manager
            .workspaces
            .rename_workspace(WorkspaceId::new(1), "Alpha".into())
            .unwrap()
    });
    open_workspace_switcher(cx);
    for query in ["", "space", "a l p h a"] {
        cx.simulate_keystrokes(query);
        cx.run_until_parked();
        let matched = cx.debug_bounds("workspace-switcher-result-1").unwrap();
        let local = cx
            .debug_bounds("workspace-switcher-new-scratch-workspace")
            .unwrap();
        let open_local = cx.debug_bounds("workspace-switcher-new-workspace").unwrap();
        let separator = cx
            .debug_bounds("workspace-switcher-new-scratch-workspace-group-separator")
            .expect("the creation group must be separated from matching Workspaces");
        assert!(matched.bottom() <= separator.top());
        assert!(separator.bottom() <= local.top());
        assert!(local.bottom() <= open_local.top());
    }
}

#[gpui::test]
fn workspace_switcher_check_should_follow_active_workspace_not_keyboard_highlight(
    cx: &mut TestAppContext,
) {
    let (manager, _, cx) = workspace_manager(cx);
    publish_workspace(cx);
    cx.simulate_keystrokes("ctrl-1");
    cx.run_until_parked();
    open_workspace_switcher(cx);
    cx.simulate_keystrokes("down");
    cx.run_until_parked();
    let marker = cx.debug_bounds("combo-box-row-0-check").unwrap();
    let identity = cx.debug_bounds("combo-box-row-0-identity-icon").unwrap();
    let first = cx.debug_bounds("workspace-switcher-result-1").unwrap();
    assert!(first.contains(&marker.center()));
    assert!(marker.right() < identity.left());
    assert_eq!(cx.debug_bounds("workspace-switcher-active-marker"), None);
    assert_eq!(
        manager.read_with(cx, |manager, _| manager.workspaces.active_id()),
        WorkspaceId::new(1)
    );
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    open_workspace_switcher(cx);
    let marker = cx.debug_bounds("combo-box-row-1-check").unwrap();
    let identity = cx.debug_bounds("combo-box-row-1-identity-icon").unwrap();
    let second = cx.debug_bounds("workspace-switcher-result-2").unwrap();
    assert!(second.contains(&marker.center()));
    assert!(marker.right() < identity.left());
    assert_eq!(cx.debug_bounds("workspace-switcher-active-marker"), None);
    assert_eq!(
        manager.read_with(cx, |manager, _| manager.workspaces.active_id()),
        WorkspaceId::new(2)
    );
}

#[gpui::test]
fn workspace_switcher_creation_rows_should_start_in_the_checkmark_column(cx: &mut TestAppContext) {
    let (_, _, cx) = workspace_manager(cx);
    open_workspace_switcher(cx);

    let marker = cx.debug_bounds("combo-box-row-0-check").unwrap();
    let workspace_label = cx.debug_bounds("combo-box-row-0-label").unwrap();
    for (icon, label) in [
        ("combo-box-row-1-identity-icon", "combo-box-row-1-label"),
        ("combo-box-row-2-identity-icon", "combo-box-row-2-label"),
    ] {
        let icon = cx.debug_bounds(icon).unwrap();
        let label = cx.debug_bounds(label).unwrap();
        assert!(icon.left() < marker.right(), "{icon:?} {marker:?}");
        assert!(label.left() < workspace_label.left());
    }
}

#[gpui::test]
fn workspace_activation_hints_should_follow_sidebar_order_after_closing(cx: &mut TestAppContext) {
    let (manager, _, cx) = workspace_manager(cx);
    for _ in 0..9 {
        publish_workspace(cx);
    }
    cx.run_until_parked();
    let hints = cx.update(|_, cx| {
        let presentation = crate::desktop_profile::DesktopPresentation::get(cx);
        [0, 8, 9].map(|index| workspace_activation_shortcut(index, presentation))
    });
    assert_eq!(hints, [Some("Ctrl+1".into()), Some("Ctrl+9".into()), None]);
    open_workspace_switcher(cx);
    assert_eq!(switcher_shortcut_row(9, cx), Some(8));
    assert_eq!(switcher_shortcut_row(10, cx), None);
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    cx.update(|window, cx| {
        manager.update(cx, |manager, cx| {
            manager.close_workspace_activating(WorkspaceId::new(1), true, window, cx)
        })
    });
    cx.simulate_keystrokes("ctrl-1");
    cx.run_until_parked();
    assert_eq!(
        manager.read_with(cx, |manager, _| manager.workspaces.active_id()),
        WorkspaceId::new(2)
    );
    open_workspace_switcher(cx);
    assert_eq!(switcher_shortcut_row(2, cx), Some(0));
    assert_eq!(switcher_shortcut_row(9, cx), Some(7));
    cx.simulate_keystrokes("end");
    cx.run_until_parked();
    assert_eq!(switcher_shortcut_row(10, cx), Some(8));
}

fn switcher_shortcut_row(workspace: u64, cx: &mut VisualTestContext) -> Option<usize> {
    let row = cx
        .debug_bounds(format!("workspace-switcher-result-{workspace}").leak())
        .expect("the Workspace switcher row should render");
    (0..12).find(|position| {
        cx.debug_bounds(format!("combo-box-row-{position}-shortcut").leak())
            .is_some_and(|shortcut| {
                row.top() <= shortcut.center().y && shortcut.center().y <= row.bottom()
            })
    })
}

#[gpui::test]
fn workspace_creation_and_switcher_buttons_should_show_hover_tooltips(cx: &mut TestAppContext) {
    let (_, _, cx) = workspace_manager(cx);
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    for (button, tooltip) in [
        ("toggle-sidebar-button", "toggle-sidebar-tooltip"),
        ("create-workspace-button", "create-workspace-tooltip"),
        ("workspace-switcher", "workspace-switcher-tooltip"),
    ] {
        let center = cx.debug_bounds(button).unwrap().center();
        cx.simulate_mouse_move(center, None, Modifiers::default());
        cx.run_until_parked();
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(1));
        cx.run_until_parked();
        assert!(
            cx.debug_bounds(tooltip).is_some(),
            "missing tooltip: {tooltip}"
        );
        cx.simulate_mouse_move(point(px(500.0), px(300.0)), None, Modifiers::default());
        cx.run_until_parked();
    }
}

#[gpui::test]
fn collapsed_sidebar_toggle_shows_hover_tooltip(cx: &mut TestAppContext) {
    let (_, _, cx) = workspace_manager(cx);
    cx.update(|window, _| window.activate_window());
    click("toggle-sidebar-button", cx);
    cx.simulate_mouse_move(point(px(500.0), px(300.0)), None, Modifiers::default());
    cx.run_until_parked();
    let center = cx.debug_bounds("toggle-sidebar-button").unwrap().center();
    cx.simulate_mouse_move(center, None, Modifiers::default());
    cx.run_until_parked();
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    cx.run_until_parked();
    assert!(cx.debug_bounds("toggle-sidebar-tooltip").is_some());
    assert_eq!(
        crate::desktop_profile::testing_presentation()
            .shortcut(&ToggleSidebar)
            .as_deref(),
        Some("Primary+B")
    );
}

#[gpui::test]
fn sidebar_should_constrain_width_after_window_shrink_and_reopen(cx: &mut TestAppContext) {
    let (manager, _, cx) = workspace_manager(cx);
    cx.simulate_resize(gpui::size(px(1000.0), px(600.0)));
    cx.update(|window, cx| {
        manager.update(cx, |manager, cx| {
            manager.resize_sidebar(px(420.0), window, cx)
        })
    });
    cx.run_until_parked();
    cx.simulate_resize(gpui::size(px(480.0), px(600.0)));
    cx.run_until_parked();
    assert_eq!(
        cx.debug_bounds("workspace-sidebar").unwrap().size.width,
        px(240.0)
    );
    assert!(cx.debug_bounds("tab-manager-content").unwrap().size.width >= px(240.0));

    cx.simulate_resize(gpui::size(px(1000.0), px(600.0)));
    cx.update(|window, cx| {
        manager.update(cx, |manager, cx| {
            manager.resize_sidebar(px(420.0), window, cx)
        })
    });
    cx.simulate_keystrokes("cmd-b");
    cx.simulate_resize(gpui::size(px(480.0), px(600.0)));
    cx.simulate_keystrokes("cmd-b");
    cx.run_until_parked();
    assert_eq!(
        cx.debug_bounds("workspace-sidebar").unwrap().size.width,
        px(240.0)
    );
    assert!(cx.debug_bounds("tab-manager-content").unwrap().size.width >= px(240.0));
}

#[gpui::test]
fn sidebar_resize_cancel_should_respect_the_current_window_width(cx: &mut TestAppContext) {
    let (manager, _, cx) = workspace_manager(cx);
    cx.simulate_resize(gpui::size(px(1000.0), px(600.0)));
    cx.update(|window, cx| {
        manager.update(cx, |manager, cx| {
            manager.resize_sidebar(px(420.0), window, cx)
        })
    });
    cx.run_until_parked();
    let start = cx
        .debug_bounds("workspace-sidebar-resize-handle-hitbox")
        .unwrap()
        .center();
    cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        point(start.x - px(50.0), start.y),
        MouseButton::Left,
        Modifiers::none(),
    );
    cx.simulate_resize(gpui::size(px(480.0), px(600.0)));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(cx.debug_bounds("tab-manager-content").unwrap().size.width >= px(240.0));
}

#[gpui::test]
fn sidebar_keyboard_should_navigate_reveal_and_stop_at_both_ends(cx: &mut TestAppContext) {
    let (manager, records, cx) = workspace_manager(cx);
    for _ in 0..24 {
        publish_workspace(cx);
    }
    cx.simulate_keystrokes("cmd-shift-e home up");
    cx.run_until_parked();
    assert_eq!(
        manager.read_with(cx, |manager, _| manager.workspaces.active_id()),
        WorkspaceId::new(1)
    );
    let first = cx.debug_bounds("workspace-row-1-active").unwrap();
    let list = cx.debug_bounds("workspace-list").unwrap();
    assert!(first.top() >= list.top());
    assert!(
        cx.debug_bounds("workspace-sidebar-focus-indicator")
            .is_none(),
        "collection rows must not paint a focus ring"
    );
    cx.simulate_keystrokes("down");
    cx.run_until_parked();
    assert_eq!(
        manager.read_with(cx, |manager, _| manager.workspaces.active_id()),
        WorkspaceId::new(2)
    );
    cx.simulate_keystrokes("end down");
    cx.run_until_parked();
    assert_eq!(
        manager.read_with(cx, |manager, _| manager.workspaces.active_id()),
        WorkspaceId::new(25)
    );
    let last = cx.debug_bounds("workspace-row-25-active").unwrap();
    assert!(last.bottom() <= list.bottom());
    assert!(cx.update(|window, cx| {
        !manager
            .read(cx)
            .workspaces
            .active()
            .payload()
            .read(cx)
            .focused_terminal_has_input_focus(window, cx)
    }));
    assert!(
        !records
            .commands()
            .iter()
            .any(|call| matches!(call.command, RecordedCommand::Key(_)))
    );
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(cx.update(|window, cx| {
        manager
            .read(cx)
            .workspaces
            .active()
            .payload()
            .read(cx)
            .focused_terminal_is_focused(window, cx)
    }));
    assert!(cx.update(|window, cx| !manager.read(cx).sidebar.read(cx).is_focused(window)));
}

#[gpui::test]
fn hiding_sidebar_with_its_menu_open_should_restore_terminal_input(cx: &mut TestAppContext) {
    let (manager, records, cx) = workspace_manager(cx);
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    cx.simulate_keystrokes("cmd-shift-e shift-f10");
    cx.run_until_parked();
    assert!(cx.update(|window, cx| spaceterm_ui::window_menu_is_open(window, cx)));

    cx.simulate_keystrokes("cmd-b");
    cx.run_until_parked();
    assert!(!manager.read_with(cx, |manager, cx| manager.sidebar.read(cx).layout().visible));
    assert!(!cx.update(|window, cx| spaceterm_ui::window_menu_is_open(window, cx)));
    assert!(active_terminal_has_input_focus(&manager, cx));
    cx.simulate_keystrokes("x");
    assert!(
        records
            .commands()
            .iter()
            .any(|call| matches!(call.command, RecordedCommand::Key(_)))
    );
}

#[gpui::test]
fn hiding_sidebar_with_create_workspace_menu_open_should_restore_terminal_input(
    cx: &mut TestAppContext,
) {
    let (manager, records, cx) = workspace_manager(cx);
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    click("create-workspace-button", cx);
    assert!(cx.update(|window, cx| spaceterm_ui::window_menu_is_open(window, cx)));

    cx.simulate_keystrokes("cmd-b");
    cx.run_until_parked();
    assert!(!manager.read_with(cx, |manager, cx| manager.sidebar.read(cx).layout().visible));
    assert!(!cx.update(|window, cx| spaceterm_ui::window_menu_is_open(window, cx)));
    assert!(active_terminal_has_input_focus(&manager, cx));
    cx.simulate_keystrokes("x");
    assert!(
        records
            .commands()
            .iter()
            .any(|call| matches!(call.command, RecordedCommand::Key(_)))
    );
}

#[gpui::test]
fn native_text_ui_should_keep_workspace_rename_until_the_emoji_is_committed(
    cx: &mut TestAppContext,
) {
    let (manager, _, cx) = workspace_manager(cx);
    cx.update(|window, cx| {
        window.activate_window();
        spaceterm_ui::TextInputFocus::set(Some(window.window_handle()), cx);
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("cmd-shift-e shift-f10 down enter");
    cx.run_until_parked();
    assert!(manager.read_with(cx, |manager, cx| manager.sidebar.read(cx).is_renaming()));

    cx.deactivate_window();
    cx.run_until_parked();
    assert!(manager.read_with(cx, |manager, cx| manager.sidebar.read(cx).is_renaming()));
    cx.simulate_input("🙂");
    cx.run_until_parked();
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(
        manager.read_with(cx, |manager, _| manager
            .workspaces
            .active()
            .name()
            .to_owned()),
        "🙂"
    );
    assert!(!manager.read_with(cx, |manager, cx| manager.sidebar.read(cx).is_renaming()));
}

#[gpui::test]
fn sidebar_keyboard_rename_cancel_should_preserve_name_and_restore_sidebar_focus(
    cx: &mut TestAppContext,
) {
    let (manager, records, cx) = workspace_manager(cx);
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    let original_name = manager.read_with(cx, |manager, _| {
        manager.workspaces.active().name().to_owned()
    });
    cx.simulate_keystrokes("cmd-shift-e shift-f10 down enter");
    cx.run_until_parked();
    assert!(cx.update(|window, cx| manager.read(cx).sidebar.read(cx).rename_is_focused(window)));

    cx.simulate_keystrokes("cmd-a D e v escape");
    cx.run_until_parked();
    assert_eq!(
        manager.read_with(cx, |manager, _| manager
            .workspaces
            .active()
            .name()
            .to_owned()),
        original_name
    );
    assert!(!manager.read_with(cx, |manager, cx| manager.sidebar.read(cx).is_renaming()));
    assert!(cx.update(|window, cx| manager.read(cx).sidebar.read(cx).is_focused(window)));
    assert!(cx.update(|window, cx| {
        !manager
            .read(cx)
            .workspaces
            .active()
            .payload()
            .read(cx)
            .focused_terminal_has_input_focus(window, cx)
    }));
    assert!(
        !records
            .commands()
            .iter()
            .any(|call| matches!(call.command, RecordedCommand::Key(_)))
    );

    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(active_terminal_has_input_focus(&manager, cx));
}

#[gpui::test]
fn sidebar_workspace_menu_should_show_an_icon_before_every_label(cx: &mut TestAppContext) {
    let (_, _, cx) = workspace_manager(cx);
    cx.simulate_keystrokes("cmd-shift-e shift-f10");
    cx.run_until_parked();

    for row in [
        "workspace-menu-row-new-tab",
        "workspace-menu-row-rename",
        "workspace-menu-row-pin-directory",
        "workspace-menu-row-close",
    ] {
        let icon_selector: &'static str = format!("{row}-icon").leak();
        let label_selector: &'static str = format!("{row}-label").leak();
        let icon = cx
            .debug_bounds(icon_selector)
            .unwrap_or_else(|| panic!("{row} has no icon"));
        let label = cx.debug_bounds(label_selector).unwrap();
        assert!(icon.right() <= label.left(), "{row}: {icon:?} {label:?}");
    }
}

#[gpui::test]
fn sidebar_keyboard_menu_should_rename_and_restore_focus(cx: &mut TestAppContext) {
    let (manager, _, cx) = workspace_manager(cx);
    cx.simulate_keystrokes("cmd-shift-e shift-f10");
    cx.run_until_parked();
    assert!(cx.debug_bounds("workspace-menu-row-rename").is_some());
    cx.simulate_keystrokes("down enter");
    cx.run_until_parked();
    assert!(cx.debug_bounds("workspace-rename-input").is_some());
    cx.simulate_keystrokes("cmd-a D e v enter");
    cx.run_until_parked();
    assert_eq!(
        manager.read_with(cx, |manager, _| manager
            .workspaces
            .active()
            .name()
            .to_owned()),
        "Dev"
    );
    assert!(
        cx.debug_bounds("workspace-sidebar-focus-indicator")
            .is_none(),
        "restored collection focus must not add a row focus ring"
    );
    cx.simulate_keystrokes("shift-f10");
    cx.run_until_parked();
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(!cx.update(|window, cx| spaceterm_ui::window_menu_is_open(window, cx)));
    assert!(cx.update(|window, cx| manager.read(cx).sidebar.read(cx).is_focused(window)));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(cx.update(|window, cx| {
        manager
            .read(cx)
            .workspaces
            .active()
            .payload()
            .read(cx)
            .focused_terminal_is_focused(window, cx)
    }));
}

/// The first Tab's leading inset reaches under the top-left chrome, so the mark before an inactive
/// first Tab paints in the chrome's bounds.
#[gpui::test]
fn tab_strip_start_mark_should_stay_visible_beside_the_opaque_top_chrome(cx: &mut TestAppContext) {
    let (_manager, _records, cx) = workspace_manager(cx);
    cx.update(|window, cx| {
        let appearance = crate::ui::appearance::ChromeAppearance {
            materials: crate::appearance::SurfaceMaterials::OPAQUE,
            ..crate::ui::appearance::chrome(cx).clone()
        };
        cx.set_global(crate::ui::appearance::InstalledChrome::single(Arc::new(
            appearance,
        )));
        window.activate_window();
        window.refresh();
    });
    cx.simulate_keystrokes("cmd-t cmd-2");
    cx.run_until_parked();

    let mark = cx
        .debug_bounds("tab-separator-start-1")
        .expect("the mark before inactive Tab 1 should be drawn beside the visible sidebar");
    let chrome = cx
        .debug_bounds("workspace-top-chrome")
        .expect("Workspace top chrome must be rendered");
    assert!(
        chrome.intersects(&mark),
        "the mark should rest inside the top chrome's bounds for this check to guard its paint \
         order, got {mark:?} and {chrome:?}"
    );
    cx.update(|window, _| {
        let mark = mark.scale(window.scale_factor());
        let quads = window.painted_quads();
        let visible = |quad: &gpui::Quad| quad.bounds.intersect(&quad.content_mask.bounds);
        let mark_order = quads
            .iter()
            .find(|quad| visible(quad) == mark)
            .expect("the mark should be painted")
            .order;
        let covering = quads
            .iter()
            .filter(|quad| quad.order > mark_order && !quad.background.is_transparent())
            .map(visible)
            .filter(|bounds| bounds.intersects(&mark))
            .collect::<Vec<_>>();
        assert!(
            covering.is_empty(),
            "no surface should paint over the strip-start mark at {mark:?}, got {covering:?}"
        );
    });
}

#[gpui::test]
fn client_window_controls_follow_live_layout_on_both_sides_of_the_sidebar_toggle(
    cx: &mut TestAppContext,
) {
    let (_, _, cx) = workspace_manager(cx);
    cx.simulate_decorations(gpui::Decorations::Client {
        tiling: gpui::Tiling::default(),
    });
    for collapsed in [false, true] {
        if collapsed {
            click("toggle-sidebar-button", cx);
        }
        for style in [
            spaceterm_ui::DesktopWindowStyle::Adwaita,
            spaceterm_ui::DesktopWindowStyle::Breeze,
        ] {
            cx.update(|window, cx| {
                cx.set_global(spaceterm_ui::DesktopWindowControls {
                    style,
                    ..Default::default()
                });
                window.refresh();
            });
            let (target, diameter, gap) = match style {
                spaceterm_ui::DesktopWindowStyle::Adwaita => (34.0, 24.0, 3.0),
                spaceterm_ui::DesktopWindowStyle::Breeze => (20.0, 18.0, 4.0),
            };
            for (left, right) in [
                ([None; 3], [Some(gpui::WindowButton::Close), None, None]),
                (
                    [None; 3],
                    [
                        Some(gpui::WindowButton::Minimize),
                        Some(gpui::WindowButton::Maximize),
                        Some(gpui::WindowButton::Close),
                    ],
                ),
                (
                    [
                        Some(gpui::WindowButton::Close),
                        Some(gpui::WindowButton::Minimize),
                        Some(gpui::WindowButton::Maximize),
                    ],
                    [None; 3],
                ),
            ] {
                cx.simulate_button_layout(Some(gpui::WindowButtonLayout { left, right }));
                redraw(cx);
                let toggle = cx.debug_bounds("toggle-sidebar-button").unwrap();
                let close = cx.debug_bounds("window-close").unwrap();
                assert_eq!(close.size.width, px(target));
                if style == spaceterm_ui::DesktopWindowStyle::Adwaita {
                    cx.update(|window, _| {
                    let circle = close.inset(px((target - diameter) / 2.0)).scale(window.scale_factor());
                    assert!(
                        window
                            .painted_quads()
                            .iter()
                            .any(|quad| { quad.bounds == circle && !quad.background.is_transparent() }),
                        "the native 24px circle must retain its full size inside the 34px target"
                    );
                });
                }
                if left[0].is_some() {
                    let minimize = cx.debug_bounds("window-minimize").unwrap();
                    let maximize = cx.debug_bounds("window-maximize").unwrap();
                    assert!(close.right() < minimize.left());
                    assert!(minimize.right() < maximize.left());
                    assert!(maximize.right() < toggle.left());
                    assert_eq!(minimize.left() - close.right(), px(gap));
                } else {
                    assert!(toggle.right() < close.left());
                }
            }
        }
    }
}

fn active_terminal_has_input_focus(
    manager: &Entity<WorkspaceManager>,
    cx: &mut VisualTestContext,
) -> bool {
    cx.update(|window, cx| {
        manager
            .read(cx)
            .workspaces
            .active()
            .payload()
            .read(cx)
            .focused_terminal_has_input_focus(window, cx)
    })
}

#[derive(Default)]
struct RecordingRenderedText(Mutex<Vec<String>>, Option<(String, Pixels)>);

impl RecordingRenderedText {
    fn context_with_measurement(
        cx: &TestAppContext,
        text: &str,
        width: Pixels,
    ) -> (TestAppContext, Arc<Self>) {
        let text_system = Arc::new(Self(Mutex::default(), Some((text.to_owned(), width))));
        let context = TestAppContext::build_with_text_system(
            cx.dispatcher.clone(),
            cx.test_function_name(),
            text_system.clone(),
        );
        (context, text_system)
    }

    fn context(cx: &TestAppContext) -> (TestAppContext, Arc<Self>) {
        let text = Arc::new(Self::default());
        let context = TestAppContext::build_with_text_system(
            cx.dispatcher.clone(),
            cx.test_function_name(),
            text.clone(),
        );
        (context, text)
    }
}

impl gpui::PlatformTextSystem for RecordingRenderedText {
    fn add_fonts(&self, fonts: Vec<std::borrow::Cow<'static, [u8]>>) -> anyhow::Result<()> {
        gpui::NoopTextSystem.add_fonts(fonts)
    }
    fn all_font_names(&self) -> Vec<String> {
        gpui::NoopTextSystem.all_font_names()
    }
    fn font_id(&self, font: &gpui::Font) -> anyhow::Result<gpui::FontId> {
        gpui::NoopTextSystem.font_id(font)
    }
    fn font_metrics(&self, id: gpui::FontId) -> gpui::FontMetrics {
        gpui::NoopTextSystem.font_metrics(id)
    }
    fn typographic_bounds(
        &self,
        id: gpui::FontId,
        glyph: gpui::GlyphId,
    ) -> anyhow::Result<gpui::Bounds<f32>> {
        gpui::NoopTextSystem.typographic_bounds(id, glyph)
    }
    fn advance(&self, id: gpui::FontId, glyph: gpui::GlyphId) -> anyhow::Result<gpui::Size<f32>> {
        gpui::NoopTextSystem.advance(id, glyph)
    }
    fn glyph_for_char(&self, id: gpui::FontId, c: char) -> Option<gpui::GlyphId> {
        gpui::NoopTextSystem.glyph_for_char(id, c)
    }
    fn glyph_raster_bounds(
        &self,
        params: &gpui::RenderGlyphParams,
    ) -> anyhow::Result<gpui::Bounds<gpui::DevicePixels>> {
        gpui::NoopTextSystem.glyph_raster_bounds(params)
    }
    fn rasterize_glyph(
        &self,
        params: &gpui::RenderGlyphParams,
        bounds: gpui::Bounds<gpui::DevicePixels>,
    ) -> anyhow::Result<(gpui::Size<gpui::DevicePixels>, Vec<u8>)> {
        gpui::NoopTextSystem.rasterize_glyph(params, bounds)
    }
    fn layout_line(&self, text: &str, size: Pixels, runs: &[gpui::FontRun]) -> gpui::LineLayout {
        self.0.lock().unwrap().push(text.to_owned());
        let mut layout = gpui::NoopTextSystem.layout_line(text, size, runs);
        // The platform font boundary supplies deterministic fractional advances to layout tests.
        if let Some((label, width)) = &self.1
            && text == label
        {
            let ratio = *width / layout.width;
            for run in &mut layout.runs {
                for glyph in &mut run.glyphs {
                    glyph.position.x *= ratio;
                }
            }
            layout.width = *width;
        }
        layout
    }
    fn recommended_rendering_mode(
        &self,
        id: gpui::FontId,
        size: Pixels,
    ) -> gpui::TextRenderingMode {
        gpui::NoopTextSystem.recommended_rendering_mode(id, size)
    }
}

fn assert_rendered_text(
    selector: &'static str,
    expected: &str,
    text: &RecordingRenderedText,
    cx: &mut VisualTestContext,
) {
    text.0.lock().unwrap().clear();
    // A font reload invalidates GPUI's line cache so this observation belongs to the current mount.
    cx.update(|_, cx| cx.text_system().add_fonts(Vec::new()).unwrap());
    redraw(cx);
    assert!(
        cx.debug_bounds(selector).is_some(),
        "the expected text element must be mounted"
    );
    let lines = text.0.lock().unwrap();
    for line in expected.lines().filter(|line| !line.is_empty()) {
        assert!(
            lines.iter().any(|rendered| rendered == line),
            "the current mount must shape the exact expected text: {line:?}"
        );
    }
}

#[gpui::test]
fn workspace_rows_publish_a_tree_that_selects_on_press(cx: &mut TestAppContext) {
    use gpui::accesskit::Action;
    use spaceterm_ui::a11y_testing::{A11yTree, perform};

    let (_manager, _records, cx) = workspace_manager(cx);
    publish_workspace(cx);

    let tree = A11yTree::read(cx);
    let list = tree.node("Workspaces");
    assert_eq!(list["aria"]["role"], "Tree");
    let rows = tree.with_role("TreeItem");
    assert_eq!(rows.len(), 2);
    assert!(
        rows.iter()
            .all(|row| row["aria"]["level"] == 1 && row["aria"]["expanded"].is_null()),
        "Workspaces outside a repository are top-level items with nothing to expand"
    );
    let selected = |tree: &A11yTree| {
        tree.with_role("TreeItem")
            .iter()
            .map(|row| row["aria"]["selected"] == true)
            .collect::<Vec<_>>()
    };
    assert_eq!(selected(&tree), [false, true]);

    perform(cx, rows[0], Action::Click);
    let tree = A11yTree::read(cx);
    assert_eq!(selected(&tree), [true, false]);

    perform(cx, tree.with_role("TreeItem")[0], Action::ShowContextMenu);
    assert_eq!(A11yTree::read(cx).with_role("Menu").len(), 1);
}

/// The main window's controls a reader meets, keyed by the accessible name before any detail.
fn main_window_reading_order(cx: &mut VisualTestContext) -> Vec<String> {
    use spaceterm_ui::a11y_testing::A11yTree;

    const CONTROLS: [&str; 11] = [
        "Hide Sidebar",
        "Show Sidebar",
        "Choose Workspace",
        "Workspaces",
        "Settings",
        "Create Workspace",
        "Resize Workspace sidebar",
        "Tabs",
        "New Tab",
        "Pane Caption",
        "Context actions",
    ];
    A11yTree::read(cx)
        .in_order()
        .into_iter()
        .filter_map(|node| node["aria"]["label"].as_str()?.split(", ").next())
        .filter(|name| CONTROLS.contains(name))
        .map(str::to_owned)
        .collect()
}

/// The roles between the window and the first node with this accessible name.
fn ancestor_roles(cx: &mut VisualTestContext, label: &str) -> Vec<String> {
    use spaceterm_ui::a11y_testing::A11yTree;

    fn walk<'a>(
        tree: &'a A11yTree,
        node: &'a serde_json::Value,
        label: &str,
        path: &mut Vec<&'a serde_json::Value>,
    ) -> bool {
        if node["aria"]["label"] == label {
            return true;
        }
        path.push(node);
        if tree
            .children(node)
            .into_iter()
            .any(|child| walk(tree, child, label, path))
        {
            return true;
        }
        path.pop();
        false
    }

    let tree = A11yTree::read(cx);
    let root = tree.in_order()[0];
    let mut path = Vec::new();
    assert!(
        walk(&tree, root, label, &mut path),
        "no node is named {label:?}"
    );
    path[1..]
        .iter()
        .map(|node| node["aria"]["role"].as_str().unwrap().to_owned())
        .collect()
}

#[gpui::test]
fn main_window_reads_in_presented_layout_order(cx: &mut TestAppContext) {
    let (_manager, _records, cx) = workspace_manager(cx);

    // Assistive technology omits generic containers, so ordering adds no node a reader meets.
    for label in ["Hide Sidebar", "Workspaces", "Tabs"] {
        assert!(
            ancestor_roles(cx, label)
                .iter()
                .all(|role| role == "GenericContainer"),
            "{label}"
        );
    }

    assert_eq!(
        main_window_reading_order(cx),
        [
            "Hide Sidebar",
            "Choose Workspace",
            "Workspaces",
            "Settings",
            "Create Workspace",
            "Resize Workspace sidebar",
            "Tabs",
            "New Tab",
            "Pane Caption",
            "Context actions",
        ]
    );

    cx.simulate_keystrokes("cmd-b");
    assert_eq!(
        main_window_reading_order(cx),
        [
            "Show Sidebar",
            "Choose Workspace",
            "Resize Workspace sidebar",
            "Tabs",
            "New Tab",
            "Pane Caption",
            "Context actions",
        ]
    );
}

/// The widest sidebar the window allows, the same limit a drag clamps to.
fn sidebar_maximum_width(cx: &mut VisualTestContext) -> Pixels {
    cx.update(|window, _| {
        (spaceterm_ui::content_viewport(window).size.width - px(TERMINAL_CONTENT_MINIMUM_WIDTH))
            .min(px(SIDEBAR_MAXIMUM_WIDTH))
            .max(px(WORKSPACE_SIDEBAR_MINIMUM_WIDTH))
    })
}

/// The sidebar Resize Handle's published value, minimum, and maximum.
fn sidebar_splitter_range(cx: &mut VisualTestContext) -> (f64, f64, f64) {
    use spaceterm_ui::a11y_testing::A11yTree;

    let tree = A11yTree::read(cx);
    let splitter = tree.node("Resize Workspace sidebar");
    let number = |key: &str| {
        splitter["aria"][key]
            .as_f64()
            .unwrap_or_else(|| panic!("the sidebar splitter publishes no {key}"))
    };
    (
        number("numeric_value"),
        number("min_numeric_value"),
        number("max_numeric_value"),
    )
}

#[gpui::test]
fn an_opening_sidebar_should_publish_its_resting_width(cx: &mut TestAppContext) {
    use crate::ui::drag_and_drop::AnimatePresence;

    let (manager, _records, cx) = workspace_manager(cx);
    let width = |cx: &mut VisualTestContext| {
        manager.read_with(cx, |manager, cx| {
            f64::from(f32::from(manager.sidebar.read(cx).layout().width))
        })
    };
    cx.simulate_keystrokes("cmd-b");
    cx.run_until_parked();
    cx.update(|_, cx| cx.set_global(AnimatePresence));
    cx.update(|window, cx| manager.update(cx, |manager, cx| manager.toggle_sidebar(window, cx)));
    sidebar_motion_frame(cx);
    let rest = width(cx);

    let published = sidebar_splitter_range(cx).0;
    let tree = spaceterm_ui::a11y_testing::A11yTree::read(cx);
    spaceterm_ui::a11y_testing::perform(
        cx,
        tree.node("Resize Workspace sidebar"),
        gpui::accesskit::Action::Increment,
    );
    cx.run_until_parked();

    assert_eq!(
        published, rest,
        "the splitter must publish the sidebar's model width"
    );
    assert!(width(cx) > rest, "Increment must widen the sidebar");
}

#[gpui::test]
fn sidebar_resize_handle_publishes_the_range_its_model_resizes_within(cx: &mut TestAppContext) {
    let (manager, _records, cx) = workspace_manager(cx);
    let maximum = f64::from(f32::from(sidebar_maximum_width(cx)));

    // Every width below the minimum collapses the sidebar, so the range reaches zero width.
    assert_eq!(
        sidebar_splitter_range(cx),
        (f64::from(WORKSPACE_SIDEBAR_DEFAULT_WIDTH), 0.0, maximum)
    );

    let root = cx
        .debug_bounds("workspace-manager")
        .expect("the Workspace manager was not rendered");
    drag_to(
        "workspace-sidebar-resize-handle",
        root.origin.x + px(300.0),
        cx,
    );
    let width = manager.read_with(cx, |manager, cx| manager.sidebar.read(cx).layout().width);
    assert_eq!(
        sidebar_splitter_range(cx),
        (f64::from(f32::from(width)), 0.0, maximum)
    );

    cx.simulate_keystrokes("cmd-b");
    cx.run_until_parked();
    let collapsed = cx
        .debug_bounds("workspace-top-chrome")
        .expect("the collapsed top-left chrome was not rendered")
        .size
        .width;
    let collapsed = f64::from(f32::from(collapsed));
    // The handle stays at the collapsed chrome's edge, but the hidden sidebar is zero wide.
    assert_eq!(
        sidebar_splitter_range(cx),
        (0.0, 0.0, maximum.max(collapsed))
    );
}

#[gpui::test]
fn sidebar_resize_handle_moves_to_the_width_assistive_technology_sets(cx: &mut TestAppContext) {
    use gpui::accesskit::{Action, ActionData};
    use spaceterm_ui::a11y_testing::{A11yTree, perform_with};

    let (manager, _records, cx) = workspace_manager(cx);
    let maximum = sidebar_maximum_width(cx);
    let set_width = |width: f64, cx: &mut VisualTestContext| {
        let tree = A11yTree::read(cx);
        perform_with(
            cx,
            tree.node("Resize Workspace sidebar"),
            Action::SetValue,
            Some(ActionData::NumericValue(width)),
        );
        cx.run_until_parked();
    };
    let layout = |cx: &mut VisualTestContext| {
        manager.read_with(cx, |manager, cx| {
            let sidebar = manager.sidebar.read(cx);
            (sidebar.layout().visible, sidebar.layout().width)
        })
    };

    set_width(300.0, cx);
    assert_eq!(layout(cx), (true, px(300.0)));
    assert_eq!(sidebar_splitter_range(cx).0, 300.0);

    set_width(10_000.0, cx);
    assert_eq!(layout(cx), (true, maximum));
    assert_eq!(sidebar_splitter_range(cx).0, f64::from(f32::from(maximum)));

    set_width(-50.0, cx);
    assert!(
        !layout(cx).0,
        "a width below the minimum collapses the sidebar"
    );
    assert!(manager.read_with(cx, |manager, cx| !manager.sidebar.read(cx).is_resizing()));
    assert_eq!(sidebar_splitter_range(cx).0, 0.0);

    // VoiceOver steps a splitter from its published value, so its first step from a hidden
    // sidebar requests a width below the minimum.
    let hidden_width = layout(cx).1;
    set_width(1.0, cx);
    assert_eq!(layout(cx), (true, hidden_width));
    assert_eq!(
        sidebar_splitter_range(cx).0,
        f64::from(f32::from(hidden_width))
    );
}

#[gpui::test]
fn tab_menu_opened_by_assistive_technology_returns_focus_to_its_tab(cx: &mut TestAppContext) {
    use gpui::accesskit::Action;
    use spaceterm_ui::a11y_testing::{A11yTree, node_id, perform};

    let (_manager, _records, cx) = workspace_manager(cx);
    cx.simulate_keystrokes("cmd-t");
    // VoiceOver moves keyboard focus with its cursor, so focus rests on the last focusable
    // control the cursor passed before it reached the Tab.
    let tree = A11yTree::read(cx);
    perform(cx, tree.node("Resize Workspace sidebar"), Action::Focus);
    let tree = A11yTree::read(cx);
    let tab = node_id(tree.with_role("Tab")[0]);
    perform(cx, tree.with_role("Tab")[0], Action::ShowContextMenu);
    assert_eq!(A11yTree::read(cx).with_role("Menu").len(), 1);

    cx.simulate_keystrokes("escape");
    let tree = A11yTree::read(cx);
    assert!(tree.with_role("Menu").is_empty());
    assert_eq!(tree.focused().map(node_id), Some(tab));
}

#[gpui::test]
fn tab_menu_opened_by_the_pointer_returns_focus_to_where_it_was(cx: &mut TestAppContext) {
    use gpui::accesskit::Action;
    use spaceterm_ui::a11y_testing::{A11yTree, node_id, perform};

    let (manager, _records, cx) = workspace_manager(cx);
    cx.update(|window, _| window.activate_window());
    cx.simulate_keystrokes("cmd-t");
    right_click("tab-item-1-inactive", cx);
    assert_eq!(A11yTree::read(cx).with_role("Menu").len(), 1);
    cx.simulate_keystrokes("escape");
    assert!(A11yTree::read(cx).with_role("Menu").is_empty());
    assert!(active_terminal_has_input_focus(&manager, cx));

    let tree = A11yTree::read(cx);
    let handle = node_id(tree.node("Resize Workspace sidebar"));
    perform(cx, tree.node("Resize Workspace sidebar"), Action::Focus);
    right_click("tab-item-1-inactive", cx);
    assert_eq!(A11yTree::read(cx).with_role("Menu").len(), 1);
    cx.simulate_keystrokes("escape");
    let tree = A11yTree::read(cx);
    assert!(tree.with_role("Menu").is_empty());
    assert_eq!(tree.focused().map(node_id), Some(handle));
}

/// Opens a Workspace whose Terminal Panes publish their accessibility nodes.
fn workspace_manager_with_terminal_nodes(
    cx: &mut TestAppContext,
) -> (
    Entity<WorkspaceManager>,
    TestTerminalSessionRecords,
    &mut VisualTestContext,
) {
    use crate::platform::accesskit_terminal_accessibility::AccessKitTerminalAccessibilityAdapterFactory;

    cx.update(crate::ui::init)
        .expect("UI initialization should succeed");
    let records = TestTerminalSessionRecords::default();
    let session_factory: Rc<dyn TerminalSessionFactory> =
        Rc::new(core_sessions(records.clone()).with_fallback_title("zsh"));
    let (manager, cx) = cx.add_window_view(|window, cx| {
        local_core_manager(
            session_factory,
            std::env::temp_dir(),
            WorkspaceManagerAdapters {
                accessibility: Rc::new(AccessKitTerminalAccessibilityAdapterFactory),
                ..workspace_adapters()
            },
            SidebarState::Expanded,
            window,
            cx,
        )
    });
    cx.update(|window, cx| {
        window.activate_window();
        manager.update(cx, |manager, cx| manager.focus(window, cx));
    });
    cx.run_until_parked();
    (manager, records, cx)
}

#[gpui::test]
fn pane_split_accessibility_reads_between_its_panes_in_both_orientations(cx: &mut TestAppContext) {
    use spaceterm_ui::a11y_testing::A11yTree;

    let (_manager, _records, cx) = workspace_manager_with_terminal_nodes(cx);
    for shortcut in ["cmd-d", "cmd-shift-d"] {
        if shortcut == "cmd-shift-d" {
            cx.simulate_keystrokes("cmd-t");
        }
        cx.simulate_keystrokes(shortcut);
        for hidden_sidebar in [false, true] {
            if hidden_sidebar {
                cx.simulate_keystrokes("cmd-b");
            }
            let tree = A11yTree::read(cx);
            let order = tree
                .in_order()
                .into_iter()
                .filter_map(|node| match node["aria"]["role"].as_str()? {
                    "Group"
                        if node["aria"]["label"]
                            .as_str()
                            .is_some_and(|label| label.starts_with("Pane Caption, ")) =>
                    {
                        Some("Pane Caption")
                    }
                    "Terminal" => Some("Terminal"),
                    "Splitter" if node["aria"]["label"] == "Resize Pane split" => {
                        Some("Resize Pane split")
                    }
                    _ => None,
                })
                .collect::<Vec<_>>();
            assert_eq!(
                order,
                [
                    "Pane Caption",
                    "Terminal",
                    "Resize Pane split",
                    "Pane Caption",
                    "Terminal"
                ],
                "{shortcut}, hidden sidebar: {hidden_sidebar}"
            );
        }
        cx.simulate_keystrokes("cmd-b");
    }
}

/// Children retained by the platform after it removes layout-only containers.
fn platform_children<'a>(
    tree: &'a spaceterm_ui::a11y_testing::A11yTree,
    parent: &serde_json::Value,
) -> Vec<&'a serde_json::Value> {
    tree.children(parent)
        .into_iter()
        .flat_map(|child| {
            if child["aria"]["role"] == "GenericContainer" {
                platform_children(tree, child)
            } else {
                vec![child]
            }
        })
        .collect()
}

#[gpui::test]
fn pane_split_accessibility_scopes_contents_to_its_two_sides(cx: &mut TestAppContext) {
    use spaceterm_ui::a11y_testing::{A11yTree, node_id};

    let (_manager, _records, cx) = workspace_manager_with_terminal_nodes(cx);
    for shortcut in ["cmd-d", "cmd-shift-d"] {
        if shortcut == "cmd-shift-d" {
            cx.simulate_keystrokes("cmd-t");
        }
        cx.simulate_keystrokes(shortcut);
        for hidden_sidebar in [false, true] {
            if hidden_sidebar {
                cx.simulate_keystrokes("cmd-b");
            }
            let tree = A11yTree::read(cx);
            let splitter = tree.node("Resize Pane split");
            let parent = tree
                .in_order()
                .into_iter()
                .filter(|node| node["aria"]["role"] != "GenericContainer")
                .find(|node| {
                    platform_children(&tree, node)
                        .iter()
                        .any(|child| node_id(child) == node_id(splitter))
                })
                .expect("the splitter has a platform parent");
            assert_eq!(parent["aria"]["role"], "Group");
            let children = platform_children(&tree, parent);
            assert_eq!(
                children
                    .iter()
                    .map(|node| node["aria"]["role"].as_str().unwrap())
                    .collect::<Vec<_>>(),
                [
                    "Group", "Group", "Terminal", "Splitter", "Group", "Group", "Terminal"
                ],
                "{shortcut}, hidden sidebar: {hidden_sidebar}"
            );
            for caption in [children[0], children[4]] {
                assert!(
                    caption["aria"]["label"]
                        .as_str()
                        .unwrap()
                        .starts_with("Pane Caption, ")
                );
            }
            for context in [children[1], children[5]] {
                assert_eq!(context["aria"]["label"], "Context actions");
            }
        }
        cx.simulate_keystrokes("cmd-b");
    }
}

#[gpui::test]
fn pane_split_accessibility_keeps_nested_splitters_between_their_own_sides(
    cx: &mut TestAppContext,
) {
    use spaceterm_ui::a11y_testing::{A11yTree, node_id};

    let (_manager, _records, cx) = workspace_manager_with_terminal_nodes(cx);
    for shortcut in ["cmd-d", "cmd-shift-d", "cmd-d"] {
        cx.simulate_keystrokes(shortcut);
        cx.run_until_parked();
    }
    for hidden_sidebar in [false, true] {
        if hidden_sidebar {
            cx.simulate_keystrokes("cmd-b");
        }
        let tree = A11yTree::read(cx);
        let captions = tree
            .in_order()
            .into_iter()
            .filter(|node| {
                node["aria"]["label"]
                    .as_str()
                    .is_some_and(|label| label.starts_with("Pane Caption, "))
            })
            .collect::<Vec<_>>();
        let terminals = tree
            .in_order()
            .into_iter()
            .filter(|node| node["aria"]["role"] == "Terminal")
            .collect::<Vec<_>>();
        let contexts = tree
            .in_order()
            .into_iter()
            .filter(|node| node["aria"]["label"] == "Context actions")
            .collect::<Vec<_>>();
        assert_eq!(captions.len(), 4);
        assert_eq!(terminals.len(), 4);
        assert_eq!(contexts.len(), 4);
        let groups = tree
            .in_order()
            .into_iter()
            .filter(|node| {
                node["aria"]["role"] == "Group"
                    && platform_children(&tree, node)
                        .iter()
                        .any(|child| child["aria"]["label"] == "Resize Pane split")
            })
            .collect::<Vec<_>>();
        assert_eq!(
            groups.len(),
            3,
            "each Split retains its own platform parent"
        );
        for (index, group) in groups.iter().enumerate() {
            let children = platform_children(&tree, group);
            let splitter = children
                .iter()
                .find(|node| node["aria"]["role"] == "Splitter")
                .unwrap();
            let mut expected = vec![
                node_id(captions[index]),
                node_id(contexts[index]),
                node_id(terminals[index]),
                node_id(splitter),
            ];
            if index < 2 {
                expected.push(node_id(groups[index + 1]));
            } else {
                expected.extend([
                    node_id(captions[3]),
                    node_id(contexts[3]),
                    node_id(terminals[3]),
                ]);
            }
            assert_eq!(
                children.into_iter().map(node_id).collect::<Vec<_>>(),
                expected,
                "Split {index}, hidden sidebar: {hidden_sidebar}"
            );
        }
    }
}

/// Returns the "Close Tab" button inside the Tab at this Tab bar position.
fn tab_close_button(
    tree: &spaceterm_ui::a11y_testing::A11yTree,
    index: usize,
) -> &serde_json::Value {
    let mut pending = vec![tree.with_role("Tab")[index]];
    while let Some(node) = pending.pop() {
        if node["aria"]["label"] == "Close Tab" {
            return node;
        }
        pending.extend(tree.children(node));
    }
    panic!("Tab {index} has no Close Tab button");
}

/// Asserts that the Active Tab's terminal holds focus and no node of a closed Tab remains.
fn assert_closed_tab_left_focus_on_the_active_terminal(
    manager: &Entity<WorkspaceManager>,
    closed: &[gpui::accesskit::NodeId],
    cx: &mut VisualTestContext,
) {
    use spaceterm_ui::a11y_testing::{A11yTree, node_id};

    let tree = A11yTree::read(cx);
    assert_eq!(tree.with_role("Tab").len(), 1);
    let focused = tree.focused().expect("a node holds focus");
    assert_eq!(focused["aria"]["role"], "Terminal");
    assert!(active_terminal_has_input_focus(manager, cx));
    let remaining = tree.in_order().into_iter().map(node_id).collect::<Vec<_>>();
    for node in closed {
        assert!(
            !remaining.contains(node),
            "a node of the closed Tab remains"
        );
    }
}

#[gpui::test]
fn closing_an_inactive_tab_from_its_close_button_by_assistive_technology_keeps_focus(
    cx: &mut TestAppContext,
) {
    use gpui::accesskit::Action;
    use spaceterm_ui::a11y_testing::{A11yTree, node_id, perform};

    let (manager, _records, cx) = workspace_manager_with_terminal_nodes(cx);
    cx.simulate_keystrokes("cmd-t");
    cx.run_until_parked();
    // VoiceOver moves keyboard focus with its cursor onto the button it then presses.
    let tree = A11yTree::read(cx);
    let closed = [
        node_id(tree.with_role("Tab")[0]),
        node_id(tab_close_button(&tree, 0)),
    ];
    perform(cx, tab_close_button(&tree, 0), Action::Focus);
    assert_eq!(A11yTree::read(cx).focused().map(node_id), Some(closed[1]));
    let tree = A11yTree::read(cx);
    perform(cx, tab_close_button(&tree, 0), Action::Click);

    assert!(manager.read_with(cx, |manager, _| {
        manager.close_confirmation.pending().is_none()
    }));
    assert_eq!(
        core_closes(cx),
        1,
        "the idle Tab closes without confirmation"
    );
    assert_closed_tab_left_focus_on_the_active_terminal(&manager, &closed, cx);
}

#[gpui::test]
fn closing_the_active_tab_from_its_close_button_by_assistive_technology_keeps_focus(
    cx: &mut TestAppContext,
) {
    use gpui::accesskit::Action;
    use spaceterm_ui::a11y_testing::{A11yTree, node_id, perform};

    let (manager, _records, cx) = workspace_manager_with_terminal_nodes(cx);
    cx.simulate_keystrokes("cmd-t");
    cx.run_until_parked();
    let tree = A11yTree::read(cx);
    let closed = [
        node_id(tree.with_role("Tab")[1]),
        node_id(tab_close_button(&tree, 1)),
    ];
    perform(cx, tab_close_button(&tree, 1), Action::Focus);
    assert_eq!(A11yTree::read(cx).focused().map(node_id), Some(closed[1]));
    let tree = A11yTree::read(cx);
    perform(cx, tab_close_button(&tree, 1), Action::Click);

    assert!(manager.read_with(cx, |manager, _| {
        manager.close_confirmation.pending().is_none()
    }));
    assert_eq!(
        core_closes(cx),
        1,
        "the idle Tab closes without confirmation"
    );
    assert_closed_tab_left_focus_on_the_active_terminal(&manager, &closed, cx);
}

#[gpui::test]
fn cancelling_a_tab_close_pressed_by_assistive_technology_returns_focus_to_its_button(
    cx: &mut TestAppContext,
) {
    use gpui::accesskit::Action;
    use spaceterm_ui::a11y_testing::{A11yTree, node_id, perform};

    let (manager, records, cx) = workspace_manager_with_terminal_nodes(cx);
    local_core(cx).edits.run_shells();
    // A command runs in the Tab, so closing it asks first.
    records.set_foreground_job(Some(true));
    cx.simulate_keystrokes("cmd-t");
    cx.run_until_parked();
    let tree = A11yTree::read(cx);
    let button = node_id(tab_close_button(&tree, 0));
    perform(cx, tab_close_button(&tree, 0), Action::Focus);
    let tree = A11yTree::read(cx);
    perform(cx, tab_close_button(&tree, 0), Action::Click);
    assert!(manager.read_with(cx, |manager, _| {
        manager.close_confirmation.pending().is_some()
    }));

    let tree = A11yTree::read(cx);
    perform(cx, tree.node("Cancel"), Action::Click);
    redraw(cx);
    let tree = A11yTree::read(cx);
    assert!(manager.read_with(cx, |manager, _| {
        manager.close_confirmation.pending().is_none()
    }));
    assert_eq!(tree.with_role("Tab").len(), 2);
    assert!(records.dropped_session_ids().is_empty());
    assert_eq!(tree.focused().map(node_id), Some(button));
}

#[gpui::test]
fn close_confirmation_publishes_text_before_actions_and_contains_accessibility(
    cx: &mut TestAppContext,
) {
    use spaceterm_ui::a11y_testing::A11yTree;

    let (_manager, records, cx) = workspace_manager(cx);
    cx.update(|window, _| window.activate_window());
    local_core(cx).edits.run_shells();
    // A command runs in the Tab, so closing it asks first.
    records.set_foreground_job(Some(true));
    cx.simulate_keystrokes("cmd-t");
    cx.run_until_parked();
    A11yTree::read(cx);
    click("tab-close-button-1", cx);
    let tree = A11yTree::read(cx);
    let dialog = tree.node("Close Tab?");
    assert_eq!(dialog["aria"]["role"], "AlertDialog");
    assert_eq!(dialog["aria"]["modal"], true);
    let title = tree.text("Close Tab?");
    let message =
        tree.text("The Tab and its Pane close for every client. This ends 1 Terminal Session.");
    let content = tree.descendants(dialog);
    let position = |node: &serde_json::Value| {
        content
            .iter()
            .position(|child| child["accesskit_id"] == node["accesskit_id"])
            .expect("confirmation content belongs to the dialog")
    };
    assert!(position(title) < position(message));
    for name in ["Cancel", "Close Tab"] {
        let button = content
            .iter()
            .find(|node| node["aria"]["role"] == "Button" && node["aria"]["label"] == name)
            .expect("a dialog action");
        assert!(position(message) < position(button));
        assert!(tree.exposed(button));
    }
    assert_eq!(tree.focused().unwrap()["aria"]["label"], "Cancel");
    for name in ["Tabs", "Workspaces", "Context actions"] {
        assert!(!tree.exposed(tree.node(name)), "{name}");
    }
}

#[gpui::test]
fn close_confirmation_restores_accessibility_focus_after_escape_and_cancel(
    cx: &mut TestAppContext,
) {
    use gpui::accesskit::Action;
    use spaceterm_ui::a11y_testing::{A11yTree, perform};

    let (manager, records, cx) = workspace_manager(cx);
    cx.update(|window, _| window.activate_window());
    for escape in [true, false] {
        let tree = A11yTree::read(cx);
        perform(cx, tree.node("Close Tab"), Action::Focus);
        let tree = A11yTree::read(cx);
        assert_eq!(tree.focused().unwrap()["aria"]["label"], "Close Tab");
        perform(cx, tree.node("Close Tab"), Action::Click);
        let tree = A11yTree::read(cx);
        assert_eq!(tree.focused().unwrap()["aria"]["label"], "Cancel");
        if escape {
            cx.simulate_keystrokes("escape");
        } else {
            perform(cx, tree.node("Cancel"), Action::Click);
        }
        let tree = A11yTree::read(cx);
        assert!(tree.with_role("AlertDialog").is_empty());
        assert_eq!(tree.focused().unwrap()["aria"]["label"], "Close Tab");
        assert!(tree.exposed(tree.focused().unwrap()));
        assert!(tree.exposed(tree.node("Context actions")));
        assert!(manager.read_with(cx, |manager, _| {
            manager.close_confirmation.pending().is_none()
        }));
        assert!(records.dropped_session_ids().is_empty());
    }
}

#[gpui::test]
fn an_inactive_workspace_menu_should_open_its_tab_there_and_rename_it_in_place(
    cx: &mut TestAppContext,
) {
    let (manager, _records, cx) = workspace_manager(cx);
    cx.update(|window, _| window.activate_window());
    publish_workspace(cx);
    cx.run_until_parked();

    right_click("workspace-row-1-inactive", cx);
    click("workspace-menu-row-rename", cx);
    cx.simulate_keystrokes("cmd-a D e v enter");
    cx.run_until_parked();
    let renamed = manager.read_with(cx, |manager, _| {
        (
            manager.workspaces.active_id(),
            manager
                .workspaces
                .workspace(WorkspaceId::new(1))
                .unwrap()
                .name()
                .to_owned(),
        )
    });
    let typing_after_rename = active_terminal_has_input_focus(&manager, cx);

    right_click("workspace-row-1-inactive", cx);
    click("workspace-menu-row-new-tab", cx);
    let opened = manager.read_with(cx, |manager, cx| {
        (
            manager.workspaces.active_id(),
            manager
                .workspaces
                .active()
                .payload()
                .read(cx)
                .tab_ids()
                .len(),
        )
    });

    assert_eq!(
        renamed,
        (WorkspaceId::new(2), "Dev".to_owned()),
        "renaming leaves the active Workspace active"
    );
    assert!(
        typing_after_rename,
        "a finished rename returns typing to the Pane"
    );
    assert_eq!(
        opened,
        (WorkspaceId::new(1), 2),
        "New Tab opens in its row's Workspace and shows it"
    );
    assert!(active_terminal_has_input_focus(&manager, cx));
}

/// The pin version a Workspace's chooser opened at, carried through the completion route
/// the Directory Picker and System Directory Selection share.
#[gpui::test]
fn a_pin_chosen_while_another_client_pins_should_submit_the_version_it_opened_at(
    cx: &mut TestAppContext,
) {
    use crate::ui::workspaces::testing::{ScriptedEdits, ScriptedPanes};
    use crate::ui::workspaces::{WorkspaceEditSource, WorkspacePaneSessions};
    use spaceterm_core::hierarchy::{Inventory, Mutation, Pane, Side, Tab, Workspace};

    const CORE_WORKSPACE: [u8; 32] = [1; 32];
    const CORE_TAB: [u8; 32] = [2; 32];
    const CORE_PANE: [u8; 32] = [3; 32];

    // One server Workspace at `pin_version`, with the Pinned Directory it published.
    let published = |revision: u64, pin_version: u64, pinned: Option<PathBuf>| Inventory {
        repositories: None,
        revision,
        close: None,
        workspaces: vec![Workspace {
            id: CORE_WORKSPACE,
            name: "Build".to_owned(),
            name_version: 0,
            group: None,
            group_version: 0,
            pin_version,
            pinned_directory: pinned,
            root_tab: CORE_TAB,
            tabs: vec![Tab {
                worktree: None,
                worktree_membership: spaceterm_core::hierarchy::WorktreeMembership::Following,
                worktree_repository: None,
                id: CORE_TAB,
                root_pane: CORE_PANE,
                panes: vec![Pane {
                    id: CORE_PANE,
                    source: None,
                    side: Side::Right,
                    starting_directory: PathBuf::from("/server/work"),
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
    };

    let chosen = temporary_directory("workspace-pin-draft");
    fs::create_dir_all(&chosen).unwrap();
    let (manager, _records, cx) = open_workspace_window(
        directory_selection_adapters([Ok(Some(chosen.clone()))]),
        false,
        cx,
    );
    let edits = Rc::new(ScriptedEdits::new(Some(published(1, 0, None))));
    cx.update(|window, cx| {
        manager.update(cx, |manager, cx| {
            let session_factory = WorkspaceTerminalSessionFactory::new_core(Rc::new(
                core_sessions(TestTerminalSessionRecords::default()),
            ));
            manager.present_workspaces(
                WorkspaceEditSource::new(Rc::clone(&edits) as Rc<_>),
                WorkspacePaneSessions::with_opener(
                    ScriptedPanes::new(session_factory) as Rc<_>,
                    &PaneConstruction::testing(),
                ),
                window,
                cx,
            );
            manager.sync_workspaces(MachineKey::LOCAL, window, cx);
        });
    });
    cx.run_until_parked();
    let core_workspace_id = manager
        .read_with(cx, |manager, _| {
            manager
                .workspaces
                .iter()
                .map(|workspace| workspace.id())
                .find(|id| manager.has_workspace(*id))
        })
        .expect("the published Workspace should join the sidebar");

    // The person opens the chooser while the Workspace sits at pin version 0, and asks for the
    // system chooser from it.
    cx.update(|window, cx| {
        manager.update(cx, |manager, cx| {
            manager.choose_pin_directory(core_workspace_id, window, cx);
        });
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        manager.update(cx, |manager, cx| {
            manager.choose_local_pin_directory(PinTarget::Workspace(core_workspace_id), window, cx);
        });
    });

    // Another client pins the Workspace while that chooser is still open, and this client reads
    // the publication before the chooser finishes.
    edits.set_inventory(published(2, 1, Some(PathBuf::from("/server/theirs"))));
    cx.update(|window, cx| {
        manager.update(cx, |manager, cx| {
            manager.sync_workspaces(MachineKey::LOCAL, window, cx)
        });
    });
    cx.run_until_parked();

    assert_eq!(
        edits.submitted().last(),
        Some(&Mutation::PinWorkspace {
            workspace: CORE_WORKSPACE,
            version: 0,
            directory: Some(chosen),
        }),
        "the chooser's draft must stay fenced to the pin version it opened at, so the server \
         refuses it instead of overwriting the other client"
    );
}

/// Two servers may publish Workspaces with the same server identity. Each edit reaches the server
/// that owns the Workspace, a folder on this computer never becomes another computer's pin, and
/// disconnecting from one server leaves the other's Workspaces in place.
#[gpui::test]
fn each_machines_workspaces_should_take_edits_and_withdrawal_only_from_their_own_machine(
    cx: &mut TestAppContext,
) {
    use crate::ui::workspaces::testing::{ScriptedEdits, ScriptedPanes};
    use crate::ui::workspaces::{WorkspaceEditSource, WorkspacePaneSessions};
    use spaceterm_core::hierarchy::{Inventory, Mutation, Pane, Side, Tab, Workspace};

    // Both servers name their only Workspace, Tab, and Pane with the same identities.
    let published = |name: &str| Inventory {
        repositories: None,
        revision: 1,
        close: None,
        workspaces: vec![Workspace {
            id: [1; 32],
            name: name.to_owned(),
            name_version: 0,
            group: None,
            group_version: 0,
            pin_version: 0,
            pinned_directory: None,
            root_tab: [2; 32],
            tabs: vec![Tab {
                worktree: None,
                worktree_membership: spaceterm_core::hierarchy::WorktreeMembership::Following,
                worktree_repository: None,
                id: [2; 32],
                root_pane: [3; 32],
                panes: vec![Pane {
                    id: [3; 32],
                    source: None,
                    side: Side::Right,
                    starting_directory: PathBuf::from("/srv/work"),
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
    };

    let chosen = temporary_directory("remote-server-local-pin");
    fs::create_dir_all(&chosen).unwrap();
    let (manager, _records, cx) =
        open_workspace_window(directory_selection_adapters([Ok(Some(chosen))]), false, cx);
    let local = Rc::new(ScriptedEdits::new(Some(published("Here"))));
    let remote = Rc::new(ScriptedEdits::new(Some(published("There"))));
    let remote_key = cx.update(|window, cx| {
        manager.update(cx, |manager, cx| {
            let sessions = || {
                WorkspacePaneSessions::with_opener(
                    ScriptedPanes::new(WorkspaceTerminalSessionFactory::new_core(Rc::new(
                        core_sessions(TestTerminalSessionRecords::default()),
                    ))) as Rc<_>,
                    &PaneConstruction::testing(),
                )
            };
            manager.present_workspaces(
                WorkspaceEditSource::new(Rc::clone(&local) as Rc<_>),
                sessions(),
                window,
                cx,
            );
            let remote_key = manager.present_core_workspaces(
                MachineOrigin::Direct(crate::ui::workspaces::DirectMachine {
                    route: named_route("penguin"),
                    name: "penguin".into(),
                }),
                WorkspaceEditSource::new(Rc::clone(&remote) as Rc<_>),
                sessions(),
                window,
                cx,
            );
            manager.sync_workspaces(MachineKey::LOCAL, window, cx);
            manager.sync_workspaces(remote_key, window, cx);
            remote_key
        })
    });
    cx.run_until_parked();
    let named = |name: &str, cx: &mut VisualTestContext| {
        let name = name.to_owned();
        manager.read_with(cx, move |manager, _| {
            manager
                .workspaces
                .iter()
                .find(|workspace| workspace.name() == name)
                .map(|workspace| workspace.id())
        })
    };
    let here = named("Here", cx).expect("the local server's Workspace should be presented");
    let there = named("There", cx).expect("the paired server's Workspace should be presented");

    cx.update(|window, cx| {
        manager.update(cx, |manager, cx| {
            assert!(manager.rename_workspace(there, "Renamed", None, window, cx));
        });
    });
    assert_eq!(
        remote.submitted().last(),
        Some(&Mutation::RenameWorkspace {
            workspace: [1; 32],
            version: 0,
            name: "Renamed".to_owned(),
        }),
        "the rename must reach the server that owns the Workspace"
    );
    assert!(
        local.submitted().is_empty(),
        "the local server must not receive another server's edit"
    );

    cx.update(|window, cx| {
        manager.update(cx, |manager, cx| {
            manager.choose_local_pin_directory(PinTarget::Workspace(there), window, cx);
        });
    });
    cx.run_until_parked();
    assert!(
        !remote
            .submitted()
            .iter()
            .chain(local.submitted().iter())
            .any(|mutation| matches!(mutation, Mutation::PinWorkspace { .. })),
        "a folder on this computer must never become another computer's pinned directory"
    );

    cx.update(|window, cx| {
        manager.update(cx, |manager, cx| {
            manager.withdraw_core_workspaces(remote_key, window, cx);
        });
    });
    cx.run_until_parked();
    assert_eq!(
        named("There", cx),
        None,
        "disconnecting withdraws that server's Workspaces"
    );
    assert_eq!(
        named("Here", cx),
        Some(here),
        "the local server's Workspaces stay presented"
    );
}

/// One inventory at `revision` publishing each named Workspace, identified by its number below 50.
fn core_inventory(
    revision: u64,
    workspaces: &[(&str, u8)],
) -> spaceterm_core::hierarchy::Inventory {
    use spaceterm_core::hierarchy::{Inventory, Pane, Side, Tab, Workspace};

    Inventory {
        repositories: None,
        revision,
        close: None,
        workspaces: workspaces
            .iter()
            .map(|(name, number)| Workspace {
                id: [*number; 32],
                name: (*name).to_owned(),
                name_version: 0,
                group: None,
                group_version: 0,
                pin_version: 0,
                pinned_directory: None,
                root_tab: [number + 50; 32],
                tabs: vec![Tab {
                    worktree: None,
                    worktree_membership: spaceterm_core::hierarchy::WorktreeMembership::Following,
                    worktree_repository: None,
                    id: [number + 50; 32],
                    root_pane: [number + 100; 32],
                    panes: vec![Pane {
                        id: [number + 100; 32],
                        source: None,
                        side: Side::Right,
                        starting_directory: PathBuf::from("/srv/work"),
                        current_directory: None,
                        repository_directory: None,
                        presentation: None,
                        observers: Default::default(),
                        activity: None,
                        confirmed_directory: None,
                        creator: None,
                    }],
                }],
            })
            .collect(),
    }
}

use crate::ui::workspaces::testing::FixedOwner;

/// The account-local presentation's owner in [`MultiMachineHarness`].
const LOCAL_OWNER: spaceterm_core::hierarchy::Id = [0xA0; 32];

/// A window presenting the account-local server beside paired servers, each with scripted edits.
struct MultiMachineHarness {
    manager: Entity<WorkspaceManager>,
    local: Rc<crate::ui::workspaces::testing::ScriptedEdits>,
    /// The revision the next publication carries, so every server reads it as new.
    revision: std::cell::Cell<u64>,
}

impl MultiMachineHarness {
    fn new(cx: &mut TestAppContext) -> (Self, &mut VisualTestContext) {
        Self::using(workspace_adapters(), cx)
    }

    /// The harness over `adapters`.
    fn using(
        adapters: WorkspaceManagerAdapters,
        cx: &mut TestAppContext,
    ) -> (Self, &mut VisualTestContext) {
        use crate::ui::workspaces::testing::{ScriptedEdits, ScriptedPanes};
        use crate::ui::workspaces::{WorkspaceEditSource, WorkspacePaneSessions};

        // A test installs the paired registry its machines need.
        let (manager, _records, cx) = open_workspace_window(adapters, false, cx);
        let local = Rc::new(ScriptedEdits::new(Some(core_inventory(1, &[]))));
        cx.update(|window, cx| {
            manager.update(cx, |manager, cx| {
                manager.present_workspaces(
                    WorkspaceEditSource::new(Rc::clone(&local) as Rc<_>),
                    WorkspacePaneSessions::with_opener(
                        ScriptedPanes::connected(Self::session_factory()) as Rc<_>,
                        &PaneConstruction::testing(),
                    ),
                    window,
                    cx,
                );
                if let Some(binding) = manager.binding.local_mut() {
                    binding.identify(Rc::new(FixedOwner(LOCAL_OWNER)));
                }
                manager.sync_workspaces(MachineKey::LOCAL, window, cx);
            });
        });
        cx.run_until_parked();
        (
            Self {
                manager,
                local,
                revision: std::cell::Cell::new(2),
            },
            cx,
        )
    }

    fn session_factory() -> WorkspaceTerminalSessionFactory {
        core_session_factory()
    }

    /// Presents the paired server `name` at `route`, publishing `workspaces`, and attaches each
    /// one. Its writer is registered as the Workspace Window registers a connected route's.
    fn present_direct(
        &self,
        name: &str,
        route: crate::direct_connections::DirectRouteId,
        workspaces: &[(&str, u8)],
        cx: &mut VisualTestContext,
    ) -> (
        MachineKey,
        Rc<crate::ui::workspaces::testing::ScriptedEdits>,
    ) {
        let (key, edits, _) = self.present_direct_panes(name, route, workspaces, cx);
        (key, edits)
    }

    /// Presents the paired server as [`Self::present_direct`] does, with the scripted Panes it
    /// opens.
    fn present_direct_panes(
        &self,
        name: &str,
        route: crate::direct_connections::DirectRouteId,
        workspaces: &[(&str, u8)],
        cx: &mut VisualTestContext,
    ) -> (
        MachineKey,
        Rc<crate::ui::workspaces::testing::ScriptedEdits>,
        Rc<crate::ui::workspaces::testing::ScriptedPanes>,
    ) {
        let edits = Rc::new(crate::ui::workspaces::testing::ScriptedEdits::new(Some(
            core_inventory(self.next_revision(), workspaces),
        )));
        let (key, panes) = self.present_direct_edits(name, route, &edits, cx);
        self.attach(key, workspaces, cx);
        (key, edits, panes)
    }

    /// Presents the paired server `name` at `route` over `edits`, which may still be connecting.
    fn present_direct_edits(
        &self,
        name: &str,
        route: crate::direct_connections::DirectRouteId,
        edits: &Rc<crate::ui::workspaces::testing::ScriptedEdits>,
        cx: &mut VisualTestContext,
    ) -> (
        MachineKey,
        Rc<crate::ui::workspaces::testing::ScriptedPanes>,
    ) {
        // Each route has its own owner, which keeps its identity across reconnects.
        self.present_direct_edits_identified(name, route, Rc::new(FixedOwner(route)), edits, cx)
    }

    /// Presents the saved route `route` named `name` over the connection `identity` names,
    /// publishing `workspaces`, and attaches each one.
    fn present_direct_identified(
        &self,
        name: &str,
        route: crate::direct_connections::DirectRouteId,
        identity: Rc<dyn crate::ui::workspaces::WorkspaceOwner>,
        workspaces: &[(&str, u8)],
        cx: &mut VisualTestContext,
    ) -> (
        MachineKey,
        Rc<crate::ui::workspaces::testing::ScriptedEdits>,
    ) {
        let edits = Rc::new(crate::ui::workspaces::testing::ScriptedEdits::new(Some(
            core_inventory(self.next_revision(), workspaces),
        )));
        let (key, _) = self.present_direct_edits_identified(name, route, identity, &edits, cx);
        self.attach(key, workspaces, cx);
        (key, edits)
    }

    /// Presents the paired server `name` at `route` over `edits`, named by `identity`.
    fn present_direct_edits_identified(
        &self,
        name: &str,
        route: crate::direct_connections::DirectRouteId,
        identity: Rc<dyn crate::ui::workspaces::WorkspaceOwner>,
        edits: &Rc<crate::ui::workspaces::testing::ScriptedEdits>,
        cx: &mut VisualTestContext,
    ) -> (
        MachineKey,
        Rc<crate::ui::workspaces::testing::ScriptedPanes>,
    ) {
        use crate::ui::workspaces::testing::ScriptedPanes;
        use crate::ui::workspaces::{DirectMachine, WorkspaceEditSource, WorkspacePaneSessions};

        let panes = ScriptedPanes::new(Self::session_factory());
        let key = cx.update(|window, cx| {
            crate::ui::core_worktrees::testing::present_direct(
                route,
                Rc::clone(edits),
                crate::ui::core_worktrees::testing::ScriptedReads::new("~/{branch}"),
                cx,
            );
            self.manager.update(cx, |manager, cx| {
                let key = manager.present_core_workspaces(
                    MachineOrigin::Direct(DirectMachine {
                        route,
                        name: name.to_owned().into(),
                    }),
                    WorkspaceEditSource::new(Rc::clone(edits) as Rc<_>),
                    WorkspacePaneSessions::with_opener(
                        Rc::clone(&panes) as Rc<_>,
                        &PaneConstruction::testing(),
                    ),
                    window,
                    cx,
                );
                if let Some(binding) = manager.binding.get_mut(key) {
                    binding.identify(identity);
                }
                manager.sync_workspaces(key, window, cx);
                key
            })
        });
        cx.run_until_parked();
        (key, panes)
    }

    /// Publishes `workspaces` from the server at `key` and attaches each one.
    fn publish(
        &self,
        key: MachineKey,
        edits: &crate::ui::workspaces::testing::ScriptedEdits,
        workspaces: &[(&str, u8)],
        cx: &mut VisualTestContext,
    ) {
        edits.set_inventory(core_inventory(self.next_revision(), workspaces));
        cx.update(|window, cx| {
            self.manager.update(cx, |manager, cx| {
                manager.sync_workspaces(key, window, cx);
            });
        });
        self.attach(key, workspaces, cx);
    }

    /// Attaches each of `workspaces` this client does not present yet, as choosing it in the
    /// Workspace Switcher does.
    fn attach(&self, key: MachineKey, workspaces: &[(&str, u8)], cx: &mut VisualTestContext) {
        cx.update(|window, cx| {
            self.manager.update(cx, |manager, cx| {
                for (_, number) in workspaces {
                    let core = [*number; 32];
                    if manager
                        .binding
                        .get(key)
                        .is_some_and(|binding| binding.local(core).is_none())
                    {
                        manager.attach_detached_workspace(key, core, window, cx);
                    }
                }
            });
        });
        cx.run_until_parked();
    }

    fn next_revision(&self) -> u64 {
        let revision = self.revision.get();
        self.revision.set(revision + 1);
        revision
    }

    /// Every presented Workspace's name, in Workspace order.
    fn names(&self, cx: &mut VisualTestContext) -> Vec<String> {
        self.manager.read_with(cx, |manager, _| {
            manager
                .workspaces
                .iter()
                .map(|workspace| workspace.name().to_owned())
                .collect()
        })
    }

    fn named(&self, name: &str, cx: &mut VisualTestContext) -> WorkspaceId {
        let name = name.to_owned();
        self.manager.read_with(cx, move |manager, _| {
            manager
                .workspaces
                .iter()
                .find(|workspace| workspace.name() == name)
                .map(|workspace| workspace.id())
                .expect("the Workspace should be presented")
        })
    }

    fn active_name(&self, cx: &mut VisualTestContext) -> String {
        self.manager.read_with(cx, |manager, _| {
            manager.workspaces.active().name().to_owned()
        })
    }

    /// Moves the Workspace `name` to `position`, as dropping its sidebar row there does.
    fn move_workspace(&self, name: &str, position: usize, cx: &mut VisualTestContext) {
        let workspace_id = self.named(name, cx);
        cx.update(|window, cx| {
            self.manager.update(cx, |manager, cx| {
                manager.handle_sidebar_event(
                    SidebarEvent::Move {
                        workspace_id,
                        position,
                    },
                    window,
                    cx,
                );
            });
        });
        cx.run_until_parked();
    }
}

/// Workspaces join the end of Workspace order as their servers publish them, whichever server
/// owns them, so no server's Workspaces are gathered together.
#[gpui::test]
fn workspaces_from_several_machines_should_keep_the_order_they_arrived_in(cx: &mut TestAppContext) {
    let (harness, cx) = MultiMachineHarness::new(cx);
    harness.publish(MachineKey::LOCAL, &harness.local, &[("Here", 1)], cx);
    let (zeta, zeta_edits) = harness.present_direct("zeta", named_route("zeta"), &[("Far", 1)], cx);
    harness.publish(
        MachineKey::LOCAL,
        &harness.local,
        &[("Here", 1), ("Also Here", 2)],
        cx,
    );
    harness.present_direct("Alpha", named_route("Alpha"), &[("Near", 1)], cx);
    harness.publish(zeta, &zeta_edits, &[("Far", 1), ("Farther", 2)], cx);

    assert_eq!(
        harness.names(cx),
        ["Here", "Far", "Also Here", "Near", "Farther"]
    );
}

/// A Workspace moves to any place in the list, between other servers' Workspaces too.
#[gpui::test]
fn moving_a_workspace_should_interleave_it_with_other_machines_workspaces(cx: &mut TestAppContext) {
    let (harness, cx) = MultiMachineHarness::new(cx);
    harness.publish(MachineKey::LOCAL, &harness.local, &[("Here", 1)], cx);
    harness.present_direct(
        "penguin",
        named_route("penguin"),
        &[("Far", 1), ("Farther", 2)],
        cx,
    );

    harness.move_workspace("Farther", 0, cx);
    let toward_start = harness.names(cx);
    harness.move_workspace("Here", 2, cx);

    assert_eq!(
        (toward_start, harness.names(cx)),
        (
            vec!["Farther".to_owned(), "Here".to_owned(), "Far".to_owned()],
            vec!["Farther".to_owned(), "Far".to_owned(), "Here".to_owned()]
        )
    );
}

/// The Workspace Switcher and the position shortcuts follow the order the person arranged across
/// servers, the same order the sidebar shows.
#[gpui::test]
fn the_switcher_and_shortcuts_should_follow_the_interleaved_order(cx: &mut TestAppContext) {
    let (harness, cx) = MultiMachineHarness::new(cx);
    harness.publish(MachineKey::LOCAL, &harness.local, &[("Here", 1)], cx);
    harness.present_direct("penguin", named_route("penguin"), &[("Far", 1)], cx);
    harness.publish(
        MachineKey::LOCAL,
        &harness.local,
        &[("Here", 1), ("Also Here", 2)],
        cx,
    );
    harness.move_workspace("Far", 0, cx);

    let switcher: Vec<String> = harness.manager.read_with(cx, |manager, cx| {
        manager
            .workspace_switcher_items(cx)
            .iter()
            .map(|item| item.label().to_owned())
            .collect()
    });
    cx.simulate_keystrokes("ctrl-2");
    cx.run_until_parked();
    let second = harness.active_name(cx);
    cx.simulate_keystrokes("ctrl-3");
    cx.run_until_parked();

    assert_eq!(switcher, ["Far", "Here", "Also Here"]);
    assert_eq!(
        (second, harness.active_name(cx)),
        ("Here".to_owned(), "Also Here".to_owned())
    );
}

/// Disconnecting from one server removes only its Workspaces. The Active Workspace and the order
/// of the others stay as the person left them.
#[gpui::test]
fn withdrawing_one_machine_should_keep_the_other_machines_workspaces_and_active_workspace(
    cx: &mut TestAppContext,
) {
    let (harness, cx) = MultiMachineHarness::new(cx);
    harness.publish(
        MachineKey::LOCAL,
        &harness.local,
        &[("Here", 1), ("Also Here", 2)],
        cx,
    );
    let (penguin, _) = harness.present_direct("penguin", named_route("penguin"), &[("Far", 1)], cx);
    harness.move_workspace("Here", 2, cx);
    let here = harness.named("Here", cx);
    cx.update(|window, cx| {
        harness.manager.update(cx, |manager, cx| {
            manager.activate_workspace(here, window, cx);
        });
    });

    cx.update(|window, cx| {
        harness.manager.update(cx, |manager, cx| {
            manager.withdraw_core_workspaces(penguin, window, cx);
        });
    });
    cx.run_until_parked();

    assert_eq!(
        (harness.names(cx), harness.active_name(cx)),
        (
            vec!["Also Here".to_owned(), "Here".to_owned()],
            "Here".to_owned()
        )
    );
}

/// A server that reconnects returns each of its Workspaces to the place the person gave it among
/// other servers' Workspaces, rather than adding them at the end.
#[gpui::test]
fn a_reconnected_core_should_return_its_workspaces_to_their_places(cx: &mut TestAppContext) {
    let (harness, cx) = MultiMachineHarness::new(cx);
    harness.publish(
        MachineKey::LOCAL,
        &harness.local,
        &[("Here", 1), ("Also Here", 2)],
        cx,
    );
    let route = named_route("penguin");
    let (penguin, _) = harness.present_direct("penguin", route, &[("Far", 1)], cx);
    harness.move_workspace("Far", 1, cx);
    cx.update(|window, cx| {
        harness.manager.update(cx, |manager, cx| {
            manager.withdraw_core_workspaces(penguin, window, cx);
        });
    });
    cx.run_until_parked();
    let absent = harness.names(cx);

    harness.present_direct("penguin", route, &[("Far", 1)], cx);

    assert_eq!(absent, ["Here", "Also Here"]);
    assert_eq!(harness.names(cx), ["Here", "Far", "Also Here"]);
}

/// Two saved routes may reach one server, each through its own pairing with its own client
/// identity. Each route keeps its own presentation: its Workspaces, their places in the order
/// across a reconnect, and the edits it submits stay with that route, even while the other route
/// is offline.
#[gpui::test]
fn routes_paired_separately_to_one_machine_should_stay_independent(cx: &mut TestAppContext) {
    use spaceterm_core::hierarchy::Mutation;

    // The registry connects each route on its own thread.
    cx.executor().allow_parking();
    let (harness, cx) = MultiMachineHarness::new(cx);
    let (direct, routes) = crate::direct_connections::tests::connected_routes_to_one_core(
        &["penguin", "penguin new"],
        [0x5E; 32],
    );
    cx.update(|_, cx| crate::ui::direct_machines::install(direct.clone(), cx));
    let connection = |route| {
        Rc::new(direct.core(route).expect("the route is connected"))
            as Rc<dyn crate::ui::workspaces::WorkspaceOwner>
    };
    let owners = |cx: &mut VisualTestContext| {
        harness.manager.read_with(cx, |manager, _| {
            manager
                .workspaces
                .iter()
                .map(|workspace| manager.binding.owner(workspace.id()))
                .collect::<Vec<_>>()
        })
    };
    let (earlier, earlier_edits) = harness.present_direct_identified(
        "penguin",
        routes[0],
        connection(&routes[0]),
        &[("Far", 1)],
        cx,
    );
    let (newer, _) = harness.present_direct_identified(
        "penguin new",
        routes[1],
        connection(&routes[1]),
        &[("Far", 1)],
        cx,
    );
    let presented = owners(cx);
    let newer_far = harness.manager.read_with(cx, |manager, _| {
        manager
            .binding
            .get(newer)
            .and_then(|binding| binding.local([1; 32]))
    });
    cx.update(|window, cx| {
        harness.manager.update(cx, |manager, cx| {
            manager.handle_sidebar_event(
                SidebarEvent::Move {
                    workspace_id: newer_far.expect("the newer route presents Far"),
                    position: 0,
                },
                window,
                cx,
            );
            manager.withdraw_core_workspaces(newer, window, cx);
        });
    });
    cx.run_until_parked();

    let (returned, returned_edits) = harness.present_direct_identified(
        "penguin new",
        routes[1],
        connection(&routes[1]),
        &[("Far", 1)],
        cx,
    );
    // The earlier route loses its connection while the newer one stays connected.
    earlier_edits.set_connected(false);
    cx.update(|window, cx| {
        harness.manager.update(cx, |manager, cx| {
            manager.sync_workspaces(earlier, window, cx);
        });
    });
    cx.run_until_parked();
    let earlier_offline = harness.manager.read_with(cx, |manager, _| {
        manager
            .binding
            .get(earlier)
            .is_some_and(|binding| !binding.accepts_edits())
    });
    cx.update(|window, cx| {
        harness.manager.update(cx, |manager, cx| {
            let newer = manager
                .machine_key(&crate::ui::MachineTarget::Direct(routes[1]))
                .expect("the newer route is presented");
            manager.open_core_directory(
                newer,
                String::new(),
                std::path::PathBuf::from("/srv/new"),
                window,
                cx,
            );
        });
    });

    assert_eq!(presented, [Some(earlier), Some(newer)]);
    assert!(
        earlier_offline,
        "the earlier route is offline when the newer one creates"
    );
    assert_eq!(
        owners(cx),
        [Some(returned), Some(earlier), Some(returned)],
        "the newer route's Workspace returns before the earlier route's, where the person put it, \
         and the Workspace it is creating joins at the end"
    );
    assert_eq!(
        returned_edits.submitted(),
        vec![Mutation::CreateWorkspace {
            name: String::new(),
            directory: Some(std::path::PathBuf::from("/srv/new")),
            control: spaceterm_core::hierarchy::CreateControl::Creator,
        }]
    );
    assert_eq!(earlier_edits.submitted(), Vec::new());
}

/// A Workspace the person moves while its server hasn't confirmed creating it keeps that place
/// once the server confirms it.
#[gpui::test]
fn a_pending_creation_should_keep_the_place_it_was_moved_to(cx: &mut TestAppContext) {
    use spaceterm_core::hierarchy::Outcome;

    let (harness, cx) = MultiMachineHarness::new(cx);
    harness.publish(MachineKey::LOCAL, &harness.local, &[("A", 1), ("B", 2)], cx);
    cx.update(|window, cx| {
        harness.manager.update(cx, |manager, cx| {
            manager.create_workspace("C".to_owned(), None, window, cx);
            manager.sync_workspaces(MachineKey::LOCAL, window, cx);
        });
    });
    cx.run_until_parked();
    let pending = harness.names(cx);
    harness.move_workspace("C", 0, cx);

    harness.local.answer(Outcome::Accepted { target: [3; 32] });
    harness.publish(
        MachineKey::LOCAL,
        &harness.local,
        &[("A", 1), ("B", 2), ("C", 3)],
        cx,
    );

    assert_eq!(pending, ["A", "B", "C"]);
    assert_eq!(harness.names(cx), ["C", "A", "B"]);
}

/// The sidebar lists every server's Workspaces together in Workspace order, with no machine
/// headings, and a paired server's row names its machine on its first line. A presented server
/// with no attached Workspaces adds nothing to the list.
#[gpui::test]
fn the_sidebar_should_list_every_machines_workspaces_together(cx: &mut TestAppContext) {
    let (harness, cx) = MultiMachineHarness::new(cx);
    harness.publish(MachineKey::LOCAL, &harness.local, &[("Here", 1)], cx);
    harness.present_direct("penguin", named_route("penguin"), &[("Far", 1)], cx);
    harness.present_direct("studio", named_route("studio"), &[], cx);
    harness.move_workspace("Far", 0, cx);
    redraw(cx);
    let here = harness.named("Here", cx).get();
    let far = harness.named("Far", cx).get();
    let bounds = |selector: String, cx: &mut VisualTestContext| {
        cx.debug_bounds(selector.leak())
            .expect("the sidebar should present it")
    };
    let list = bounds("workspace-list".to_owned(), cx);
    let groups = [far, here].map(|id| bounds(format!("workspace-group-{id}"), cx));

    assert_eq!(groups[0].top(), list.top(), "the first row starts the list");
    assert!(
        groups
            .windows(2)
            .all(|pair| (pair[1].top() - pair[0].bottom()).abs() < px(0.5)),
        "each row follows the one before it with nothing between them: {groups:?}"
    );
    assert!(
        spaceterm_ui::a11y_testing::A11yTree::read(cx)
            .with_role("Heading")
            .is_empty()
    );
    assert!(
        cx.debug_bounds(format!("workspace-machine-{far}").leak())
            .is_some()
    );
    assert!(
        cx.debug_bounds(format!("workspace-machine-{here}").leak())
            .is_none()
    );
}

/// Same-named Workspaces in the same directory on two paired servers stay distinguishable to
/// assistive technology: each row's own description names its machine, as its first line shows.
#[gpui::test]
fn same_named_remote_rows_should_each_name_their_machine(cx: &mut TestAppContext) {
    use spaceterm_ui::a11y_testing::A11yTree;

    let (harness, cx) = MultiMachineHarness::new(cx);
    harness.present_direct("penguin", named_route("penguin"), &[("SpaceTerm", 1)], cx);
    harness.present_direct("studio", named_route("studio"), &[("SpaceTerm", 1)], cx);
    redraw(cx);

    let mut machines: Vec<String> = A11yTree::read(cx)
        .with_role("TreeItem")
        .into_iter()
        .filter(|node| {
            node["aria"]["label"]
                .as_str()
                .is_some_and(|label| label.starts_with("SpaceTerm"))
        })
        .map(|node| {
            node["aria"]["description"]
                .as_str()
                .and_then(|description| description.split(", ").next())
                .unwrap_or_default()
                .to_owned()
        })
        .collect();
    machines.sort();

    assert_eq!(machines, ["penguin", "studio"]);
}

/// Dragging a paired server's Workspace onto this computer's lands it there.
#[gpui::test]
fn dragging_a_workspace_should_land_it_among_other_machines_workspaces(cx: &mut TestAppContext) {
    let (harness, cx) = MultiMachineHarness::new(cx);
    harness.publish(MachineKey::LOCAL, &harness.local, &[("Here", 1)], cx);
    harness.present_direct(
        "penguin",
        named_route("penguin"),
        &[("Far", 1), ("Farther", 2)],
        cx,
    );
    harness.manager.update(cx, |manager, cx| {
        manager
            .workspaces
            .activate_workspace(WorkspaceId::new(1))
            .unwrap();
        cx.notify();
    });
    redraw(cx);
    let farther = harness.named("Farther", cx).get();
    let row = cx
        .debug_bounds(format!("workspace-row-{farther}-inactive").leak())
        .expect("the row to drag");
    let first = cx
        .debug_bounds("workspace-row-1-active")
        .expect("the local row");

    cx.simulate_mouse_move(row.center(), None, Modifiers::none());
    cx.simulate_mouse_down(row.center(), MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        row.center() - point(px(0.0), px(8.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    cx.run_until_parked();
    cx.simulate_mouse_move(first.center(), MouseButton::Left, Modifiers::none());
    finish_slides(cx);
    let landing = cx
        .debug_bounds(format!("workspace-row-{farther}-inactive").leak())
        .map(|face| face.origin);
    cx.simulate_mouse_up(first.center(), MouseButton::Left, Modifiers::none());
    cx.run_until_parked();

    assert_eq!(
        landing,
        Some(first.origin),
        "the dragged row's place opens before this computer's Workspace"
    );
    assert_eq!(harness.names(cx), ["Farther", "Here", "Far"]);
}

/// Reconnect on a paired server's Workspace resumes that Workspace's route alone.
#[gpui::test]
fn reconnecting_a_remote_workspace_should_resume_its_route_alone(cx: &mut TestAppContext) {
    use crate::direct_connections::DirectRouteStatus;

    // Reconnect starts the route's native job, which reports from its own thread.
    cx.executor().allow_parking();
    let (harness, cx) = MultiMachineHarness::new(cx);
    let (direct, routes) = crate::direct_connections::tests::disconnected_routes_at(&[
        ("studio", "quic://192.168.1.2:9231"),
        ("penguin", "quic://192.168.1.3:9231"),
    ]);
    cx.update(|_, cx| crate::ui::direct_machines::install(direct.clone(), cx));
    harness.present_direct("studio", routes[0], &[("Far", 1)], cx);
    let far = harness.named("Far", cx);

    cx.update(|window, cx| {
        harness.manager.update(cx, |manager, cx| {
            manager.handle_sidebar_event(
                SidebarEvent::Command {
                    workspace_id: far,
                    command: crate::ui::workspace_sidebar::WorkspaceMenuCommand::Reconnect,
                },
                window,
                cx,
            );
        });
    });

    assert_ne!(
        direct.status(&routes[0]),
        Some(DirectRouteStatus::Disconnected)
    );
    assert_eq!(
        direct.status(&routes[1]),
        Some(DirectRouteStatus::Disconnected)
    );
}

/// A server Workspace presented in this window, with the server Pane its scripted
/// connection drives. Its Panes reach the same presentation the local Development server's do.
struct WorkspacePaneHarness {
    manager: Entity<WorkspaceManager>,
    panes: Rc<crate::ui::workspaces::testing::ScriptedPanes>,
}

const FOCUS_WORKSPACE: [u8; 32] = [11; 32];
const FOCUS_TAB: [u8; 32] = [12; 32];
const FOCUS_PANE: [u8; 32] = [13; 32];

/// The Workspace the sidebar lists first, which every harness here publishes.
const WORKSPACE_ROW: WorkspaceId = WorkspaceId::new(1);

/// One connected Workspace, opened from the sidebar so its Pane is the Focused Pane of the
/// Active Workspace and holds the keyboard.
fn pane_harness(cx: &mut TestAppContext) -> (WorkspacePaneHarness, &mut VisualTestContext) {
    use crate::ui::workspaces::testing::{ScriptedEdits, ScriptedPanes};
    use crate::ui::workspaces::{WorkspaceEditSource, WorkspacePaneSessions};
    use spaceterm_core::hierarchy::{Inventory, Pane, Side, Tab, Workspace};

    let (manager, _records, cx) = serverless_workspace_manager(cx);
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    let published = Inventory {
        repositories: None,
        revision: 1,
        close: None,
        workspaces: vec![
            Workspace {
                id: FOCUS_WORKSPACE,
                name: "Build".to_owned(),
                name_version: 0,
                group: None,
                group_version: 0,
                pin_version: 0,
                pinned_directory: None,
                root_tab: FOCUS_TAB,
                tabs: vec![Tab {
                    worktree: None,
                    worktree_membership: spaceterm_core::hierarchy::WorktreeMembership::Following,
                    worktree_repository: None,
                    id: FOCUS_TAB,
                    root_pane: FOCUS_PANE,
                    panes: vec![Pane {
                        id: FOCUS_PANE,
                        source: None,
                        side: Side::Right,
                        starting_directory: PathBuf::from("/server/work"),
                        current_directory: None,
                        repository_directory: None,
                        presentation: None,
                        observers: Default::default(),
                        activity: None,
                        confirmed_directory: None,
                        creator: None,
                    }],
                }],
            },
            close_other(),
        ],
    };
    let edits = Rc::new(ScriptedEdits::new(Some(published)));
    let session_factory = core_session_factory();
    let panes = ScriptedPanes::new(session_factory);
    cx.update(|window, cx| {
        manager.update(cx, |manager, cx| {
            manager.present_workspaces(
                WorkspaceEditSource::new(Rc::clone(&edits) as Rc<_>),
                WorkspacePaneSessions::with_opener(
                    Rc::clone(&panes) as Rc<_>,
                    &PaneConstruction::testing(),
                ),
                window,
                cx,
            );
            manager.sync_workspaces(MachineKey::LOCAL, window, cx);
        });
    });
    cx.run_until_parked();
    let harness = WorkspacePaneHarness { manager, panes };
    assert!(
        harness
            .manager
            .read_with(cx, |manager, _| manager.has_workspace(WORKSPACE_ROW)),
        "the published Workspace should join the sidebar as the first row"
    );
    // The person attaches the server's other Workspace, then returns to this one.
    cx.update(|window, cx| {
        harness.manager.update(cx, |manager, cx| {
            manager.attach_detached_workspace(MachineKey::LOCAL, CLOSE_OTHER_WORKSPACE, window, cx);
            manager.activate_workspace(WORKSPACE_ROW, window, cx);
        });
    });
    // The server reaches the Pane and publishes this client's screen, as a fresh connection does.
    harness.panes.pane(FOCUS_PANE).reconnect();
    settle_panes(cx);
    // A new client's first view opens the server's Workspace and focuses its Focused Pane.
    focus_active_workspace(&harness.manager, cx);
    assert!(
        terminal_is_focused(&harness, cx),
        "opening the Workspace should leave the keyboard in its Pane"
    );
    (harness, cx)
}

/// Returns the keyboard to the Active Workspace once its Pane's screen is connected.
fn focus_active_workspace(manager: &Entity<WorkspaceManager>, cx: &mut VisualTestContext) {
    cx.update(|window, cx| manager.update(cx, |manager, cx| manager.focus(window, cx)));
    cx.run_until_parked();
}

/// Lets every Pane read its connection and paints the frame that follows.
fn settle_panes(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
}

fn terminal_is_focused(harness: &WorkspacePaneHarness, cx: &mut VisualTestContext) -> bool {
    cx.update(|window, cx| {
        harness
            .manager
            .read(cx)
            .workspaces
            .active()
            .payload()
            .read(cx)
            .focused_terminal_is_focused(window, cx)
    })
}

fn sidebar_rename_is_focused(harness: &WorkspacePaneHarness, cx: &mut VisualTestContext) -> bool {
    cx.update(|window, cx| {
        harness
            .manager
            .read(cx)
            .sidebar
            .read(cx)
            .rename_is_focused(window)
    })
}

/// Starts the inline rename of the Workspace the sidebar lists first, which the Workspace
/// is not, so the keyboard sits in an editor outside the Pane.
fn start_sidebar_rename(harness: &WorkspacePaneHarness, cx: &mut VisualTestContext) {
    right_click("workspace-row-2-inactive", cx);
    click("workspace-menu-row-rename", cx);
    assert!(
        sidebar_rename_is_focused(harness, cx),
        "the inline rename should hold the keyboard"
    );
}

/// A reconnection is server news rather than a person's action, so it returns the keyboard only to
/// the Pane that already held it.
#[gpui::test]
fn a_pane_reconnection_should_return_focus_only_to_the_pane_that_held_it(cx: &mut TestAppContext) {
    use crate::terminal::core_session::CorePaneStatus;

    let (harness, cx) = pane_harness(cx);
    let pane = harness.panes.pane(FOCUS_PANE);
    start_sidebar_rename(&harness, cx);

    pane.set(CorePaneStatus::Reconnecting);
    settle_panes(cx);
    pane.reconnect();
    settle_panes(cx);

    assert!(
        sidebar_rename_is_focused(&harness, cx),
        "a reconnection must leave the keyboard in the editor a person is typing in"
    );
    assert!(
        !terminal_is_focused(&harness, cx),
        "a reconnection must not pull focus into the Pane's terminal"
    );

    // The Pane a person left the keyboard in gets it back, so typing returns to the shell.
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    click("workspace-row-1-active", cx);
    assert!(terminal_is_focused(&harness, cx));
    pane.set(CorePaneStatus::Reconnecting);
    settle_panes(cx);
    pane.reconnect();
    settle_panes(cx);

    assert!(
        terminal_is_focused(&harness, cx),
        "the Pane that held the keyboard should keep it once its screens return"
    );
}

/// Another client's takeover replaces the Pane, so the keyboard leaves its terminal for the screen
/// that explains the change, and nothing else loses the keyboard.
#[gpui::test]
fn a_pane_takeover_should_take_focus_only_from_the_pane_that_held_it(cx: &mut TestAppContext) {
    use crate::terminal::core_session::CorePaneStatus;

    let (harness, cx) = pane_harness(cx);
    let pane = harness.panes.pane(FOCUS_PANE);

    pane.set(CorePaneStatus::Takeover);
    settle_panes(cx);

    assert!(
        cx.debug_bounds("pane-takeover-1").is_some(),
        "another client's control should replace the Pane with its screen"
    );
    assert!(
        !terminal_is_focused(&harness, cx),
        "typing must not reach a shell this client no longer controls"
    );

    // Control returns, so the screen hands the keyboard back to the terminal it replaced.
    pane.reconnect();
    settle_panes(cx);
    assert!(
        terminal_is_focused(&harness, cx),
        "the Pane should take the keyboard back from the screen it replaced"
    );

    // The same takeover while a person types in the sidebar leaves that editor alone.
    start_sidebar_rename(&harness, cx);
    pane.set(CorePaneStatus::Takeover);
    settle_panes(cx);

    assert!(
        sidebar_rename_is_focused(&harness, cx),
        "another client's takeover must not pull the keyboard out of the rename editor"
    );
    assert!(
        cx.debug_bounds("pane-takeover-1").is_some(),
        "the screen should still replace the Pane it took over"
    );
}

/// A notice over a screen follows the screen's content in a short Pane, so it never covers the
/// action that recovers the Pane.
#[gpui::test]
fn a_pane_notice_should_never_cover_its_screen_actions(cx: &mut TestAppContext) {
    use crate::machine_connection::CoreError;
    use crate::terminal::core_session::CorePaneStatus;

    let (harness, cx) = pane_harness(cx);
    let pane = harness.panes.pane(FOCUS_PANE);
    pane.set(CorePaneStatus::Restored);
    settle_panes(cx);
    pane.set(CorePaneStatus::Failed(CoreError::Protocol));
    cx.simulate_resize(gpui::size(px(640.0), px(260.0)));
    settle_panes(cx);

    let action = cx
        .debug_bounds("pane-start-shell-1")
        .expect("the restored screen keeps Start New Shell");
    let notice = cx
        .debug_bounds("pane-notice-1")
        .expect("the failure is explained");
    assert!(
        notice.top() >= action.bottom(),
        "the notice follows the screen's actions instead of covering them: {notice:?} over \
         {action:?}"
    );
}

/// A Pane blocked by a Core too old for this SpaceTerm shows the Core's download, then offers
/// Restart Core, which asks the Core for a preview and confirms before anything restarts.
#[gpui::test]
fn a_blocked_pane_follows_the_cores_download_and_restarts_only_after_approval(
    cx: &mut TestAppContext,
) {
    use crate::machine_connection::CoreError;
    use crate::terminal::core_session::CorePaneStatus;
    use crate::updates::machines::{
        MachineAction, MachineLink, MachineUpdate, MachineUpdatesEvent,
    };
    use spaceterm_core::protocol::version::Incompatible;
    use spaceterm_core::update::facts::{
        Operation, PendingVersion, Protocols, UpdateCheck, UpdateFacts, Version,
    };
    use spaceterm_ui::a11y_testing::A11yTree;
    const MACHINE: [u8; 32] = [44; 32];
    const CONFIRM: &str = "modal-action-update-confirm-proceed";
    const CANCEL: &str = "modal-action-update-confirm-cancel";
    let update = |operation: Option<Operation>, pending: Option<PendingVersion>| MachineUpdate {
        detailed: None,
        machine: MACHINE,
        name: "This Mac".into(),
        local: true,
        link: MachineLink::Incompatible(Incompatible::ListenerTooOld),
        facts: Some(UpdateFacts {
            revision: 1,
            platform: spaceterm_core::update::facts::HOST_PLATFORM,
            running: Version::parse("0.11.4").unwrap(),
            pending,
            sessions: 3,
            operation,
            check: UpdateCheck::Never,
            skipped: None,
            last_failure: None,
        }),
        boot: None,
        capabilities: spaceterm_core::protocol::capability::Capabilities::fake(
            &spaceterm_core::protocol::capability::Capability::ALL,
        ),
        push: None,
        bundled: None,
        failed_push: None,
        asked: None,
    };
    let machines = Rc::new(crate::updates::machines::testing::ScriptedMachines::default());
    cx.update(|cx| {
        crate::updates::machines::store::MachineUpdates::install(machines.clone(), cx);
    });
    let (harness, cx) = pane_harness(cx);
    let pane = harness.panes.pane(FOCUS_PANE);
    pane.set(CorePaneStatus::Failed(CoreError::IncompatibleProtocol(
        Incompatible::ListenerTooOld,
    )));
    machines.emit(MachineUpdatesEvent::Machines(vec![update(
        Some(Operation::Installing {
            version: Version::parse("0.14.0").unwrap(),
            received: 1,
            total: 2,
        }),
        None,
    )]));
    settle_panes(cx);
    assert_eq!(
        A11yTree::read(cx).node("SpaceTerm Core Is Too Old")["aria"]["description"],
        "SpaceTerm Core on This Mac is too old for this SpaceTerm. Downloading SpaceTerm Core \
         0.14.0\u{2026}"
    );
    assert!(cx.debug_bounds("pane-blocked-action-1").is_none());

    let pending = PendingVersion {
        version: Version::parse("0.14.0").unwrap(),
        protocols: Protocols::CURRENT,
        breaking: true,
        installed_at: crate::updates::now() - 60,
        overdue_since: None,
        stranded: Vec::new(),
    };
    machines.emit(MachineUpdatesEvent::Changed(Box::new(update(
        None,
        Some(pending.clone()),
    ))));
    settle_panes(cx);
    let click = |selector: &'static str, cx: &mut VisualTestContext| {
        let bounds = cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} was not rendered"));
        cx.simulate_click(bounds.center(), gpui::Modifiers::none());
        settle_panes(cx);
    };
    click("pane-blocked-action-1", cx);
    assert_eq!(machines.asked(), vec![(MACHINE, MachineAction::Restart)]);
    assert!(
        machines.executed().is_empty(),
        "nothing runs before approval"
    );
    click(CANCEL, cx);
    assert!(machines.executed().is_empty(), "Cancel runs nothing");
    click("pane-blocked-action-1", cx);
    click(CONFIRM, cx);
    let executed = machines.executed();
    assert_eq!(executed.len(), 1);
    assert_eq!(
        (executed[0].machine, executed[0].target.clone()),
        (MACHINE, Some(pending.version))
    );
}

/// A Workspace whose Root Tab is split in two beside a second Tab, presented in this window
/// with the scripted server that answers its edits.
struct WorkspaceCloseHarness {
    manager: Entity<WorkspaceManager>,
    edits: Rc<crate::ui::workspaces::testing::ScriptedEdits>,
    panes: Rc<crate::ui::workspaces::testing::ScriptedPanes>,
}

const CLOSE_WORKSPACE: [u8; 32] = [21; 32];
const CLOSE_ROOT_TAB: [u8; 32] = [22; 32];
const CLOSE_ROOT_PANE: [u8; 32] = [23; 32];
const CLOSE_SPLIT_PANE: [u8; 32] = [24; 32];
const CLOSE_SECOND_TAB: [u8; 32] = [25; 32];
const CLOSE_SECOND_PANE: [u8; 32] = [26; 32];
const CLOSE_NEW_PANE: [u8; 32] = [27; 32];
const CLOSE_BOOT: [u8; 32] = [29; 32];
/// Another Workspace of the same server, which this window presents beside the one it closes.
const CLOSE_OTHER_WORKSPACE: [u8; 32] = [41; 32];
const CLOSE_OTHER_TAB: [u8; 32] = [42; 32];
const CLOSE_OTHER_PANE: [u8; 32] = [43; 32];

/// One published Pane and the live Session it presents, if a shell runs.
type WorkspaceClosePane = ([u8; 32], Option<[u8; 32]>);

/// The other Workspace the server publishes, whose one Pane runs no shell.
fn close_other() -> spaceterm_core::hierarchy::Workspace {
    use spaceterm_core::hierarchy::{Pane, Side, Tab, Workspace};

    Workspace {
        id: CLOSE_OTHER_WORKSPACE,
        name: "Other".to_owned(),
        name_version: 0,
        group: None,
        group_version: 0,
        pin_version: 0,
        pinned_directory: None,
        root_tab: CLOSE_OTHER_TAB,
        tabs: vec![Tab {
            worktree: None,
            worktree_membership: spaceterm_core::hierarchy::WorktreeMembership::Following,
            worktree_repository: None,
            id: CLOSE_OTHER_TAB,
            root_pane: CLOSE_OTHER_PANE,
            panes: vec![Pane {
                id: CLOSE_OTHER_PANE,
                source: None,
                side: Side::Right,
                starting_directory: PathBuf::from("/server/work"),
                current_directory: None,
                repository_directory: None,
                presentation: None,
                observers: Default::default(),
                activity: None,
                confirmed_directory: None,
                creator: None,
            }],
        }],
    }
}

/// The published inventory once the closed Workspace is gone, leaving only the other one.
fn close_remaining(revision: u64) -> spaceterm_core::hierarchy::Inventory {
    use spaceterm_core::hierarchy::{CloseInventory, ConfirmedPane, Inventory};

    Inventory {
        repositories: None,
        revision,
        close: Some(CloseInventory {
            controls: Vec::new(),
            boot: CLOSE_BOOT,
            sessions: vec![ConfirmedPane {
                id: CLOSE_OTHER_PANE,
                session: None,
            }],
        }),
        workspaces: vec![close_other()],
    }
}

/// The published inventory: each Tab and its Panes, with every Pane's live Session, beside the
/// other Workspace.
fn close_inventory(
    revision: u64,
    tabs: &[([u8; 32], &[WorkspaceClosePane])],
) -> spaceterm_core::hierarchy::Inventory {
    use spaceterm_core::hierarchy::{
        CloseInventory, ConfirmedPane, Inventory, Pane, Side, Tab, Workspace,
    };

    let pane = |id: [u8; 32], source: Option<[u8; 32]>| Pane {
        id,
        source,
        side: Side::Right,
        starting_directory: PathBuf::from("/server/work"),
        current_directory: None,
        repository_directory: None,
        presentation: None,
        observers: Default::default(),
        activity: None,
        confirmed_directory: None,
        creator: None,
    };
    let workspace_tabs = tabs
        .iter()
        .map(|(tab, panes)| Tab {
            worktree: None,
            worktree_membership: spaceterm_core::hierarchy::WorktreeMembership::Following,
            worktree_repository: None,
            id: *tab,
            root_pane: panes[0].0,
            panes: panes
                .iter()
                .enumerate()
                .map(|(index, (id, _))| pane(*id, (index > 0).then_some(panes[0].0)))
                .collect(),
        })
        .collect::<Vec<_>>();
    Inventory {
        repositories: None,
        revision,
        close: Some(CloseInventory {
            controls: Vec::new(),
            boot: CLOSE_BOOT,
            sessions: tabs
                .iter()
                .flat_map(|(_, panes)| panes.iter())
                .map(|(id, session)| ConfirmedPane {
                    id: *id,
                    session: *session,
                })
                .chain([ConfirmedPane {
                    id: CLOSE_OTHER_PANE,
                    session: None,
                }])
                .collect(),
        }),
        workspaces: vec![
            Workspace {
                id: CLOSE_WORKSPACE,
                name: "Build".to_owned(),
                name_version: 0,
                group: None,
                group_version: 0,
                pin_version: 0,
                pinned_directory: None,
                root_tab: tabs[0].0,
                tabs: workspace_tabs,
            },
            close_other(),
        ],
    }
}

fn close_published() -> spaceterm_core::hierarchy::Inventory {
    close_inventory(
        1,
        &[
            (
                CLOSE_ROOT_TAB,
                &[
                    (CLOSE_ROOT_PANE, Some([31; 32])),
                    (CLOSE_SPLIT_PANE, Some([32; 32])),
                ],
            ),
            (CLOSE_SECOND_TAB, &[(CLOSE_SECOND_PANE, None)]),
        ],
    )
}

/// Opens the Workspace so its Root Pane holds the keyboard, with the server's other
/// Workspace attached beside it.
fn close_harness(cx: &mut TestAppContext) -> (WorkspaceCloseHarness, &mut VisualTestContext) {
    close_harness_recording(TestTerminalSessionRecords::default(), cx)
}

/// [`close_harness`], whose Panes' Terminal Sessions report through `records`.
fn close_harness_recording(
    records: TestTerminalSessionRecords,
    cx: &mut TestAppContext,
) -> (WorkspaceCloseHarness, &mut VisualTestContext) {
    use crate::ui::workspaces::testing::{ScriptedEdits, ScriptedPanes};
    use crate::ui::workspaces::{WorkspaceEditSource, WorkspacePaneSessions};

    let (manager, _records, cx) = serverless_workspace_manager(cx);
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    let edits = Rc::new(ScriptedEdits::new(Some(close_published())));
    let panes = ScriptedPanes::new(WorkspaceTerminalSessionFactory::new_core(Rc::new(
        core_sessions(records),
    )));
    cx.update(|window, cx| {
        manager.update(cx, |manager, cx| {
            manager.present_workspaces(
                WorkspaceEditSource::new(Rc::clone(&edits) as Rc<_>),
                WorkspacePaneSessions::with_opener(
                    Rc::clone(&panes) as Rc<_>,
                    &PaneConstruction::testing(),
                ),
                window,
                cx,
            );
            manager.sync_workspaces(MachineKey::LOCAL, window, cx);
        });
    });
    cx.run_until_parked();
    let harness = WorkspaceCloseHarness {
        manager,
        edits,
        panes,
    };
    // The person attaches the other Workspace, then returns to the one they started in.
    cx.update(|window, cx| {
        harness.manager.update(cx, |manager, cx| {
            manager.attach_detached_workspace(MachineKey::LOCAL, CLOSE_OTHER_WORKSPACE, window, cx);
            manager.activate_workspace(WORKSPACE_ROW, window, cx);
        });
    });
    harness.panes.pane(CLOSE_ROOT_PANE).reconnect();
    harness.panes.pane(CLOSE_OTHER_PANE).reconnect();
    settle_panes(cx);
    focus_active_workspace(&harness.manager, cx);
    (harness, cx)
}

impl WorkspaceCloseHarness {
    /// The server publishes `inventory`, and the window reads it.
    fn publish(&self, inventory: spaceterm_core::hierarchy::Inventory, cx: &mut VisualTestContext) {
        self.edits.set_inventory(inventory);
        self.sync(cx);
    }

    fn sync(&self, cx: &mut VisualTestContext) {
        cx.update(|window, cx| {
            self.manager.update(cx, |manager, cx| {
                manager.sync_workspaces(MachineKey::LOCAL, window, cx)
            });
        });
        redraw(cx);
    }

    fn closes(&self) -> Vec<spaceterm_core::hierarchy::Mutation> {
        self.edits
            .submitted()
            .into_iter()
            .filter(|mutation| {
                matches!(mutation, spaceterm_core::hierarchy::Mutation::Close { .. })
            })
            .collect()
    }

    /// How many rows present the Workspace these tests close, which is 1 or 0.
    fn rows(&self, cx: &mut VisualTestContext) -> usize {
        self.manager.read_with(cx, |manager, _| {
            let other = manager
                .binding
                .local()
                .and_then(|binding| binding.local(CLOSE_OTHER_WORKSPACE));
            manager
                .workspaces
                .iter()
                .filter(|workspace| {
                    manager.has_workspace(workspace.id()) && Some(workspace.id()) != other
                })
                .count()
        })
    }

    /// Stops presenting the other Workspace, so the one these tests close is this window's last.
    fn detach_other(&self, cx: &mut VisualTestContext) {
        cx.update(|window, cx| {
            self.manager.update(cx, |manager, cx| {
                let other = manager
                    .binding
                    .local()
                    .and_then(|binding| binding.local(CLOSE_OTHER_WORKSPACE))
                    .expect("the other Workspace is presented");
                manager.detach_workspace(other, window, cx);
                manager.activate_workspace(WORKSPACE_ROW, window, cx);
            });
        });
        settle_panes(cx);
    }
}

/// The largest part of the hierarchy a shared close removes, as the server reports it.
#[derive(Clone, Copy)]
enum WorkspaceCloseRemoves {
    Pane,
    Tab,
    Workspace,
}

fn close_mutation(
    target: spaceterm_core::hierarchy::CloseTarget,
    panes: &[WorkspaceClosePane],
    removes: WorkspaceCloseRemoves,
) -> spaceterm_core::hierarchy::Mutation {
    use spaceterm_core::hierarchy::{CloseConfirmation, ConfirmedPane, Mutation};

    Mutation::Close {
        target,
        confirmation: CloseConfirmation {
            own_controls: None,
            boot: CLOSE_BOOT,
            panes: panes
                .iter()
                .map(|(id, session)| ConfirmedPane {
                    id: *id,
                    session: *session,
                })
                .collect(),
            removes_tab: !matches!(removes, WorkspaceCloseRemoves::Pane),
            removes_workspace: matches!(removes, WorkspaceCloseRemoves::Workspace),
        },
    }
}

/// Kill Workspace on a Workspace asks its server. Its confirmation starts on
/// Cancel, and confirming asks the server to end every Pane and Session it showed; the Workspace
/// leaves this window immediately while its server decides the exact operation.
#[gpui::test]
fn kill_workspace_should_confirm_then_end_exactly_what_it_showed_for_every_client(
    cx: &mut TestAppContext,
) {
    use spaceterm_core::hierarchy::{CloseTarget as MachineCloseTarget, Outcome};

    let (harness, cx) = close_harness(cx);
    right_click("workspace-row-1-active", cx);
    click("workspace-menu-row-close", cx);
    redraw(cx);

    assert!(
        cx.debug_bounds("modal-action-close-cancel-keyboard-focus")
            .is_some(),
        "a destructive confirmation should start on Cancel"
    );
    assert!(
        harness.closes().is_empty(),
        "nothing ends before confirmation"
    );
    assert_eq!(harness.rows(cx), 1);

    click("modal-action-close-confirm", cx);
    redraw(cx);
    assert_eq!(
        harness.closes(),
        vec![close_mutation(
            MachineCloseTarget::KillWorkspace {
                workspace: CLOSE_WORKSPACE,
            },
            &[
                (CLOSE_ROOT_PANE, Some([31; 32])),
                (CLOSE_SPLIT_PANE, Some([32; 32])),
                (CLOSE_SECOND_PANE, None),
            ],
            WorkspaceCloseRemoves::Workspace,
        )]
    );
    assert_eq!(
        harness.rows(cx),
        0,
        "the approved Workspace close hides it before the server answers"
    );
    harness.manager.read_with(cx, |manager, _| {
        assert_eq!(
            manager.binding.local().unwrap().latest_inventory(),
            Some(&close_published()),
            "hiding the Workspace changes no authoritative membership or Session facts"
        );
        assert_eq!(manager.workspaces.len(), 1);
    });
    assert!(close_terminal_is_focused(&harness, cx));

    harness.edits.answer(Outcome::Accepted {
        target: CLOSE_WORKSPACE,
    });
    harness.publish(close_remaining(2), cx);
    assert_eq!(harness.rows(cx), 0);
    assert!(
        harness
            .manager
            .read_with(cx, |manager, _| manager.workspaces.len())
            == 1,
        "this window keeps its own Workspace"
    );
    assert!(
        close_terminal_is_focused(&harness, cx),
        "the Workspace that takes its place takes the keyboard, as a local close does"
    );
}

/// Control-Command-W runs the kill_workspace Command, which opens Kill Workspace on a
/// Workspace rather than Close Pane.
#[gpui::test]
fn control_command_w_should_open_kill_workspace(cx: &mut TestAppContext) {
    let (harness, cx) = close_harness(cx);

    cx.simulate_keystrokes("ctrl-cmd-w");
    redraw(cx);

    assert!(cx.debug_bounds("modal-action-close-confirm").is_some());
    assert!(matches!(
        harness.manager.read_with(cx, |manager, _| manager
            .close_confirmation
            .pending()
            .map(|pending| pending.target)),
        Some(CloseTarget::KillWorkspace(_))
    ));
    click("modal-action-close-cancel", cx);
    redraw(cx);
    assert!(harness.closes().is_empty(), "Cancel ends nothing");
    assert_eq!(harness.rows(cx), 1);
}

/// Closing a Tab ends Panes another client controls without taking them over first.
#[gpui::test]
fn tab_close_should_end_panes_another_client_controls_without_taking_over(cx: &mut TestAppContext) {
    use crate::terminal::core_session::CorePaneStatus;
    use spaceterm_core::hierarchy::CloseTarget as MachineCloseTarget;

    let (harness, cx) = close_harness(cx);
    harness
        .panes
        .pane(CLOSE_ROOT_PANE)
        .set(CorePaneStatus::Takeover);
    settle_panes(cx);

    cx.dispatch_action(crate::ui::CloseTab);
    redraw(cx);
    click("modal-action-close-confirm", cx);
    redraw(cx);

    assert_eq!(
        harness.closes(),
        vec![close_mutation(
            MachineCloseTarget::Tab {
                workspace: CLOSE_WORKSPACE,
                tab: CLOSE_ROOT_TAB,
            },
            &[
                (CLOSE_ROOT_PANE, Some([31; 32])),
                (CLOSE_SPLIT_PANE, Some([32; 32])),
            ],
            WorkspaceCloseRemoves::Tab,
        )]
    );
    assert_eq!(
        harness.panes.pane(CLOSE_ROOT_PANE).take_overs(),
        0,
        "closing needs no control of the Pane"
    );
}

/// Another client's change while the confirmation is open withdraws it, ends nothing, and Review
/// opens a fresh confirmation of what the server holds now.
#[gpui::test]
fn close_made_stale_by_another_client_should_end_nothing_until_reviewed_again(
    cx: &mut TestAppContext,
) {
    use spaceterm_core::hierarchy::CloseTarget as MachineCloseTarget;

    let (harness, cx) = close_harness(cx);
    cx.dispatch_action(crate::ui::CloseTab);
    redraw(cx);
    assert!(cx.debug_bounds("modal-action-close-confirm").is_some());

    // Another client splits the Tab while this confirmation is open.
    let grown = [
        (CLOSE_ROOT_PANE, Some([31; 32])),
        (CLOSE_SPLIT_PANE, Some([32; 32])),
        (CLOSE_NEW_PANE, None),
    ];
    harness.publish(
        close_inventory(
            2,
            &[
                (CLOSE_ROOT_TAB, &grown),
                (CLOSE_SECOND_TAB, &[(CLOSE_SECOND_PANE, None)]),
            ],
        ),
        cx,
    );

    assert!(
        cx.debug_bounds("modal-action-close-confirm").is_none(),
        "the stale confirmation is withdrawn"
    );
    assert!(cx.debug_bounds("modal-action-close-review").is_some());
    assert!(harness.closes().is_empty(), "a stale approval ends nothing");

    click("modal-action-close-review", cx);
    redraw(cx);
    click("modal-action-close-confirm", cx);
    redraw(cx);
    assert_eq!(
        harness.closes(),
        vec![close_mutation(
            MachineCloseTarget::Tab {
                workspace: CLOSE_WORKSPACE,
                tab: CLOSE_ROOT_TAB,
            },
            &grown,
            WorkspaceCloseRemoves::Tab,
        )],
        "the fresh review approves the Pane the other client added"
    );
}

/// Another client closes the sibling Tab while Close Tab is open. The Tab's Panes and Sessions
/// stay the same, but closing it now removes the Workspace, so the confirmation is withdrawn and
/// only a fresh review that says so can approve it.
#[gpui::test]
fn tab_close_made_final_by_a_sibling_close_should_end_nothing_until_reviewed_again(
    cx: &mut TestAppContext,
) {
    use spaceterm_core::hierarchy::CloseTarget as MachineCloseTarget;

    let (harness, cx) = close_harness(cx);
    cx.dispatch_action(crate::ui::CloseTab);
    redraw(cx);
    assert!(cx.debug_bounds("modal-action-close-confirm").is_some());

    let root = [
        (CLOSE_ROOT_PANE, Some([31; 32])),
        (CLOSE_SPLIT_PANE, Some([32; 32])),
    ];
    harness.publish(close_inventory(2, &[(CLOSE_ROOT_TAB, &root)]), cx);

    assert!(
        cx.debug_bounds("modal-action-close-confirm").is_none(),
        "a confirmation that never said the Workspace is removed is withdrawn"
    );
    assert!(harness.closes().is_empty(), "a stale approval ends nothing");

    click("modal-action-close-review", cx);
    redraw(cx);
    click("modal-action-close-confirm", cx);
    redraw(cx);
    assert_eq!(
        harness.closes(),
        vec![close_mutation(
            MachineCloseTarget::Tab {
                workspace: CLOSE_WORKSPACE,
                tab: CLOSE_ROOT_TAB,
            },
            &root,
            WorkspaceCloseRemoves::Workspace,
        )],
        "the fresh review approves the Workspace's removal"
    );
}

/// The server refuses an approval that went stale before it arrived. Nothing ends, nothing asks
/// again on its own, and Review stays a person's choice.
#[gpui::test]
fn close_stale_answer_should_offer_review_without_retrying(cx: &mut TestAppContext) {
    use spaceterm_core::hierarchy::Outcome;

    let (harness, cx) = close_harness(cx);
    cx.dispatch_action(crate::ui::CloseTab);
    redraw(cx);
    click("modal-action-close-confirm", cx);
    redraw(cx);
    assert_eq!(harness.closes().len(), 1);

    harness.edits.answer(Outcome::StaleConfirmation);
    harness.sync(cx);

    assert!(cx.debug_bounds("modal-action-close-review").is_some());
    assert_eq!(
        harness.closes().len(),
        1,
        "a stale approval is never retried"
    );
    assert_eq!(harness.rows(cx), 1);
    click("modal-action-close-dismiss", cx);
    redraw(cx);
    assert_eq!(harness.closes().len(), 1);
}

/// A Tab another client closes while this confirmation is open is gone, so the confirmation says
/// so instead of asking for anything.
#[gpui::test]
fn close_of_a_target_another_client_closed_should_be_withdrawn(cx: &mut TestAppContext) {
    let (harness, cx) = close_harness(cx);
    cx.dispatch_action(crate::ui::CloseTab);
    redraw(cx);

    harness.publish(
        close_inventory(2, &[(CLOSE_SECOND_TAB, &[(CLOSE_SECOND_PANE, None)])]),
        cx,
    );

    assert!(cx.debug_bounds("modal-action-close-confirm").is_none());
    assert!(cx.debug_bounds("modal-action-close-review").is_none());
    assert!(cx.debug_bounds("modal-action-close-dismiss").is_some());
    assert!(harness.closes().is_empty());
}

/// An offline client offers no shared close and keeps nothing for later.
#[gpui::test]
fn close_offline_should_close_nothing_and_say_why(cx: &mut TestAppContext) {
    let (harness, cx) = close_harness(cx);
    harness.edits.set_connected(false);
    harness.sync(cx);

    cx.dispatch_action(crate::ui::ClosePane);
    redraw(cx);

    assert!(cx.debug_bounds("modal-action-close-confirm").is_none());
    assert!(
        cx.debug_bounds("modal-action-workspace-unavailable-ok")
            .is_some()
    );
    harness.edits.set_connected(true);
    harness.sync(cx);
    assert!(
        harness.closes().is_empty(),
        "nothing was queued while offline"
    );
}

/// Close Pane on a split Pane closes that Pane only, after confirmation.
#[gpui::test]
fn pane_close_should_ask_the_core_for_that_pane_only(cx: &mut TestAppContext) {
    use spaceterm_core::hierarchy::CloseTarget as MachineCloseTarget;

    let (harness, cx) = close_harness(cx);
    cx.dispatch_action(crate::ui::ClosePane);
    redraw(cx);
    click("modal-action-close-confirm", cx);
    redraw(cx);

    assert_eq!(
        harness.closes(),
        vec![close_mutation(
            MachineCloseTarget::Pane {
                workspace: CLOSE_WORKSPACE,
                tab: CLOSE_ROOT_TAB,
                pane: CLOSE_ROOT_PANE,
            },
            &[(CLOSE_ROOT_PANE, Some([31; 32]))],
            WorkspaceCloseRemoves::Pane,
        )]
    );
}

/// Close in a retained Pane's caption reviews the close without asking the server for that Pane,
/// so neither Cancel nor the approval starts its shell first. The Pane still takes the keyboard,
/// and Cancel returns it there.
#[gpui::test]
fn caption_close_should_confirm_a_retained_pane_without_starting_it(cx: &mut TestAppContext) {
    use spaceterm_core::hierarchy::CloseTarget as MachineCloseTarget;

    let (harness, cx) = close_harness(cx);
    // After a server restart the split Pane is retained without a shell.
    let retained = [(CLOSE_ROOT_PANE, Some([31; 32])), (CLOSE_SPLIT_PANE, None)];
    harness.publish(
        close_inventory(
            2,
            &[
                (CLOSE_ROOT_TAB, &retained),
                (CLOSE_SECOND_TAB, &[(CLOSE_SECOND_PANE, None)]),
            ],
        ),
        cx,
    );
    let split = harness.panes.pane(CLOSE_SPLIT_PANE);
    assert_eq!(split.selections(), 0);
    let close_split = |cx: &mut VisualTestContext| {
        // The unfocused Pane reveals its controls under the pointer before they take a click.
        let pane = cx.debug_bounds("pane-surface-2").unwrap();
        cx.simulate_mouse_move(pane.center(), None, Modifiers::none());
        crate::ui::settle_hover(cx);
        click("pane-close-2", cx);
        redraw(cx);
    };

    close_split(cx);
    assert!(
        cx.debug_bounds("modal-action-close-cancel-keyboard-focus")
            .is_some()
    );
    assert_eq!(
        split.selections(),
        0,
        "reviewing a close must not start the retained shell"
    );

    click("modal-action-close-cancel", cx);
    redraw(cx);
    assert!(cx.debug_bounds("modal-action-close-confirm").is_none());
    assert!(harness.closes().is_empty(), "Cancel ends nothing");
    assert_eq!(split.selections(), 0, "Cancel leaves no shell started");
    assert!(
        close_terminal_is_focused(&harness, cx),
        "the keyboard returns to the Pane"
    );

    close_split(cx);
    click("modal-action-close-confirm", cx);
    redraw(cx);
    assert_eq!(
        harness.closes(),
        vec![close_mutation(
            MachineCloseTarget::Pane {
                workspace: CLOSE_WORKSPACE,
                tab: CLOSE_ROOT_TAB,
                pane: CLOSE_SPLIT_PANE,
            },
            &[(CLOSE_SPLIT_PANE, None)],
            WorkspaceCloseRemoves::Pane,
        )],
        "the approval ends the Pane as it was reviewed"
    );
    assert_eq!(split.selections(), 0);
}

fn close_terminal_is_focused(harness: &WorkspaceCloseHarness, cx: &mut VisualTestContext) -> bool {
    cx.update(|window, cx| {
        harness
            .manager
            .read(cx)
            .workspaces
            .active()
            .payload()
            .read(cx)
            .focused_terminal_is_focused(window, cx)
    })
}

fn close_counts(harness: &WorkspaceCloseHarness, cx: &mut VisualTestContext) -> (usize, usize) {
    harness.manager.read_with(cx, |manager, cx| {
        manager
            .workspaces
            .active()
            .payload()
            .read(cx)
            .aggregate_counts(cx)
    })
}

/// The Close Pane Shortcut opens the shared confirmation on Cancel, and Escape cancels it,
/// ending nothing and returning the keyboard to the Pane.
#[gpui::test]
fn close_pane_shortcut_should_confirm_and_escape_should_cancel(cx: &mut TestAppContext) {
    let (harness, cx) = close_harness(cx);
    assert!(close_terminal_is_focused(&harness, cx));

    cx.simulate_keystrokes("cmd-w");
    redraw(cx);
    assert!(
        cx.debug_bounds("modal-action-close-cancel-keyboard-focus")
            .is_some()
    );

    cx.simulate_keystrokes("escape");
    redraw(cx);
    assert!(cx.debug_bounds("modal-action-close-confirm").is_none());
    assert!(harness.closes().is_empty(), "Escape ends nothing");
    assert_eq!(close_counts(&harness, cx), (2, 3));
    assert!(
        close_terminal_is_focused(&harness, cx),
        "the keyboard returns to the Pane"
    );
}

/// The published inventory in which this client controls the Root Pane's live Session.
fn close_published_controlling_root() -> (
    spaceterm_core::hierarchy::Inventory,
    spaceterm_core::hierarchy::ConfirmedControl,
) {
    let mut inventory = close_published();
    let control = spaceterm_core::hierarchy::ConfirmedControl {
        pane: CLOSE_ROOT_PANE,
        session: Some([31; 32]),
        owner: [1; 32],
        epoch: 7,
    };
    inventory.close.as_mut().unwrap().controls = vec![control.clone()];
    (inventory, control)
}

/// A fresh shell has a Terminal Session and no prompt yet. Nothing verifies a running command in
/// it, so Close Pane ends it without asking.
#[gpui::test]
fn close_pane_should_end_an_own_idle_session_without_asking(cx: &mut TestAppContext) {
    let records = TestTerminalSessionRecords::default();
    let (harness, cx) = close_harness_recording(records.clone(), cx);
    let (inventory, control) = close_published_controlling_root();
    harness.publish(inventory, cx);
    settle_panes(cx);
    assert!(close_terminal_is_focused(&harness, cx));

    cx.simulate_keystrokes("cmd-w");
    redraw(cx);
    assert!(cx.debug_bounds("modal-action-close-confirm").is_none());
    assert!(matches!(harness.closes().as_slice(),
        [spaceterm_core::hierarchy::Mutation::Close { confirmation, .. }]
            if confirmation.own_controls.as_deref() == Some(&[control][..])
    ));
}

/// SpaceTerm Core says a program other than the shell owns the Session's foreground, so Close
/// Pane asks first.
#[gpui::test]
fn close_pane_should_ask_when_core_verifies_a_running_command(cx: &mut TestAppContext) {
    let records = TestTerminalSessionRecords::default();
    let (harness, cx) = close_harness_recording(records.clone(), cx);
    let (inventory, _) = close_published_controlling_root();
    harness.publish(inventory, cx);
    records.set_foreground_job(Some(true));
    settle_panes(cx);

    cx.simulate_keystrokes("cmd-w");
    redraw(cx);
    assert!(cx.debug_bounds("modal-action-close-confirm").is_some());
    assert!(harness.closes().is_empty());
}

/// A shell that is starting says nothing of what it is doing in its Tab and its Pane Caption,
/// for as long as it starts. Neither says Terminal first and then its real name.
#[gpui::test]
fn a_starting_shell_waits_for_its_name_in_its_tab_and_caption(cx: &mut TestAppContext) {
    let (harness, cx) = close_harness(cx);
    let (tab, pane) = harness.manager.read_with(cx, |manager, cx| {
        manager
            .active_tab_manager()
            .expect("an active Workspace")
            .read(cx)
            .active_terminal_identity(cx)
    });
    let tab_activity: &'static str = format!("tab-activity-{}", tab.get()).leak();
    let caption_label: &'static str = format!("pane-caption-label-{}", pane.get()).leak();
    let caption_name: &'static str = format!("pane-caption-name-{}", pane.get()).leak();
    // The Tab and the Pane Caption say where the shell starts, and no activity.
    let waiting = |cx: &mut VisualTestContext| {
        cx.debug_bounds(tab_activity).is_none()
            && cx.debug_bounds(caption_label).is_none()
            && cx.debug_bounds(caption_name).is_some()
    };
    harness.panes.pane(CLOSE_ROOT_PANE).start_shell();
    settle_panes(cx);
    assert!(waiting(cx));

    // A slow start never falls back to Terminal while it is still starting.
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(2));
    settle_panes(cx);
    assert!(waiting(cx));

    // The shell attached with a blank first screen and no name yet. Both keep waiting.
    harness.panes.pane(CLOSE_ROOT_PANE).reconnect();
    settle_panes(cx);
    assert!(waiting(cx), "a blank first screen is no name");
    spaceterm_ui::a11y_testing::A11yTree::read(cx).node("Pane Caption, work");
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(2));
    settle_panes(cx);
    assert!(
        cx.debug_bounds(tab_activity).is_some(),
        "a started shell that never names itself says Terminal once its wait ends"
    );
    spaceterm_ui::a11y_testing::A11yTree::read(cx).node("Pane Caption, Terminal");
}

/// A starting shell's Tab and Pane Caption say where the shell starts at once, before the shell
/// reports anything. What the shell is doing still waits for the shell to name itself.
#[gpui::test]
fn a_starting_shell_shows_its_starting_directory_in_its_tab_and_caption(cx: &mut TestAppContext) {
    let (harness, cx) = close_harness(cx);
    let (tab, pane) = harness.manager.read_with(cx, |manager, cx| {
        manager
            .active_tab_manager()
            .expect("an active Workspace")
            .read(cx)
            .active_terminal_identity(cx)
    });
    let tab_view = harness.manager.read_with(cx, |manager, cx| {
        manager
            .active_tab_manager()
            .expect("an active Workspace")
            .read(cx)
            .active_tab_view()
    });
    let of_tab = |part: &str| -> &'static str { format!("tab-{part}-{}", tab.get()).leak() };
    let of_caption =
        |part: &str| -> &'static str { format!("pane-caption-{part}-{}", pane.get()).leak() };

    // The published Pane starts in `/server/work`.
    harness.panes.pane(CLOSE_ROOT_PANE).start_shell();
    settle_panes(cx);

    assert_eq!(
        tab_view.read_with(cx, |view, _| view.tab_title()).as_ref(),
        "work",
        "the Tab says the Starting Directory's folder alone"
    );
    assert!(cx.debug_bounds(of_tab("place")).is_some());
    assert!(
        cx.debug_bounds(of_tab("activity")).is_none()
            && cx.debug_bounds(of_tab("name-pending")).is_none(),
        "the Tab shows its place and no activity yet"
    );
    spaceterm_ui::a11y_testing::A11yTree::read(cx).node("Pane Caption, work");
    assert!(
        cx.debug_bounds(of_caption("name-pending")).is_none(),
        "the Pane Caption shows the Starting Directory"
    );
    assert!(
        cx.debug_bounds(of_caption("label")).is_none(),
        "the Pane Caption says no activity before the shell names itself"
    );
}

/// A starting shell whose Pane the inventory places nowhere shows no words in its Tab and its
/// Pane Caption until its wait ends, rather than saying Terminal first.
#[gpui::test]
fn a_starting_shell_with_no_known_directory_shows_no_words_while_it_starts(
    cx: &mut TestAppContext,
) {
    let (harness, cx) = close_harness(cx);
    let (tab, pane) = harness.manager.read_with(cx, |manager, cx| {
        manager
            .active_tab_manager()
            .expect("an active Workspace")
            .read(cx)
            .active_terminal_identity(cx)
    });
    let tab_pending: &'static str = format!("tab-name-pending-{}", tab.get()).leak();
    let caption_pending: &'static str = format!("pane-caption-name-pending-{}", pane.get()).leak();
    let mut inventory = close_published();
    inventory.revision = 2;
    inventory.workspaces[0].tabs[0].panes[0].starting_directory = PathBuf::new();
    harness.publish(inventory, cx);

    harness.panes.pane(CLOSE_ROOT_PANE).start_shell();
    settle_panes(cx);

    assert!(
        cx.debug_bounds(tab_pending).is_some() && cx.debug_bounds(caption_pending).is_some(),
        "neither the Tab nor the Pane Caption has words to show"
    );
    spaceterm_ui::a11y_testing::A11yTree::read(cx).node("Pane Caption, Starting shell");
}

/// A starting shell's place is abbreviated against its Machine's home at once, which another
/// Pane's published Terminal Metadata already names, so it never shows whole and then as `~`.
#[gpui::test]
fn a_starting_shell_in_the_home_directory_says_the_home_abbreviation(cx: &mut TestAppContext) {
    use spaceterm_core::pane::metadata;
    let (harness, cx) = close_harness(cx);
    let tab_view = harness.manager.read_with(cx, |manager, cx| {
        manager
            .active_tab_manager()
            .expect("an active Workspace")
            .read(cx)
            .active_tab_view()
    });
    let mut inventory = close_published();
    inventory.revision = 2;
    // A Pane of another Tab has published Terminal Metadata, which names the Machine's home.
    let published = &mut inventory.workspaces[0].tabs[1].panes[0];
    assert_eq!(published.id, CLOSE_SECOND_PANE);
    published.presentation = Some(Box::new(metadata::Snapshot {
        revision: 1,
        shell_name: "zsh".into(),
        title: "zsh".into(),
        title_provenance: metadata::TitleProvenance::Fallback,
        directory: "/server/work".into(),
        directory_provenance: metadata::DirectoryProvenance::Initial,
        user: None,
        host: None,
        home: Some("/server/work".into()),
        freshness: metadata::Freshness::Live,
        finished_commands: 0,
        prompt_zone: metadata::PromptZone::Unknown,
        command: None,
        title_activity: false,
        title_glyph: metadata::TitleGlyph::Reported,
        progress: metadata::Progress::None,
    }));
    harness.publish(inventory, cx);

    harness.panes.pane(CLOSE_ROOT_PANE).start_shell();
    settle_panes(cx);

    assert_eq!(
        tab_view.read_with(cx, |view, _| view.tab_title()).as_ref(),
        "zsh \u{b7} ~"
    );
    spaceterm_ui::a11y_testing::A11yTree::read(cx).node("Pane Caption, ~");
}

/// A starting shell's Pane Caption names its Machine at once, from what another Pane of that
/// Machine published, so the starting path never moves aside for it a moment later.
#[gpui::test]
fn a_starting_shells_caption_names_its_machine_at_once(cx: &mut TestAppContext) {
    use spaceterm_core::pane::metadata;
    let (harness, cx) = close_harness(cx);
    let (_, pane) = harness.manager.read_with(cx, |manager, cx| {
        manager
            .active_tab_manager()
            .expect("an active Workspace")
            .read(cx)
            .active_terminal_identity(cx)
    });
    let shows = |cx: &mut VisualTestContext, part: &str| {
        cx.debug_bounds(format!("pane-caption-{part}-{}", pane.get()).leak())
            .is_some()
    };
    assert!(
        !shows(cx, "host") && !shows(cx, "account"),
        "the Pane has published no Machine of its own"
    );
    let mut inventory = close_published();
    inventory.revision = 2;
    inventory.workspaces[0].tabs[1].panes[0].presentation = Some(Box::new(metadata::Snapshot {
        revision: 1,
        shell_name: "zsh".into(),
        title: "zsh".into(),
        title_provenance: metadata::TitleProvenance::Fallback,
        directory: "/server/work".into(),
        directory_provenance: metadata::DirectoryProvenance::Initial,
        user: Some("alex".into()),
        host: Some("studio.local".into()),
        home: Some("/server".into()),
        freshness: metadata::Freshness::Live,
        finished_commands: 0,
        prompt_zone: metadata::PromptZone::Unknown,
        command: None,
        title_activity: false,
        title_glyph: metadata::TitleGlyph::Reported,
        progress: metadata::Progress::None,
    }));
    harness.publish(inventory, cx);

    harness.panes.pane(CLOSE_ROOT_PANE).start_shell();
    settle_panes(cx);

    assert!(
        shows(cx, "host") && shows(cx, "account") && shows(cx, "origin-separator"),
        "the starting Pane Caption names its Machine before its shell reports anything"
    );
    spaceterm_ui::a11y_testing::A11yTree::read(cx).node("Pane Caption, work");
}

/// A starting shell's Tab and Pane Caption say its whole name at once: the shell another Pane
/// of its Machine published, and where it starts. The shell name is drawn quietly until the
/// shell reports.
#[gpui::test]
fn a_starting_shell_says_the_shell_its_machine_starts(cx: &mut TestAppContext) {
    use spaceterm_core::pane::metadata;
    let (harness, cx) = close_harness(cx);
    let (tab, pane) = harness.manager.read_with(cx, |manager, cx| {
        manager
            .active_tab_manager()
            .expect("an active Workspace")
            .read(cx)
            .active_terminal_identity(cx)
    });
    let tab_view = harness.manager.read_with(cx, |manager, cx| {
        manager
            .active_tab_manager()
            .expect("an active Workspace")
            .read(cx)
            .active_tab_view()
    });
    let mut inventory = close_published();
    inventory.revision = 2;
    inventory.workspaces[0].tabs[1].panes[0].presentation = Some(Box::new(metadata::Snapshot {
        revision: 1,
        shell_name: "fish".into(),
        title: "fish".into(),
        title_provenance: metadata::TitleProvenance::Fallback,
        directory: "/server/work".into(),
        directory_provenance: metadata::DirectoryProvenance::Initial,
        user: None,
        host: None,
        home: None,
        freshness: metadata::Freshness::Live,
        finished_commands: 0,
        prompt_zone: metadata::PromptZone::Unknown,
        command: None,
        title_activity: false,
        title_glyph: metadata::TitleGlyph::Reported,
        progress: metadata::Progress::None,
    }));
    harness.publish(inventory, cx);

    harness.panes.pane(CLOSE_ROOT_PANE).start_shell();
    settle_panes(cx);

    let shows =
        |cx: &mut VisualTestContext, selector: String| cx.debug_bounds(selector.leak()).is_some();
    assert_eq!(
        tab_view.read_with(cx, |view, _| view.tab_title()).as_ref(),
        "fish \u{b7} work"
    );
    assert!(
        tab_view.read_with(cx, |view, _| view.tab_identity().pending),
        "the shell name is a prediction until the shell reports"
    );
    assert!(shows(cx, format!("tab-activity-predicted-{}", tab.get())));
    assert!(
        shows(cx, format!("pane-caption-label-{}", pane.get()))
            && shows(cx, format!("pane-caption-label-predicted-{}", pane.get())),
        "the Pane Caption says the predicted shell name quietly"
    );
}

/// A Starting Directory is written without the invisible characters Terminal Metadata never
/// carries, so its folder reads the same before and after the shell reports it.
#[gpui::test]
fn a_starting_shells_place_drops_invisible_characters(cx: &mut TestAppContext) {
    let (harness, cx) = close_harness(cx);
    let tab_view = harness.manager.read_with(cx, |manager, cx| {
        manager
            .active_tab_manager()
            .expect("an active Workspace")
            .read(cx)
            .active_tab_view()
    });
    let mut inventory = close_published();
    inventory.revision = 2;
    // U+202E reverses the text that follows it.
    inventory.workspaces[0].tabs[0].panes[0].starting_directory =
        PathBuf::from("/server/wo\u{202e}rk");
    harness.publish(inventory, cx);

    harness.panes.pane(CLOSE_ROOT_PANE).start_shell();
    settle_panes(cx);

    assert_eq!(
        tab_view.read_with(cx, |view, _| view.tab_title()).as_ref(),
        "work"
    );
}

/// A Starting Directory too long to present whole still names its own folder in the Tab and
/// the Pane Caption. The parent path is what gets shortened.
#[gpui::test]
fn a_starting_shell_in_a_long_directory_shows_that_directorys_folder(cx: &mut TestAppContext) {
    let (harness, cx) = close_harness(cx);
    let tab_view = harness.manager.read_with(cx, |manager, cx| {
        manager
            .active_tab_manager()
            .expect("an active Workspace")
            .read(cx)
            .active_tab_view()
    });
    // Thirty ten-character folders put the last folder past the 256 characters a caption shows.
    let mut directory = PathBuf::from("/");
    for _ in 0..30 {
        directory.push("abcdefghij");
    }
    directory.push("last-folder");
    let mut inventory = close_published();
    inventory.revision = 2;
    inventory.workspaces[0].tabs[0].panes[0].starting_directory = directory;
    harness.publish(inventory, cx);

    harness.panes.pane(CLOSE_ROOT_PANE).start_shell();
    settle_panes(cx);

    assert_eq!(
        tab_view.read_with(cx, |view, _| view.tab_title()).as_ref(),
        "last-folder"
    );
    spaceterm_ui::a11y_testing::A11yTree::read(cx).node("Pane Caption, last-folder");
}

/// A shell whose Connecting state the view never read, because it attached in one reading,
/// still waits for its name from the Session's own startup evidence, however long its startup
/// takes, and resolves only once the Session leaves startup.
#[gpui::test]
fn a_shell_that_attached_in_one_reading_still_waits_for_its_name(cx: &mut TestAppContext) {
    let (harness, cx) = close_harness(cx);
    let (tab, pane) = harness.manager.read_with(cx, |manager, cx| {
        manager
            .active_tab_manager()
            .expect("an active Workspace")
            .read(cx)
            .active_terminal_identity(cx)
    });
    let tab_activity: &'static str = format!("tab-activity-{}", tab.get()).leak();
    let caption_label: &'static str = format!("pane-caption-label-{}", pane.get()).leak();
    // The Tab and the Pane Caption say where the shell starts, and no activity.
    let waiting = |cx: &mut VisualTestContext| {
        cx.debug_bounds(tab_activity).is_none() && cx.debug_bounds(caption_label).is_none()
    };
    harness.panes.pane(CLOSE_ROOT_PANE).attach_quietly();
    settle_panes(cx);
    assert!(waiting(cx));
    spaceterm_ui::a11y_testing::A11yTree::read(cx).node("Pane Caption, work");
    // A startup longer than the name wait still waits.
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(6));
    settle_panes(cx);
    assert!(waiting(cx));

    harness.panes.pane(CLOSE_ROOT_PANE).end_startup();
    settle_panes(cx);
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(2));
    settle_panes(cx);
    assert!(
        cx.debug_bounds(tab_activity).is_some(),
        "a shell past startup that never named itself says Terminal once its wait ends"
    );
    spaceterm_ui::a11y_testing::A11yTree::read(cx).node("Pane Caption, Terminal");
}

/// An approved Tab close hides its exact membership and focuses the surviving Tab immediately.
/// The final Tab's close hides the Workspace while the server decides the operation.
#[gpui::test]
fn tab_closes_should_reconcile_through_publication_down_to_the_final_tab(cx: &mut TestAppContext) {
    use spaceterm_core::hierarchy::{CloseTarget as MachineCloseTarget, Outcome};

    let (harness, cx) = close_harness(cx);
    harness.panes.pane(CLOSE_SECOND_PANE).reconnect();
    settle_panes(cx);
    cx.dispatch_action(crate::ui::CloseTab);
    redraw(cx);
    assert_eq!(close_counts(&harness, cx), (2, 3));
    assert!(harness.closes().is_empty());
    click("modal-action-close-confirm", cx);
    redraw(cx);
    assert_eq!(
        harness.closes(),
        [close_mutation(
            MachineCloseTarget::Tab {
                workspace: CLOSE_WORKSPACE,
                tab: CLOSE_ROOT_TAB,
            },
            &[
                (CLOSE_ROOT_PANE, Some([31; 32])),
                (CLOSE_SPLIT_PANE, Some([32; 32])),
            ],
            WorkspaceCloseRemoves::Tab,
        )]
    );
    assert_eq!(
        close_counts(&harness, cx),
        (1, 1),
        "the approved Tab close hides its Panes before the server answers"
    );
    harness.manager.read_with(cx, |manager, _| {
        assert_eq!(
            manager.binding.local().unwrap().latest_inventory(),
            Some(&close_published())
        );
    });
    assert!(close_terminal_is_focused(&harness, cx));

    harness.edits.answer(Outcome::Accepted {
        target: CLOSE_ROOT_TAB,
    });
    harness.publish(
        close_inventory(2, &[(CLOSE_SECOND_TAB, &[(CLOSE_SECOND_PANE, None)])]),
        cx,
    );
    assert_eq!(close_counts(&harness, cx), (1, 1));
    assert_eq!(harness.rows(cx), 1);
    redraw(cx);
    assert!(
        close_terminal_is_focused(&harness, cx),
        "the surviving Tab's Pane takes the keyboard after this client's own close"
    );

    // The final Tab's close is its Workspace's removal.
    cx.dispatch_action(crate::ui::CloseTab);
    redraw(cx);
    click("modal-action-close-confirm", cx);
    redraw(cx);
    assert_eq!(
        harness.closes().last(),
        Some(&close_mutation(
            MachineCloseTarget::Tab {
                workspace: CLOSE_WORKSPACE,
                tab: CLOSE_SECOND_TAB,
            },
            &[(CLOSE_SECOND_PANE, None)],
            WorkspaceCloseRemoves::Workspace,
        ))
    );
    assert_eq!(harness.rows(cx), 0);
    assert!(close_terminal_is_focused(&harness, cx));
    harness.edits.answer(Outcome::Accepted {
        target: CLOSE_SECOND_TAB,
    });
    harness.publish(close_remaining(3), cx);
    assert_eq!(harness.rows(cx), 0);
}

fn close_rename_is_focused(harness: &WorkspaceCloseHarness, cx: &mut VisualTestContext) -> bool {
    cx.update(|window, cx| {
        harness
            .manager
            .read(cx)
            .sidebar
            .read(cx)
            .rename_is_focused(window)
    })
}

/// Another client's closes are membership here. A person typing in the sidebar keeps typing there
/// while the server removes a Pane, a Tab, and finally the Workspace they are not typing in.
#[gpui::test]
fn another_clients_removals_should_leave_the_keyboard_where_a_person_is_typing(
    cx: &mut TestAppContext,
) {
    let (harness, cx) = close_harness(cx);
    right_click("workspace-row-2-inactive", cx);
    click("workspace-menu-row-rename", cx);
    assert!(close_rename_is_focused(&harness, cx));

    harness.publish(
        close_inventory(
            2,
            &[
                (CLOSE_ROOT_TAB, &[(CLOSE_ROOT_PANE, None)]),
                (CLOSE_SECOND_TAB, &[(CLOSE_SECOND_PANE, None)]),
            ],
        ),
        cx,
    );
    assert_eq!(close_counts(&harness, cx), (2, 2));
    assert!(
        close_rename_is_focused(&harness, cx),
        "another client's Pane close must not pull the keyboard into the remaining Pane"
    );

    harness.publish(
        close_inventory(3, &[(CLOSE_SECOND_TAB, &[(CLOSE_SECOND_PANE, None)])]),
        cx,
    );
    assert_eq!(close_counts(&harness, cx), (1, 1));
    assert!(
        close_rename_is_focused(&harness, cx),
        "another client's Tab close must not pull the keyboard into the Tab that remains"
    );

    harness.publish(close_remaining(4), cx);
    assert_eq!(harness.rows(cx), 0);
    assert!(
        close_rename_is_focused(&harness, cx),
        "another client's Kill Workspace must not end a rename in this window's own Workspace"
    );
    assert_eq!(
        harness.panes.pane(CLOSE_SECOND_PANE).selections(),
        0,
        "nobody here selected the Pane that remained, so the server is asked for nothing"
    );
}

/// The keyboard was in what another client removed, so it rests in what remains, the way a
/// split's exited shell hands it on, without asking the server for that Pane.
#[gpui::test]
fn another_clients_removal_of_where_the_keyboard_rests_should_hand_it_to_what_remains(
    cx: &mut TestAppContext,
) {
    let (harness, cx) = close_harness(cx);
    harness.panes.pane(CLOSE_SPLIT_PANE).reconnect();
    harness.panes.pane(CLOSE_SECOND_PANE).reconnect();
    settle_panes(cx);
    click("pane-surface-2", cx);
    assert!(close_terminal_is_focused(&harness, cx));
    let root_selections = harness.panes.pane(CLOSE_ROOT_PANE).selections();

    // Another client closes the split Pane the keyboard is in.
    harness.publish(
        close_inventory(
            2,
            &[
                (CLOSE_ROOT_TAB, &[(CLOSE_ROOT_PANE, None)]),
                (CLOSE_SECOND_TAB, &[(CLOSE_SECOND_PANE, None)]),
            ],
        ),
        cx,
    );
    assert!(
        close_terminal_is_focused(&harness, cx),
        "the keyboard should rest in the Pane that remains rather than nowhere"
    );
    assert_eq!(
        harness.panes.pane(CLOSE_ROOT_PANE).selections(),
        root_selections,
        "resting the keyboard is not a Pane selection"
    );

    // Another client closes the Active Tab the keyboard is in.
    harness.publish(
        close_inventory(3, &[(CLOSE_SECOND_TAB, &[(CLOSE_SECOND_PANE, None)])]),
        cx,
    );
    assert!(
        close_terminal_is_focused(&harness, cx),
        "the keyboard should rest in the Tab that becomes active"
    );
    assert_eq!(
        harness.panes.pane(CLOSE_SECOND_PANE).selections(),
        0,
        "the Tab that becomes active asks the server for nothing"
    );

    // Another client kills the Workspace the keyboard is in.
    harness.publish(close_remaining(4), cx);
    assert_eq!(harness.rows(cx), 0);
    assert!(
        close_terminal_is_focused(&harness, cx),
        "the keyboard should rest in the Workspace that becomes active"
    );
}

const ATTACHED_BUILD: [u8; 32] = [21; 32];
const ATTACHED_BUILD_TAB: [u8; 32] = [22; 32];
const ATTACHED_BUILD_PANE: [u8; 32] = [23; 32];
const ATTACHED_DOCS: [u8; 32] = [24; 32];
const ATTACHED_DOCS_TAB: [u8; 32] = [25; 32];
const ATTACHED_DOCS_PANE: [u8; 32] = [26; 32];
/// The Workspace Switcher result of the detached Build Workspace, named by its leading bytes.
const DETACHED_BUILD_RESULT: &str = "workspace-switcher-detached-15151515";
const DETACHED_DOCS_RESULT: &str = "workspace-switcher-detached-18181818";

/// Two Workspaces, Build and Docs, beside this window's own Workspace. A new client
/// attaches Build, and the person attaches Docs, so the sidebar lists the desktop Workspace
/// first, then Build as Workspace 2 and Docs as Workspace 3.
struct AttachmentHarness {
    manager: Entity<WorkspaceManager>,
    edits: Rc<crate::ui::workspaces::testing::ScriptedEdits>,
    panes: Rc<crate::ui::workspaces::testing::ScriptedPanes>,
}

fn attachment_inventory() -> spaceterm_core::hierarchy::Inventory {
    use spaceterm_core::hierarchy::{Inventory, Pane, Side, Tab, Workspace};

    let workspace = |id, name: &str, tab, pane| Workspace {
        id,
        name: name.to_owned(),
        name_version: 0,
        group: None,
        group_version: 0,
        pin_version: 0,
        pinned_directory: None,
        root_tab: tab,
        tabs: vec![Tab {
            worktree: None,
            worktree_membership: spaceterm_core::hierarchy::WorktreeMembership::Following,
            worktree_repository: None,
            id: tab,
            root_pane: pane,
            panes: vec![Pane {
                id: pane,
                source: None,
                side: Side::Right,
                starting_directory: PathBuf::from("/server/work"),
                current_directory: None,
                repository_directory: None,
                presentation: None,
                observers: Default::default(),
                activity: None,
                confirmed_directory: None,
                creator: None,
            }],
        }],
    };
    Inventory {
        repositories: None,
        revision: 1,
        close: Some(spaceterm_core::hierarchy::CloseInventory {
            boot: [27; 32],
            controls: Vec::new(),
            sessions: [ATTACHED_BUILD_PANE, ATTACHED_DOCS_PANE]
                .map(|id| spaceterm_core::hierarchy::ConfirmedPane { id, session: None })
                .to_vec(),
        }),
        workspaces: vec![
            workspace(
                ATTACHED_BUILD,
                "Build",
                ATTACHED_BUILD_TAB,
                ATTACHED_BUILD_PANE,
            ),
            workspace(ATTACHED_DOCS, "Docs", ATTACHED_DOCS_TAB, ATTACHED_DOCS_PANE),
        ],
    }
}

fn attachment_harness(cx: &mut TestAppContext) -> (AttachmentHarness, &mut VisualTestContext) {
    use crate::ui::workspaces::testing::{ScriptedEdits, ScriptedPanes};
    use crate::ui::workspaces::{WorkspaceEditSource, WorkspacePaneSessions};

    let (manager, _records, cx) = serverless_workspace_manager(cx);
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    let edits = Rc::new(ScriptedEdits::new(Some(attachment_inventory())));
    let panes = ScriptedPanes::new(core_session_factory());
    cx.update(|window, cx| {
        manager.update(cx, |manager, cx| {
            manager.present_workspaces(
                WorkspaceEditSource::new(Rc::clone(&edits) as Rc<_>),
                WorkspacePaneSessions::with_opener(
                    Rc::clone(&panes) as Rc<_>,
                    &PaneConstruction::testing(),
                ),
                window,
                cx,
            );
        });
    });
    let harness = AttachmentHarness {
        manager,
        edits,
        panes,
    };
    harness.sync(cx);
    assert_eq!(
        harness.presented(cx),
        vec![1],
        "a new client attaches only the server's first Workspace"
    );
    // The person attaches the other Workspace, then returns to the one they started in.
    cx.update(|window, cx| {
        harness.manager.update(cx, |manager, cx| {
            manager.attach_detached_workspace(MachineKey::LOCAL, ATTACHED_DOCS, window, cx);
            manager.activate_workspace(WorkspaceId::new(1), window, cx);
            manager.focus(window, cx);
        });
    });
    settle_panes(cx);
    assert_eq!(harness.presented(cx), vec![1, 2]);
    (harness, cx)
}

impl AttachmentHarness {
    fn sync(&self, cx: &mut VisualTestContext) {
        cx.update(|window, cx| {
            self.manager.update(cx, |manager, cx| {
                manager.sync_workspaces(MachineKey::LOCAL, window, cx)
            });
        });
        settle_panes(cx);
    }

    /// The Workspaces this window presents, in sidebar order.
    fn presented(&self, cx: &mut VisualTestContext) -> Vec<u64> {
        workspace_order(&self.manager, cx)
    }

    fn active(&self, cx: &mut VisualTestContext) -> Option<WorkspaceId> {
        self.manager
            .read_with(cx, |manager, _| manager.workspaces.active_workspace_id())
    }

    /// Opens a row's context menu and chooses Detach Workspace.
    fn detach(&self, workspace: u64, cx: &mut VisualTestContext) {
        right_click(workspace_row(&self.manager, workspace, cx), cx);
        click("workspace-menu-row-detach", cx);
        settle_panes(cx);
    }

    /// Kills a Workspace through its menu and confirms.
    fn kill(&self, workspace: u64, cx: &mut VisualTestContext) {
        right_click(workspace_row(&self.manager, workspace, cx), cx);
        click("workspace-menu-row-close", cx);
        click("modal-action-close-confirm", cx);
        settle_panes(cx);
    }
}

/// The row selector a Workspace's sidebar row carries in its current state.
fn workspace_row(
    manager: &Entity<WorkspaceManager>,
    workspace: u64,
    cx: &mut VisualTestContext,
) -> &'static str {
    let active = manager.read_with(cx, |manager, _| {
        manager.workspaces.active_workspace_id() == Some(WorkspaceId::new(workspace))
    });
    let state = if active { "active" } else { "inactive" };
    format!("workspace-row-{workspace}-{state}").leak()
}

/// The accessible names of the open menu's items, in order.
fn menu_item_labels(cx: &mut VisualTestContext) -> Vec<String> {
    spaceterm_ui::a11y_testing::A11yTree::read(cx)
        .with_role("MenuItem")
        .iter()
        .map(|item| {
            item["aria"]["label"]
                .as_str()
                .unwrap_or_default()
                .to_owned()
        })
        .collect()
}

#[gpui::test]
fn detach_workspace_should_stop_presenting_it_here_and_offer_it_detached_in_the_switcher(
    cx: &mut TestAppContext,
) {
    use spaceterm_ui::a11y_testing::A11yTree;

    let (harness, cx) = attachment_harness(cx);

    harness.detach(2, cx);
    let presented = harness.presented(cx);
    let confirmation = cx.debug_bounds("modal-action-close-confirm").is_some();
    open_workspace_switcher(cx);
    let tree = A11yTree::read(cx);
    let detached = tree
        .with_role("ListBoxOption")
        .into_iter()
        .find(|option| option["aria"]["label"] == "Docs")
        .cloned();

    assert_eq!(presented, vec![1], "only Docs stops being presented");
    assert!(
        !confirmation,
        "Detach Workspace ends nothing, so it asks for no confirmation"
    );
    assert_eq!(
        harness.edits.submitted(),
        Vec::new(),
        "detaching asks the server for nothing: no Kill and no replacement Workspace"
    );
    assert_eq!(
        harness.active(cx),
        Some(WorkspaceId::new(1)),
        "detaching an inactive Workspace leaves the Active Workspace where it was"
    );
    let detached = detached.expect("the switcher lists the detached Workspace");
    assert_eq!(detached["aria"]["description"], "Detached");
    assert!(
        detached["aria"]["keyboard_shortcut"].is_null(),
        "a detached Workspace takes no activation Shortcut"
    );
}

#[gpui::test]
fn choosing_a_detached_workspace_should_attach_and_activate_it_without_taking_over(
    cx: &mut TestAppContext,
) {
    let (harness, cx) = attachment_harness(cx);
    harness.detach(2, cx);

    open_workspace_switcher(cx);
    click(DETACHED_DOCS_RESULT, cx);
    harness.sync(cx);
    let reattached = harness.manager.read_with(cx, |manager, _| {
        manager
            .binding
            .local()
            .and_then(|binding| binding.local(ATTACHED_DOCS))
    });
    let switcher_open = cx.update(|window, cx| window_combo_box_is_open(window, cx));

    let reattached = reattached.expect("choosing the detached Workspace attaches it");
    assert_eq!(
        harness.active(cx),
        Some(reattached),
        "choosing the detached Workspace also activates it"
    );
    assert!(!switcher_open);
    assert_eq!(
        harness.presented(cx).len(),
        2,
        "attaching presents the Workspace again beside the others"
    );
    assert_eq!(
        harness.panes.pane(ATTACHED_DOCS_PANE).take_overs(),
        0,
        "attaching reinstates no control by taking the Pane over"
    );
    assert_eq!(harness.edits.submitted(), Vec::new());
}

/// The Workspace that takes the place of one the person closed gets the keyboard, but nobody chose
/// it, so its Focused Pane is not selected and a restored Pane starts no shell.
#[gpui::test]
fn killing_the_active_workspace_should_open_its_neighbor_without_selecting_its_pane(
    cx: &mut TestAppContext,
) {
    let (harness, cx) = attachment_harness(cx);
    for pane in [ATTACHED_BUILD_PANE, ATTACHED_DOCS_PANE] {
        harness.panes.pane(pane).reconnect();
    }
    settle_panes(cx);
    focus_active_workspace(&harness.manager, cx);
    let selections = || {
        [ATTACHED_BUILD_PANE, ATTACHED_DOCS_PANE].map(|pane| harness.panes.pane(pane).selections())
    };
    let before = selections();

    harness.kill(1, cx);

    assert_eq!(harness.presented(cx), vec![2]);
    assert_eq!(harness.active(cx), Some(WorkspaceId::new(2)));
    assert_eq!(selections(), before);
    assert!(
        cx.update(|window, cx| {
            harness
                .manager
                .read(cx)
                .workspaces
                .active()
                .payload()
                .read(cx)
                .focused_terminal_is_focused(window, cx)
        }),
        "the keyboard moves into the Workspace that took the closed one's place"
    );
}

/// Switching away from an ended Pane and back, or opening its Tab again, keeps Session Ended and
/// its cause. Nothing starts a shell until the person chooses Start Session.
#[gpui::test]
fn returning_to_an_ended_pane_should_keep_session_ended_without_starting_a_shell(
    cx: &mut TestAppContext,
) {
    use crate::terminal::core_session::CorePaneStatus;
    use spaceterm_core::pane::SessionEnd;
    use spaceterm_ui::a11y_testing::A11yTree;

    let (harness, cx) = attachment_harness(cx);
    let pane = harness.panes.pane(ATTACHED_BUILD_PANE);
    let activate = |workspace: u64, cx: &mut VisualTestContext| {
        cx.update(|window, cx| {
            harness.manager.update(cx, |manager, cx| {
                manager.activate_workspace(WorkspaceId::new(workspace), window, cx);
            });
        });
        settle_panes(cx);
    };
    activate(1, cx);
    pane.set(CorePaneStatus::SessionEnded(SessionEnd::Exited { code: 1 }));
    settle_panes(cx);
    let cause = "Session Ended. The shell exited with code 1.";
    assert!(A11yTree::read(cx).find(cause).is_some());

    for workspace in [2, 1, 2, 1] {
        activate(workspace, cx);
    }

    assert_eq!(harness.active(cx), Some(WorkspaceId::new(1)));
    assert!(
        A11yTree::read(cx).find(cause).is_some(),
        "the cause outlives switching away and back"
    );
    assert_eq!(pane.restored_starts(), 0, "switching back starts no shell");
    assert_eq!(pane.take_overs(), 0, "switching back takes nothing over");
}

/// A neighbor whose Pane waits for first use takes the keyboard on the screen in the Pane's
/// place, so Tab reaches Start Session and nothing starts until the person presses it.
#[gpui::test]
fn a_dormant_neighbor_should_take_the_keyboard_on_its_screen(cx: &mut TestAppContext) {
    use spaceterm_ui::a11y_testing::A11yTree;

    let (harness, cx) = attachment_harness(cx);
    for pane in [ATTACHED_BUILD_PANE, ATTACHED_DOCS_PANE] {
        harness
            .panes
            .pane(pane)
            .set(crate::terminal::core_session::CorePaneStatus::Restored);
    }
    settle_panes(cx);
    let selections = harness.panes.pane(ATTACHED_DOCS_PANE).selections();

    harness.kill(1, cx);
    let landing = A11yTree::read(cx)
        .focused()
        .map(|node| node["aria"]["label"].clone());
    assert_eq!(landing, Some(serde_json::json!("SpaceTerm Core Restarted")));
    cx.simulate_keystrokes("tab");
    cx.run_until_parked();
    let focused = A11yTree::read(cx)
        .focused()
        .map(|node| node["aria"]["label"].clone());

    assert_eq!(harness.active(cx), Some(WorkspaceId::new(2)));
    assert_eq!(focused, Some(serde_json::json!("Start Session")));
    assert_eq!(
        harness.panes.pane(ATTACHED_DOCS_PANE).selections(),
        selections
    );
    assert_eq!(harness.panes.pane(ATTACHED_DOCS_PANE).restored_starts(), 0);
}

/// Detaching the Active Workspace opens its neighbor the same way: with the keyboard, without
/// selecting the neighbor's Focused Pane.
#[gpui::test]
fn detaching_the_active_workspace_should_open_its_neighbor_without_selecting_its_pane(
    cx: &mut TestAppContext,
) {
    let (harness, cx) = attachment_harness(cx);
    cx.update(|window, cx| {
        harness.manager.update(cx, |manager, cx| {
            manager.activate_workspace(WorkspaceId::new(2), window, cx);
        });
    });
    settle_panes(cx);
    let before = harness.panes.pane(ATTACHED_BUILD_PANE).selections();

    harness.detach(2, cx);

    assert_eq!(harness.presented(cx), vec![1]);
    assert_eq!(harness.active(cx), Some(WorkspaceId::new(1)));
    assert_eq!(harness.panes.pane(ATTACHED_BUILD_PANE).selections(), before);
    assert!(active_terminal_has_input_focus(&harness.manager, cx));
}

#[gpui::test]
fn detaching_the_final_workspace_should_leave_an_empty_view_without_a_replacement(
    cx: &mut TestAppContext,
) {
    use spaceterm_ui::a11y_testing::A11yTree;

    let (harness, cx) = attachment_harness(cx);
    harness.detach(1, cx);
    harness.detach(2, cx);

    let count = harness
        .manager
        .read_with(cx, |manager, _| manager.workspace_count());
    let tree = A11yTree::read(cx);
    let empty = tree.node(super::empty::EMPTY_TITLE).clone();
    let focused = tree.focused().map(|node| node["aria"]["label"].clone());
    let action = tree.node(super::empty::EMPTY_ACTION).clone();

    assert_eq!(count, 0, "nothing replaces the detached final Workspace");
    assert_eq!(
        harness.edits.submitted(),
        Vec::new(),
        "the empty view asks the server to create nothing"
    );
    assert_eq!(empty["aria"]["role"], "Group");
    assert_eq!(empty["aria"]["description"], super::empty::EMPTY_DETAIL);
    assert_eq!(
        focused,
        Some(serde_json::json!(super::empty::EMPTY_TITLE)),
        "the keyboard rests on the empty view, which names itself and explains what to do"
    );
    assert_eq!(action["aria"]["role"], "Button");
    assert!(cx.debug_bounds("tab-bar").is_none(), "no Tab strip remains");
}

#[gpui::test]
fn the_empty_view_action_should_open_the_switcher_with_the_detached_workspaces(
    cx: &mut TestAppContext,
) {
    use crate::ui::workspace_creation::WorkspaceCreation;
    use spaceterm_ui::a11y_testing::A11yTree;

    let (harness, cx) = attachment_harness(cx);
    harness.detach(1, cx);
    harness.detach(2, cx);

    // Plain Tab moves from the empty view to its action, and Return activates it.
    cx.simulate_keystrokes("tab");
    cx.run_until_parked();
    let focused = A11yTree::read(cx)
        .focused()
        .map(|node| node["aria"]["label"].clone());
    press_return(cx);
    let switcher_open = cx.update(|window, cx| window_combo_box_is_open(window, cx));
    // The switcher's creation commands share its option role, and how many of them render
    // depends on the platform's viewport, so only the remaining options are Workspaces.
    let creations = WorkspaceCreation::ALL
        .into_iter()
        .map(|creation| creation.label().to_string())
        .collect::<Vec<_>>();
    let workspaces: Vec<(String, String)> = A11yTree::read(cx)
        .with_role("ListBoxOption")
        .iter()
        .map(|option| {
            let text = |key: &str| option["aria"][key].as_str().unwrap_or_default().to_owned();
            (text("label"), text("description"))
        })
        .filter(|(label, _)| !creations.contains(label))
        .collect();
    click(DETACHED_BUILD_RESULT, cx);
    harness.sync(cx);

    assert_eq!(focused, Some(serde_json::json!(super::empty::EMPTY_ACTION)));
    assert!(switcher_open, "the action opens the Workspace Switcher");
    assert_eq!(
        workspaces,
        [("Build", "Detached"), ("Docs", "Detached")]
            .map(|(label, description)| (label.to_owned(), description.to_owned())),
        "the switcher offers the two detached Workspaces and no other Workspace"
    );
    assert_eq!(
        harness.presented(cx).len(),
        1,
        "choosing a detached Workspace leaves the empty view"
    );
    assert!(cx.debug_bounds("empty-workspace").is_none());
    assert!(
        harness.active(cx).is_some(),
        "the attached Workspace becomes the Active Workspace"
    );
}

#[gpui::test]
fn workspace_context_menu_should_fill_its_row_until_dismissed(cx: &mut TestAppContext) {
    let (harness, cx) = attachment_harness(cx);
    let second = workspace_row(&harness.manager, 2, cx);
    let chip = "workspace-row-selection-2";
    let before = sidebar_chip_accent(chip, cx);
    right_click(second, cx);
    let open = sidebar_chip_accent(chip, cx);
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    let dismissed = sidebar_chip_accent(chip, cx);

    assert_eq!(
        (before, open, dismissed),
        ((false, false), (true, false), (false, false))
    );
    assert_eq!(harness.active(cx), Some(WorkspaceId::new(1)));
}

#[gpui::test]
fn workspace_context_menu_should_keep_the_selection_fill_on_the_batch(cx: &mut TestAppContext) {
    let (harness, cx) = attachment_harness(cx);
    let second = workspace_row(&harness.manager, 2, cx);
    let point = cx.debug_bounds(second).expect("Docs row").center();
    cx.simulate_click(point, Modifiers::shift());
    cx.run_until_parked();

    let chips = ["workspace-row-selection-1", "workspace-row-selection-2"];
    let before = chips.map(|selector| sidebar_chip_accent(selector, cx));
    right_click(second, cx);
    let open = chips.map(|selector| sidebar_chip_accent(selector, cx));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    let dismissed = chips.map(|selector| sidebar_chip_accent(selector, cx));

    assert_eq!(
        (before, open, dismissed),
        ([(true, false); 2], [(true, false); 2], [(true, false); 2])
    );
}

fn sidebar_chip_accent(selector: &'static str, cx: &mut VisualTestContext) -> (bool, bool) {
    let chip = cx.debug_bounds(selector).expect("sidebar selection chip");
    cx.update(|window, cx| {
        let accent = gpui_color(
            crate::ui::appearance::chrome(cx)
                .host_colors(spaceterm_ui::ControlHost::Panel)
                .primary_background,
        );
        let scale = window.scale_factor();
        let bounds = chip.scale(scale);
        let quads = window.painted_quads();
        let mut matching = quads.iter().filter(|quad| quad.bounds == bounds);
        let fill = matching
            .clone()
            .any(|quad| quad.background == gpui::Background::from(accent));
        let outline = matching.any(|quad| {
            quad.border_color == gpui::Hsla::from(accent)
                && quad.border_widths.top == px(2.).scale(scale)
        });
        (fill, outline)
    })
}

#[gpui::test]
fn workspace_batch_menu_should_target_the_range_without_activating_it(cx: &mut TestAppContext) {
    let (harness, cx) = attachment_harness(cx);
    open_workspace_batch_menu(&harness, cx);

    assert_eq!(harness.active(cx), Some(WorkspaceId::new(1)));
    assert_eq!(
        menu_item_labels(cx),
        ["Detach 2 Workspaces", "Kill 2 Workspaces…"]
    );
}

fn open_workspace_batch_menu(harness: &AttachmentHarness, cx: &mut VisualTestContext) {
    let second = workspace_row(&harness.manager, 2, cx);
    let point = cx.debug_bounds(second).expect("Docs row").center();
    cx.simulate_click(point, Modifiers::shift());
    cx.run_until_parked();
    right_click(second, cx);
}

#[gpui::test]
fn workspace_batch_detach_should_work_offline_without_killing_either_workspace(
    cx: &mut TestAppContext,
) {
    use spaceterm_ui::a11y_testing::A11yTree;

    let (harness, cx) = attachment_harness(cx);
    harness.edits.set_connected(false);
    harness.sync(cx);
    open_workspace_batch_menu(&harness, cx);

    let tree = A11yTree::read(cx);
    assert_eq!(tree.node("Kill 2 Workspaces…")["aria"]["disabled"], true);
    click("workspace-menu-batch-detach", cx);

    assert!(harness.presented(cx).is_empty());
    assert!(harness.edits.submitted().is_empty());
    assert!(cx.debug_bounds("modal-action-close-confirm").is_none());
}

#[gpui::test]
fn workspace_batch_kill_should_confirm_both_then_report_a_partial_result(cx: &mut TestAppContext) {
    use spaceterm_core::hierarchy::{CloseTarget, Mutation, Outcome};
    use spaceterm_ui::a11y_testing::A11yTree;

    let (harness, cx) = attachment_harness(cx);
    open_workspace_batch_menu(&harness, cx);
    click("workspace-menu-batch-kill", cx);
    let tree = A11yTree::read(cx);
    assert!(tree.find("Kill 2 Workspaces?").is_some());
    let has_line = |prefix: &str| {
        tree.with_role("Label").iter().any(|node| {
            node["aria"]["value"]
                .as_str()
                .is_some_and(|value| value.starts_with(prefix))
        })
    };
    assert!(has_line("“Build” ("));
    assert!(has_line("“Docs” ("));
    assert!(harness.edits.submitted().is_empty());

    click("modal-action-close-confirm", cx);
    assert!(
        matches!(harness.edits.submitted().as_slice(), [Mutation::Close { target: CloseTarget::KillWorkspace { workspace }, .. }] if *workspace == ATTACHED_BUILD)
    );
    cx.update(|window, cx| {
        harness
            .manager
            .update(cx, |manager, cx| manager.request_window_close(window, cx));
    });
    redraw(cx);
    assert_eq!(cx.windows().len(), 1);
    click("modal-action-workspace-unavailable-ok", cx);
    let mut remaining = attachment_inventory();
    remaining.revision += 1;
    remaining.workspaces.remove(0);
    remaining.close.as_mut().unwrap().sessions.remove(0);
    harness.edits.set_inventory(remaining);
    harness.edits.answer(Outcome::Accepted {
        target: ATTACHED_BUILD,
    });
    harness.sync(cx);
    assert!(
        matches!(harness.edits.submitted().last(), Some(Mutation::Close { target: CloseTarget::KillWorkspace { workspace }, .. }) if *workspace == ATTACHED_DOCS)
    );
    harness.edits.answer(Outcome::StaleConfirmation);
    harness.sync(cx);

    let tree = A11yTree::read(cx);
    assert!(tree.find("Kill Workspaces Result").is_some());
    let has_result = |phrase: &str| {
        tree.with_role("Label").iter().any(|node| {
            node["aria"]["value"]
                .as_str()
                .is_some_and(|value| value.contains(phrase))
        })
    };
    assert!(has_result("Killed."));
    assert!(has_result("Its Panes or Terminal Sessions changed."));
    assert_eq!(harness.presented(cx), vec![2]);
    click("modal-action-close-dismiss", cx);
    assert!(harness.edits.unseen().is_empty());
}

#[gpui::test]
fn workspace_batch_kill_should_send_nothing_if_any_approval_changes(cx: &mut TestAppContext) {
    let (harness, cx) = attachment_harness(cx);
    open_workspace_batch_menu(&harness, cx);
    click("workspace-menu-batch-kill", cx);
    let mut changed = attachment_inventory();
    changed.close.as_mut().unwrap().sessions[1].session = Some([35; 32]);
    harness.edits.set_inventory(changed);
    click("modal-action-close-confirm", cx);

    let tree = spaceterm_ui::a11y_testing::A11yTree::read(cx);
    assert!(harness.edits.submitted().is_empty());
    assert!(tree.find("Workspace change unavailable").is_some());
}

#[gpui::test]
fn detach_workspace_should_be_named_apart_from_kill_and_carry_no_shortcut(cx: &mut TestAppContext) {
    use spaceterm_ui::a11y_testing::A11yTree;

    let (harness, cx) = attachment_harness(cx);

    right_click(workspace_row(&harness.manager, 2, cx), cx);
    let menu = menu_item_labels(cx);
    let detach = A11yTree::read(cx).node("Detach Workspace").clone();

    let position = |label: &str| menu.iter().position(|item| item == label);
    assert!(
        position("Detach Workspace") < position("Kill Workspace"),
        "Detach Workspace sits apart from Kill Workspace: {menu:?}"
    );
    assert!(
        detach["aria"]["keyboard_shortcut"].is_null(),
        "Detach Workspace has no default Shortcut"
    );
    assert_ne!(detach["aria"]["disabled"], true);
}

#[gpui::test]
fn offline_detach_should_still_stop_presenting_while_edits_stay_unavailable(
    cx: &mut TestAppContext,
) {
    use spaceterm_ui::a11y_testing::A11yTree;

    let (harness, cx) = attachment_harness(cx);
    harness.edits.set_connected(false);
    harness.sync(cx);

    // Navigation through what this window presents keeps working offline.
    click(workspace_row(&harness.manager, 2, cx), cx);
    let navigated = harness.active(cx);
    right_click(workspace_row(&harness.manager, 1, cx), cx);
    let tree = A11yTree::read(cx);
    let detach_disabled = tree.node("Detach Workspace")["aria"]["disabled"].clone();
    let kill_disabled = tree.node("Kill Workspace")["aria"]["disabled"].clone();
    click("workspace-menu-row-detach", cx);
    settle_panes(cx);
    let after_detach = harness.presented(cx);
    open_workspace_switcher(cx);
    let offered_offline = cx.debug_bounds(DETACHED_BUILD_RESULT).is_some();
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    harness.edits.set_connected(true);
    harness.sync(cx);
    open_workspace_switcher(cx);
    let offered_online = cx.debug_bounds(DETACHED_BUILD_RESULT).is_some();

    assert!(
        detach_disabled.is_null() || detach_disabled == false,
        "Detach Workspace needs no server"
    );
    assert_eq!(kill_disabled, true, "Kill Workspace waits for the server");
    assert_eq!(navigated, Some(WorkspaceId::new(2)));
    assert_eq!(after_detach, vec![2]);
    assert!(
        !offered_offline,
        "an unreachable server's detached Workspaces are not offered"
    );
    assert!(
        offered_online,
        "the detached Workspace is offered again once the server is reachable"
    );
    assert_eq!(harness.edits.submitted(), Vec::new());
}

#[gpui::test]
fn the_offline_empty_view_should_name_the_unreachable_machine_and_offer_a_way_back(
    cx: &mut TestAppContext,
) {
    use spaceterm_ui::a11y_testing::A11yTree;

    let (harness, cx) = attachment_harness(cx);
    harness.edits.set_connected(false);
    harness.sync(cx);
    harness.detach(1, cx);
    harness.detach(2, cx);

    let tree = A11yTree::read(cx);
    let empty = tree.node(super::empty::OFFLINE_TITLE).clone();
    let count = harness
        .manager
        .read_with(cx, |manager, _| manager.workspace_count());

    assert_eq!(count, 0);
    assert_eq!(
        empty["aria"]["description"],
        super::empty::offline_detail("this computer").as_ref()
    );
    assert!(
        tree.find(super::empty::EMPTY_TITLE).is_none(),
        "an unreachable server says so instead of listing nothing to choose"
    );
    assert!(
        cx.debug_bounds(super::empty::RECONNECT_SELECTOR).is_some(),
        "Try Again"
    );
    assert!(
        cx.debug_bounds("server-launch-settings").is_some(),
        "Server Settings"
    );
    assert!(
        cx.debug_bounds("empty-workspace-choose").is_none(),
        "the switcher lists nothing to attach while the server is unreachable"
    );
}

#[gpui::test]
fn try_again_on_the_offline_empty_view_should_reconnect_now_and_say_when_it_fails(
    cx: &mut TestAppContext,
) {
    use spaceterm_ui::a11y_testing::A11yTree;

    let (harness, cx) = attachment_harness(cx);
    harness.edits.set_connected(false);
    harness.sync(cx);
    harness.detach(1, cx);
    harness.detach(2, cx);

    click(super::empty::RECONNECT_SELECTOR, cx);
    let retries = harness.edits.retries();
    let trying = A11yTree::read(cx)
        .find_text("Reconnecting\u{2026}")
        .is_some();
    harness
        .edits
        .fail_attempt(spaceterm_core::CoreError::NotRunning);
    harness.sync(cx);
    let failed = A11yTree::read(cx)
        .find_text("Still not connected. SpaceTerm Core is not running.")
        .is_some();

    assert_eq!(retries, 1, "Try Again asks the connection to reconnect now");
    assert!(trying, "the view says it is reconnecting");
    assert!(failed, "an attempt that fails says so");
}

#[gpui::test]
fn a_stopped_core_offers_start_core_on_the_empty_view(cx: &mut TestAppContext) {
    let (harness, cx) = attachment_harness(cx);
    harness.edits.set_connected(false);
    harness.edits.set_error(spaceterm_core::CoreError::Stopped);
    harness.sync(cx);
    harness.detach(1, cx);
    harness.detach(2, cx);

    assert!(
        cx.debug_bounds("server-launch-start").is_some(),
        "Start SpaceTerm Core"
    );
    assert!(
        cx.debug_bounds(super::empty::RECONNECT_SELECTOR).is_none(),
        "a stopped server answers no reconnect"
    );
}

/// The empty view offers New Workspace, which opens the Directory Picker on This Mac or This
/// Computer rather than creating a Workspace at once.
#[gpui::test]
fn the_empty_view_should_draw_a_panes_rim_and_offer_new_workspace(cx: &mut TestAppContext) {
    let (harness, cx) = attachment_harness(cx);
    harness.detach(1, cx);
    harness.detach(2, cx);

    let stage = cx.debug_bounds("empty-workspace-stage");
    let pane = cx.debug_bounds("empty-workspace-pane");
    let create = cx.debug_bounds("empty-workspace-create");

    assert!(
        stage.is_some() && pane.is_some(),
        "the stage draws an empty Pane"
    );
    assert!(
        create.is_some(),
        "the empty view offers New Workspace beside Choose Workspace"
    );
    assert!(
        cx.debug_bounds("workspace-list-empty").is_some(),
        "the sidebar says its list is empty where the first row would be"
    );

    click("empty-workspace-create", cx);

    assert!(
        harness
            .manager
            .read_with(cx, |manager, _| manager.pin_picker.is_some()),
        "New Workspace opens the Directory Picker"
    );
    assert_eq!(harness.edits.submitted(), Vec::new());
}

#[gpui::test]
fn the_empty_stage_should_reach_the_window_top_when_no_tab_strip_holds_the_band(
    cx: &mut TestAppContext,
) {
    let (harness, cx) = attachment_harness(cx);
    harness.detach(1, cx);
    harness.detach(2, cx);

    let frame = workspace_frame(cx);
    let stage = cx
        .debug_bounds("empty-workspace-stage")
        .expect("the stage renders");
    let pane = cx
        .debug_bounds("empty-workspace-pane")
        .expect("the stage draws an empty Pane");

    assert_eq!(
        pane.top() - stage.top(),
        frame.window_edge_inset(),
        "the stage keeps the window edge inset at the top, as at the right and bottom"
    );
    assert_eq!(
        stage.right() - pane.right(),
        frame.window_edge_inset(),
        "the right edge keeps the same inset"
    );
    assert!(
        cx.debug_bounds("empty-workspace-drag-region").is_some(),
        "the band stays the window's drag region"
    );
}

/// Asserts that, with no Workspace, one chrome surface covers each point of the window outside the
/// empty Pane: the title bar's above the stage, and the sidebar's or the stage's beside it. A gap
/// shows the window's darker base, and a second translucent fill darkens what it covers.
fn assert_empty_chrome_covers_the_window_once(state: &str, cx: &mut VisualTestContext) {
    let window = cx.debug_bounds("workspace-manager").unwrap();
    let pane = cx
        .debug_bounds("empty-workspace-pane")
        .expect("the stage draws an empty Pane");
    let colors = cx.update(|_, cx| {
        let appearance = crate::ui::appearance::chrome(cx);
        let base =
            |color| gpui_color(appearance.surface(crate::appearance::SurfaceRole::Base, color));
        [
            base(appearance.colors.title_bar_background),
            base(appearance.colors.title_bar_inactive_background),
            base(crate::ui::workspace_frame::base_surface(&appearance.colors)),
        ]
    });
    let painted = surface_paint(window, &colors, cx);
    let scale = cx.update(|window, _| window.scale_factor());
    let pane = pane.scale(scale);
    // The fills' edges split the window into cells that each fill covers whole or not at all.
    let edges = |sides: &dyn Fn(&gpui::Bounds<gpui::ScaledPixels>) -> [gpui::ScaledPixels; 2]| {
        let mut edges = painted
            .iter()
            .chain([&window.scale(scale), &pane])
            .flat_map(sides)
            .collect::<Vec<_>>();
        edges.sort();
        edges.dedup();
        edges
    };
    let columns = edges(&|bounds| [bounds.left(), bounds.right()]);
    let rows = edges(&|bounds| [bounds.top(), bounds.bottom()]);
    for row in rows.windows(2) {
        for column in columns.windows(2) {
            let center = gpui::point((column[0] + column[1]) * 0.5, (row[0] + row[1]) * 0.5);
            if pane.contains(&center) {
                continue;
            }
            let fills = painted.iter().filter(|part| part.contains(&center)).count();
            assert_eq!(
                fills, 1,
                "{state}: chrome must cover {center:?} once, beside the Pane {pane:?}"
            );
        }
    }
}

#[gpui::test]
fn the_empty_views_workspace_switcher_should_slide_with_the_sidebar_like_its_toggle(
    cx: &mut TestAppContext,
) {
    use crate::ui::drag_and_drop::AnimatePresence;

    let (harness, cx) = attachment_harness(cx);
    harness.detach(1, cx);
    harness.detach(2, cx);
    let surface = |selector: &'static str, cx: &mut VisualTestContext| {
        let bounds = cx.debug_bounds(selector).unwrap();
        let painted = cx.update(|window, _| {
            let scaled = bounds.scale(window.scale_factor());
            window
                .painted_quads()
                .into_iter()
                .find(|quad| quad.bounds.intersect(&quad.content_mask.bounds) == scaled)
                .map(|quad| quad.background)
        });
        (bounds, painted)
    };
    // With no Workspace there is no label or Tab strip for a chip to match, so the switcher
    // looks like the sidebar toggle beside it.
    let plain = |cx: &mut VisualTestContext| {
        let (switcher, painted) = surface("workspace-switcher", cx);
        let (toggle_bounds, toggle) = surface("toggle-sidebar-button", cx);
        assert_eq!(
            (painted, switcher.size),
            (toggle, toggle_bounds.size),
            "the switcher must look like the sidebar toggle"
        );
        switcher
    };
    let shown = plain(cx);
    assert_empty_chrome_covers_the_window_once("shown", cx);
    let sidebar = cx
        .debug_bounds("workspace-sidebar")
        .expect("the sidebar starts shown");
    assert_eq!(
        shown.right() + frame_space(cx),
        sidebar.right(),
        "beside a shown sidebar the switcher ends at the sidebar's edge"
    );
    cx.update(|window, cx| {
        harness
            .manager
            .update(cx, |manager, cx| manager.toggle_sidebar(window, cx))
    });
    finish_slides(cx);
    let hidden = plain(cx);
    assert_empty_chrome_covers_the_window_once("hidden", cx);
    let toggle = cx.debug_bounds("toggle-sidebar-button").unwrap();
    assert_eq!(
        hidden.left() - toggle.right(),
        frame_space(cx),
        "beside a hidden sidebar the switcher follows the toggle"
    );
    cx.update(|_, cx| cx.set_global(AnimatePresence));

    for showing in [true, false] {
        let resting = cx.debug_bounds("empty-workspace-pane").unwrap();
        let mut tops = vec![resting.top()];
        let mut leading = vec![resting.left()];
        cx.update(|window, cx| {
            harness
                .manager
                .update(cx, |manager, cx| manager.toggle_sidebar(window, cx))
        });
        cx.run_until_parked();
        for _ in 0..60 {
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(8));
            cx.update(|window, cx| window.simulate_next_frame(cx));
            cx.run_until_parked();
            let switcher = plain(cx);
            assert_empty_chrome_covers_the_window_once(&format!("while showing is {showing}"), cx);
            let reveal = cx
                .debug_bounds("workspace-sidebar")
                .map_or(0.0, |drawn| 1.0 + drawn.left() / drawn.size.width);
            let expected = hidden.left() + (shown.left() - hidden.left()) * reveal;
            assert!(
                (switcher.left() - expected).abs() <= px(1.0) && switcher.top() == shown.top(),
                "the switcher must slide with the sidebar: {switcher:?} at reveal {reveal}"
            );
            let pane = cx
                .debug_bounds("empty-workspace-pane")
                .expect("the stage draws an empty Pane");
            assert!(
                !pane.intersects(&switcher),
                "the stage must not pass under the switcher: {pane:?} and {switcher:?}"
            );
            tops.push(pane.top());
            leading.push(pane.left());
        }
        // Each edge eases on the sidebar's curve, which starts quickly, so no frame may carry
        // more than a third of the travel.
        for edge in [&tops, &leading] {
            let travel = (edge[edge.len() - 1] - edge[0]).abs();
            let largest_step = edge
                .windows(2)
                .map(|pair| (pair[1] - pair[0]).abs())
                .fold(px(0.0), Pixels::max);
            assert!(
                travel > px(0.0) && largest_step < travel / 3.0,
                "the stage's edge must ease, not jump, while showing is {showing}: {edge:?}"
            );
        }
        assert_eq!(
            cx.debug_bounds("workspace-sidebar").is_some(),
            showing,
            "the sidebar must have settled"
        );
    }

    let hovered = |selector: &'static str, cx: &mut VisualTestContext| {
        let center = cx.debug_bounds(selector).unwrap().center();
        cx.simulate_mouse_move(center, None, Modifiers::none());
        crate::ui::settle_hover(cx);
        surface(selector, cx).1
    };
    let switcher = hovered("workspace-switcher", cx);
    assert!(switcher.is_some(), "the switcher needs hover feedback");
    assert_eq!(
        switcher,
        hovered("toggle-sidebar-button", cx),
        "the switcher must hover like the sidebar toggle"
    );
}

/// One Workspace with a Tab in each of two Worktrees, its Git facts published by the
/// server, beside the local Workspace the window keeps active.
mod workspace_repositories {
    use std::path::PathBuf;
    use std::rc::Rc;

    use gpui::{Entity, TestAppContext, VisualTestContext};
    use spaceterm_core::hierarchy::{Inventory, Pane, Side, Tab, Workspace};
    use spaceterm_core::repository::{
        ChangeSummary, ChangeTotal, DirectoryFacts, GitToolStatus, Repository, RepositoryHead,
        RepositoryReadError, Snapshot, ToolVersion, WorktreeHead, WorktreeInventory,
        WorktreeRecord,
    };

    use super::*;
    use crate::ui::workspace_sidebar::WorktreeRemoval;
    use crate::ui::workspaces::testing::{ScriptedEdits, ScriptedPanes};
    use crate::ui::workspaces::{WorkspaceEditSource, WorkspacePaneSessions};

    const WORKSPACE: [u8; 32] = [21; 32];
    const ROOT_TAB: [u8; 32] = [22; 32];
    const ROOT_PANE: [u8; 32] = [23; 32];
    const FEATURE_TAB: [u8; 32] = [24; 32];
    const FEATURE_PANE: [u8; 32] = [25; 32];
    const MAIN_ROOT: &str = "/srv/app";
    const FEATURE_ROOT: &str = "/srv/app-feature";
    const EXTRA_ROOT: &str = "/srv/app-extra";

    fn pane(id: [u8; 32], directory: &str) -> Pane {
        Pane {
            id,
            source: None,
            side: Side::Right,
            starting_directory: PathBuf::from(directory),
            current_directory: None,
            repository_directory: None,
            presentation: None,
            observers: Default::default(),
            activity: None,
            confirmed_directory: Some(PathBuf::from(directory)),
            creator: None,
        }
    }

    fn record(root: &str, branch: &str, missing: bool) -> WorktreeRecord {
        WorktreeRecord {
            root: root.into(),
            head: WorktreeHead::Branch(branch.to_owned()),
            locked: false,
            missing,
        }
    }

    fn facts(directory: &str, branch: &str, listed: &[WorktreeRecord]) -> DirectoryFacts {
        DirectoryFacts {
            inside_git_directory: false,
            directory: directory.into(),
            repository: Some(Repository {
                root: directory.into(),
                head: RepositoryHead::Branch(branch.into()),
                commit: Some("abc1234".into()),
                upstream: None,
                operation: None,
                counting: None,
                changes: Ok(ChangeSummary {
                    total: ChangeTotal::Exact(1),
                    modified: 1,
                    ..ChangeSummary::default()
                }),
                pull_request: None,
            }),
            worktrees: Some(WorktreeInventory {
                main_root: MAIN_ROOT.into(),
                current: listed
                    .iter()
                    .position(|record| record.root == std::path::Path::new(directory)),
                worktrees: listed.to_vec(),
            }),
            failure: None,
        }
    }

    /// The server's inventory at organization revision 1, with Git facts at `revision`.
    fn published(revision: u64, main_branch: &str, feature_listed: bool) -> Inventory {
        let mut listed = vec![record(MAIN_ROOT, main_branch, false)];
        let mut directories = Vec::new();
        if feature_listed {
            listed.push(record(FEATURE_ROOT, "feature", false));
            directories.push(facts(FEATURE_ROOT, "feature", &listed));
        }
        directories.insert(0, facts(MAIN_ROOT, main_branch, &listed));
        Inventory {
            repositories: Some(Snapshot {
                boot: [1; 32],
                revision,
                git: GitToolStatus::Ready(ToolVersion {
                    major: 2,
                    minor: 47,
                    patch: 0,
                }),
                directories,
                pinned_worktrees: Vec::new(),
                pin_check: spaceterm_core::repository::PinCheckState::Ready,
            }),
            revision: 1,
            close: None,
            workspaces: vec![Workspace {
                id: WORKSPACE,
                name: "Build".to_owned(),
                name_version: 0,
                group: None,
                group_version: 0,
                pin_version: 0,
                pinned_directory: None,
                root_tab: ROOT_TAB,
                tabs: vec![
                    Tab {
                        worktree: Some(MAIN_ROOT.into()),
                        worktree_membership:
                            spaceterm_core::hierarchy::WorktreeMembership::Following,
                        worktree_repository: Some(MAIN_ROOT.into()),
                        id: ROOT_TAB,
                        root_pane: ROOT_PANE,
                        panes: vec![pane(ROOT_PANE, MAIN_ROOT)],
                    },
                    Tab {
                        worktree: Some(FEATURE_ROOT.into()),
                        worktree_membership:
                            spaceterm_core::hierarchy::WorktreeMembership::Following,
                        worktree_repository: Some(MAIN_ROOT.into()),
                        id: FEATURE_TAB,
                        root_pane: FEATURE_PANE,
                        panes: vec![pane(FEATURE_PANE, FEATURE_ROOT)],
                    },
                ],
            }],
        }
    }

    /// The server's inventory when the Workspace's Root Tab is in the feature Worktree, with the
    /// Git facts it read at `revision`.
    fn rooted_in_feature(revision: u64, directories: Vec<DirectoryFacts>) -> Inventory {
        let mut inventory = published(revision, "main", true);
        inventory.workspaces[0].root_tab = FEATURE_TAB;
        if let Some(snapshot) = &mut inventory.repositories {
            snapshot.directories = directories;
        }
        inventory
    }

    /// The server's inventory after a restart when the Workspace's only Tab is in the feature
    /// Worktree and its directory is gone. The server reads the Main Worktree the Tab saved, which
    /// lists `main_listing`, and keeps no facts from before the restart.
    fn restarted_in_removed_feature(revision: u64, main_listing: &[WorktreeRecord]) -> Inventory {
        let mut inventory = rooted_in_feature(
            revision,
            vec![
                facts(MAIN_ROOT, "main", main_listing),
                DirectoryFacts {
                    inside_git_directory: false,
                    directory: FEATURE_ROOT.into(),
                    repository: None,
                    worktrees: None,
                    failure: Some(RepositoryReadError::Unavailable),
                },
            ],
        );
        inventory.workspaces[0]
            .tabs
            .retain(|tab| tab.id == FEATURE_TAB);
        inventory
    }

    /// A Reveal moves the view only from the Focused Pane, and only while nothing newer was
    /// selected.
    mod reveal {
        use super::*;
        use spaceterm_core::hierarchy::{Placement, WorktreeMembership};

        const NEW_TAB: [u8; 32] = [26; 32];
        const NEW_PANE: [u8; 32] = [27; 32];
        const TARGET: Placement = Placement {
            workspace: WORKSPACE,
            tab: NEW_TAB,
            pane: NEW_PANE,
        };

        fn with_new_tab() -> Inventory {
            let mut inventory = published(1, "main", false);
            inventory.revision = 2;
            inventory.workspaces[0].tabs.push(Tab {
                worktree: Some(MAIN_ROOT.into()),
                worktree_membership: WorktreeMembership::Following,
                worktree_repository: Some(MAIN_ROOT.into()),
                id: NEW_TAB,
                root_pane: NEW_PANE,
                panes: vec![pane(NEW_PANE, MAIN_ROOT)],
            });
            inventory
        }

        fn tabs(harness: &Harness, cx: &mut VisualTestContext) -> Entity<TabManager> {
            harness.manager.read_with(cx, |manager, _| {
                manager
                    .workspaces
                    .workspace(harness.binding)
                    .expect("the Workspace")
                    .payload()
                    .clone()
            })
        }

        /// The Workspace is active with its Root Tab's Pane focused.
        fn opened(cx: &mut TestAppContext) -> (Harness, &mut VisualTestContext) {
            let (harness, cx) = harness(cx, published(1, "main", false));
            let tabs = tabs(&harness, cx);
            cx.update(|window, cx| {
                window.activate_window();
                harness.manager.update(cx, |manager, cx| {
                    manager.activate_workspace(harness.binding, window, cx);
                });
                tabs.update(cx, |tabs, cx| tabs.open_accepted(ROOT_PANE, window, cx));
            });
            cx.run_until_parked();
            (harness, cx)
        }

        fn focused(harness: &Harness, cx: &mut VisualTestContext) -> Option<[u8; 32]> {
            let tabs = tabs(harness, cx);
            tabs.read_with(cx, |tabs, cx| tabs.focused_core_pane(cx))
        }

        fn reveal(harness: &Harness, origin: (TabId, PaneId), cx: &mut VisualTestContext) {
            cx.update(|window, cx| {
                harness.manager.update(cx, |manager, cx| {
                    manager.request_reveal(harness.binding, origin, TARGET, window, cx);
                });
            });
            cx.run_until_parked();
        }

        #[gpui::test]
        fn a_reveal_from_the_focused_pane_opens_its_target_once_published(cx: &mut TestAppContext) {
            let (harness, cx) = opened(cx);
            assert_eq!(focused(&harness, cx), Some(ROOT_PANE));
            let origin =
                tabs(&harness, cx).read_with(cx, |tabs, cx| tabs.active_terminal_identity(cx));
            reveal(&harness, origin, cx);
            assert_eq!(
                focused(&harness, cx),
                Some(ROOT_PANE),
                "it waits for publication"
            );
            harness.publish(with_new_tab(), cx);
            assert_eq!(focused(&harness, cx), Some(NEW_PANE));
        }

        #[gpui::test]
        fn a_newer_selection_wins_over_a_reveal(cx: &mut TestAppContext) {
            let (harness, cx) = opened(cx);
            let tabs = tabs(&harness, cx);
            let origin = tabs.read_with(cx, |tabs, cx| tabs.active_terminal_identity(cx));
            reveal(&harness, origin, cx);
            cx.update(|window, cx| {
                tabs.update(cx, |tabs, cx| tabs.open_accepted(FEATURE_PANE, window, cx));
            });
            cx.run_until_parked();
            harness.publish(with_new_tab(), cx);
            assert_eq!(focused(&harness, cx), Some(FEATURE_PANE));
        }

        /// A forged `SPACETERM_PANE` makes the server reveal on that Pane's channel. Unless it is
        /// the Focused Pane, the desktop drops it.
        #[gpui::test]
        fn a_reveal_from_another_pane_is_dropped(cx: &mut TestAppContext) {
            let (harness, cx) = opened(cx);
            let (tab, pane) =
                tabs(&harness, cx).read_with(cx, |tabs, cx| tabs.active_terminal_identity(cx));
            let other = PaneId::new(pane.get().wrapping_add(1000));
            reveal(&harness, (tab, other), cx);
            harness.publish(with_new_tab(), cx);
            assert_eq!(focused(&harness, cx), Some(ROOT_PANE));
        }
    }

    /// `spaceterm open` and `spaceterm show` reach only what this window presents, and only a
    /// Local Pane's own filesystem authority opens a file.
    mod desktop_requests {
        use super::*;
        use crate::desktop_channel::{Refusal, Reply, Request, SessionContext};
        use crate::terminal::native_services::file_preview::{
            FilePreviewError, FilePreviewFactory, FilePreviewPanel,
        };
        use crate::ui::workspace_manager::desktop_requests::DesktopRequests;
        use spaceterm_core::hierarchy::{CloseInventory, ConfirmedPane};
        use std::cell::RefCell;
        use std::path::Path;
        use std::time::{Duration, Instant};

        const LOCAL: [u8; 32] = [40; 32];
        const PENGUIN: [u8; 32] = [41; 32];
        const SESSION: [u8; 32] = [42; 32];
        const DESKTOP_WORKSPACE: WorkspaceId = WorkspaceId::new(1);

        fn core_of(origin: &MachineOrigin, _: &App) -> Option<[u8; 32]> {
            Some(match origin {
                MachineOrigin::Local => LOCAL,
                MachineOrigin::Direct(_) => PENGUIN,
            })
        }

        /// The published inventory, with each Pane's live Terminal Session.
        fn live() -> Inventory {
            let mut inventory = published(1, "main", true);
            inventory.close = Some(CloseInventory {
                boot: [1; 32],
                controls: Vec::new(),
                sessions: [ROOT_PANE, FEATURE_PANE]
                    .map(|id| ConfirmedPane {
                        id,
                        session: Some(SESSION),
                    })
                    .to_vec(),
            });
            inventory
        }

        fn context() -> DesktopRequests {
            DesktopRequests::new(Rc::new(core_of))
        }

        /// Asks `manager` and returns its answer once it settles. File validation runs on a
        /// worker thread, so this lets the window run until the answer arrives.
        fn ask_with(
            manager: &Entity<WorkspaceManager>,
            request: Request,
            context: &DesktopRequests,
            cx: &mut VisualTestContext,
        ) -> Option<Reply> {
            let answer = submit(manager, request, context, cx);
            settle(&answer, cx)
        }

        type Answer = Rc<RefCell<Option<Option<Reply>>>>;

        fn submit(
            manager: &Entity<WorkspaceManager>,
            request: Request,
            context: &DesktopRequests,
            cx: &mut VisualTestContext,
        ) -> Answer {
            let answer: Answer = Rc::default();
            let settled = Rc::clone(&answer);
            cx.update(|window, cx| {
                let task = manager.update(cx, |manager, cx| {
                    manager.answer_desktop_request(
                        request,
                        Instant::now() + Duration::from_secs(10),
                        context,
                        window,
                        cx,
                    )
                });
                cx.spawn(async move |_| {
                    *settled.borrow_mut() = Some(task.await);
                })
                .detach();
            });
            answer
        }

        fn settle(answer: &Answer, cx: &mut VisualTestContext) -> Option<Reply> {
            let started = Instant::now();
            loop {
                cx.executor().advance_clock(Duration::from_millis(20));
                cx.run_until_parked();
                if let Some(reply) = answer.borrow_mut().take() {
                    return reply;
                }
                assert!(
                    started.elapsed() < Duration::from_secs(5),
                    "the answer never settled"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
        }

        fn ask(harness: &Harness, request: Request, cx: &mut VisualTestContext) -> Reply {
            ask_with(&harness.manager, request, &context(), cx).expect("an answer")
        }

        fn open(core: [u8; 32], pane: [u8; 32], path: &Path, preview: bool) -> Request {
            Request::Open {
                session: SessionContext {
                    core,
                    pane,
                    session: SESSION,
                },
                path: path.to_owned(),
                preview,
            }
        }

        /// The Active Workspace and the server Pane its Tab strip focuses.
        fn view(
            harness: &Harness,
            cx: &mut VisualTestContext,
        ) -> (Option<WorkspaceId>, Option<[u8; 32]>) {
            harness.manager.read_with(cx, |manager, cx| {
                let active = manager.workspaces.active_workspace_id();
                let focused = manager
                    .workspaces
                    .workspace(harness.binding)
                    .and_then(|entry| entry.payload().read(cx).focused_core_pane(cx));
                (active, focused)
            })
        }

        /// A private temporary directory holding one readable file, removed on drop.
        struct Files(PathBuf);
        impl Files {
            fn new() -> Self {
                use std::sync::atomic::{AtomicU32, Ordering};
                static NEXT: AtomicU32 = AtomicU32::new(0);
                let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
                    "spaceterm-desktop-requests-{}-{}",
                    std::process::id(),
                    NEXT.fetch_add(1, Ordering::Relaxed)
                ));
                std::fs::create_dir(&root).unwrap();
                std::fs::write(root.join("plan.md"), b"plan").unwrap();
                Self(root)
            }
            fn file(&self) -> PathBuf {
                self.0.join("plan.md")
            }
        }
        impl Drop for Files {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        #[gpui::test]
        fn show_brings_this_windows_view_to_a_presented_pane(cx: &mut TestAppContext) {
            let (harness, cx) = harness(cx, live());
            assert_eq!(view(&harness, cx).0, Some(DESKTOP_WORKSPACE));
            let reply = ask(
                &harness,
                Request::Show {
                    core: LOCAL,
                    workspace: WORKSPACE,
                    tab: Some(FEATURE_TAB),
                    pane: Some(FEATURE_PANE),
                },
                cx,
            );
            assert_eq!(reply, Reply::Done);
            assert_eq!(
                view(&harness, cx),
                (Some(harness.binding), Some(FEATURE_PANE))
            );
        }

        #[gpui::test]
        fn show_refuses_what_this_window_does_not_present_without_moving(cx: &mut TestAppContext) {
            let (harness, cx) = harness(cx, live());
            for (core, workspace, tab, pane) in [
                (PENGUIN, WORKSPACE, None, None),
                (LOCAL, [77; 32], None, None),
                (LOCAL, WORKSPACE, Some([77; 32]), None),
                (LOCAL, WORKSPACE, Some(ROOT_TAB), Some(FEATURE_PANE)),
            ] {
                let request = Request::Show {
                    core,
                    workspace,
                    tab,
                    pane,
                };
                assert_eq!(
                    ask(&harness, request, cx),
                    Reply::Refused(Refusal::NotShown)
                );
                assert_eq!(view(&harness, cx).0, Some(DESKTOP_WORKSPACE));
            }
        }

        #[gpui::test]
        fn open_hands_a_local_sessions_file_to_its_default_application(cx: &mut TestAppContext) {
            let files = Files::new();
            let (harness, cx) = harness(cx, live());
            let reply = ask(&harness, open(LOCAL, ROOT_PANE, &files.file(), false), cx);
            assert_eq!(reply, Reply::Done);
            let opened = cx.opened_url().expect("the file was opened");
            assert!(
                opened.starts_with("file://") && opened.ends_with("/plan.md"),
                "{opened}"
            );
            assert_eq!(
                view(&harness, cx).0,
                Some(DESKTOP_WORKSPACE),
                "opening a file moves no view"
            );
        }

        #[gpui::test]
        fn open_refuses_another_core_pane_or_session(cx: &mut TestAppContext) {
            let files = Files::new();
            let (harness, cx) = harness(cx, live());
            for request in [
                open(PENGUIN, ROOT_PANE, &files.file(), false),
                open(LOCAL, [77; 32], &files.file(), false),
                Request::Open {
                    session: SessionContext {
                        core: LOCAL,
                        pane: ROOT_PANE,
                        session: [43; 32],
                    },
                    path: files.file(),
                    preview: false,
                },
            ] {
                assert_eq!(
                    ask(&harness, request, cx),
                    Reply::Refused(Refusal::NotShown)
                );
            }
            assert_eq!(cx.opened_url(), None);
        }

        #[gpui::test]
        fn open_refuses_a_path_that_names_no_regular_file(cx: &mut TestAppContext) {
            let files = Files::new();
            let (harness, cx) = harness(cx, live());
            for path in [
                files.0.join("missing.md"),
                files.0.clone(),
                PathBuf::from("plan.md"),
            ] {
                for preview in [false, true] {
                    assert_eq!(
                        ask(&harness, open(LOCAL, ROOT_PANE, &path, preview), cx),
                        Reply::Refused(Refusal::FileUnavailable),
                        "{}",
                        path.display()
                    );
                }
            }
            assert_eq!(cx.opened_url(), None);
        }

        /// The account cannot open the file, as for one without read permission. The native
        /// identity adapter's own tests cover the operating system's refusal.
        #[gpui::test]
        fn open_refuses_a_file_this_account_has_no_authority_to_read(cx: &mut TestAppContext) {
            let files = Files::new();
            let (harness, cx) = harness_constructing(
                cx,
                live(),
                &PaneConstruction::testing(),
                TestTerminalSessionFactory::new(TestTerminalSessionRecords::default()),
                LocalFilesystemAuthority::testing_with_failure(
                    crate::platform::local_filesystem::LocalFilesystemError::PermissionDenied,
                ),
            );
            for preview in [false, true] {
                assert_eq!(
                    ask(&harness, open(LOCAL, ROOT_PANE, &files.file(), preview), cx),
                    Reply::Refused(Refusal::FileUnavailable)
                );
            }
            assert_eq!(cx.opened_url(), None);
            assert_eq!(view(&harness, cx).0, Some(DESKTOP_WORKSPACE));
        }

        /// File validation that waits until the test releases it, as on an unresponsive network
        /// mount, and then finds the file unreadable.
        fn gated() -> (LocalFilesystemAuthority, std::sync::mpsc::Sender<()>) {
            let (release, gate) = std::sync::mpsc::channel();
            (
                LocalFilesystemAuthority::testing_gated(
                    gate,
                    crate::platform::local_filesystem::LocalFilesystemError::PermissionDenied,
                ),
                release,
            )
        }

        #[gpui::test]
        fn a_file_check_that_blocks_never_holds_the_window(cx: &mut TestAppContext) {
            let files = Files::new();
            let (filesystem, release) = gated();
            let (harness, cx) = harness_constructing(
                cx,
                live(),
                &PaneConstruction::testing(),
                TestTerminalSessionFactory::new(TestTerminalSessionRecords::default()),
                filesystem,
            );
            let context = context();
            let blocked = submit(
                &harness.manager,
                open(LOCAL, ROOT_PANE, &files.file(), false),
                &context,
                cx,
            );
            cx.run_until_parked();
            assert!(blocked.borrow().is_none(), "the check is still blocked");
            // The window keeps answering while the check waits.
            let shown = ask_with(
                &harness.manager,
                Request::Show {
                    core: LOCAL,
                    workspace: WORKSPACE,
                    tab: None,
                    pane: Some(FEATURE_PANE),
                },
                &context,
                cx,
            );
            assert_eq!(shown, Some(Reply::Done));
            release.send(()).unwrap();
            assert_eq!(
                settle(&blocked, cx),
                Some(Reply::Refused(Refusal::FileUnavailable))
            );
        }

        #[gpui::test]
        fn a_session_that_ends_during_its_file_check_opens_nothing(cx: &mut TestAppContext) {
            let files = Files::new();
            let (filesystem, release) = gated();
            let (harness, cx) = harness_constructing(
                cx,
                live(),
                &PaneConstruction::testing(),
                TestTerminalSessionFactory::new(TestTerminalSessionRecords::default()),
                filesystem,
            );
            let blocked = submit(
                &harness.manager,
                open(LOCAL, ROOT_PANE, &files.file(), true),
                &context(),
                cx,
            );
            let mut replaced = live();
            replaced.revision = 2;
            if let Some(close) = &mut replaced.close {
                close.sessions[0].session = Some([43; 32]);
            }
            harness.publish(replaced, cx);
            release.send(()).unwrap();
            assert_eq!(
                settle(&blocked, cx),
                Some(Reply::Refused(Refusal::NotShown))
            );
            assert_eq!(view(&harness, cx).0, Some(DESKTOP_WORKSPACE));
            assert_eq!(cx.opened_url(), None);
        }

        #[gpui::test]
        fn file_checks_beyond_the_bound_are_refused_as_busy(cx: &mut TestAppContext) {
            let files = Files::new();
            let (filesystem, release) = gated();
            let (harness, cx) = harness_constructing(
                cx,
                live(),
                &PaneConstruction::testing(),
                TestTerminalSessionFactory::new(TestTerminalSessionRecords::default()),
                filesystem,
            );
            let context = context();
            let blocked: Vec<_> = (0..4)
                .map(|_| {
                    submit(
                        &harness.manager,
                        open(LOCAL, ROOT_PANE, &files.file(), false),
                        &context,
                        cx,
                    )
                })
                .collect();
            assert_eq!(
                ask_with(
                    &harness.manager,
                    open(LOCAL, ROOT_PANE, &files.file(), false),
                    &context,
                    cx,
                ),
                Some(Reply::Refused(Refusal::Busy))
            );
            for _ in &blocked {
                release.send(()).unwrap();
            }
            for answer in &blocked {
                assert_eq!(
                    settle(answer, cx),
                    Some(Reply::Refused(Refusal::FileUnavailable))
                );
            }
        }

        #[gpui::test]
        fn nothing_acts_after_the_clients_deadline(cx: &mut TestAppContext) {
            let files = Files::new();
            let (harness, cx) = harness(cx, live());
            let task = cx.update(|window, cx| {
                harness.manager.update(cx, |manager, cx| {
                    manager.answer_desktop_request(
                        open(LOCAL, ROOT_PANE, &files.file(), false),
                        Instant::now(),
                        &context(),
                        window,
                        cx,
                    )
                })
            });
            let answer: Answer = Rc::default();
            let settled = Rc::clone(&answer);
            cx.update(|_, cx| {
                cx.spawn(async move |_| *settled.borrow_mut() = Some(task.await))
                    .detach()
            });
            assert_eq!(settle(&answer, cx), None);
            assert_eq!(cx.opened_url(), None);
        }

        /// A preview that records each file it presents.
        #[derive(Clone, Default)]
        struct RecordingPreview(Rc<RefCell<Vec<PathBuf>>>);
        impl FilePreviewPanel for RecordingPreview {
            fn preview_file(&mut self, path: &Path) -> Result<(), FilePreviewError> {
                self.0.borrow_mut().push(path.to_owned());
                Ok(())
            }
            fn dismiss(&mut self) {}
        }
        impl FilePreviewFactory for RecordingPreview {
            fn create(&self) -> Box<dyn FilePreviewPanel> {
                Box::new(self.clone())
            }
        }

        #[gpui::test]
        fn preview_shows_the_sessions_pane_and_presents_its_file(cx: &mut TestAppContext) {
            let files = Files::new();
            let preview = RecordingPreview::default();
            let construction = PaneConstruction::new(
                Rc::new(GpuiTerminalKeyInputAdapterFactory::default()),
                Rc::new(
                    crate::platform::terminal_accessibility::testing::RecordingAccessibilityFactory::default(),
                ),
                crate::terminal::native_services::NativeServiceAdapters {
                    file_preview: Rc::new(preview.clone()),
                    ..crate::terminal::native_services::testing::adapters()
                },
                PaneLifecycleDependencies::testing(),
            );
            let (harness, cx) = harness_constructing(
                cx,
                live(),
                &construction,
                TestTerminalSessionFactory::new(TestTerminalSessionRecords::default())
                    .with_client_filesystem(crate::runtime::local_filesystem()),
                crate::runtime::local_filesystem(),
            );
            let reply = ask(&harness, open(LOCAL, FEATURE_PANE, &files.file(), true), cx);
            assert_eq!(reply, Reply::Done);
            assert_eq!(*preview.0.borrow(), [files.file()]);
            assert_eq!(
                view(&harness, cx),
                (Some(harness.binding), Some(FEATURE_PANE))
            );
            assert_eq!(cx.opened_url(), None);
        }

        /// A file on a mount that can stall after its check must not freeze the window, so a
        /// preview checks and resolves the file only on the worker.
        #[gpui::test]
        fn preview_touches_no_file_on_the_windows_thread(cx: &mut TestAppContext) {
            let files = Files::new();
            let preview = RecordingPreview::default();
            let construction = PaneConstruction::new(
                Rc::new(GpuiTerminalKeyInputAdapterFactory::default()),
                Rc::new(
                    crate::platform::terminal_accessibility::testing::RecordingAccessibilityFactory::default(),
                ),
                crate::terminal::native_services::NativeServiceAdapters {
                    file_preview: Rc::new(preview.clone()),
                    ..crate::terminal::native_services::testing::adapters()
                },
                PaneLifecycleDependencies::testing(),
            );
            let checks = Arc::new(std::sync::Mutex::new(Vec::new()));
            let releases = Arc::new(std::sync::Mutex::new(Vec::new()));
            let (harness, cx) = harness_constructing(
                cx,
                live(),
                &construction,
                TestTerminalSessionFactory::new(TestTerminalSessionRecords::default())
                    .with_client_filesystem(crate::runtime::local_filesystem()),
                LocalFilesystemAuthority::testing_observed(
                    &crate::runtime::local_filesystem(),
                    Arc::clone(&checks),
                    Arc::clone(&releases),
                ),
            );
            let window_thread = std::thread::current().id();
            let reply = ask(&harness, open(LOCAL, FEATURE_PANE, &files.file(), true), cx);
            assert_eq!(reply, Reply::Done);
            assert_eq!(*preview.0.borrow(), [files.file()]);
            // A refused preview returns its file the same way.
            let mut ended = live();
            ended.revision = 2;
            if let Some(close) = &mut ended.close {
                close.sessions[0].session = Some([43; 32]);
            }
            harness.publish(ended, cx);
            assert_eq!(
                ask(&harness, open(LOCAL, ROOT_PANE, &files.file(), true), cx),
                Reply::Refused(Refusal::NotShown)
            );
            let checks = checks.lock().unwrap().clone();
            assert!(!checks.is_empty(), "the worker checked the file");
            assert!(
                checks.iter().all(|thread| *thread != window_thread),
                "the window's thread checked the file"
            );
            // Every handle the checks opened closes, and none on the window's thread.
            let started = Instant::now();
            while releases.lock().unwrap().len() < checks.len() {
                assert!(
                    started.elapsed() < Duration::from_secs(5),
                    "a file handle stayed open"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(
                releases
                    .lock()
                    .unwrap()
                    .iter()
                    .all(|thread| *thread != window_thread),
                "the window's thread closed a file handle"
            );
        }

        #[gpui::test]
        fn preview_without_a_file_preview_is_refused(cx: &mut TestAppContext) {
            let files = Files::new();
            // The testing File Preview reports its platform unavailable.
            let (harness, cx) = harness_constructing(
                cx,
                live(),
                &PaneConstruction::testing(),
                TestTerminalSessionFactory::new(TestTerminalSessionRecords::default())
                    .with_client_filesystem(crate::runtime::local_filesystem()),
                crate::runtime::local_filesystem(),
            );
            assert_eq!(
                ask(&harness, open(LOCAL, ROOT_PANE, &files.file(), true), cx),
                Reply::Refused(Refusal::PreviewUnavailable)
            );
        }

        /// A paired route's Panes, which carry no local filesystem authority.
        struct RemotePanes(Rc<ScriptedPanes>);
        impl crate::ui::workspaces::WorkspacePaneOpener for RemotePanes {
            fn open(
                &self,
                pane: [u8; 32],
            ) -> Option<crate::ui::workspaces::WorkspacePaneSubscription> {
                self.0.open(pane)
            }
            fn placeholder(&self) -> WorkspaceTerminalSessionFactory {
                self.0.placeholder()
            }
        }

        #[gpui::test]
        fn a_remote_sessions_path_never_opens_a_local_file(cx: &mut TestAppContext) {
            let files = Files::new();
            let (manager, _, cx) = workspace_manager(cx);
            let edits = Rc::new(ScriptedEdits::new(Some(live())));
            cx.update(|window, cx| {
                manager.update(cx, |manager, cx| {
                    let penguin = super::super::named_route("penguin");
                    let source = crate::ui::core_worktrees::Client::route_source(penguin, cx);
                    source.replace_transport(Rc::clone(&edits) as Rc<_>);
                    let session_factory = WorkspaceTerminalSessionFactory::new_core(Rc::new(
                        TestTerminalSessionFactory::new(TestTerminalSessionRecords::default()),
                    ));
                    let key = manager.present_core_workspaces(
                        MachineOrigin::Direct(crate::ui::workspaces::DirectMachine {
                            route: penguin,
                            name: "penguin".into(),
                        }),
                        source,
                        WorkspacePaneSessions::with_opener(
                            Rc::new(RemotePanes(ScriptedPanes::new(session_factory))) as Rc<_>,
                            &PaneConstruction::testing(),
                        ),
                        window,
                        cx,
                    );
                    manager.sync_workspaces(key, window, cx);
                });
            });
            cx.run_until_parked();
            for preview in [false, true] {
                let reply = ask_with(
                    &manager,
                    open(PENGUIN, ROOT_PANE, &files.file(), preview),
                    &context(),
                    cx,
                );
                assert_eq!(reply, Some(Reply::Refused(Refusal::RemoteSession)));
            }
            assert_eq!(cx.opened_url(), None);
        }
    }

    struct Harness {
        manager: Entity<WorkspaceManager>,
        edits: Rc<ScriptedEdits>,
        binding: WorkspaceId,
        /// What the Panes' Terminal Sessions were asked.
        sessions: TestTerminalSessionRecords,
    }

    const OTHER_WORKSPACE: [u8; 32] = [61; 32];
    const OTHER_TAB: [u8; 32] = [62; 32];
    const OTHER_PANE: [u8; 32] = [63; 32];

    /// `inventory` with the server's other Workspace first, outside every repository.
    fn with_other(mut inventory: Inventory) -> Inventory {
        inventory.workspaces.insert(
            0,
            Workspace {
                id: OTHER_WORKSPACE,
                name: "Other".to_owned(),
                name_version: 0,
                group: None,
                group_version: 0,
                pin_version: 0,
                pinned_directory: None,
                root_tab: OTHER_TAB,
                tabs: vec![Tab {
                    worktree: None,
                    worktree_membership: spaceterm_core::hierarchy::WorktreeMembership::Following,
                    worktree_repository: None,
                    id: OTHER_TAB,
                    root_pane: OTHER_PANE,
                    panes: vec![pane(OTHER_PANE, "/srv/elsewhere")],
                }],
            },
        );
        if let Some(close) = inventory.close.as_mut() {
            close
                .sessions
                .push(spaceterm_core::hierarchy::ConfirmedPane {
                    id: OTHER_PANE,
                    session: None,
                });
        }
        inventory
    }

    impl Harness {
        /// The server publishes `inventory` beside its other Workspace, and the window reads it.
        fn publish(&self, inventory: Inventory, cx: &mut VisualTestContext) {
            self.edits.set_inventory(with_other(inventory));
            cx.update(|window, cx| {
                self.manager.update(cx, |manager, cx| {
                    manager.sync_workspaces(MachineKey::LOCAL, window, cx)
                });
            });
            cx.run_until_parked();
        }

        fn row(&self, cx: &mut VisualTestContext) -> WorkspaceRowViewModel {
            cx.update(|_, cx| {
                self.manager
                    .read(cx)
                    .sidebar_rows(cx)
                    .into_iter()
                    .find(|row| row.workspace_id == self.binding)
                    .expect("the Workspace has a row")
            })
        }

        /// Each Pane's Repository Status caption, as its Pane presents it.
        fn captions(&self, cx: &mut VisualTestContext) -> Vec<Option<String>> {
            cx.update(|_, cx| {
                let manager = self.manager.read(cx);
                let tabs = manager
                    .workspaces
                    .workspace(self.binding)
                    .expect("the Workspace")
                    .payload()
                    .read(cx);
                tabs.terminal_panes(cx)
                    .map(|(_, _, pane)| pane.caption().repository.map(|caption| caption.branch))
                    .collect()
            })
        }
    }

    fn harness(cx: &mut TestAppContext, initial: Inventory) -> (Harness, &mut VisualTestContext) {
        let records = TestTerminalSessionRecords::default();
        harness_recording(
            cx,
            initial,
            &PaneConstruction::testing(),
            TestTerminalSessionFactory::new(records.clone()),
            records,
            crate::runtime::local_filesystem(),
        )
    }

    /// [`harness`] whose Panes are built by `construction` over `sessions`, with the
    /// account-local route's filesystem authority `local_files`.
    fn harness_constructing<'a>(
        cx: &'a mut TestAppContext,
        initial: Inventory,
        construction: &PaneConstruction,
        sessions: TestTerminalSessionFactory,
        local_files: LocalFilesystemAuthority,
    ) -> (Harness, &'a mut VisualTestContext) {
        harness_recording(
            cx,
            initial,
            construction,
            sessions,
            TestTerminalSessionRecords::default(),
            local_files,
        )
    }

    /// [`harness_constructing`] whose `sessions` record what they are asked in `records`.
    fn harness_recording<'a>(
        cx: &'a mut TestAppContext,
        initial: Inventory,
        construction: &PaneConstruction,
        sessions: TestTerminalSessionFactory,
        records: TestTerminalSessionRecords,
        local_files: LocalFilesystemAuthority,
    ) -> (Harness, &'a mut VisualTestContext) {
        let (manager, _, cx) = serverless_workspace_manager(cx);
        let edits = Rc::new(ScriptedEdits::new(Some(with_other(initial))));
        let session_factory = WorkspaceTerminalSessionFactory::new_core(Rc::new(sessions));
        cx.update(|window, cx| {
            manager.update(cx, |manager, cx| {
                manager.present_workspaces(
                    WorkspaceEditSource::new(Rc::clone(&edits) as Rc<_>),
                    WorkspacePaneSessions::with_opener(
                        ScriptedPanes::with_local_files(session_factory, local_files) as Rc<_>,
                        construction,
                    ),
                    window,
                    cx,
                );
                manager.sync_workspaces(MachineKey::LOCAL, window, cx);
                // The person attaches this Workspace, then returns to the other one, so this
                // one is inactive.
                manager.attach_detached_workspace(MachineKey::LOCAL, WORKSPACE, window, cx);
                manager.activate_workspace(WorkspaceId::new(1), window, cx);
            });
        });
        cx.run_until_parked();
        let binding = manager
            .read_with(cx, |manager, _| {
                manager
                    .binding
                    .local()
                    .and_then(|binding| binding.local(WORKSPACE))
            })
            .expect("the published Workspace joins the sidebar");
        (
            Harness {
                manager,
                edits,
                binding,
                sessions: records,
            },
            cx,
        )
    }

    /// Presents `initial` as the Workspaces of penguin's paired server, whose writer accepts
    /// Worktree writes and records each Worktree read it is asked.
    fn paired_harness(
        cx: &mut TestAppContext,
        initial: Inventory,
    ) -> (
        Harness,
        Rc<ScriptedEdits>,
        Arc<crate::ui::core_worktrees::testing::ScriptedReads>,
        &mut VisualTestContext,
    ) {
        let (manager, sessions, cx) = workspace_manager(cx);
        let edits = Rc::new(ScriptedEdits::new(Some(initial)));
        let reads = crate::ui::core_worktrees::testing::ScriptedReads::new("~/{branch}");
        cx.update(|window, cx| {
            crate::ui::core_worktrees::testing::present_direct(
                super::named_route("penguin"),
                Rc::clone(&edits),
                Arc::clone(&reads),
                cx,
            );
            manager.update(cx, |manager, cx| {
                present_penguin(manager, &edits, window, cx);
            });
        });
        cx.run_until_parked();
        let binding = manager
            .read_with(cx, |manager, _| {
                manager
                    .workspaces
                    .iter()
                    .map(|workspace| workspace.id())
                    .find(|id| manager.has_workspace(*id) && !manager.is_local_core_workspace(*id))
            })
            .expect("penguin's Workspace joins the sidebar");
        (
            Harness {
                manager,
                edits: Rc::clone(&edits),
                binding,
                sessions,
            },
            edits,
            reads,
            cx,
        )
    }

    /// Presents penguin's Workspaces in `manager`'s window, read through `edits`. Penguin's writer
    /// queues through the window's interactions, as a connected route's does.
    fn present_penguin(
        manager: &mut WorkspaceManager,
        edits: &Rc<ScriptedEdits>,
        window: &mut Window,
        cx: &mut Context<WorkspaceManager>,
    ) {
        let penguin = super::named_route("penguin");
        let session_factory = WorkspaceTerminalSessionFactory::new_core(Rc::new(
            TestTerminalSessionFactory::new(TestTerminalSessionRecords::default()),
        ));
        // As launch does, the window presents the route through its one source.
        let source = crate::ui::core_worktrees::Client::route_source(penguin, cx);
        source.replace_transport(Rc::clone(edits) as Rc<_>);
        let key = manager.present_core_workspaces(
            MachineOrigin::Direct(crate::ui::workspaces::DirectMachine {
                route: penguin,
                name: "penguin".into(),
            }),
            source.clone(),
            WorkspacePaneSessions::with_opener(
                ScriptedPanes::new(session_factory) as Rc<_>,
                &PaneConstruction::testing(),
            ),
            window,
            cx,
        );
        manager.sync_workspaces(key, window, cx);
    }

    /// Closes `cx`'s window, as Cmd+Q does while SpaceTerm keeps running.
    fn close_window(cx: &mut VisualTestContext) {
        cx.update(|window, _| window.remove_window());
        cx.run_until_parked();
    }

    /// A Workspace Window SpaceTerm opens over `edits`, as after Cmd+Q closed the last one, or
    /// in a relaunched process when `edits` is [`ScriptedEdits::relaunched`].
    fn reopened_window(edits: &Rc<ScriptedEdits>, cx: &VisualTestContext) -> VisualTestContext {
        let mut app = cx.cx.clone();
        let session_factory: Rc<dyn TerminalSessionFactory> = Rc::new(
            core_sessions(TestTerminalSessionRecords::default()).with_fallback_title("zsh"),
        );
        let handle = app.add_window(|window, cx| {
            local_core_manager(
                session_factory,
                std::env::temp_dir(),
                workspace_adapters(),
                SidebarState::Expanded,
                window,
                cx,
            )
        });
        let edits = Rc::clone(edits);
        handle
            .update(&mut app, |manager, window, cx| {
                present_penguin(manager, &edits, window, cx);
            })
            .expect("the reopened window is open");
        let reopened = VisualTestContext::from_window(handle.into(), &app);
        reopened.run_until_parked();
        reopened
    }

    /// A Workspace Window in a relaunched process, which starts with none of this process's
    /// routes, over `edits`, which is [`ScriptedEdits::relaunched`].
    fn relaunched_window(edits: &Rc<ScriptedEdits>, cx: &VisualTestContext) -> VisualTestContext {
        cx.cx
            .update(crate::ui::core_worktrees::testing::forget_routes);
        reopened_window(edits, cx)
    }

    /// Whether the window shows the alert for a failed Worktree operation nobody else presented.
    fn alerts_worktree_failure(cx: &mut VisualTestContext) -> bool {
        cx.run_until_parked();
        cx.debug_bounds("modal-action-server-worktree-operation-failed-ok")
            .is_some()
    }

    /// Whether the form shows `error` for its Create.
    fn form_reports(error: &str, cx: &mut VisualTestContext) -> bool {
        spaceterm_ui::a11y_testing::A11yTree::read(cx)
            .find_text(error)
            .is_some()
    }

    /// A paired server's Workspace offers New Worktree and Remove Worktree, because that server
    /// runs Git on its own computer.
    #[gpui::test]
    fn a_paired_machine_workspace_should_offer_worktree_writes_through_its_machine(
        cx: &mut TestAppContext,
    ) {
        let (harness, _, _, cx) = paired_harness(cx, published(1, "main", true));
        let row = harness.row(cx);
        let section = row
            .worktrees
            .expect("the repository discloses its Worktrees");
        let removals: Vec<_> = section.rows().map(|row| row.removal).collect();

        assert!(
            row.creates_worktrees,
            "New Worktree reaches penguin's server"
        );
        assert_eq!(
            removals,
            vec![WorktreeRemoval::Main, WorktreeRemoval::Allowed]
        );
    }

    /// The removal alert for the feature Worktree is open when the Root Pane runs `cd` into
    /// another repository. The feature Worktree still exists, so the alert stays.
    #[gpui::test]
    fn an_open_removal_alert_should_survive_the_root_pane_leaving_the_repository(
        cx: &mut TestAppContext,
    ) {
        let close = spaceterm_core::hierarchy::CloseInventory {
            boot: [1; 32],
            sessions: Vec::new(),
            controls: Vec::new(),
        };
        let mut initial = published(1, "main", true);
        initial.close = Some(close.clone());
        let (harness, edits, reads, cx) = paired_harness(cx, initial.clone());
        reads.review_removals_as(spaceterm_core::worktree::Removal {
            boot: close.boot,
            confirmation: [5; 32],
            root: MAIN_ROOT.into(),
            path: FEATURE_ROOT.into(),
            changes: false,
            submodules: false,
            tabs: initial.affected_worktree_tabs(
                std::path::Path::new(MAIN_ROOT),
                std::path::Path::new(FEATURE_ROOT),
            ),
        });
        let feature = harness
            .row(cx)
            .worktrees
            .and_then(|section| {
                section
                    .rows()
                    .find(|row| row.name.as_ref() == "app-feature")
                    .map(|row| row.worktree_id)
            })
            .expect("the feature Worktree has a row");
        cx.update(|window, cx| {
            window.activate_window();
            harness.manager.update(cx, |manager, cx| {
                manager.request_machine_worktree_removal(harness.binding, feature, window, cx);
            })
        });
        cx.run_until_parked();
        let asked = cx
            .debug_bounds("modal-action-worktree-removal-confirm")
            .is_some();

        let mut moved = published(2, "main", true);
        moved.close = Some(close);
        moved.workspaces[0].tabs[0].panes[0].repository_directory = Some("/srv/other".into());
        if let Some(snapshot) = &mut moved.repositories {
            let mut other = facts("/srv/other", "main", &[record("/srv/other", "main", false)]);
            other.worktrees.as_mut().unwrap().main_root = "/srv/other".into();
            snapshot.directories.push(other);
        }
        edits.set_inventory(moved);
        cx.update(|window, cx| {
            harness.manager.update(cx, |manager, cx| {
                for key in manager.binding.keys() {
                    manager.sync_workspaces(key, window, cx);
                }
            })
        });
        cx.run_until_parked();

        assert!(asked, "the removal alert opened");
        assert!(
            cx.debug_bounds("modal-action-worktree-removal-confirm")
                .is_some(),
            "the alert stays open"
        );
        assert!(
            cx.debug_bounds("modal-action-worktree-removal-failed-ok")
                .is_none(),
            "nothing says the Worktree was removed"
        );

        // Git then removes the feature Worktree, so the alert closes and says so.
        let mut removed = published(3, "main", false);
        removed.close = initial.close;
        edits.set_inventory(removed);
        cx.update(|window, cx| {
            harness.manager.update(cx, |manager, cx| {
                for key in manager.binding.keys() {
                    manager.sync_workspaces(key, window, cx);
                }
            })
        });
        cx.run_until_parked();

        assert!(
            cx.debug_bounds("modal-action-worktree-removal-confirm")
                .is_none()
        );
        assert!(
            cx.debug_bounds("modal-action-worktree-removal-failed-ok")
                .is_some()
        );
    }

    /// While Git removes one Worktree, Remove is unavailable on every Worktree row, because one
    /// removal runs at a time.
    #[gpui::test]
    fn remove_should_be_unavailable_while_another_removal_runs(cx: &mut TestAppContext) {
        let close = spaceterm_core::hierarchy::CloseInventory {
            boot: [1; 32],
            sessions: Vec::new(),
            controls: Vec::new(),
        };
        let mut initial = published(1, "main", true);
        initial.close = Some(close.clone());
        let (harness, edits, reads, cx) = paired_harness(cx, initial.clone());
        reads.review_removals_as(spaceterm_core::worktree::Removal {
            boot: close.boot,
            confirmation: [5; 32],
            root: MAIN_ROOT.into(),
            path: FEATURE_ROOT.into(),
            changes: false,
            submodules: false,
            tabs: initial.affected_worktree_tabs(
                std::path::Path::new(MAIN_ROOT),
                std::path::Path::new(FEATURE_ROOT),
            ),
        });
        let removal = |cx: &mut VisualTestContext| {
            harness
                .row(cx)
                .worktrees
                .and_then(|section| {
                    section
                        .rows()
                        .find(|row| row.name.as_ref() == "app-feature")
                        .map(|row| (row.worktree_id, row.removal))
                })
                .expect("the feature Worktree has a row")
        };
        let (feature, before) = removal(cx);
        cx.update(|window, cx| {
            window.activate_window();
            harness.manager.update(cx, |manager, cx| {
                manager.request_machine_worktree_removal(harness.binding, feature, window, cx);
            })
        });
        cx.run_until_parked();

        click("modal-action-worktree-removal-confirm", cx);
        let running = removal(cx).1;
        edits.answer(spaceterm_core::hierarchy::Outcome::Accepted { target: [1; 32] });
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(100));
        cx.run_until_parked();

        assert_eq!(
            (before, running, removal(cx).1),
            (
                WorktreeRemoval::Allowed,
                WorktreeRemoval::RemovalRunning,
                WorktreeRemoval::Allowed
            )
        );
    }

    /// A removal that discards changes and submodules and closes Tabs in other Workspaces gets
    /// the specific confirmation. It names everything `--force` deletes.
    #[gpui::test]
    fn the_specific_removal_confirmation_should_name_submodule_directories(
        cx: &mut TestAppContext,
    ) {
        use spaceterm_core::hierarchy::ConfirmedPane;
        use spaceterm_core::worktree::AffectedTab;

        let close = spaceterm_core::hierarchy::CloseInventory {
            boot: [1; 32],
            sessions: Vec::new(),
            controls: Vec::new(),
        };
        let mut initial = published(1, "main", true);
        initial.close = Some(close.clone());
        let (harness, _, reads, cx) = paired_harness(cx, initial);
        // Tabs in two Workspaces this window doesn't present, each with a running Session.
        let tab = |id: u8| AffectedTab {
            workspace: [id; 32],
            tab: [id; 32],
            panes: vec![ConfirmedPane {
                id: [id; 32],
                session: Some([id; 32]),
            }],
        };
        reads.review_removals_as(spaceterm_core::worktree::Removal {
            boot: close.boot,
            confirmation: [5; 32],
            root: MAIN_ROOT.into(),
            path: FEATURE_ROOT.into(),
            changes: true,
            submodules: true,
            tabs: vec![tab(40), tab(41)],
        });
        let feature = harness
            .row(cx)
            .worktrees
            .and_then(|section| {
                section
                    .rows()
                    .find(|row| row.name.as_ref() == "app-feature")
                    .map(|row| row.worktree_id)
            })
            .expect("the feature Worktree has a row");

        cx.update(|window, cx| {
            window.activate_window();
            harness.manager.update(cx, |manager, cx| {
                manager.request_machine_worktree_removal(harness.binding, feature, window, cx);
            })
        });
        cx.run_until_parked();

        assert!(form_reports(
            "This deletes its uncommitted changes, untracked files, and submodule directories on \u{201C}penguin\u{201D}, closes 2 Tabs, and ends 2 Terminal Sessions for every client. The branch \u{201C}feature\u{201D} is kept.",
            cx
        ));
    }

    /// Git found changes after the removal closed the feature Worktree's Tabs. The alert says
    /// the Tabs closed instead of saying nothing was removed.
    #[gpui::test]
    fn a_removal_that_failed_after_closing_tabs_should_say_they_closed(cx: &mut TestAppContext) {
        let close = spaceterm_core::hierarchy::CloseInventory {
            boot: [1; 32],
            sessions: Vec::new(),
            controls: Vec::new(),
        };
        let mut initial = published(1, "main", true);
        initial.close = Some(close.clone());
        let (harness, edits, reads, cx) = paired_harness(cx, initial.clone());
        let tabs = initial.affected_worktree_tabs(
            std::path::Path::new(MAIN_ROOT),
            std::path::Path::new(FEATURE_ROOT),
        );
        assert!(!tabs.is_empty(), "the feature Worktree has a Tab");
        reads.review_removals_as(spaceterm_core::worktree::Removal {
            boot: close.boot,
            confirmation: [5; 32],
            root: MAIN_ROOT.into(),
            path: FEATURE_ROOT.into(),
            changes: false,
            submodules: false,
            tabs,
        });
        let feature = harness
            .row(cx)
            .worktrees
            .and_then(|section| {
                section
                    .rows()
                    .find(|row| row.name.as_ref() == "app-feature")
                    .map(|row| row.worktree_id)
            })
            .expect("the feature Worktree has a row");
        cx.update(|window, cx| {
            window.activate_window();
            harness.manager.update(cx, |manager, cx| {
                manager.request_machine_worktree_removal(harness.binding, feature, window, cx);
            })
        });
        cx.run_until_parked();
        click("modal-action-worktree-removal-confirm", cx);

        answer_worktree(
            &edits,
            spaceterm_core::worktree::Error::ChangedAfterClosing,
            cx,
        );

        assert!(form_reports(
            "Git kept the Worktree because it changed after its Tabs closed and their Terminal Sessions ended. Review it before removing it.",
            cx
        ));
        assert!(!form_reports("Nothing was removed.", cx));
    }

    /// New Worktree and Remove Worktree on a paired server's Workspace ask that server, over its
    /// own route, about its own paths. This computer's server is never asked and no client-local
    /// Git or filesystem check runs on the other computer's paths.
    #[gpui::test]
    fn paired_machine_worktree_operations_should_read_only_through_that_machine(
        cx: &mut TestAppContext,
    ) {
        use spaceterm_core::worktree::Read;

        let (harness, edits, reads, cx) = paired_harness(cx, published(1, "main", true));
        let feature = harness
            .row(cx)
            .worktrees
            .and_then(|section| {
                section
                    .rows()
                    .find(|row| row.name.as_ref() == "app-feature")
                    .map(|row| row.worktree_id)
            })
            .expect("the feature Worktree has a row");

        cx.update(|window, cx| {
            harness.manager.update(cx, |manager, cx| {
                assert!(manager.new_worktree(harness.binding, window, cx));
                manager.request_machine_worktree_removal(harness.binding, feature, window, cx);
            })
        });
        cx.run_until_parked();

        let mut asked: Vec<_> = reads
            .reads()
            .into_iter()
            .map(|read| match read {
                Read::Context { root } => format!("context {}", root.display()),
                Read::CheckRemoval { root, path } => {
                    format!("check {} {}", root.display(), path.display())
                }
                other => format!("{other:?}"),
            })
            .collect();
        asked.sort();
        assert_eq!(
            asked,
            vec![
                format!("check {MAIN_ROOT} {FEATURE_ROOT}"),
                format!("context {MAIN_ROOT}"),
            ]
        );
        assert!(
            cx.update(|_, cx| cx
                .try_global::<crate::ui::core_worktrees::Client>()
                .is_none()),
            "this computer's server writer is never created for penguin's Worktrees"
        );
        assert_eq!(
            edits.submitted(),
            Vec::new(),
            "nothing is written before review"
        );
    }

    #[gpui::test]
    fn a_new_worktree_uses_the_owning_machines_location(cx: &mut TestAppContext) {
        use spaceterm_core::hierarchy::Mutation;
        use spaceterm_core::worktree::{Branch, BranchName, Operation};
        use spaceterm_ui::a11y_testing::A11yTree;

        // This server uses ~/{branch}; the client's retained default is ~/.worktrees/....
        let (harness, edits, _, cx) = paired_harness(cx, published(1, "main", true));
        cx.update(|window, cx| {
            window.activate_window();
            harness.manager.update(cx, |manager, cx| {
                assert!(manager.new_worktree(harness.binding, window, cx));
            });
        });
        cx.run_until_parked();
        click("new-worktree-name", cx);
        cx.simulate_input("topic/new");
        cx.run_until_parked();
        assert_eq!(
            A11yTree::read(cx).node("Location")["aria"]["value"],
            "~/topic-new"
        );
        click("modal-action-new-worktree-create", cx);
        cx.run_until_parked();
        assert_eq!(
            edits.submitted(),
            [Mutation::Worktree(Operation::Create {
                control: spaceterm_core::hierarchy::CreateControl::Creator,
                workspace: WORKSPACE,
                root: MAIN_ROOT.into(),
                path: "/srv/home/topic-new".into(),
                branch: Branch::New {
                    name: "topic/new".into(),
                    base: BranchName::Local("main".into()),
                },
            })]
        );
    }

    /// Opens the New Worktree form for penguin's Workspace and asks git for `topic/new`.
    fn create_worktree(harness: &Harness, cx: &mut VisualTestContext) {
        create_named_worktree(harness, "topic/new", cx);
    }

    /// Opens the New Worktree form for penguin's Workspace and types `branch`.
    fn open_worktree_form(harness: &Harness, branch: &str, cx: &mut VisualTestContext) {
        cx.update(|window, cx| {
            window.activate_window();
            harness.manager.update(cx, |manager, cx| {
                assert!(manager.new_worktree(harness.binding, window, cx));
            });
        });
        cx.run_until_parked();
        click("new-worktree-name", cx);
        cx.simulate_input(branch);
        cx.run_until_parked();
    }

    /// Opens the New Worktree form for penguin's Workspace and asks git for `branch`.
    fn create_named_worktree(harness: &Harness, branch: &str, cx: &mut VisualTestContext) {
        open_worktree_form(harness, branch, cx);
        click("modal-action-new-worktree-create", cx);
    }

    /// Starts a Create in a form that the person then cancels while the connection is lost. The
    /// Create stays in flight with no form waiting for it.
    fn create_and_abandon(
        harness: &Harness,
        edits: &ScriptedEdits,
        branch: &str,
        cx: &mut VisualTestContext,
    ) {
        create_named_worktree(harness, branch, cx);
        edits.set_connected(false);
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(200));
        cx.run_until_parked();
        click("modal-action-new-worktree-cancel", cx);
        edits.set_connected(true);
        cx.run_until_parked();
    }

    /// Answers the form's Create, which reads the answer on its next poll.
    fn answer_worktree(
        edits: &ScriptedEdits,
        error: spaceterm_core::worktree::Error,
        cx: &mut VisualTestContext,
    ) {
        edits.answer(spaceterm_core::hierarchy::Outcome::WorktreeFailed(error));
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(50));
        cx.run_until_parked();
    }

    #[gpui::test]
    fn a_branch_git_finds_taken_should_be_reported_on_the_branch_name(cx: &mut TestAppContext) {
        use spaceterm_ui::a11y_testing::A11yTree;

        let (harness, edits, _, cx) = paired_harness(cx, published(1, "main", true));
        create_worktree(&harness, cx);

        answer_worktree(&edits, spaceterm_core::worktree::Error::BranchExists, cx);

        let tree = A11yTree::read(cx);
        assert!(
            tree.with_role("Label")
                .iter()
                .any(|node| node["aria"]["value"] == "Branch name already exists."),
            "the name field reports the taken branch"
        );
    }

    /// The form presents its own failed Create. Neither the window, a window reopened after
    /// Cmd+Q, nor a relaunched process presents it again.
    #[gpui::test]
    fn a_failure_the_form_presented_should_never_alert(cx: &mut TestAppContext) {
        let (harness, edits, _, cx) = paired_harness(cx, published(1, "main", true));
        create_worktree(&harness, cx);
        answer_worktree(&edits, spaceterm_core::worktree::Error::BranchExists, cx);
        let reported = form_reports("Branch name already exists.", cx);
        click("modal-action-new-worktree-cancel", cx);
        let alerted = alerts_worktree_failure(cx);

        close_window(cx);
        let mut reopened = reopened_window(&edits, cx);
        let reopened_alerts = alerts_worktree_failure(&mut reopened);
        close_window(&mut reopened);
        let mut relaunched = relaunched_window(&Rc::new(edits.relaunched()), &reopened);

        assert!(reported, "the form reports the taken branch");
        assert!(!alerted);
        assert!(!reopened_alerts, "a reopened window presents nothing");
        assert!(
            !alerts_worktree_failure(&mut relaunched),
            "a relaunched process presents nothing"
        );
        assert!(edits.unseen().is_empty());
    }

    /// The process ends after git's answer arrived but before the form presented it. The
    /// relaunched process alerts once, and never again after that.
    #[gpui::test]
    fn an_answer_a_crash_interrupted_should_alert_once_after_the_relaunch(cx: &mut TestAppContext) {
        let (harness, edits, _, cx) = paired_harness(cx, published(1, "main", true));
        create_worktree(&harness, cx);
        edits.answer(spaceterm_core::hierarchy::Outcome::WorktreeFailed(
            spaceterm_core::worktree::Error::BranchExists,
        ));
        let relaunched = Rc::new(edits.relaunched());
        close_window(cx);

        let mut first = relaunched_window(&relaunched, cx);
        let alerted = alerts_worktree_failure(&mut first);
        click(
            "modal-action-server-worktree-operation-failed-ok",
            &mut first,
        );
        close_window(&mut first);
        let mut reopened = reopened_window(&relaunched, &first);
        let reopened_alerts = alerts_worktree_failure(&mut reopened);
        close_window(&mut reopened);
        let mut later = relaunched_window(&Rc::new(relaunched.relaunched()), &reopened);

        assert!(
            alerted,
            "the relaunched process presents the unseen failure"
        );
        assert!(!reopened_alerts, "a presented failure never returns");
        assert!(!alerts_worktree_failure(&mut later));
    }

    /// A Create whose form closed is still in flight when a second form asks for another. Both
    /// fail: the open form presents its own, and the window alerts the other once that form
    /// closes.
    #[gpui::test]
    fn two_failed_creates_should_each_reach_the_person_once(cx: &mut TestAppContext) {
        let (harness, edits, _, cx) = paired_harness(cx, published(1, "main", true));
        create_and_abandon(&harness, &edits, "topic/one", cx);
        create_named_worktree(&harness, "topic/two", cx);

        answer_worktree(&edits, spaceterm_core::worktree::Error::Location, cx);
        answer_worktree(&edits, spaceterm_core::worktree::Error::BranchExists, cx);
        let reported = form_reports("Branch name already exists.", cx);
        let alerted_behind_the_form = alerts_worktree_failure(cx);
        click("modal-action-new-worktree-cancel", cx);
        let alerted = alerts_worktree_failure(cx);
        let names_the_first = spaceterm_ui::a11y_testing::A11yTree::read(cx)
            .in_order()
            .iter()
            .any(|node| node["aria"].to_string().contains("topic-one"));

        assert_eq!(
            edits.submitted().len(),
            2,
            "both Creates reached the server"
        );
        assert!(reported, "the open form presents its own Create's failure");
        assert!(!alerted_behind_the_form, "the alert waits behind the form");
        assert!(alerted, "the window alerts the Create whose form closed");
        assert!(names_the_first);
        click("modal-action-server-worktree-operation-failed-ok", cx);
        assert!(edits.unseen().is_empty());
    }

    /// An alert still queued behind a dialog when Cmd+Q closes the window has not been seen.
    /// The reopened window presents it once.
    #[gpui::test]
    fn a_queued_alert_should_survive_cmd_q_and_appear_once(cx: &mut TestAppContext) {
        let (harness, edits, _, cx) = paired_harness(cx, published(1, "main", true));
        create_and_abandon(&harness, &edits, "topic/one", cx);
        open_worktree_form(&harness, "topic/two", cx);
        answer_worktree(&edits, spaceterm_core::worktree::Error::Location, cx);
        let queued = !alerts_worktree_failure(cx) && edits.unseen().len() == 1;

        close_window(cx);
        let mut reopened = reopened_window(&edits, cx);
        let alerted = alerts_worktree_failure(&mut reopened);
        click(
            "modal-action-server-worktree-operation-failed-ok",
            &mut reopened,
        );
        close_window(&mut reopened);
        let mut again = reopened_window(&edits, &reopened);
        let alerted_again = alerts_worktree_failure(&mut again);
        close_window(&mut again);
        let mut relaunched = relaunched_window(&Rc::new(edits.relaunched()), &again);

        assert!(queued, "the alert waits behind the open form");
        assert!(alerted, "the reopened window presents the queued failure");
        assert!(!alerted_again);
        assert!(!alerts_worktree_failure(&mut relaunched));
    }

    /// The server stopped before it could confirm a Create. The form closes and the window asks
    /// the person to check the Worktree, once.
    #[gpui::test]
    fn an_interrupted_create_should_ask_for_a_check_once(cx: &mut TestAppContext) {
        let (harness, edits, _, cx) = paired_harness(cx, published(1, "main", true));
        create_worktree(&harness, cx);
        answer_worktree(&edits, spaceterm_core::worktree::Error::Interrupted, cx);
        let form_closed = cx
            .debug_bounds("modal-action-new-worktree-create")
            .is_none();
        let asked = cx
            .debug_bounds("modal-action-server-worktree-interrupted-ok")
            .is_some();
        click("modal-action-server-worktree-interrupted-ok", cx);
        close_window(cx);
        let mut reopened = reopened_window(&edits, cx);
        reopened.run_until_parked();

        assert!(form_closed);
        assert!(asked, "the window asks the person to check the Worktree");
        assert!(
            reopened
                .debug_bounds("modal-action-server-worktree-interrupted-ok")
                .is_none()
        );
        assert!(edits.unseen().is_empty());
    }

    /// The person never answers an alert before Cmd+Q closes its window and SpaceTerm relaunches,
    /// so the failure shows again, once.
    #[gpui::test]
    fn an_unanswered_alert_should_show_again_after_a_relaunch(cx: &mut TestAppContext) {
        use spaceterm_core::worktree::{Branch, BranchName, Operation};

        let (_, edits, _, cx) = paired_harness(cx, published(1, "main", true));
        edits.submit_for_recovery(spaceterm_core::hierarchy::Mutation::Worktree(
            Operation::Create {
                control: spaceterm_core::hierarchy::CreateControl::Creator,
                workspace: WORKSPACE,
                root: MAIN_ROOT.into(),
                path: "/srv/home/topic-unanswered".into(),
                branch: Branch::New {
                    name: "topic/unanswered".into(),
                    base: BranchName::Local("main".into()),
                },
            },
        ));
        edits.answer(spaceterm_core::hierarchy::Outcome::WorktreeFailed(
            spaceterm_core::worktree::Error::BranchExists,
        ));
        let opened = alerts_worktree_failure(cx);
        close_window(cx);
        let relaunched = Rc::new(edits.relaunched());

        let mut first = relaunched_window(&relaunched, cx);
        let shown_again = alerts_worktree_failure(&mut first);
        click(
            "modal-action-server-worktree-operation-failed-ok",
            &mut first,
        );
        close_window(&mut first);
        let mut later = relaunched_window(&Rc::new(relaunched.relaunched()), &first);

        assert!(opened, "the alert opened");
        assert!(shown_again, "an unanswered alert was never seen");
        assert!(
            !alerts_worktree_failure(&mut later),
            "an answered alert never returns"
        );
    }

    /// The form shows its failure, but the window closes before the person responds to the form.
    /// The failure was never answered, so the next window alerts it once.
    #[gpui::test]
    fn a_form_closed_without_a_response_should_hand_its_failure_back(cx: &mut TestAppContext) {
        let (harness, edits, _, cx) = paired_harness(cx, published(1, "main", true));
        create_worktree(&harness, cx);
        answer_worktree(&edits, spaceterm_core::worktree::Error::BranchExists, cx);
        let reported = form_reports("Branch name already exists.", cx);

        close_window(cx);
        let mut reopened = reopened_window(&edits, cx);
        let alerted = alerts_worktree_failure(&mut reopened);
        click(
            "modal-action-server-worktree-operation-failed-ok",
            &mut reopened,
        );
        close_window(&mut reopened);
        let mut again = reopened_window(&edits, &reopened);

        assert!(reported, "the form showed the failure");
        assert!(
            alerted,
            "the next window presents what the person never answered"
        );
        assert!(!alerts_worktree_failure(&mut again));
    }

    /// A New Worktree Location change fails after Settings closed or moved to another server, so
    /// Settings never showed it. The window alerts it once, and records it once the person
    /// answers that alert.
    #[gpui::test]
    fn a_location_failure_settings_never_showed_should_alert_once(cx: &mut TestAppContext) {
        let (_, edits, _, cx) = paired_harness(cx, published(1, "main", true));
        edits.submit_for_recovery(spaceterm_core::hierarchy::Mutation::Worktree(
            spaceterm_core::worktree::Operation::SetLocation {
                version: 0,
                template: "~/elsewhere/{branch}".into(),
            },
        ));
        edits.answer(spaceterm_core::hierarchy::Outcome::WorktreeFailed(
            spaceterm_core::worktree::Error::Changed,
        ));
        cx.run_until_parked();
        let alerted = cx
            .debug_bounds("modal-action-server-worktree-location-failed-ok")
            .is_some();
        click("modal-action-server-worktree-location-failed-ok", cx);
        close_window(cx);
        let mut reopened = reopened_window(&edits, cx);
        reopened.run_until_parked();

        assert!(alerted);
        assert!(edits.unseen().is_empty());
        assert!(
            reopened
                .debug_bounds("modal-action-server-worktree-location-failed-ok")
                .is_none()
        );
    }

    /// The form presents a failure, the person retries at the same location, then cancels
    /// while the connection is lost. The retry's own failure alerts once.
    #[gpui::test]
    fn a_retry_whose_form_closed_should_alert_its_own_failure_once(cx: &mut TestAppContext) {
        let (harness, edits, _, cx) = paired_harness(cx, published(1, "main", true));
        create_worktree(&harness, cx);
        answer_worktree(&edits, spaceterm_core::worktree::Error::BranchExists, cx);
        click("modal-action-new-worktree-create", cx);
        edits.set_connected(false);
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(200));
        cx.run_until_parked();
        click("modal-action-new-worktree-cancel", cx);
        edits.set_connected(true);

        answer_worktree(&edits, spaceterm_core::worktree::Error::Branch, cx);
        let alerted = alerts_worktree_failure(cx);
        click("modal-action-server-worktree-operation-failed-ok", cx);
        close_window(cx);
        let mut reopened = reopened_window(&edits, cx);

        let submitted = edits.submitted();
        assert_eq!(submitted.len(), 2);
        assert_eq!(
            submitted[0], submitted[1],
            "the retry asks for the same location"
        );
        assert!(alerted, "the retry's failure reaches the person");
        assert!(!alerts_worktree_failure(&mut reopened));
    }

    /// The server reads Git for a Workspace nobody is looking at, and a new reading reaches its
    /// row and every Pane even though its organization revision never changes.
    #[gpui::test]
    fn an_inactive_workspace_should_present_each_new_git_reading(cx: &mut TestAppContext) {
        let (harness, cx) = harness(cx, published(1, "main", true));
        let first_badge = harness
            .row(cx)
            .repository
            .map(|badge| badge.text().to_owned());
        let first_captions = harness.captions(cx);

        harness.publish(published(2, "next", true), cx);

        let active = harness
            .manager
            .read_with(cx, |manager, _| manager.workspaces.active_workspace_id());
        let next_badge = harness
            .row(cx)
            .repository
            .map(|badge| badge.text().to_owned());
        let next_captions = harness.captions(cx);

        assert_ne!(
            active,
            Some(harness.binding),
            "the local Workspace stays active"
        );
        assert_eq!(first_badge.as_deref(), Some("main"));
        assert_eq!(next_badge.as_deref(), Some("next"));
        assert_eq!(
            first_captions,
            vec![Some("main".to_owned()), Some("feature".to_owned())]
        );
        assert_eq!(
            next_captions,
            vec![Some("next".to_owned()), Some("feature".to_owned())],
            "every Pane presents the server's reading, including one outside the Active Tab"
        );
        assert_eq!(harness.edits.submitted(), Vec::new());
    }

    /// Worktree actions follow the owning server's availability and existing Tab membership.
    #[gpui::test]
    fn worktree_rows_should_follow_machine_membership_and_available_actions(
        cx: &mut TestAppContext,
    ) {
        let (harness, cx) = harness(cx, published(1, "main", true));
        let section = harness
            .row(cx)
            .worktrees
            .expect("a repository with two Worktrees discloses them");
        let rows: Vec<_> = section.rows().cloned().collect();
        let creates_worktrees = harness.row(cx).creates_worktrees;

        assert_eq!(
            rows.iter()
                .map(|row| (row.name.to_string(), row.label.to_string(), row.has_tabs))
                .collect::<Vec<_>>(),
            vec![
                ("app".to_owned(), "main".to_owned(), true),
                ("app-feature".to_owned(), "feature".to_owned(), true),
            ],
            "each server Tab sits in the Worktree the server says it belongs to"
        );
        assert_eq!(rows[0].removal, WorktreeRemoval::Main);
        // This window has no writer for the server, so nothing can remove the Worktree yet.
        assert_eq!(rows[1].removal, WorktreeRemoval::NeedsCore);
        assert!(rows.iter().all(|row| !row.opens_tabs() && row.closes_tabs));
        assert!(!creates_worktrees, "New Worktree stays unavailable");
    }

    /// A second Workspace pinned through a server-side alias of the feature Worktree, which the
    /// server reports as holding a pin once its check of `state` publishes.
    fn pinned_through_an_alias(state: spaceterm_core::repository::PinCheckState) -> Inventory {
        let mut initial = published(1, "main", true);
        // This path is an opaque alias on the server. The client cannot resolve it locally.
        let mut other = initial.workspaces[0].clone();
        other.id = [90; 32];
        other.pinned_directory = Some("/server/pin-alias/src".into());
        other.root_tab = [91; 32];
        other.tabs.truncate(1);
        other.tabs[0].id = other.root_tab;
        other.tabs[0].root_pane = [92; 32];
        other.tabs[0].panes = vec![pane([92; 32], "/server/pin-alias/src")];
        initial.workspaces.push(other);
        let repositories = initial.repositories.as_mut().unwrap();
        repositories.pinned_worktrees = vec![FEATURE_ROOT.into()];
        repositories.pin_check = state;
        initial
    }

    /// Opens the feature Worktree's menu and returns its removal state, asserting that the menu
    /// shows `label` disabled and nothing reached the server.
    fn feature_removal_reads(
        initial: Inventory,
        label: &str,
        cx: &mut TestAppContext,
    ) -> WorktreeRemoval {
        use spaceterm_ui::a11y_testing::A11yTree;

        let (harness, _, _, cx) = paired_harness(cx, initial);
        cx.update(|window, cx| {
            window.activate_window();
            harness.manager.update(cx, |manager, cx| {
                manager.activate_workspace(harness.binding, window, cx);
            });
        });
        redraw(cx);
        let section = harness.row(cx).worktrees.unwrap();
        let feature = section
            .rows()
            .find(|row| row.name.as_ref() == "app-feature")
            .unwrap();
        right_click(worktree_row(harness.binding, feature.worktree_id, cx), cx);
        assert_eq!(A11yTree::read(cx).node(label)["aria"]["disabled"], true);
        assert!(harness.edits.submitted().is_empty());
        feature.removal
    }

    #[gpui::test]
    fn a_machine_physical_pin_should_disable_removal_across_workspaces(cx: &mut TestAppContext) {
        use spaceterm_core::repository::PinCheckState;

        let removal = feature_removal_reads(
            pinned_through_an_alias(PinCheckState::Ready),
            "Unpin Directory to Remove",
            cx,
        );
        assert_eq!(removal, WorktreeRemoval::HoldsPinnedDirectory);
    }

    /// A pin list from before the current check confirms nothing, and removal waits for it.
    #[gpui::test]
    fn removal_should_wait_while_the_machine_checks_pinned_directories(cx: &mut TestAppContext) {
        use spaceterm_core::repository::PinCheckState;

        let removal = feature_removal_reads(
            pinned_through_an_alias(PinCheckState::Checking),
            "Checking for Pinned Directories\u{2026}",
            cx,
        );
        assert_eq!(removal, WorktreeRemoval::CheckingPinnedDirectories);
    }

    #[gpui::test]
    fn removal_should_stay_unavailable_when_the_machine_cannot_check_pins(cx: &mut TestAppContext) {
        use spaceterm_core::repository::PinCheckState;

        let mut initial = published(1, "main", true);
        initial.repositories.as_mut().unwrap().pin_check = PinCheckState::Unavailable;
        let removal =
            feature_removal_reads(initial, "Pinned Directories Couldn\u{2019}t Be Checked", cx);
        assert_eq!(removal, WorktreeRemoval::PinnedDirectoriesUnavailable);
    }

    /// A Worktree removed outside SpaceTerm keeps its row while the server keeps its Tab there.
    /// When it was the Workspace's own directory, the server's failed read of it keeps its last
    /// facts, and the rows follow what git lists from a surviving Worktree: the removal, later
    /// additions, and a prune. Nothing asks the server to recreate it, and its row opens only the
    /// Tab it has.
    #[gpui::test]
    fn an_externally_removed_worktree_should_stay_missing_with_its_tab(cx: &mut TestAppContext) {
        let both = [
            record(MAIN_ROOT, "main", false),
            record(FEATURE_ROOT, "feature", false),
        ];
        let (harness, cx) = harness(
            cx,
            rooted_in_feature(
                1,
                vec![
                    facts(MAIN_ROOT, "main", &both),
                    facts(FEATURE_ROOT, "feature", &both),
                ],
            ),
        );
        // The server keeps the removed directory's last facts, including its former listing.
        let removed_source = DirectoryFacts {
            failure: Some(RepositoryReadError::Unavailable),
            ..facts(FEATURE_ROOT, "feature", &both)
        };
        let rows = |cx: &mut VisualTestContext| {
            harness
                .row(cx)
                .worktrees
                .expect("the Workspace lists its Worktrees")
                .rows()
                .map(|row| (row.name.to_string(), row.missing, row.has_tabs))
                .collect::<Vec<_>>()
        };
        let feature_row = |cx: &mut VisualTestContext| {
            harness
                .row(cx)
                .worktrees
                .and_then(|section| {
                    section
                        .rows()
                        .find(|row| row.name.as_ref() == "app-feature")
                        .cloned()
                })
                .expect("the removed Worktree keeps its row")
        };

        harness.publish(
            rooted_in_feature(
                2,
                vec![
                    facts(
                        MAIN_ROOT,
                        "main",
                        &[
                            record(MAIN_ROOT, "main", false),
                            record(FEATURE_ROOT, "feature", true),
                        ],
                    ),
                    removed_source.clone(),
                ],
            ),
            cx,
        );
        let after_removal = rows(cx);
        let badge = harness
            .row(cx)
            .repository
            .map(|badge| badge.text().to_owned());
        harness.publish(
            rooted_in_feature(
                3,
                vec![
                    facts(
                        MAIN_ROOT,
                        "main",
                        &[
                            record(MAIN_ROOT, "main", false),
                            record(FEATURE_ROOT, "feature", true),
                            record(EXTRA_ROOT, "extra", false),
                        ],
                    ),
                    removed_source.clone(),
                ],
            ),
            cx,
        );
        let after_addition = rows(cx);
        harness.publish(
            rooted_in_feature(
                4,
                vec![
                    facts(
                        MAIN_ROOT,
                        "main",
                        &[
                            record(MAIN_ROOT, "main", false),
                            record(EXTRA_ROOT, "extra", false),
                        ],
                    ),
                    removed_source,
                ],
            ),
            cx,
        );
        let after_prune = rows(cx);
        let pruned = feature_row(cx);

        assert_eq!(
            after_removal,
            vec![
                ("app".to_owned(), false, true),
                ("app-feature".to_owned(), true, true),
            ],
            "a surviving Worktree's listing marks the Workspace's own Worktree Missing"
        );
        assert_eq!(
            badge.as_deref(),
            Some("feature"),
            "the row keeps the removed directory's last Repository Status"
        );
        assert_eq!(
            after_addition,
            vec![
                ("app".to_owned(), false, true),
                ("app-feature".to_owned(), true, true),
                ("app-extra".to_owned(), false, false),
            ],
            "a Worktree added outside SpaceTerm joins the rows"
        );
        assert_eq!(
            after_prune
                .iter()
                .find(|(name, ..)| name == "app-extra")
                .cloned(),
            Some(("app-extra".to_owned(), false, false))
        );
        assert!(pruned.missing);
        assert!(pruned.has_tabs && pruned.openable() && !pruned.opens_tabs());
        assert_eq!(pruned.removal, WorktreeRemoval::Unlisted);
        assert_eq!(harness.edits.submitted(), Vec::new());
    }

    /// A fresh window after a server restart finds the repository of a Workspace whose only Tab
    /// is in a removed Worktree through the Main Worktree the Tab saved. The window can receive
    /// the restarted server's inventory before the server reads any directory, and git can have
    /// pruned the Worktree before the restart, so the Main Worktree's listing never names it. The
    /// Tab still stays in the saved repository as a Missing Worktree, and the rows follow what git
    /// lists from the Main Worktree: an addition and a prune.
    #[gpui::test]
    fn a_fresh_window_should_find_the_repository_of_a_removed_worktree_after_a_machine_restart(
        cx: &mut TestAppContext,
    ) {
        let mut unread = restarted_in_removed_feature(1, &[]);
        if let Some(snapshot) = &mut unread.repositories {
            snapshot.directories.clear();
        }
        let (harness, cx) = harness(cx, unread);
        let rows = |cx: &mut VisualTestContext| {
            let section = harness
                .row(cx)
                .worktrees
                .expect("the Workspace lists its Worktrees");
            let rows = section
                .rows()
                .map(|row| (row.name.to_string(), row.missing, row.has_tabs))
                .collect::<Vec<_>>();
            (section.repository.map(|root| root.to_string()), rows)
        };

        let before_reads = harness.row(cx).worktrees;
        harness.publish(
            restarted_in_removed_feature(
                2,
                &[
                    record(MAIN_ROOT, "main", false),
                    record(EXTRA_ROOT, "extra", false),
                ],
            ),
            cx,
        );
        let after_restart = rows(cx);
        harness.publish(
            restarted_in_removed_feature(3, &[record(MAIN_ROOT, "main", false)]),
            cx,
        );
        let after_prune = rows(cx);
        let pruned = harness
            .row(cx)
            .worktrees
            .and_then(|section| {
                section
                    .rows()
                    .find(|row| row.name.as_ref() == "app-feature")
                    .cloned()
            })
            .expect("the removed Worktree keeps its row");

        assert_eq!(
            before_reads, None,
            "before the server reads any directory, one saved Worktree lists nothing"
        );
        assert_eq!(
            after_restart,
            (
                Some(MAIN_ROOT.to_owned()),
                vec![
                    ("app".to_owned(), false, false),
                    ("app-extra".to_owned(), false, false),
                    ("app-feature".to_owned(), true, true),
                ],
            ),
            "the saved Main Worktree locates the repository the pruned Worktree's Tab is in, and a \
             Worktree added outside SpaceTerm joins the rows"
        );
        assert_eq!(
            after_prune,
            (
                Some(MAIN_ROOT.to_owned()),
                vec![
                    ("app".to_owned(), false, false),
                    ("app-feature".to_owned(), true, true),
                ],
            ),
            "a Worktree pruned later leaves the rows while the Tab stays in its repository"
        );
        assert_eq!(pruned.removal, WorktreeRemoval::Unlisted);
        assert!(pruned.has_tabs && pruned.openable() && !pruned.opens_tabs());
        assert_eq!(harness.edits.submitted(), Vec::new());
    }

    /// Activating a Worktree row shows its Tab, and one without Tabs opens nothing.
    #[gpui::test]
    fn activating_a_worktree_should_show_its_tab_without_asking_the_core(cx: &mut TestAppContext) {
        let (harness, cx) = harness(cx, published(1, "main", true));
        let feature = harness
            .row(cx)
            .worktrees
            .and_then(|section| {
                section
                    .rows()
                    .find(|row| row.name.as_ref() == "app-feature")
                    .map(|row| row.worktree_id)
            })
            .expect("the feature Worktree row");

        cx.update(|window, cx| {
            harness.manager.update(cx, |manager, cx| {
                manager.handle_sidebar_event(
                    SidebarEvent::ActivateWorktree {
                        workspace_id: harness.binding,
                        worktree_id: feature,
                        focus_pane: false,
                    },
                    window,
                    cx,
                );
            });
        });
        cx.run_until_parked();
        let active_worktree = harness.manager.read_with(cx, |manager, cx| {
            manager
                .workspaces
                .workspace(harness.binding)
                .and_then(|workspace| workspace.payload().read(cx).active_worktree())
        });
        let copied_root = harness.manager.read_with(cx, |manager, _| {
            manager.worktree_root(harness.binding, feature)
        });

        assert_eq!(active_worktree, Some(feature));
        assert_eq!(copied_root, Some(PathBuf::from(FEATURE_ROOT)));
        assert_eq!(harness.edits.submitted(), Vec::new());
    }

    const ORBIT_ROOT: &str = "/srv/orbit";

    /// Facts for a directory inside the single-Worktree repository rooted at `root`.
    fn facts_within(directory: &str, root: &str, branch: &str) -> DirectoryFacts {
        let mut facts = facts(directory, branch, &[record(root, branch, false)]);
        if let Some(repository) = &mut facts.repository {
            repository.root = root.into();
        }
        if let Some(worktrees) = &mut facts.worktrees {
            worktrees.main_root = root.into();
            worktrees.current = Some(0);
        }
        facts
    }

    /// The Workspace in `app` whose Root Tab stays in the Main Worktree while its Root Pane is in
    /// `root_pane`: a directory of `app`, or the other repository `orbit`.
    fn root_pane_in(revision: u64, root_pane: &str) -> Inventory {
        let mut inventory = published(revision, "main", true);
        inventory.revision = revision;
        inventory.workspaces[0].tabs[0].panes = vec![pane(ROOT_PANE, root_pane)];
        if let Some(snapshot) = &mut inventory.repositories {
            let listed = [
                record(MAIN_ROOT, "main", false),
                record(FEATURE_ROOT, "feature", false),
            ];
            let mut source = facts("/srv/app/src", "main", &listed);
            if let Some(repository) = &mut source.repository {
                repository.root = MAIN_ROOT.into();
            }
            if let Some(worktrees) = &mut source.worktrees {
                worktrees.current = Some(0);
            }
            snapshot
                .directories
                .extend([facts_within(ORBIT_ROOT, ORBIT_ROOT, "trunk"), source]);
        }
        inventory
    }

    /// A repository with only its Main Worktree discloses no section. Its Workspace row still
    /// describes that Worktree while the Root Pane is in another repository.
    #[gpui::test]
    fn a_workspace_row_should_describe_its_only_worktree_while_its_pane_is_outside(
        cx: &mut TestAppContext,
    ) {
        let mut outside = published(1, "main", false);
        let workspace = &mut outside.workspaces[0];
        workspace.tabs[0].panes = vec![pane(ROOT_PANE, ORBIT_ROOT)];
        workspace.tabs[1].worktree = Some(MAIN_ROOT.into());
        workspace.tabs[1].panes = vec![pane(FEATURE_PANE, MAIN_ROOT)];
        if let Some(snapshot) = &mut outside.repositories {
            snapshot
                .directories
                .push(facts_within(ORBIT_ROOT, ORBIT_ROOT, "trunk"));
        }
        let (harness, cx) = harness(cx, outside);

        let row = harness.row(cx);

        assert_eq!(row.worktrees, None);
        assert_eq!(
            (
                row.path.to_string(),
                row.repository.map(|badge| badge.text().to_owned())
            ),
            (MAIN_ROOT.to_owned(), Some("main".to_owned())),
            "the row keeps its repository's directory and branch"
        );
        assert_eq!(
            row.tooltip.as_ref(),
            format!("{CORE_WORKSPACE_BADGE}: {MAIN_ROOT}\n{OUTSIDE_PANE_LABEL}: {ORBIT_ROOT}"),
            "the tooltip names the Worktree the row shows, then where the Pane is"
        );
    }

    /// A Core older than ADR 0020's one-repository rule lets the Root Tab leave while another Tab
    /// stays in a repository with only its Main Worktree. Both Tabs keep a row that shows them.
    #[gpui::test]
    fn a_tab_an_older_core_left_outside_should_keep_a_row_beside_the_only_worktree(
        cx: &mut TestAppContext,
    ) {
        const NOTES: &str = "/srv/notes";
        let mut older = published(1, "main", false);
        let workspace = &mut older.workspaces[0];
        workspace.tabs[0].worktree = None;
        workspace.tabs[0].worktree_repository = None;
        workspace.tabs[0].panes = vec![pane(ROOT_PANE, NOTES)];
        workspace.tabs[1].worktree = Some(MAIN_ROOT.into());
        workspace.tabs[1].panes = vec![pane(FEATURE_PANE, MAIN_ROOT)];
        if let Some(snapshot) = &mut older.repositories {
            snapshot.directories.push(DirectoryFacts {
                inside_git_directory: false,
                directory: NOTES.into(),
                repository: None,
                worktrees: None,
                failure: None,
            });
        }
        let (harness, cx) = harness(cx, older);
        let active_worktree = |cx: &mut VisualTestContext| {
            harness.manager.read_with(cx, |manager, cx| {
                manager
                    .workspaces
                    .workspace(harness.binding)
                    .and_then(|workspace| workspace.payload().read(cx).active_worktree())
            })
        };
        let activate = |event: SidebarEvent, cx: &mut VisualTestContext| {
            cx.update(|window, cx| {
                harness.manager.update(cx, |manager, cx| {
                    manager.handle_sidebar_event(event, window, cx);
                });
            });
            cx.run_until_parked();
        };

        let rows = harness
            .row(cx)
            .worktrees
            .expect("the only Worktree keeps a row beside the Tab outside it")
            .rows()
            .map(|row| (row.name.to_string(), row.worktree_id, row.has_tabs))
            .collect::<Vec<_>>();
        let outside = active_worktree(cx);
        let [(_, app, _)] = rows.as_slice() else {
            panic!("one Worktree row, got {rows:?}");
        };
        activate(
            SidebarEvent::ActivateWorktree {
                workspace_id: harness.binding,
                worktree_id: *app,
                focus_pane: false,
            },
            cx,
        );
        let inside = active_worktree(cx);
        activate(
            SidebarEvent::Activate {
                workspace_id: harness.binding,
                focus_pane: false,
            },
            cx,
        );

        assert_eq!(rows, [("app".to_owned(), *app, true)]);
        assert_eq!(
            (outside, inside, active_worktree(cx)),
            (None, Some(*app), None),
            "the Worktree row shows its Tab and the Workspace row shows the Tab outside it"
        );
    }

    /// A Core older than ADR 0020's one-repository rule lets the Root Tab follow into another
    /// repository while a second Tab stays in the first. The Workspace lists the Root Tab's
    /// repository, and its row shows the Tab the listing has no row for.
    #[gpui::test]
    fn a_tab_an_older_core_left_in_another_repository_should_show_with_the_workspace_row(
        cx: &mut TestAppContext,
    ) {
        let mut older = published(1, "main", false);
        let workspace = &mut older.workspaces[0];
        workspace.tabs[0].worktree = Some(ORBIT_ROOT.into());
        workspace.tabs[0].worktree_repository = Some(ORBIT_ROOT.into());
        workspace.tabs[0].panes = vec![pane(ROOT_PANE, ORBIT_ROOT)];
        workspace.tabs[1].worktree = Some(MAIN_ROOT.into());
        workspace.tabs[1].panes = vec![pane(FEATURE_PANE, MAIN_ROOT)];
        if let Some(snapshot) = &mut older.repositories {
            snapshot
                .directories
                .push(facts_within(ORBIT_ROOT, ORBIT_ROOT, "trunk"));
        }
        let (harness, cx) = harness(cx, older);
        let active_worktree = |cx: &mut VisualTestContext| {
            harness.manager.read_with(cx, |manager, cx| {
                manager
                    .workspaces
                    .workspace(harness.binding)
                    .and_then(|workspace| workspace.payload().read(cx).active_worktree())
            })
        };

        let rows = harness
            .row(cx)
            .worktrees
            .expect("the Root Tab's Worktree keeps a row beside the Tab outside its repository")
            .rows()
            .map(|row| (row.name.to_string(), row.worktree_id))
            .collect::<Vec<_>>();
        let listed = active_worktree(cx);
        cx.update(|window, cx| {
            harness.manager.update(cx, |manager, cx| {
                manager.handle_sidebar_event(
                    SidebarEvent::Activate {
                        workspace_id: harness.binding,
                        focus_pane: false,
                    },
                    window,
                    cx,
                );
            });
        });
        cx.run_until_parked();

        let [(name, orbit)] = rows.as_slice() else {
            panic!("one Worktree row, got {rows:?}");
        };
        assert_eq!(name, "orbit");
        assert_eq!(
            (listed, active_worktree(cx)),
            (Some(*orbit), None),
            "the Workspace row shows the Tab in the repository it does not list"
        );
    }

    /// A pinned Workspace in a repository with only its Main Worktree keeps its Pinned Directory
    /// on its row while its Pane is elsewhere in the Worktree.
    #[gpui::test]
    fn a_pinned_workspace_row_should_keep_its_pinned_directory_in_its_only_worktree(
        cx: &mut TestAppContext,
    ) {
        let mut pinned = published(1, "main", false);
        let workspace = &mut pinned.workspaces[0];
        workspace.pinned_directory = Some(MAIN_ROOT.into());
        workspace.tabs.retain(|tab| tab.id == ROOT_TAB);
        workspace.tabs[0].panes = vec![pane(ROOT_PANE, "/srv/app/src")];
        let (harness, cx) = harness(cx, pinned);

        let row = harness.row(cx);

        assert!(row.pinned && row.worktrees.is_none());
        assert_eq!(row.path.as_ref(), MAIN_ROOT);
    }

    /// A Worktree row kept for a Tab whose Pane left it names the Worktree's own directory and
    /// branch, and tells where that Pane is instead. Inside the Worktree, the row still follows
    /// the Pane. Selecting the row shows the Tab it keeps.
    #[gpui::test]
    fn a_worktree_row_should_describe_its_worktree_after_its_pane_leaves(cx: &mut TestAppContext) {
        let (harness, cx) = harness(cx, root_pane_in(1, "/srv/app/src"));
        let app_row = |cx: &mut VisualTestContext| {
            let section = harness.row(cx).worktrees.expect("the Worktree rows");
            assert_eq!(
                section
                    .rows()
                    .map(|row| row.name.to_string())
                    .collect::<Vec<_>>(),
                ["app", "app-feature"],
                "the Workspace lists its own repository wherever its Root Pane is"
            );
            let row = section
                .rows()
                .next()
                .cloned()
                .expect("the app Worktree row");
            (
                row.worktree_id,
                (
                    row.name.to_string(),
                    row.directory.to_string(),
                    row.directory_tooltip.to_string(),
                    row.repository.map(|badge| badge.text().to_owned()),
                    row.outside_pane_directory
                        .map(|directory| directory.to_string()),
                ),
            )
        };

        let mark = |cx: &mut VisualTestContext| {
            let (app, _) = app_row(cx);
            cx.debug_bounds(
                format!("worktree-row-{}-{app}-outside-pane", harness.binding.get()).leak(),
            )
        };

        let (_, inside) = app_row(cx);
        let unmarked = mark(cx);
        harness.publish(root_pane_in(2, ORBIT_ROOT), cx);
        let (app, outside) = app_row(cx);
        let marked = mark(cx);
        cx.update(|window, cx| {
            harness.manager.update(cx, |manager, cx| {
                manager.handle_sidebar_event(
                    SidebarEvent::ActivateWorktree {
                        workspace_id: harness.binding,
                        worktree_id: app,
                        focus_pane: false,
                    },
                    window,
                    cx,
                );
            });
        });
        cx.run_until_parked();
        let active_worktree = harness.manager.read_with(cx, |manager, cx| {
            manager
                .workspaces
                .workspace(harness.binding)
                .and_then(|workspace| workspace.payload().read(cx).active_worktree())
        });

        assert_eq!(
            inside,
            (
                "app".to_owned(),
                "/srv/app/src".to_owned(),
                "/srv/app/src".to_owned(),
                Some("main".to_owned()),
                None,
            ),
            "inside its Worktree, the row follows the Pane"
        );
        assert_eq!(
            outside,
            (
                "app".to_owned(),
                MAIN_ROOT.to_owned(),
                MAIN_ROOT.to_owned(),
                Some("main".to_owned()),
                Some(ORBIT_ROOT.to_owned()),
            ),
            "outside its Worktree, the row keeps the Worktree's directory and branch and names \
             the Pane's directory apart"
        );
        assert_eq!(unmarked, None, "a row whose Pane is inside draws no mark");
        assert!(
            marked.is_some_and(|mark| mark.size.width > px(0.0)),
            "a row whose Pane left draws the outside mark, got {marked:?}"
        );
        assert_eq!(active_worktree, Some(app));
        assert_eq!(harness.edits.submitted(), Vec::new());
    }

    /// The Workspace with only its Root Tab, whose Root Pane is in `directory`. The server keeps
    /// the Tab's `membership` and has read `directories`. It keeps reading the Worktree a Tab is
    /// in, so a pending read of the Root Pane's new directory leaves the old repository's facts.
    fn following_root_pane(
        revision: u64,
        directory: &str,
        membership: Option<&str>,
        directories: Vec<DirectoryFacts>,
    ) -> Inventory {
        let mut inventory = published(revision, "main", false);
        inventory.revision = revision;
        let workspace = &mut inventory.workspaces[0];
        workspace.tabs.retain(|tab| tab.id == ROOT_TAB);
        workspace.tabs[0].worktree = membership.map(PathBuf::from);
        workspace.tabs[0].worktree_repository = membership.map(PathBuf::from);
        workspace.tabs[0].panes = vec![pane(ROOT_PANE, directory)];
        if let Some(snapshot) = &mut inventory.repositories {
            snapshot.directories = directories;
        }
        inventory
    }

    /// The server publishes a Root Pane's new directory before it reads Git there. Its read then
    /// reports the directory's repository before it lists that repository's Worktrees, and the
    /// server keeps the Root Tab's saved membership until the listing arrives. Through that window
    /// the row presents the repository the Tab is still in, so a `cd` between repositories, or out
    /// of one and back, never flashes a Worktree group.
    #[gpui::test]
    fn a_root_tab_moving_between_repositories_should_flash_no_worktree_group(
        cx: &mut TestAppContext,
    ) {
        const OUTSIDE: &str = "/srv/notes";
        let app = || facts_within(MAIN_ROOT, MAIN_ROOT, "main");
        let orbit = || facts_within(ORBIT_ROOT, ORBIT_ROOT, "trunk");
        let unlisted = |facts: DirectoryFacts| DirectoryFacts {
            worktrees: None,
            ..facts
        };
        let outside = DirectoryFacts {
            inside_git_directory: false,
            directory: OUTSIDE.into(),
            repository: None,
            worktrees: None,
            failure: None,
        };
        let steps = [
            following_root_pane(2, ORBIT_ROOT, Some(MAIN_ROOT), vec![app()]),
            following_root_pane(
                3,
                ORBIT_ROOT,
                Some(MAIN_ROOT),
                vec![app(), unlisted(orbit())],
            ),
            following_root_pane(4, ORBIT_ROOT, Some(ORBIT_ROOT), vec![orbit()]),
            following_root_pane(5, OUTSIDE, Some(ORBIT_ROOT), vec![orbit()]),
            following_root_pane(6, OUTSIDE, None, vec![outside]),
            following_root_pane(7, MAIN_ROOT, None, vec![]),
            following_root_pane(8, MAIN_ROOT, None, vec![unlisted(app())]),
            following_root_pane(9, MAIN_ROOT, Some(MAIN_ROOT), vec![app()]),
        ];
        let (harness, cx) = harness(
            cx,
            following_root_pane(1, MAIN_ROOT, Some(MAIN_ROOT), vec![app()]),
        );

        let mut presented = vec![harness.row(cx).worktrees.is_some()];
        for step in steps {
            harness.publish(step, cx);
            presented.push(harness.row(cx).worktrees.is_some());
        }

        assert_eq!(
            presented,
            vec![false; 9],
            "no Worktree group appears before, during, or after any read"
        );
        assert_eq!(harness.edits.submitted(), Vec::new());
    }

    /// A linked Worktree inside the Main Worktree's directory is its own: a Pane that moved into
    /// it has left the Main Worktree, though its directory starts with the Main Worktree's root.
    /// A later failed read keeps the nested Worktree the server last read there.
    #[gpui::test]
    fn a_pane_in_a_nested_worktree_should_be_outside_the_main_worktree(cx: &mut TestAppContext) {
        const NESTED_ROOT: &str = "/srv/app/.worktrees/nested";
        let listed = [
            record(MAIN_ROOT, "main", false),
            record(NESTED_ROOT, "nested", false),
        ];
        let nested = |revision: u64, failure: Option<RepositoryReadError>| {
            let mut inventory = root_pane_in(revision, NESTED_ROOT);
            if let Some(snapshot) = &mut inventory.repositories {
                // The server keeps a failed read's last repository and Worktree listing.
                snapshot.directories.push(DirectoryFacts {
                    failure,
                    ..facts(NESTED_ROOT, "nested", &listed)
                });
            }
            inventory
        };
        let (harness, cx) = harness(cx, nested(1, None));
        let app_row = |cx: &mut VisualTestContext| {
            let row = harness
                .row(cx)
                .worktrees
                .and_then(|section| {
                    section
                        .rows()
                        .find(|row| row.name.as_ref() == "app")
                        .cloned()
                })
                .expect("the Main Worktree keeps the Root Tab");
            (
                row.directory.to_string(),
                row.repository.map(|badge| badge.text().to_owned()),
                row.outside_pane_directory
                    .map(|directory| directory.to_string()),
            )
        };

        let read = app_row(cx);
        harness.publish(nested(2, Some(RepositoryReadError::Unavailable)), cx);
        let failed = app_row(cx);

        let outside = (
            MAIN_ROOT.to_owned(),
            Some("main".to_owned()),
            Some(NESTED_ROOT.to_owned()),
        );
        assert_eq!(read, outside);
        assert_eq!(
            failed, outside,
            "a failed read keeps the Pane in the nested Worktree it was last read in"
        );
    }

    /// The Workspace, active, with its two Worktree rows disclosed.
    fn active_harness(cx: &mut TestAppContext) -> (Harness, &mut VisualTestContext) {
        let (harness, cx) = harness(cx, published(1, "main", true));
        cx.update(|window, cx| {
            harness.manager.update(cx, |manager, cx| {
                manager.activate_workspace(harness.binding, window, cx);
            });
        });
        cx.run_until_parked();
        (harness, cx)
    }

    fn worktree_ids(
        harness: &Harness,
        cx: &mut VisualTestContext,
    ) -> (crate::domain::WorktreeId, crate::domain::WorktreeId) {
        let section = harness.row(cx).worktrees.expect("the Worktree rows");
        let rows: Vec<_> = section.rows().map(|row| row.worktree_id).collect();
        (rows[0], rows[1])
    }

    /// New Tab in a Worktree with two Tabs, pressed twice before the server answers, keeps the
    /// Worktree's Tabs in the strip and opens the latest new Tab there, even when a reading that
    /// does not yet carry the new Tabs arrives in between.
    #[gpui::test]
    fn new_tabs_in_a_worktree_should_stay_in_its_strip_before_the_core_answers(
        cx: &mut TestAppContext,
    ) {
        let with_second_main_tab = |revision| {
            let mut inventory = published(revision, "main", true);
            let mut second = inventory.workspaces[0].tabs[0].clone();
            second.id = [70; 32];
            second.root_pane = [71; 32];
            second.panes[0].id = second.root_pane;
            inventory.workspaces[0].tabs.push(second);
            inventory
        };
        let (harness, cx) = harness(cx, with_second_main_tab(1));
        let (main, _) = worktree_ids(&harness, cx);
        cx.update(|window, cx| {
            harness.manager.update(cx, |manager, cx| {
                manager.activate_workspace(harness.binding, window, cx);
                manager.handle_sidebar_event(
                    SidebarEvent::ActivateWorktree {
                        workspace_id: harness.binding,
                        worktree_id: main,
                        focus_pane: true,
                    },
                    window,
                    cx,
                );
            });
        });
        cx.run_until_parked();
        let tabs = harness.manager.read_with(cx, |manager, _| {
            manager
                .workspaces
                .workspace(harness.binding)
                .expect("the Workspace")
                .payload()
                .clone()
        });
        let existing = tabs.read_with(cx, |tabs, _| tabs.worktree_tab_ids(main));
        let strip = |cx: &mut VisualTestContext| {
            tabs.read_with(cx, |tabs, cx| {
                (
                    tabs.active_worktree(),
                    tabs.worktree_tab_ids(main),
                    tabs.active_terminal_identity(cx).0,
                )
            })
        };

        for _ in 0..2 {
            cx.update(|window, cx| tabs.update(cx, |tabs, cx| tabs.create_tab(window, cx)));
        }
        cx.run_until_parked();
        let created = strip(cx);
        harness.publish(with_second_main_tab(2), cx);
        let after_reading = strip(cx);

        assert_eq!(existing.len(), 2, "the main Worktree starts with two Tabs");
        for (active_worktree, ids, active_tab) in [&created, &after_reading] {
            assert_eq!(*active_worktree, Some(main), "the Active Worktree stays");
            assert_eq!(ids.len(), 4, "each request adds one distinct Tab");
            assert_eq!(ids[..2], existing[..], "existing Tabs keep their order");
            assert_eq!(*active_tab, ids[3], "the latest new Tab is active");
        }
        assert_eq!(after_reading, created);
    }

    #[gpui::test]
    fn worktree_menu_new_tab_uses_its_recent_tabs_focused_pane(cx: &mut TestAppContext) {
        use spaceterm_core::hierarchy::Mutation;
        use spaceterm_core::worktree::Operation;

        let mut initial = published(1, "main", true);
        let mut recent = initial.workspaces[0].tabs[1].clone();
        recent.id = [70; 32];
        recent.root_pane = [71; 32];
        recent.panes[0].id = recent.root_pane;
        let mut child = pane([72; 32], "/srv/app-feature/src");
        child.source = Some(recent.root_pane);
        recent.panes.push(child);
        initial.workspaces[0].tabs.push(recent);
        let (harness, cx) = harness(cx, initial);
        cx.update(|window, cx| {
            window.activate_window();
            harness.manager.update(cx, |manager, cx| {
                manager.activate_workspace(harness.binding, window, cx);
                manager
                    .workspaces
                    .workspace(harness.binding)
                    .unwrap()
                    .payload()
                    .update(cx, |tabs, cx| {
                        tabs.open_accepted([70; 32], window, cx);
                    });
            });
        });
        redraw(cx);
        cx.dispatch_action(crate::ui::FocusPaneRight);
        cx.run_until_parked();
        let (main, feature) = worktree_ids(&harness, cx);
        click(worktree_row(harness.binding, main, cx), cx);
        cx.update(|_, cx| {
            let sidebar = harness.manager.read(cx).sidebar.clone();
            sidebar.update(cx, |_, cx| {
                cx.emit(SidebarEvent::WorktreeCommand {
                    workspace_id: harness.binding,
                    worktree_id: feature,
                    command: WorktreeMenuCommand::NewTab,
                });
            });
        });
        cx.run_until_parked();

        assert_eq!(
            harness.edits.submitted(),
            [Mutation::Worktree(Operation::OpenTab {
                workspace: WORKSPACE,
                source: Some([72; 32]),
                root: MAIN_ROOT.into(),
                path: FEATURE_ROOT.into(),
                control: spaceterm_core::hierarchy::CreateControl::Creator,
            })]
        );
    }

    #[gpui::test]
    fn worktree_context_menu_should_fill_its_row_until_dismissed(cx: &mut TestAppContext) {
        let (harness, _, _, cx) = paired_harness(cx, published(1, "main", true));
        cx.update(|window, cx| {
            window.activate_window();
            harness.manager.update(cx, |manager, cx| {
                manager.activate_workspace(harness.binding, window, cx);
            });
        });
        redraw(cx);
        let (_, feature) = worktree_ids(&harness, cx);
        let row = worktree_row(harness.binding, feature, cx);
        let chip = format!("worktree-row-{}-{feature}-selection", harness.binding.get()).leak();
        let before = sidebar_chip_accent(chip, cx);
        right_click(row, cx);
        let open = sidebar_chip_accent(chip, cx);
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        let dismissed = sidebar_chip_accent(chip, cx);

        assert_eq!(
            (before, open, dismissed),
            ((false, false), (true, false), (false, false))
        );
    }

    #[gpui::test]
    fn worktree_rows_copy_the_path_and_confirm_their_machine_tabs(cx: &mut TestAppContext) {
        use spaceterm_core::hierarchy::{
            CloseInventory, CloseTarget as MachineCloseTarget, ConfirmedPane, Mutation, Outcome,
        };
        let mut initial = published(1, "main", true);
        let mut second = initial.workspaces[0].tabs[1].clone();
        second.id = [70; 32];
        second.root_pane = [71; 32];
        second.panes[0].id = second.root_pane;
        initial.workspaces[0].tabs.push(second);
        initial.close = Some(CloseInventory {
            controls: Vec::new(),
            boot: [9; 32],
            sessions: initial.workspaces[0]
                .tabs
                .iter()
                .flat_map(|t| &t.panes)
                .map(|p| ConfirmedPane {
                    id: p.id,
                    session: None,
                })
                .collect(),
        });
        let (harness, cx) = harness(cx, initial.clone());
        cx.update(|window, cx| {
            window.activate_window();
            harness.manager.update(cx, |manager, cx| {
                manager.activate_workspace(harness.binding, window, cx);
            });
        });
        redraw(cx);
        let (_, feature) = worktree_ids(&harness, cx);
        right_click(worktree_row(harness.binding, feature, cx), cx);
        click("worktree-menu-row-copy-path", cx);
        assert_eq!(
            cx.update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text())),
            Some(FEATURE_ROOT.into())
        );
        right_click(worktree_row(harness.binding, feature, cx), cx);
        click("worktree-menu-row-close-tabs", cx);
        assert!(
            harness.edits.submitted().is_empty(),
            "confirmation sends nothing"
        );
        assert!(
            spaceterm_ui::a11y_testing::A11yTree::read(cx)
                .find("Close Tabs?")
                .is_some()
        );
        click("modal-action-close-confirm", cx);
        let target = MachineCloseTarget::Worktree {
            workspace: WORKSPACE,
            tab: FEATURE_TAB,
        };
        assert_eq!(
            harness.edits.submitted(),
            [Mutation::Close {
                target,
                confirmation: initial.close_confirmation(target).unwrap()
            }]
        );
        assert!(
            harness
                .row(cx)
                .worktrees
                .unwrap()
                .rows()
                .any(|row| row.worktree_id == feature && !row.has_tabs),
            "the approved close hides the Tabs and keeps their Git Worktree row"
        );
        harness.manager.read_with(cx, |manager, _| {
            assert_eq!(
                manager.binding.local().unwrap().latest_inventory(),
                Some(&with_other(initial.clone())),
                "optimistic presentation changes no server membership"
            );
        });
        harness
            .edits
            .answer(Outcome::Accepted { target: WORKSPACE });
        initial.workspaces[0].tabs.retain(|tab| tab.id == ROOT_TAB);
        initial.revision += 1;
        harness.publish(initial, cx);
        assert!(
            harness
                .row(cx)
                .worktrees
                .unwrap()
                .rows()
                .any(|row| row.worktree_id == feature && !row.has_tabs),
            "the Git Worktree row remains"
        );
    }

    mod worktree_fallback {
        include!("worktrees/fallback_tests.rs");
    }

    #[gpui::test]
    fn a_disclosure_chevron_should_trail_the_workspace_name(cx: &mut TestAppContext) {
        let (harness, cx) = active_harness(cx);
        redraw(cx);
        let id = harness.binding.get();
        let name = cx
            .debug_bounds(format!("workspace-row-name-{id}").leak())
            .expect("the Workspace name");
        let disclosure = cx
            .debug_bounds(format!("workspace-disclosure-{id}-expanded").leak())
            .expect("the disclosure chevron");
        let group = cx
            .debug_bounds(format!("workspace-group-{id}").leak())
            .expect("the Workspace group");

        click(format!("workspace-disclosure-{id}-expanded").leak(), cx);
        let collapsed_name = cx
            .debug_bounds(format!("workspace-row-name-{id}").leak())
            .expect("the Workspace name");
        let collapsed = cx
            .debug_bounds(format!("workspace-disclosure-{id}-collapsed").leak())
            .expect("the collapsed disclosure chevron");
        let branch = cx
            .debug_bounds(format!("workspace-row-branch-{id}").leak())
            .expect("line 2's branch");

        assert!(
            disclosure.left() >= name.right() && disclosure.right() > group.right() - px(40.0),
            "the chevron trails the Workspace name at the row's end"
        );
        assert_eq!(
            (collapsed.center().y, branch.right()),
            (collapsed_name.center().y, collapsed.right()),
            "a collapsed row's chevron trails line 1, so line 2 runs to the row's end"
        );
    }

    #[gpui::test]
    fn a_focused_git_workspace_row_should_collapse_and_expand_from_the_keyboard(
        cx: &mut TestAppContext,
    ) {
        let (harness, cx) = active_harness(cx);
        let expanded = |cx: &mut VisualTestContext| {
            harness.manager.read_with(cx, |manager, cx| {
                manager
                    .worktree_section(harness.binding, cx)
                    .unwrap()
                    .expanded
            })
        };
        cx.update(|window, cx| {
            harness
                .manager
                .update(cx, |manager, cx| manager.toggle_sidebar_focus(window, cx));
        });
        cx.simulate_keystrokes("up");
        cx.run_until_parked();
        let mut states = vec![expanded(cx)];

        for key in ["enter", "space", "left", "left", "right", "right"] {
            cx.simulate_keystrokes(key);
            cx.run_until_parked();
            states.push(expanded(cx));
        }

        assert_eq!(states, [true, false, true, false, false, true, true]);
        assert!(
            cx.update(|window, cx| harness.manager.read(cx).sidebar.read(cx).is_focused(window)),
            "toggling keeps the keyboard in the sidebar"
        );
    }

    #[gpui::test]
    fn worktree_rows_should_match_a_two_line_workspace_row_height(cx: &mut TestAppContext) {
        let (harness, cx) = active_harness(cx);
        let (_, feature) = worktree_ids(&harness, cx);
        redraw(cx);
        let row = worktree_row(harness.binding, feature, cx);
        let worktree = cx.debug_bounds(row).expect("the feature Worktree row");

        harness.manager.update(cx, |manager, cx| {
            manager.set_worktrees_expanded(harness.binding, false);
            cx.notify();
        });
        cx.run_until_parked();
        redraw(cx);
        let workspace = cx
            .debug_bounds(format!("workspace-row-{}-active", harness.binding.get()).leak())
            .expect("the collapsed Workspace row");

        assert_eq!(worktree.size.height, workspace.size.height);
    }

    /// Arrows show the Tabs of each Worktree row they stand on, Left and Right collapse and
    /// expand the group without changing the Active Worktree, and Return moves typing to it.
    #[gpui::test]
    fn the_keyboard_should_walk_worktrees_and_return_to_the_pane(cx: &mut TestAppContext) {
        let (harness, cx) = active_harness(cx);
        let (main, feature) = worktree_ids(&harness, cx);
        let sidebar_focus = harness
            .manager
            .read_with(cx, |manager, cx| manager.sidebar.read(cx).focus_handle());
        let active_worktree = |cx: &mut VisualTestContext| {
            harness.manager.read_with(cx, |manager, cx| {
                manager
                    .workspaces
                    .workspace(harness.binding)
                    .and_then(|workspace| workspace.payload().read(cx).active_worktree())
            })
        };
        let initial = active_worktree(cx);
        cx.update(|window, cx| sidebar_focus.focus(window, cx));
        cx.run_until_parked();

        let mut steps = Vec::new();
        for keys in ["down", "left", "left", "right", "down down", "enter"] {
            cx.simulate_keystrokes(keys);
            cx.run_until_parked();
            steps.push((selected_tree_item_labels(cx), active_worktree(cx)));
        }

        let step = |selected: &str, worktree| (vec![selected.to_owned()], Some(worktree));
        assert_eq!(initial, Some(main));
        assert_eq!(
            steps,
            [
                step("app-feature", feature),
                step("Build", feature),
                step("Build", feature),
                step("Build", feature),
                step("app-feature", feature),
                step("app-feature", feature),
            ]
        );
        assert!(
            cx.update(|window, _| !sidebar_focus.is_focused(window)),
            "Return moves typing to the Worktree's Tab"
        );
        assert_eq!(harness.edits.submitted(), Vec::new());
    }

    /// A secondary click on another Worktree row opens its menu and keeps the selection, and
    /// Escape returns typing to the Pane.
    #[gpui::test]
    fn a_worktree_menu_should_keep_the_selection_and_return_typing_to_the_pane(
        cx: &mut TestAppContext,
    ) {
        let (harness, cx) = active_harness(cx);
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        let (_, feature) = worktree_ids(&harness, cx);
        redraw(cx);
        let selected = selected_tree_item_labels(cx);

        right_click(worktree_row(harness.binding, feature, cx), cx);
        let selected_with_menu = selected_tree_item_labels(cx);
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();

        assert_eq!(selected_with_menu, selected);
        assert!(
            active_terminal_has_input_focus(&harness.manager, cx),
            "Escape returns typing to the Pane"
        );
    }

    /// Turns on the motion of rows that come, go, and move, as a test that inspects it needs.
    fn animate(cx: &mut VisualTestContext) {
        cx.update(|_, cx| cx.set_global(crate::ui::drag_and_drop::AnimatePresence));
    }

    /// Turns on Reduce Motion, as the person's system setting does.
    fn reduce_motion(cx: &mut VisualTestContext) {
        cx.update(|_, cx| cx.remove_global::<crate::ui::drag_and_drop::AnimatePresence>());
    }

    /// Draws the frame a quarter of the way through a row's growth after the last one.
    fn quarter_frame(cx: &mut VisualTestContext) {
        cx.executor()
            .advance_clock(crate::ui::drag_and_drop::PRESENCE_DURATION / 4);
        cx.update(|window, cx| window.simulate_next_frame(cx));
        cx.run_until_parked();
    }

    fn bounds_of(selector: String, cx: &mut VisualTestContext) -> gpui::Bounds<Pixels> {
        cx.debug_bounds(selector.clone().leak())
            .unwrap_or_else(|| panic!("{selector} was not rendered"))
    }

    /// The Workspace row of `workspace_id`, which reads as active or not.
    fn workspace_row_bounds(
        workspace_id: WorkspaceId,
        cx: &mut VisualTestContext,
    ) -> gpui::Bounds<Pixels> {
        let id = workspace_id.get();
        cx.debug_bounds(format!("workspace-row-{id}-active").leak())
            .or_else(|| cx.debug_bounds(format!("workspace-row-{id}-inactive").leak()))
            .unwrap_or_else(|| panic!("the row of Workspace {id} was not rendered"))
    }

    fn group_bounds(workspace_id: WorkspaceId, cx: &mut VisualTestContext) -> gpui::Bounds<Pixels> {
        bounds_of(format!("workspace-group-{}", workspace_id.get()), cx)
    }

    fn workspace_chip(
        workspace_id: WorkspaceId,
        cx: &mut VisualTestContext,
    ) -> gpui::Point<Pixels> {
        bounds_of(
            format!("workspace-row-selection-{}", workspace_id.get()),
            cx,
        )
        .origin
    }

    fn worktree_chip(
        workspace_id: WorkspaceId,
        worktree_id: crate::domain::WorktreeId,
        cx: &mut VisualTestContext,
    ) -> gpui::Point<Pixels> {
        bounds_of(
            format!(
                "worktree-row-{}-{worktree_id}-selection",
                workspace_id.get()
            ),
            cx,
        )
        .origin
    }

    fn worktrees_disclosed(harness: &Harness, cx: &mut VisualTestContext) -> f32 {
        harness
            .manager
            .read_with(cx, |manager, cx| {
                manager
                    .sidebar
                    .read(cx)
                    .worktrees_disclosed(harness.binding)
            })
            .expect("the Workspace's group")
    }

    fn resizes(sessions: &TestTerminalSessionRecords) -> usize {
        sessions
            .commands()
            .iter()
            .filter(|call| matches!(call.command, RecordedCommand::Resize(_)))
            .count()
    }

    /// `inventory` with each listing changed by `change`, at Git facts revision `revision`.
    fn relisted(
        mut inventory: Inventory,
        revision: u64,
        change: impl Fn(&mut Vec<WorktreeRecord>),
    ) -> Inventory {
        if let Some(snapshot) = &mut inventory.repositories {
            snapshot.revision = revision;
            for facts in &mut snapshot.directories {
                if let Some(worktrees) = &mut facts.worktrees {
                    change(&mut worktrees.worktrees);
                }
            }
        }
        inventory
    }

    /// The Workspace with only its Main Worktree and its Root Tab, so it has no Worktree
    /// section, at organization revision `revision`.
    fn single_worktree(revision: u64) -> Inventory {
        let mut inventory = published(revision, "main", false);
        inventory.revision = revision;
        inventory.workspaces[0]
            .tabs
            .retain(|tab| tab.id == ROOT_TAB);
        inventory
    }

    #[gpui::test]
    fn selecting_another_worktree_should_move_the_selection_from_the_old_row(
        cx: &mut TestAppContext,
    ) {
        let (harness, cx) = active_harness(cx);
        let (main, feature) = worktree_ids(&harness, cx);
        finish_slides(cx);
        animate(cx);
        let workspace = harness.binding;
        let selection = worktree_chip(workspace, main, cx);
        let main_row = bounds_of(worktree_row(workspace, main, cx).to_owned(), cx);
        let feature_row = bounds_of(worktree_row(workspace, feature, cx).to_owned(), cx);

        click(worktree_row(workspace, feature, cx), cx);
        let leaving = worktree_chip(workspace, feature, cx);
        finish_slides(cx);
        let landed = worktree_chip(workspace, feature, cx);

        assert_eq!(
            (leaving, landed),
            (
                selection,
                selection + (feature_row.origin - main_row.origin)
            ),
            "the selection must leave from the old Worktree row and land on the new one"
        );
    }

    #[gpui::test]
    fn the_keyboard_should_move_the_selection_between_a_workspace_and_its_worktree_rows(
        cx: &mut TestAppContext,
    ) {
        let (harness, cx) = active_harness(cx);
        let (main, _) = worktree_ids(&harness, cx);
        let sidebar_focus = harness
            .manager
            .read_with(cx, |manager, cx| manager.sidebar.read(cx).focus_handle());
        cx.update(|window, cx| sidebar_focus.focus(window, cx));
        finish_slides(cx);
        animate(cx);
        let workspace = harness.binding;
        let child = worktree_chip(workspace, main, cx);

        cx.simulate_keystrokes("up");
        cx.run_until_parked();
        let rising = workspace_chip(workspace, cx);
        finish_slides(cx);
        let parent = workspace_chip(workspace, cx);
        cx.simulate_keystrokes("down");
        cx.run_until_parked();
        let falling = worktree_chip(workspace, main, cx);
        finish_slides(cx);

        assert_eq!(
            (rising, falling, worktree_chip(workspace, main, cx)),
            (child, parent, child),
            "the selection must leave the Worktree row for its Workspace row and come back"
        );
    }

    #[gpui::test]
    fn selecting_a_worktree_in_another_workspace_should_move_the_selection_from_the_old_row(
        cx: &mut TestAppContext,
    ) {
        let (harness, cx) = active_harness(cx);
        let (main, feature) = worktree_ids(&harness, cx);
        finish_slides(cx);
        animate(cx);
        let desktop = WorkspaceId::new(1);
        let workspace = harness.binding;
        let worktree = worktree_chip(workspace, main, cx);

        click("workspace-row-1-inactive", cx);
        let to_workspace = workspace_chip(desktop, cx);
        finish_slides(cx);
        let desktop_selection = workspace_chip(desktop, cx);
        click(worktree_row(workspace, feature, cx), cx);
        let to_worktree = worktree_chip(workspace, feature, cx);

        assert_eq!(
            (to_workspace, to_worktree),
            (worktree, desktop_selection),
            "the selection must leave a Worktree row for another Workspace, and come back"
        );
    }

    /// A Workspace that discloses its Worktree rows first appears at rest. Collapsing it moves the
    /// row's height, its Worktree rows, its chevron and the rows below in one motion that a second
    /// click reverses from where it stands, while the Terminal beside the sidebar keeps its size.
    #[gpui::test]
    fn collapsing_a_workspace_should_move_its_worktree_rows_and_the_rows_below_in_one_motion(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| cx.set_global(crate::ui::drag_and_drop::AnimatePresence));
        let (harness, cx) = harness(cx, published(1, "main", true));
        let first_frame = worktrees_disclosed(&harness, cx);
        publish_workspace(cx);
        finish_slides(cx);
        let id = harness.binding.get();
        let below = WorkspaceId::new(id + 1);
        let (main, _) = worktree_ids(&harness, cx);
        let expanded = (
            workspace_row_bounds(harness.binding, cx),
            group_bounds(harness.binding, cx),
            workspace_row_bounds(below, cx),
        );
        let resized = resizes(&harness.sessions);

        click(format!("workspace-disclosure-{id}-expanded").leak(), cx);
        let leaving = (
            workspace_row_bounds(harness.binding, cx),
            group_bounds(harness.binding, cx),
            workspace_row_bounds(below, cx),
        );
        quarter_frame(cx);
        let closing = (
            workspace_row_bounds(harness.binding, cx),
            group_bounds(harness.binding, cx),
            workspace_row_bounds(below, cx),
        );
        let turning = worktrees_disclosed(&harness, cx);
        let closing_row = cx
            .debug_bounds(format!("worktree-row-{id}-{main}-closing").leak())
            .is_some();
        let announced = spaceterm_ui::a11y_testing::A11yTree::read(cx)
            .with_role("TreeItem")
            .iter()
            .any(|item| item["aria"]["label"] == "app-feature");
        click(format!("workspace-disclosure-{id}-collapsed").leak(), cx);
        let reversed = workspace_row_bounds(harness.binding, cx);
        quarter_frame(cx);
        let reopening = workspace_row_bounds(harness.binding, cx);
        finish_slides(cx);
        let reopened = (
            workspace_row_bounds(harness.binding, cx),
            group_bounds(harness.binding, cx),
            workspace_row_bounds(below, cx),
        );

        assert_eq!(first_frame, 1.0, "a group must first appear at rest");
        assert_eq!(
            leaving, expanded,
            "collapsing must start from the expanded group"
        );
        let between =
            |value: Pixels, from: Pixels, to: Pixels| value > from.min(to) && value < from.max(to);
        let collapsed_height = closing.0.size.height.max(expanded.0.size.height);
        assert!(
            closing.0.size.height > expanded.0.size.height
                && between(closing.1.size.height, px(0.0), expanded.1.size.height)
                && between(
                    closing.2.top(),
                    expanded.2.top() - expanded.1.size.height,
                    expanded.2.top()
                ),
            "the row must grow toward two lines while its Worktree rows close and the rows below \
             follow, got {closing:?} from {expanded:?}"
        );
        assert!(
            turning > 0.0 && turning < 1.0 && closing_row && !announced,
            "the chevron must be turning ({turning}), and the closing rows drawn ({closing_row}) \
             but not announced ({announced})"
        );
        assert_eq!(
            reversed, closing.0,
            "a second click must reverse from where the row stands"
        );
        assert!(
            reopening.size.height < closing.0.size.height
                && reopening.size.height < collapsed_height,
            "the reversed motion must head back to one line, got {reopening:?}"
        );
        assert_eq!(reopened, expanded, "the group must settle expanded again");
        assert_eq!(
            resizes(&harness.sessions),
            resized,
            "disclosure must not resize a Terminal Session"
        );
    }

    #[gpui::test]
    fn worktree_rows_that_come_and_go_should_grow_in_and_close_in_place(cx: &mut TestAppContext) {
        let (harness, cx) = harness(cx, published(1, "main", true));
        finish_slides(cx);
        animate(cx);
        let rest = group_bounds(harness.binding, cx).size.height;
        let extra = |records: &mut Vec<WorktreeRecord>| {
            records.push(record(EXTRA_ROOT, "extra", false));
        };

        harness.publish(relisted(published(1, "main", true), 2, extra), cx);
        let arriving = group_bounds(harness.binding, cx).size.height;
        quarter_frame(cx);
        let growing = group_bounds(harness.binding, cx).size.height;
        finish_slides(cx);
        let grown = group_bounds(harness.binding, cx).size.height;
        harness.publish(relisted(published(1, "main", true), 3, |_| {}), cx);
        let leaving = group_bounds(harness.binding, cx).size.height;
        quarter_frame(cx);
        let closing = group_bounds(harness.binding, cx).size.height;
        finish_slides(cx);
        let closed = group_bounds(harness.binding, cx).size.height;

        assert_eq!(
            (arriving, leaving, closed),
            (rest, grown, rest),
            "a Worktree row must start growing from nothing and leave a gap that closes"
        );
        assert!(
            growing > rest && growing < grown && closing > rest && closing < grown,
            "the group must grow from {rest:?} to {grown:?} and back, got {growing:?} and \
             {closing:?}"
        );
    }

    /// A Worktree whose directory goes missing, or whose Tabs close, keeps its row in place. The
    /// selection leaves the row whose Tabs closed for the Tab that remains.
    #[gpui::test]
    fn a_worktree_row_that_changes_state_should_stay_in_place(cx: &mut TestAppContext) {
        let (harness, cx) = active_harness(cx);
        let (main, feature) = worktree_ids(&harness, cx);
        let workspace = harness.binding;
        click(worktree_row(workspace, feature, cx), cx);
        finish_slides(cx);
        animate(cx);
        let rest = group_bounds(workspace, cx);
        let row = bounds_of(worktree_row(workspace, feature, cx).to_owned(), cx);
        let selection = worktree_chip(workspace, feature, cx);
        let missing = |records: &mut Vec<WorktreeRecord>| {
            for record in records.iter_mut() {
                record.missing |= record.root == std::path::Path::new(FEATURE_ROOT);
            }
        };

        harness.publish(relisted(published(1, "main", true), 2, missing), cx);
        let gone = (
            group_bounds(workspace, cx),
            bounds_of(worktree_row(workspace, feature, cx).to_owned(), cx),
        );
        let mut closed = published(3, "main", true);
        closed.revision = 2;
        closed.workspaces[0].tabs.retain(|tab| tab.id == ROOT_TAB);
        harness.publish(closed, cx);
        let emptied = (
            group_bounds(workspace, cx),
            bounds_of(worktree_row(workspace, feature, cx).to_owned(), cx),
        );
        let leaving = worktree_chip(workspace, main, cx);
        finish_slides(cx);

        let no_tabs = harness
            .row(cx)
            .worktrees
            .expect("the Worktree rows")
            .rows()
            .any(|row| row.worktree_id == feature && !row.has_tabs && !row.missing);
        assert!(no_tabs, "the Worktree must be left without Tabs");
        assert_eq!(
            (gone, emptied, group_bounds(workspace, cx)),
            ((rest, row), (rest, row), rest),
            "a row that only changes state must not close or move"
        );
        assert_eq!(
            leaving, selection,
            "the selection must leave the row whose Tabs closed"
        );
    }

    #[gpui::test]
    fn a_second_worktree_should_disclose_the_section_in_place(cx: &mut TestAppContext) {
        let (harness, cx) = harness(cx, single_worktree(1));
        finish_slides(cx);
        animate(cx);
        let alone = (
            workspace_row_bounds(harness.binding, cx),
            group_bounds(harness.binding, cx),
        );
        let mut listed = published(2, "main", true);
        listed.revision = 2;
        listed.workspaces[0].tabs.retain(|tab| tab.id == ROOT_TAB);

        harness.publish(listed, cx);
        let appearing = (
            workspace_row_bounds(harness.binding, cx),
            group_bounds(harness.binding, cx),
        );
        quarter_frame(cx);
        let disclosing = (
            workspace_row_bounds(harness.binding, cx),
            group_bounds(harness.binding, cx),
        );
        finish_slides(cx);
        let disclosed = (
            workspace_row_bounds(harness.binding, cx),
            group_bounds(harness.binding, cx),
        );
        harness.publish(single_worktree(3), cx);
        let leaving = (
            workspace_row_bounds(harness.binding, cx),
            group_bounds(harness.binding, cx),
        );
        quarter_frame(cx);
        let closing = group_bounds(harness.binding, cx);
        finish_slides(cx);

        assert_eq!(
            (appearing, leaving),
            (alone, disclosed),
            "the section must appear and leave from the group as it stood"
        );
        assert!(
            disclosing.0.size.height < alone.0.size.height
                && disclosing.0.size.height > disclosed.0.size.height
                && disclosing.1.size.height > alone.1.size.height
                && disclosing.1.size.height < disclosed.1.size.height,
            "the row must ease to one line as the Worktree rows disclose, got {disclosing:?} \
             between {alone:?} and {disclosed:?}"
        );
        assert!(
            closing.size.height > alone.1.size.height
                && closing.size.height < disclosed.1.size.height,
            "the section must close in place, got {closing:?}"
        );
        assert_eq!(
            (
                workspace_row_bounds(harness.binding, cx),
                group_bounds(harness.binding, cx)
            ),
            alone
        );
    }

    /// The Tab strip of another Worktree starts from the strip it replaces, as another
    /// Workspace's does.
    #[gpui::test]
    fn switching_to_a_worktree_with_more_tabs_should_start_its_tab_strip_from_the_old_one(
        cx: &mut TestAppContext,
    ) {
        let mut initial = published(1, "main", true);
        let mut second = initial.workspaces[0].tabs[1].clone();
        second.id = [70; 32];
        second.root_pane = [71; 32];
        second.panes[0].id = second.root_pane;
        initial.workspaces[0].tabs.push(second);
        let (harness, cx) = harness(cx, initial);
        cx.update(|window, cx| {
            harness.manager.update(cx, |manager, cx| {
                manager.activate_workspace(harness.binding, window, cx);
            });
        });
        finish_slides(cx);
        animate(cx);
        let (_, feature) = worktree_ids(&harness, cx);
        let (_, tabs) = active_tab_manager(&harness.manager, cx);
        let tab_chip = |cx: &mut VisualTestContext| {
            let active = tabs.read_with(cx, |tabs, cx| {
                tabs.active_tab_view().read(cx).tab_id().get()
            });
            bounds_of(format!("tab-item-{active}-chip"), cx).origin
        };
        let end = |cx: &mut VisualTestContext| bounds_of("create-tab-button".to_owned(), cx).origin;
        let selection = tab_chip(cx);
        let create = end(cx);

        click(worktree_row(harness.binding, feature, cx), cx);
        let (leaving, growing) = (tab_chip(cx), end(cx));
        finish_slides(cx);
        let grown = end(cx);

        assert_eq!(
            tabs.read_with(cx, |tabs, _| tabs.worktree_tab_ids(feature).len()),
            2
        );
        assert_eq!(
            (leaving, growing),
            (selection, create),
            "the selection must leave from the old active Tab, and the strip's end from the old end"
        );
        assert!(
            create.x < grown.x,
            "the Tab the old strip lacked must grow in, got {grown:?} from {create:?}"
        );
    }

    /// With Reduce Motion on, a Worktree change shows its final layout at once, and turning it
    /// on in the middle of a collapse ends every motion in the sidebar.
    #[gpui::test]
    fn reduce_motion_should_show_each_sidebar_change_at_rest(cx: &mut TestAppContext) {
        let (harness, cx) = active_harness(cx);
        let (_, feature) = worktree_ids(&harness, cx);
        let id = harness.binding.get();
        finish_slides(cx);
        let expanded = group_bounds(harness.binding, cx);
        let feature_selection = {
            click(worktree_row(harness.binding, feature, cx), cx);
            let at_once = worktree_chip(harness.binding, feature, cx);
            finish_slides(cx);
            (at_once, worktree_chip(harness.binding, feature, cx))
        };
        click(format!("workspace-disclosure-{id}-expanded").leak(), cx);
        let collapsed_at_once = group_bounds(harness.binding, cx);
        finish_slides(cx);
        let collapsed = group_bounds(harness.binding, cx);
        click(format!("workspace-disclosure-{id}-collapsed").leak(), cx);
        let expanded_at_once = group_bounds(harness.binding, cx);
        click("workspace-row-1-inactive", cx);
        finish_slides(cx);

        animate(cx);
        click(format!("workspace-disclosure-{id}-expanded").leak(), cx);
        click(format!("workspace-row-{id}-inactive").leak(), cx);
        quarter_frame(cx);
        let moving = (
            group_bounds(harness.binding, cx),
            workspace_chip(harness.binding, cx),
        );
        reduce_motion(cx);
        cx.update(|window, cx| window.simulate_next_frame(cx));
        cx.run_until_parked();
        let reduced = (
            group_bounds(harness.binding, cx),
            workspace_chip(harness.binding, cx),
        );
        finish_slides(cx);
        let rest = (
            group_bounds(harness.binding, cx),
            workspace_chip(harness.binding, cx),
        );

        assert_eq!(feature_selection.0, feature_selection.1);
        assert_eq!((collapsed_at_once, expanded_at_once), (collapsed, expanded));
        assert_ne!(
            moving, rest,
            "the group and the selection must still be moving"
        );
        assert_eq!(
            (reduced, rest.0),
            (rest, collapsed),
            "turning on Reduce Motion during a collapse must end every motion at once"
        );
    }

    const ORBIT_FEATURE_ROOT: &str = "/srv/orbit-feature";

    /// The Workspace after its Root Tab followed its Pane into `orbit`, which lists `orbit` and
    /// `orbit-feature`, and its feature Tab closed.
    fn followed_into_orbit_with_worktrees(revision: u64) -> Inventory {
        let mut inventory = published(revision, "main", false);
        inventory.revision = revision;
        let workspace = &mut inventory.workspaces[0];
        workspace.tabs.retain(|tab| tab.id == ROOT_TAB);
        workspace.tabs[0].worktree = Some(ORBIT_ROOT.into());
        workspace.tabs[0].worktree_repository = Some(ORBIT_ROOT.into());
        workspace.tabs[0].panes = vec![pane(ROOT_PANE, ORBIT_ROOT)];
        let listed = [
            record(ORBIT_ROOT, "trunk", false),
            record(ORBIT_FEATURE_ROOT, "orbit-feature", false),
        ];
        let mut orbit = facts(ORBIT_ROOT, "trunk", &listed);
        if let Some(worktrees) = &mut orbit.worktrees {
            worktrees.main_root = ORBIT_ROOT.into();
        }
        if let Some(snapshot) = &mut inventory.repositories {
            snapshot.directories = vec![orbit];
        }
        inventory
    }

    /// A Worktree row that leaves keeps drawing its content, clipped, until its place closes.
    /// One frame of a closing Tab: where its face draws, where the selection it held draws and
    /// how opaque it is, and the same for the selection on the Tab that takes over.
    type CloseFrame = (
        Option<gpui::Point<Pixels>>,
        Option<(gpui::Point<Pixels>, f32)>,
        Option<(gpui::Point<Pixels>, f32)>,
    );

    /// Opens the feature Worktree's only Tab, then closes it, as a close the server publishes
    /// does. Returns the frames that follow:
    /// where the closed Tab's face and the selection it held draw and how opaque that selection
    /// is, and where the main Worktree's Tab and its selection draw and how opaque that is.
    fn close_the_only_tab_of_the_active_worktree(cx: &mut TestAppContext) -> Vec<CloseFrame> {
        use crate::ui::drag_and_drop::painted_quad;

        let (harness, cx) = harness(cx, published(1, "main", true));
        let (_, feature) = worktree_ids(&harness, cx);
        cx.update(|window, cx| {
            harness.manager.update(cx, |manager, cx| {
                manager.activate_workspace(harness.binding, window, cx);
                manager.handle_sidebar_event(
                    SidebarEvent::ActivateWorktree {
                        workspace_id: harness.binding,
                        worktree_id: feature,
                        focus_pane: true,
                    },
                    window,
                    cx,
                );
            });
        });
        crate::ui::drag_and_drop::finish_slides(cx);
        let tabs = harness.manager.read_with(cx, |manager, _| {
            manager
                .workspaces
                .workspace(harness.binding)
                .expect("the Workspace")
                .payload()
                .clone()
        });
        let closed = tabs.read_with(cx, |tabs, cx| tabs.active_terminal_identity(cx).0.get());
        animate(cx);

        {
            let mut without = published(2, "main", true);
            without.workspaces[0]
                .tabs
                .retain(|tab| tab.id != FEATURE_TAB);
            harness.publish(without, cx);
        }
        cx.update(|window, cx| window.simulate_next_frame(cx));
        cx.run_until_parked();
        let next = tabs.read_with(cx, |tabs, cx| tabs.active_terminal_identity(cx).0.get());
        assert_ne!(next, closed, "the main Worktree's Tab takes over");
        let leaving = format!("tab-leaving-{closed}-active").leak();
        let chip = format!("tab-item-{next}-chip").leak();
        let mut frames = Vec::new();
        for _ in 0..6 {
            frames.push((
                cx.debug_bounds(leaving).map(|face| face.origin),
                painted_quad("tab-departing-selection-chip", cx)
                    .map(|(bounds, _, opacity)| (bounds.origin, opacity)),
                painted_quad(chip, cx).map(|(bounds, _, opacity)| (bounds.origin, opacity)),
            ));
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(20));
            cx.update(|window, cx| window.simulate_next_frame(cx));
            cx.run_until_parked();
        }
        crate::ui::drag_and_drop::finish_slides(cx);
        assert!(
            cx.debug_bounds(leaving).is_none(),
            "the closed Tab's face leaves once its place closed"
        );
        frames
    }

    /// The closed Tab and the selection it held fade where they stood, while the Tab that takes
    /// the selection fades it in where it stands, across the change of Worktree.
    fn assert_the_closed_tab_fades_and_the_next_takes_the_selection_in_place(
        frames: &[CloseFrame],
    ) {
        // The next Tab's selection starts fully faded, which paints nothing.
        let (Some(face), Some((departing, _))) = (frames[0].0, frames[0].1) else {
            panic!("the closed Tab and its selection must draw, got {frames:?}");
        };
        let Some((selection, _)) = frames.iter().find_map(|(_, _, selection)| *selection) else {
            panic!("the next Tab's selection must draw, got {frames:?}");
        };
        assert!(
            frames
                .iter()
                .take_while(|(_, departing, _)| departing.is_some())
                .all(|(drawn, gone, _)| *drawn == Some(face)
                    && gone.is_some_and(|(origin, _)| origin == departing)),
            "the closed Tab and its selection must hold still where they stood, got {frames:?}"
        );
        let fading = frames
            .iter()
            .filter_map(|(_, departing, _)| departing.map(|(_, opacity)| opacity))
            .collect::<Vec<_>>();
        let rising = frames
            .iter()
            .filter_map(|(_, _, selection)| selection.map(|(_, opacity)| opacity))
            .collect::<Vec<_>>();
        assert!(
            fading.windows(2).all(|pair| pair[1] < pair[0]),
            "the closed Tab's selection must fade out, got {fading:?}"
        );
        assert!(
            rising.windows(2).all(|pair| pair[1] >= pair[0])
                && rising[0] < rising[rising.len() - 1],
            "the next Tab's selection must fade in, got {rising:?}"
        );
        assert!(
            frames
                .iter()
                .filter_map(|(_, _, selection)| *selection)
                .all(|(origin, _)| (origin.x - selection.x).abs() <= px(0.5)
                    || origin.x < selection.x),
            "the next Tab's selection must start where that Tab stands, not glide from the \
             closed one, got {frames:?}"
        );
    }

    #[gpui::test]
    fn closing_the_only_tab_of_the_active_worktree_should_fade_it_as_the_next_takes_the_selection(
        cx: &mut TestAppContext,
    ) {
        let frames = close_the_only_tab_of_the_active_worktree(cx);

        assert_the_closed_tab_fades_and_the_next_takes_the_selection_in_place(&frames);
    }

    /// New Tab from another Worktree's menu opens that Worktree's strip on its new Tab at once.
    /// The new Tab waits for its name there, without motion too, rather than saying Terminal.
    #[gpui::test]
    fn a_new_tab_opened_from_another_worktree_should_wait_for_its_name(cx: &mut TestAppContext) {
        let (harness, cx) = harness(cx, published(1, "main", true));
        let (_, feature) = worktree_ids(&harness, cx);
        cx.update(|window, cx| {
            harness.manager.update(cx, |manager, cx| {
                manager.activate_workspace(harness.binding, window, cx);
            });
        });
        crate::ui::drag_and_drop::finish_slides(cx);
        let tabs = harness.manager.read_with(cx, |manager, _| {
            manager
                .workspaces
                .workspace(harness.binding)
                .expect("the Workspace")
                .payload()
                .clone()
        });
        let before = tabs.read_with(cx, |tabs, cx| tabs.active_terminal_identity(cx).0);

        // Tests see reduced motion unless they opt into presence motion.
        cx.update(|window, cx| {
            harness.manager.update(cx, |manager, cx| {
                manager.handle_sidebar_event(
                    SidebarEvent::WorktreeCommand {
                        workspace_id: harness.binding,
                        worktree_id: feature,
                        command: crate::ui::workspace_sidebar::WorktreeMenuCommand::NewTab,
                    },
                    window,
                    cx,
                );
            });
        });
        super::redraw(cx);
        let (worktree, created) = tabs.read_with(cx, |tabs, cx| {
            (tabs.active_worktree(), tabs.active_terminal_identity(cx).0)
        });

        assert_eq!(
            worktree,
            Some(feature),
            "the feature Worktree's strip shows"
        );
        assert_ne!(created, before, "the new Tab is active");
        assert!(
            cx.debug_bounds(format!("tab-activity-{}", created.get()).leak())
                .is_none()
                && cx
                    .debug_bounds(format!("tab-place-{}", created.get()).leak())
                    .is_some(),
            "the new Tab must say where it starts and wait for its name instead of saying Terminal"
        );
    }

    #[gpui::test]
    fn a_removed_worktree_row_should_keep_drawing_until_its_place_closes(cx: &mut TestAppContext) {
        let (harness, cx) = harness(cx, published(1, "main", true));
        let extra = |records: &mut Vec<WorktreeRecord>| {
            records.push(record(EXTRA_ROOT, "extra", false));
        };
        harness.publish(relisted(published(1, "main", true), 2, extra), cx);
        finish_slides(cx);
        let extra_id = harness
            .row(cx)
            .worktrees
            .expect("the Worktree rows")
            .rows()
            .find(|row| row.name.as_ref() == "app-extra")
            .map(|row| row.worktree_id)
            .expect("the extra Worktree row");
        animate(cx);
        let departing = format!("worktree-row-{}-{extra_id}-closing", harness.binding.get());
        let drawn = |cx: &mut VisualTestContext| cx.debug_bounds(departing.clone().leak());

        harness.publish(relisted(published(1, "main", true), 3, |_| {}), cx);
        let leaving = drawn(cx);
        quarter_frame(cx);
        let closing = drawn(cx);
        finish_slides(cx);
        let closed = drawn(cx);

        assert!(
            leaving.is_some() && closing.is_some() && closed.is_none(),
            "the removed row must draw while its place closes, got {leaving:?}, {closing:?}, \
             {closed:?}"
        );
    }

    /// Collapsing while a Worktree row grows in, or while one leaves during the collapse, starts
    /// from the group as drawn, so the rows below never jump.
    #[gpui::test]
    fn collapsing_while_worktree_rows_come_and_go_should_start_from_the_drawn_group(
        cx: &mut TestAppContext,
    ) {
        let (harness, cx) = harness(cx, published(1, "main", true));
        publish_workspace(cx);
        finish_slides(cx);
        animate(cx);
        let id = harness.binding.get();
        let below = WorkspaceId::new(id + 1);
        let extra = |records: &mut Vec<WorktreeRecord>| {
            records.push(record(EXTRA_ROOT, "extra", false));
        };
        let drawn = |cx: &mut VisualTestContext| {
            (
                group_bounds(harness.binding, cx).size.height,
                workspace_row_bounds(below, cx).top(),
            )
        };

        harness.publish(relisted(published(1, "main", true), 2, extra), cx);
        quarter_frame(cx);
        let growing = drawn(cx);
        click(format!("workspace-disclosure-{id}-expanded").leak(), cx);
        let collapsing = drawn(cx);
        quarter_frame(cx);
        let closing = drawn(cx);
        harness.publish(relisted(published(1, "main", true), 3, |_| {}), cx);
        let removed = drawn(cx);

        assert_eq!(
            collapsing, growing,
            "the collapse must start from the group as drawn while a row grows in"
        );
        assert!(
            closing.0 < growing.0,
            "the group must be closing, got {closing:?}"
        );
        assert_eq!(
            removed, closing,
            "a row leaving during the collapse must not move the group"
        );
    }

    /// The selection leaves a Worktree row from where it draws, below a gap that still closes.
    #[gpui::test]
    fn the_selection_should_leave_a_worktree_row_from_where_it_draws_above_a_closing_gap(
        cx: &mut TestAppContext,
    ) {
        let mut initial = relisted(published(1, "main", true), 1, |records| {
            records.push(record(EXTRA_ROOT, "extra", false));
        });
        let tabs = &mut initial.workspaces[0].tabs;
        tabs[1].worktree = Some(EXTRA_ROOT.into());
        tabs[1].panes = vec![pane(FEATURE_PANE, EXTRA_ROOT)];
        let (harness, cx) = harness(cx, initial);
        cx.update(|window, cx| {
            harness.manager.update(cx, |manager, cx| {
                manager.activate_workspace(harness.binding, window, cx);
            });
        });
        finish_slides(cx);
        let rows = harness.row(cx).worktrees.expect("the Worktree rows");
        let id_of = |name: &str| {
            rows.rows()
                .find(|row| row.name.as_ref() == name)
                .map(|row| row.worktree_id)
                .unwrap_or_else(|| panic!("the {name} Worktree row"))
        };
        let (feature, extra) = (id_of("app-feature"), id_of("app-extra"));
        click(worktree_row(harness.binding, extra, cx), cx);
        let sidebar_focus = harness
            .manager
            .read_with(cx, |manager, cx| manager.sidebar.read(cx).focus_handle());
        cx.update(|window, cx| sidebar_focus.focus(window, cx));
        finish_slides(cx);
        animate(cx);
        let mut without_feature = relisted(published(1, "main", true), 2, |records| {
            records.retain(|record| record.root != std::path::Path::new(FEATURE_ROOT));
            records.push(record(EXTRA_ROOT, "extra", false));
        });
        let tabs = &mut without_feature.workspaces[0].tabs;
        tabs[1].worktree = Some(EXTRA_ROOT.into());
        tabs[1].panes = vec![pane(FEATURE_PANE, EXTRA_ROOT)];

        harness.publish(without_feature, cx);
        quarter_frame(cx);
        let drawn = worktree_chip(harness.binding, extra, cx);
        cx.simulate_keystrokes("left");
        cx.run_until_parked();
        let leaving = workspace_chip(harness.binding, cx);

        assert!(
            !harness
                .row(cx)
                .worktrees
                .is_some_and(|section| section.rows().any(|row| row.worktree_id == feature)),
            "the feature row must have left"
        );
        assert_eq!(
            leaving, drawn,
            "the selection must leave from where the row draws above the closing gap"
        );
    }

    /// The selection leaves a Worktree row from the rect it was painted at in the last frame,
    /// at that rect's height, even when the row has moved since because a gap above it closes.
    #[gpui::test]
    fn the_selection_should_leave_a_worktree_row_from_its_painted_rect(cx: &mut TestAppContext) {
        let mut initial = relisted(published(1, "main", true), 1, |records| {
            records.push(record(EXTRA_ROOT, "extra", false));
        });
        let tabs = &mut initial.workspaces[0].tabs;
        tabs[1].worktree = Some(EXTRA_ROOT.into());
        tabs[1].panes = vec![pane(FEATURE_PANE, EXTRA_ROOT)];
        let (harness, cx) = harness(cx, initial);
        publish_workspace(cx);
        cx.update(|window, cx| {
            harness.manager.update(cx, |manager, cx| {
                manager.activate_workspace(harness.binding, window, cx);
            });
        });
        finish_slides(cx);
        let extra = harness
            .row(cx)
            .worktrees
            .expect("the Worktree rows")
            .rows()
            .find(|row| row.name.as_ref() == "app-extra")
            .map(|row| row.worktree_id)
            .expect("the extra Worktree row");
        click(worktree_row(harness.binding, extra, cx), cx);
        cx.update(|window, cx| {
            harness
                .manager
                .update(cx, |manager, cx| manager.toggle_sidebar_focus(window, cx));
        });
        finish_slides(cx);
        animate(cx);
        let mut without_feature = relisted(published(1, "main", true), 2, |records| {
            records.retain(|record| record.root != std::path::Path::new(FEATURE_ROOT));
            records.push(record(EXTRA_ROOT, "extra", false));
        });
        let tabs = &mut without_feature.workspaces[0].tabs;
        tabs[1].worktree = Some(EXTRA_ROOT.into());
        tabs[1].panes = vec![pane(FEATURE_PANE, EXTRA_ROOT)];
        let frame = |cx: &mut VisualTestContext| {
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(8));
            cx.update(|window, cx| window.simulate_next_frame(cx));
            cx.run_until_parked();
        };

        harness.publish(without_feature, cx);
        for _ in 0..10 {
            frame(cx);
        }
        let painted = bounds_of(
            format!("worktree-row-{}-{extra}-selection", harness.binding.get()),
            cx,
        );
        cx.simulate_keystrokes("left");
        cx.run_until_parked();
        let leaving = bounds_of(
            format!("workspace-row-selection-{}", harness.binding.get()),
            cx,
        );
        finish_slides(cx);
        let landed = bounds_of(
            format!("workspace-row-selection-{}", harness.binding.get()),
            cx,
        );

        assert_eq!(
            leaving, painted,
            "the selection must leave from the rect the row painted it at"
        );
        assert!(
            landed.size.height < painted.size.height,
            "the selection must settle at the Workspace row's height, got {landed:?}"
        );
    }

    /// With Reduce Motion on, a Workspace that follows its only Tab into another repository
    /// shows each layout the server publishes at once.
    #[gpui::test]
    fn reduce_motion_should_show_each_step_of_a_workspace_following_at_rest(
        cx: &mut TestAppContext,
    ) {
        let (harness, cx) = active_harness(cx);
        finish_slides(cx);
        let layout = |cx: &mut VisualTestContext| group_bounds(harness.binding, cx);

        let mut steps = Vec::new();
        for inventory in [
            root_pane_in(2, ORBIT_ROOT),
            followed_into_orbit_with_worktrees(3),
        ] {
            harness.publish(inventory, cx);
            let at_once = layout(cx);
            finish_slides(cx);
            steps.push((at_once, layout(cx)));
        }

        for (at_once, at_rest) in steps {
            assert_eq!(
                at_once, at_rest,
                "each step must show its final layout at once"
            );
        }
    }

    /// When every Worktree row is replaced, as when an only Tab takes its Workspace into a repository with
    /// several Worktrees, the rows that leave keep drawing below the Workspace row while their
    /// place closes, take no clicks, and are not announced.
    #[gpui::test]
    fn replacing_every_worktree_row_should_close_the_old_rows_below_the_workspace_row(
        cx: &mut TestAppContext,
    ) {
        let (harness, cx) = harness(cx, single_worktree(1));
        let mut both = published(2, "main", true);
        both.revision = 2;
        both.workspaces[0].tabs.retain(|tab| tab.id == ROOT_TAB);
        harness.publish(both, cx);
        cx.update(|window, cx| {
            harness.manager.update(cx, |manager, cx| {
                manager.activate_workspace(harness.binding, window, cx);
            });
        });
        finish_slides(cx);
        let (main, _) = worktree_ids(&harness, cx);
        animate(cx);
        let id = harness.binding.get();
        let rest = group_bounds(harness.binding, cx).size.height;
        let departing = format!("worktree-row-{id}-{main}-closing");
        let active_worktree = |cx: &mut VisualTestContext| {
            harness.manager.read_with(cx, |manager, cx| {
                manager
                    .workspaces
                    .workspace(harness.binding)
                    .and_then(|workspace| workspace.payload().read(cx).active_worktree())
            })
        };

        harness.publish(followed_into_orbit_with_worktrees(3), cx);
        let leaving = (
            group_bounds(harness.binding, cx).size.height,
            cx.debug_bounds(departing.clone().leak()),
        );
        let parent = workspace_row_bounds(harness.binding, cx);
        let active = active_worktree(cx);
        let announced = spaceterm_ui::a11y_testing::A11yTree::read(cx)
            .with_role("TreeItem")
            .iter()
            .any(|item| item["aria"]["label"] == "app");
        if let Some(row) = leaving.1 {
            cx.simulate_mouse_move(row.center(), None, Modifiers::none());
            cx.simulate_click(row.center(), Modifiers::none());
            cx.run_until_parked();
        }
        let clicked = active_worktree(cx);
        quarter_frame(cx);
        let closing = (
            group_bounds(harness.binding, cx).size.height,
            cx.debug_bounds(departing.clone().leak()).is_some(),
        );
        finish_slides(cx);

        let Some(row) = leaving.1 else {
            panic!("the Main Worktree row must keep drawing while its place closes");
        };
        assert!(
            row.top() >= parent.bottom(),
            "the leaving row must draw below the Workspace row"
        );
        assert!(
            leaving.0 == rest && closing.1 && (closing.0 - rest).abs() <= px(1.0),
            "the group must keep its height while the old rows close and the new ones grow, got \
             {leaving:?} and {closing:?} from {rest:?}"
        );
        assert!(!announced, "a leaving row must not be announced");
        assert_eq!(
            (clicked, harness.edits.submitted()),
            (active, Vec::new()),
            "a leaving row must take no click"
        );
        assert!(cx.debug_bounds(departing.leak()).is_none());
    }

    /// As the Worktree section leaves, the Workspace row's line 2 returns inside the row and never
    /// draws over the rows that close below it.
    #[gpui::test]
    fn the_workspace_rows_line_2_should_stay_inside_the_row_as_the_section_leaves(
        cx: &mut TestAppContext,
    ) {
        let mut listed = published(1, "main", true);
        listed.workspaces[0].tabs.retain(|tab| tab.id == ROOT_TAB);
        let (harness, cx) = harness(cx, listed);
        finish_slides(cx);
        animate(cx);

        harness.publish(single_worktree(2), cx);
        quarter_frame(cx);
        let row = workspace_row_bounds(harness.binding, cx);
        let lines = cx
            .debug_bounds(format!("workspace-row-lines-{}", harness.binding.get()).leak())
            .expect("the Workspace row's lines while the row changes height");

        assert!(
            lines.top() >= row.top() && lines.bottom() <= row.bottom(),
            "line 2 must clip to the row, got {lines:?} in {row:?}"
        );
    }

    /// A Workspace at the bottom of an overflowing list keeps the Worktree row it selects in view
    /// as its rows disclose.
    #[gpui::test]
    fn disclosing_worktree_rows_at_the_bottom_of_the_list_should_keep_the_selection_in_view(
        cx: &mut TestAppContext,
    ) {
        let (harness, cx) = harness(cx, published(1, "main", true));
        for _ in 0..24 {
            publish_workspace(cx);
        }
        let last = harness
            .manager
            .read_with(cx, |manager, _| manager.workspaces.len() - 1);
        cx.update(|window, cx| {
            harness.manager.update(cx, |manager, cx| {
                manager.set_worktrees_expanded(harness.binding, false);
                manager.handle_sidebar_event(
                    SidebarEvent::Move {
                        workspace_id: harness.binding,
                        position: last,
                    },
                    window,
                    cx,
                );
                manager.activate_workspace(harness.binding, window, cx);
            });
        });
        redraw(cx);
        cx.update(|_, cx| {
            harness.manager.update(cx, |manager, cx| {
                manager.sidebar.update(cx, |sidebar, cx| {
                    sidebar.reveal_workspace(harness.binding, cx)
                });
            });
        });
        finish_slides(cx);
        redraw(cx);
        let (main, _) = worktree_ids(&harness, cx);
        let collapsed = workspace_row_bounds(harness.binding, cx);
        animate(cx);

        click(
            format!("workspace-disclosure-{}-collapsed", harness.binding.get()).leak(),
            cx,
        );
        finish_slides(cx);
        redraw(cx);
        let viewport = cx.debug_bounds("workspace-list").unwrap();
        let row = bounds_of(worktree_row(harness.binding, main, cx).to_owned(), cx);
        let expanded = workspace_row_bounds(harness.binding, cx);

        assert!(
            collapsed.top() + expanded.size.height + row.size.height > viewport.bottom(),
            "the disclosed row must reach below the list for this test, got {collapsed:?} in \
             {viewport:?}"
        );
        assert!(
            row.top() >= viewport.top() && row.bottom() <= viewport.bottom(),
            "the selected Worktree row must stay in view, got {row:?} in {viewport:?}"
        );
    }

    fn selected_tree_item_labels(cx: &mut VisualTestContext) -> Vec<String> {
        spaceterm_ui::a11y_testing::A11yTree::read(cx)
            .with_role("TreeItem")
            .iter()
            .filter(|item| item["aria"]["selected"] == true)
            .map(|item| {
                item["aria"]["label"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned()
            })
            .collect()
    }

    fn worktree_row(
        workspace_id: WorkspaceId,
        worktree_id: crate::domain::WorktreeId,
        cx: &mut VisualTestContext,
    ) -> &'static str {
        ["selected", "unselected"]
            .into_iter()
            .map(|state| -> &'static str {
                format!("worktree-row-{}-{worktree_id}-{state}", workspace_id.get()).leak()
            })
            .find(|selector| cx.debug_bounds(selector).is_some())
            .unwrap_or_else(|| panic!("worktree row {worktree_id} was not rendered"))
    }
}

#[path = "launch_tests.rs"]
mod launch_tests;

#[path = "retained_tests.rs"]
mod retained_tests;

#[path = "remembered_tests.rs"]
mod remembered_tests;

/// A stable route for the paired server a test names.
fn named_route(name: &str) -> crate::direct_connections::DirectRouteId {
    let mut route = [0xEE; 32];
    for (slot, byte) in route.iter_mut().zip(name.bytes()) {
        *slot = byte;
    }
    route
}

/// Two saved paired servers, "penguin" presented in the window and "studio" not connected,
/// with penguin's scripted edits. Neither route runs a connection job.
fn saved_machines(
    harness: &MultiMachineHarness,
    cx: &mut VisualTestContext,
) -> Rc<crate::ui::workspaces::testing::ScriptedEdits> {
    let (direct, routes) = crate::direct_connections::tests::disconnected_routes_at(&[
        ("penguin", "quic://192.168.1.2:9231"),
        ("studio", "quic://192.168.1.3:9231"),
    ]);
    cx.update(|_, cx| crate::ui::direct_machines::install(direct, cx));
    let (_, edits) = harness.present_direct("penguin", routes[0], &[], cx);
    redraw(cx);
    edits
}

/// The New Remote Workspace this window is choosing a directory for: the Machine and name the
/// Directory Picker on that Machine pins and creates with.
fn remote_pin_target(
    harness: &MultiMachineHarness,
    cx: &mut VisualTestContext,
) -> Option<(MachineKey, String)> {
    harness.manager.read_with(cx, |manager, _| {
        match manager.transient.pin_target.clone()? {
            PinTarget::NewRemoteWorkspace { key, name } => Some((key, name)),
            _ => None,
        }
    })
}

fn machine_chooser_open(harness: &MultiMachineHarness, cx: &mut VisualTestContext) -> bool {
    harness.manager.read_with(cx, |manager, cx| {
        manager
            .machine_chooser
            .as_ref()
            .is_some_and(|chooser| chooser.read(cx).blocks_terminal_input())
    })
}

/// The sidebar's Create Workspace menu offers the three creation Commands with their Shortcuts,
/// and no Machine of its own: New Remote Workspace lists the saved Machines in the Machine
/// chooser.
#[gpui::test]
fn the_create_workspace_menu_should_offer_the_three_creation_commands(cx: &mut TestAppContext) {
    use spaceterm_ui::a11y_testing::A11yTree;

    let (harness, cx) = MultiMachineHarness::new(cx);
    saved_machines(&harness, cx);

    click("create-workspace-button", cx);
    let rows = [
        "create-workspace-menu-new-scratch-workspace",
        "create-workspace-menu-new-workspace",
        "create-workspace-menu-new-remote-workspace",
    ]
    .map(|selector| {
        cx.debug_bounds(selector)
            .unwrap_or_else(|| panic!("missing creation row: {selector}"))
    });
    assert!(rows.is_sorted_by_key(|row| row.top()));
    let tree = A11yTree::read(cx);
    for label in [
        "New Scratch Workspace",
        "New Workspace\u{2026}",
        "New Remote Workspace\u{2026}",
    ] {
        assert!(tree.find(label).is_some(), "the menu offers {label:?}");
    }
    assert!(tree.find("penguin").is_none(), "no Machine is a menu row");

    click("create-workspace-menu-new-remote-workspace", cx);
    assert!(machine_chooser_open(&harness, cx));
    let tree = A11yTree::read(cx);
    let options: Vec<_> = tree
        .with_role("ListBoxOption")
        .iter()
        .map(|option| option["aria"]["label"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(options, ["penguin", "studio"]);
    assert_eq!(harness.local.submitted(), Vec::new());
}

/// The Workspace Switcher offers the same three Commands. Its query names the Workspace New
/// Remote Workspace creates on the Machine chosen next, and a Machine that isn't connected takes
/// nothing.
#[gpui::test]
fn the_switcher_should_create_on_a_chosen_machine_with_its_query_as_the_name(
    cx: &mut TestAppContext,
) {
    let (harness, cx) = MultiMachineHarness::new(cx);
    let (direct, routes) = crate::direct_connections::tests::disconnected_routes_at(&[
        ("penguin", "quic://192.168.1.2:9231"),
        ("studio", "quic://192.168.1.3:9231"),
    ]);
    cx.update(|_, cx| crate::ui::direct_machines::install(direct, cx));
    let (penguin, edits) = harness.present_direct("penguin", routes[0], &[], cx);
    redraw(cx);
    open_workspace_switcher_for_creation(cx);
    let rows = [
        "workspace-switcher-new-scratch-workspace",
        "workspace-switcher-new-workspace",
        "workspace-switcher-new-remote-workspace",
    ]
    .map(|selector| {
        cx.debug_bounds(selector)
            .unwrap_or_else(|| panic!("missing switcher creation row: {selector}"))
    });
    assert!(rows.is_sorted_by_key(|row| row.top()));

    click("workspace-switcher-new-remote-workspace", cx);
    assert!(machine_chooser_open(&harness, cx));
    // studio isn't connected, so the chooser starts on penguin and a click on studio takes
    // nothing.
    click("machine-chooser-machine-1", cx);
    assert!(machine_chooser_open(&harness, cx));
    press_return(cx);

    assert!(!machine_chooser_open(&harness, cx));
    assert_eq!(
        remote_pin_target(&harness, cx),
        Some((penguin, "fresh workspace".to_owned()))
    );
    assert_eq!(edits.submitted(), Vec::new());
    assert_eq!(harness.local.submitted(), Vec::new());
}

/// Two saved Machines that give one name read apart in the Machine chooser by the address each
/// route reaches, and each row reaches its own route.
#[gpui::test]
fn same_named_saved_machines_should_read_apart_in_the_machine_chooser(cx: &mut TestAppContext) {
    use spaceterm_ui::a11y_testing::A11yTree;

    let (harness, cx) = MultiMachineHarness::new(cx);
    let (direct, routes) = crate::direct_connections::tests::disconnected_routes_at(&[
        ("studio", "quic://192.168.1.3:9231"),
        ("studio", "quic://192.168.1.2:9231"),
    ]);
    cx.update(|_, cx| crate::ui::direct_machines::install(direct, cx));
    // Only the route at .3 is presented, so only its row takes a Workspace.
    let (key, _) = harness.present_direct("studio", routes[0], &[], cx);
    redraw(cx);

    cx.dispatch_action(crate::ui::NewRemoteWorkspace);
    cx.run_until_parked();
    let options: Vec<_> = A11yTree::read(cx)
        .with_role("ListBoxOption")
        .iter()
        .map(|option| option["aria"]["label"].as_str().unwrap().to_owned())
        .collect();
    // Rows follow the addresses, so the presented route at .3 is the second.
    assert_eq!(
        options,
        ["studio (192.168.1.2:9231)", "studio (192.168.1.3:9231)"]
    );
    press_return(cx);

    assert_eq!(remote_pin_target(&harness, cx), Some((key, String::new())));
    assert_eq!(harness.local.submitted(), Vec::new());
}

/// Without a saved Machine the Machine chooser says so, and its Add Machine button opens
/// Settings' Add Machine journey, so nothing enters a host here.
#[gpui::test]
fn the_machine_chooser_without_saved_machines_should_offer_add_machine(cx: &mut TestAppContext) {
    use spaceterm_ui::a11y_testing::{A11yTree, perform};

    let (_, _, cx) = workspace_manager(cx);
    let requests = Rc::new(std::cell::Cell::new(0usize));
    cx.update(|_, cx| {
        let requests = requests.clone();
        cx.on_action(
            move |_: &crate::ui::settings_window::AddMachine, _: &mut gpui::App| {
                requests.set(requests.get() + 1);
            },
        );
    });
    cx.dispatch_action(crate::ui::NewRemoteWorkspace);
    cx.run_until_parked();
    let tree = A11yTree::read(cx);
    assert!(tree.find_text("No Machines").is_some());
    assert!(tree.with_role("ListBoxOption").is_empty());

    perform(cx, tree.node("Add Machine"), gpui::accesskit::Action::Click);

    assert_eq!(requests.get(), 1, "Add Machine opens Settings' journey");
    assert!(
        A11yTree::read(cx).find_text("No Machines").is_none(),
        "the chooser closes"
    );
}

/// Choosing a saved Machine opens the Directory Picker browsing that Machine, its path led by the
/// Machine's name.
#[gpui::test]
fn choosing_a_machine_should_browse_its_directories(cx: &mut TestAppContext) {
    // The picker reads penguin's directories over a channel whose worker answers from its own
    // thread.
    cx.executor().allow_parking();
    let (harness, cx) = MultiMachineHarness::new(cx);
    saved_machines(&harness, cx);

    cx.update(|window, cx| {
        harness.manager.update(cx, |manager, cx| {
            manager.start_workspace_creation(WorkspaceCreation::Remote, String::new(), window, cx);
        })
    });
    cx.run_until_parked();
    press_return(cx);

    assert!(
        harness
            .manager
            .read_with(cx, |manager, _| manager.pin_picker.is_some()),
        "the picker opens on the chosen Machine"
    );
    assert_eq!(
        spaceterm_ui::a11y_testing::A11yTree::read(cx).node("penguin:")["aria"]["role"],
        "Label",
        "the search line names the Machine the picker browses"
    );
    assert_eq!(harness.local.submitted(), Vec::new());
}

/// Escape cancels New Remote Workspace from either step. It asks no Machine for anything and
/// returns the keyboard to the Workspace's terminal.
#[gpui::test]
fn cancelling_new_remote_workspace_should_ask_nothing_and_restore_terminal_focus(
    cx: &mut TestAppContext,
) {
    // The picker reads penguin's directories over a channel whose worker answers from its own
    // thread.
    cx.executor().allow_parking();
    let (harness, cx) = MultiMachineHarness::new(cx);
    harness.publish(MachineKey::LOCAL, &harness.local, &[("Here", 1)], cx);
    let edits = saved_machines(&harness, cx);
    cx.update(|window, cx| {
        harness
            .manager
            .update(cx, |manager, cx| manager.focus(window, cx))
    });
    cx.run_until_parked();
    let terminal_focused = |cx: &mut VisualTestContext| {
        cx.update(|window, cx| {
            harness
                .manager
                .read(cx)
                .workspaces
                .active()
                .payload()
                .read(cx)
                .focused_terminal_is_focused(window, cx)
        })
    };
    assert!(terminal_focused(cx));

    click("create-workspace-button", cx);
    click("create-workspace-menu-new-remote-workspace", cx);
    assert!(machine_chooser_open(&harness, cx));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(!machine_chooser_open(&harness, cx));
    assert!(terminal_focused(cx), "Escape in the Machine chooser");

    click("create-workspace-button", cx);
    click("create-workspace-menu-new-remote-workspace", cx);
    press_return(cx);
    assert!(
        harness
            .manager
            .read_with(cx, |manager, _| manager.pin_picker.is_some())
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    assert!(
        harness
            .manager
            .read_with(cx, |manager, _| manager.pin_picker.is_none())
    );
    assert!(terminal_focused(cx), "Escape in the Directory Picker");
    assert_eq!(edits.submitted(), Vec::new());
    assert_eq!(harness.local.submitted(), Vec::new());
}

/// Choose Workspace replaces an open Machine chooser or Directory Picker of New Remote
/// Workspace and takes over the focus owner each would restore, so Escape in the switcher returns
/// the keyboard to the Workspace's terminal.
#[gpui::test]
fn the_switcher_should_replace_new_remote_workspace_and_restore_terminal_focus(
    cx: &mut TestAppContext,
) {
    // The picker reads penguin's directories over a channel whose worker answers from its own
    // thread.
    cx.executor().allow_parking();
    let (harness, cx) = MultiMachineHarness::new(cx);
    harness.publish(MachineKey::LOCAL, &harness.local, &[("Here", 1)], cx);
    saved_machines(&harness, cx);
    cx.update(|window, cx| {
        harness
            .manager
            .update(cx, |manager, cx| manager.focus(window, cx))
    });
    cx.run_until_parked();
    let terminal_focused = |cx: &mut VisualTestContext| {
        cx.update(|window, cx| {
            harness
                .manager
                .read(cx)
                .workspaces
                .active()
                .payload()
                .read(cx)
                .focused_terminal_is_focused(window, cx)
        })
    };
    let switcher_open =
        |cx: &mut VisualTestContext| cx.update(|window, cx| window_combo_box_is_open(window, cx));
    assert!(terminal_focused(cx));

    cx.dispatch_action(crate::ui::NewRemoteWorkspace);
    cx.run_until_parked();
    assert!(machine_chooser_open(&harness, cx));
    open_workspace_switcher(cx);
    assert!(switcher_open(cx));
    assert!(!machine_chooser_open(&harness, cx));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(
        terminal_focused(cx),
        "Escape after replacing the Machine chooser"
    );

    cx.dispatch_action(crate::ui::NewRemoteWorkspace);
    cx.run_until_parked();
    press_return(cx);
    assert!(
        harness
            .manager
            .read_with(cx, |manager, _| manager.pin_picker.is_some())
    );
    open_workspace_switcher(cx);
    assert!(switcher_open(cx));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    assert!(
        harness
            .manager
            .read_with(cx, |manager, _| manager.pin_picker.is_none())
    );
    assert!(
        terminal_focused(cx),
        "Escape after replacing the Directory Picker"
    );
}

/// Switching to another application closes New Remote Workspace's Machine chooser or Directory
/// Picker, and switching back returns the keyboard to the Workspace's terminal.
#[gpui::test]
fn new_remote_workspace_should_restore_terminal_focus_after_switching_applications(
    cx: &mut TestAppContext,
) {
    // The picker reads penguin's directories over a channel whose worker answers from its own
    // thread.
    cx.executor().allow_parking();
    let (harness, cx) = MultiMachineHarness::new(cx);
    harness.publish(MachineKey::LOCAL, &harness.local, &[("Here", 1)], cx);
    saved_machines(&harness, cx);
    cx.update(|window, cx| {
        window.activate_window();
        harness
            .manager
            .update(cx, |manager, cx| manager.focus(window, cx))
    });
    cx.run_until_parked();
    let terminal_focused = |cx: &mut VisualTestContext| {
        cx.update(|window, cx| {
            harness
                .manager
                .read(cx)
                .workspaces
                .active()
                .payload()
                .read(cx)
                .focused_terminal_is_focused(window, cx)
        })
    };
    let switch_away_and_back = |cx: &mut VisualTestContext| {
        cx.deactivate_window();
        cx.run_until_parked();
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
    };
    assert!(terminal_focused(cx));

    cx.dispatch_action(crate::ui::NewRemoteWorkspace);
    cx.run_until_parked();
    assert!(machine_chooser_open(&harness, cx));
    switch_away_and_back(cx);
    assert!(!machine_chooser_open(&harness, cx));
    assert!(terminal_focused(cx), "after the Machine chooser");

    cx.dispatch_action(crate::ui::NewRemoteWorkspace);
    cx.run_until_parked();
    press_return(cx);
    assert!(
        harness
            .manager
            .read_with(cx, |manager, _| manager.pin_picker.is_some())
    );
    switch_away_and_back(cx);
    assert!(
        harness
            .manager
            .read_with(cx, |manager, _| manager.pin_picker.is_none())
    );
    assert!(terminal_focused(cx), "after the Directory Picker");
}

/// A directory chosen on penguin's server is the new Workspace's pin there. Choosing a directory
/// one of that server's Workspaces is already pinned to opens that Workspace instead.
#[gpui::test]
fn new_remote_workspace_should_pin_on_its_machine_and_reuse_a_workspace_pinned_there(
    cx: &mut TestAppContext,
) {
    use spaceterm_core::hierarchy::Mutation;

    // The harness's server matches only a directory spelled the same as the pin. The native
    // adapter test covers a server matching one directory through a symbolic link. Its directory
    // channel answers from its own thread.
    cx.executor().allow_parking();
    let (harness, cx) = MultiMachineHarness::new(cx);
    let route = named_route("penguin");
    let (key, penguin_edits) = harness.present_direct("penguin", route, &[("Far", 7)], cx);
    let mut inventory = core_inventory(harness.next_revision(), &[("Far", 7)]);
    inventory.workspaces[0].pinned_directory = Some(PathBuf::from("/srv/app"));
    penguin_edits.set_inventory(inventory);
    cx.update(|window, cx| {
        harness.manager.update(cx, |manager, cx| {
            manager.sync_workspaces(key, window, cx);
        })
    });
    cx.run_until_parked();
    let open = |directory: &str, cx: &mut VisualTestContext| {
        cx.update(|window, cx| {
            harness.manager.update(cx, |manager, cx| {
                manager.open_core_directory(
                    key,
                    String::new(),
                    PathBuf::from(directory),
                    window,
                    cx,
                );
            })
        });
        // The owning server's directory worker answers before the Workspace opens.
        let deadline = Instant::now() + std::time::Duration::from_secs(5);
        while harness
            .manager
            .read_with(cx, |manager, _| manager.pending_core_directory.is_some())
        {
            assert!(Instant::now() < deadline, "the server answers");
            std::thread::sleep(std::time::Duration::from_millis(5));
            cx.run_until_parked();
        }
    };

    open("/srv/app", cx);
    let pinned = harness.manager.read_with(cx, |manager, _| {
        let active = manager.workspaces.active_workspace_id()?;
        let on_penguin = matches!(
            manager.binding.owner(active).and_then(|key| manager.binding.origin(key)),
            Some(MachineOrigin::Direct(direct)) if direct.route == route
        );
        on_penguin.then(|| manager.workspaces.active().name().to_owned())
    });
    assert_eq!(pinned.as_deref(), Some("Far"), "the pinned Workspace opens");
    assert_eq!(penguin_edits.submitted(), Vec::new());

    open("/srv/other", cx);
    assert_eq!(
        penguin_edits.submitted(),
        vec![Mutation::CreateWorkspace {
            name: String::new(),
            directory: Some(PathBuf::from("/srv/other")),
            control: spaceterm_core::hierarchy::CreateControl::Creator,
        }]
    );
    assert_eq!(harness.local.submitted(), Vec::new());
}

/// Selecting another Workspace while penguin's server answers is newer navigation. The answer
/// naming a Workspace already pinned there then moves neither the selection nor the keyboard, and
/// creates nothing.
#[gpui::test]
fn a_late_directory_answer_should_never_override_newer_navigation(cx: &mut TestAppContext) {
    assert_eq!(
        late_directory_answer_after("/srv/app", &[Navigation::Workspace("There")], cx),
        ("There".to_owned(), Vec::new())
    );
}

/// Selecting another Workspace and returning to the first while penguin's server answers is still
/// newer navigation, though the same Workspace is active again.
#[gpui::test]
fn a_late_directory_answer_should_never_override_navigation_that_returned(cx: &mut TestAppContext) {
    assert_eq!(
        late_directory_answer_after(
            "/srv/app",
            &[
                Navigation::Workspace("There"),
                Navigation::Workspace("Here")
            ],
            cx
        ),
        ("Here".to_owned(), Vec::new())
    );
}

/// A late answer naming no pinned Workspace still creates the one the person asked for on
/// penguin's server, which joins the sidebar without overriding the newer selection.
#[gpui::test]
fn a_late_directory_creation_should_never_override_newer_navigation(cx: &mut TestAppContext) {
    use spaceterm_core::hierarchy::Mutation;

    assert_eq!(
        late_directory_answer_after("/srv/new", &[Navigation::Workspace("There")], cx),
        (
            "There".to_owned(),
            vec![Mutation::CreateWorkspace {
                name: String::new(),
                directory: Some(PathBuf::from("/srv/new")),
                control: spaceterm_core::hierarchy::CreateControl::Creator,
            }]
        )
    );
}

/// Selecting another Tab in the Active Workspace while penguin's server answers is newer
/// navigation, which the answer naming a Workspace pinned there never overrides.
#[gpui::test]
fn a_late_directory_answer_should_never_override_a_newer_tab_selection(cx: &mut TestAppContext) {
    assert_eq!(
        late_directory_answer_after("/srv/app", &[Navigation::OtherTab], cx),
        ("Here".to_owned(), Vec::new())
    );
}

/// Moving to another Pane of the Active Tab while penguin's server answers is newer navigation
/// too.
#[gpui::test]
fn a_late_directory_answer_should_never_override_a_newer_pane_focus(cx: &mut TestAppContext) {
    assert_eq!(
        late_directory_answer_after("/srv/app", &[Navigation::OtherPane], cx),
        ("Here".to_owned(), Vec::new())
    );
}

/// Opening Terminal Find in the same Pane while penguin's server answers moves the keyboard, so
/// the answer leaves it in Find.
#[gpui::test]
fn a_late_directory_answer_should_never_take_the_keyboard_from_terminal_find(
    cx: &mut TestAppContext,
) {
    assert_eq!(
        late_directory_answer_after("/srv/app", &[Navigation::FindOpened], cx),
        ("Here".to_owned(), Vec::new())
    );
}

/// Opening and closing Terminal Find before penguin's server answers is still later keyboard
/// intent, though the keyboard is back in the same terminal.
#[gpui::test]
fn a_late_directory_answer_should_never_override_terminal_find_that_closed(
    cx: &mut TestAppContext,
) {
    assert_eq!(
        late_directory_answer_after("/srv/app", &[Navigation::FindClosed], cx),
        ("Here".to_owned(), Vec::new())
    );
}

/// One explicit navigation a person makes while a directory answer is held back.
#[derive(Clone, Copy)]
enum Navigation {
    /// Selects the named Workspace's sidebar row.
    Workspace(&'static str),
    /// Selects the Active Workspace's other Tab in the Tab strip.
    OtherTab,
    /// Clicks the Active Tab's other Pane.
    OtherPane,
    /// Opens Terminal Find in the Focused Pane and leaves it open.
    FindOpened,
    /// Opens Terminal Find in the Focused Pane, then closes it, returning to the terminal.
    FindClosed,
}

/// Opens `directory` on penguin, whose "Far" is pinned to `/srv/app`, from "Here", which has a
/// second Tab and a split Pane. Makes each of `navigation` while penguin's answer is held back,
/// then releases it. Returns the Active Workspace's name once the answer settles, with what
/// penguin was asked to change.
fn late_directory_answer_after(
    directory: &str,
    navigation: &[Navigation],
    cx: &mut TestAppContext,
) -> (String, Vec<spaceterm_core::hierarchy::Mutation>) {
    use std::sync::atomic::{AtomicBool, Ordering};

    // The held answer arrives from the directory worker's own thread.
    cx.executor().allow_parking();
    let open = Arc::new(AtomicBool::new(false));
    let adapters = WorkspaceManagerAdapters {
        core_directories: crate::ui::directory_picker::core_directory_testing::gated(Arc::clone(
            &open,
        )),
        ..workspace_adapters()
    };
    let (harness, cx) = MultiMachineHarness::using(adapters, cx);
    // An active window reports each keyboard owner the person leaves.
    cx.update(|window, _| window.activate_window());
    let local = [("Here", 1), ("There", 2)];
    harness.publish(MachineKey::LOCAL, &harness.local, &local, cx);
    // "Here" gains a second Tab and a Pane split from its first.
    let mut inventory = core_inventory(harness.next_revision(), &local);
    let here = &mut inventory.workspaces[0];
    let mut tab = here.tabs[0].clone();
    tab.id = [180; 32];
    tab.root_pane = [181; 32];
    tab.panes[0].id = [181; 32];
    let mut split = here.tabs[0].panes[0].clone();
    split.id = [182; 32];
    split.source = Some(here.tabs[0].panes[0].id);
    here.tabs[0].panes.push(split);
    here.tabs.push(tab);
    harness.local.set_inventory(inventory);
    cx.update(|window, cx| {
        harness.manager.update(cx, |manager, cx| {
            manager.sync_workspaces(MachineKey::LOCAL, window, cx);
        })
    });
    let route = named_route("penguin");
    let (key, penguin_edits) = harness.present_direct("penguin", route, &[("Far", 7)], cx);
    let mut inventory = core_inventory(harness.next_revision(), &[("Far", 7)]);
    inventory.workspaces[0].pinned_directory = Some(PathBuf::from("/srv/app"));
    penguin_edits.set_inventory(inventory);
    cx.update(|window, cx| {
        harness.manager.update(cx, |manager, cx| {
            manager.sync_workspaces(key, window, cx);
        })
    });
    redraw(cx);
    let here = harness.named("Here", cx);
    cx.update(|window, cx| {
        harness.manager.update(cx, |manager, cx| {
            manager.activate_workspace(here, window, cx);
            manager.focus(window, cx);
        })
    });
    redraw(cx);
    cx.update(|window, cx| {
        harness.manager.update(cx, |manager, cx| {
            manager.open_core_directory(key, String::new(), PathBuf::from(directory), window, cx);
        })
    });
    redraw(cx);
    assert!(
        harness
            .manager
            .read_with(cx, |manager, _| manager.pending_core_directory.is_some()),
        "the server's answer is held back"
    );

    let terminal = |cx: &mut VisualTestContext| {
        harness.manager.read_with(cx, |manager, cx| {
            manager
                .workspaces
                .active()
                .payload()
                .read(cx)
                .active_terminal_identity(cx)
        })
    };
    for step in navigation {
        let before = terminal(cx);
        if let Navigation::FindOpened | Navigation::FindClosed = step {
            // Window readiness starts the Pane's Terminal Session, which Find reads, a step per
            // frame once a frame measured the stage.
            for _ in 0..4 {
                redraw(cx);
                cx.executor()
                    .advance_clock(std::time::Duration::from_millis(16));
            }
            redraw(cx);
            cx.dispatch_action(crate::ui::OpenTerminalFind);
            cx.run_until_parked();
            assert!(cx.debug_bounds("terminal-find-bar").is_some());
            if let Navigation::FindClosed = step {
                cx.simulate_keystrokes("escape");
                cx.run_until_parked();
                assert!(cx.debug_bounds("terminal-find-bar").is_none());
            }
            continue;
        }
        let selector = match *step {
            Navigation::Workspace(name) => {
                format!("workspace-row-{}-inactive", harness.named(name, cx).get())
            }
            Navigation::OtherTab => (1..=20)
                .map(|tab| format!("tab-item-{tab}-inactive"))
                .find(|selector| cx.debug_bounds(selector.clone().leak()).is_some())
                .expect("the Active Workspace shows its other Tab"),
            Navigation::OtherPane => (1..=20)
                .filter(|pane| *pane != before.1.get())
                .map(|pane| format!("pane-surface-{pane}"))
                .find(|selector| cx.debug_bounds(selector.clone().leak()).is_some())
                .expect("the Active Tab shows its other Pane"),
            Navigation::FindOpened | Navigation::FindClosed => unreachable!(),
        };
        click(selector.leak(), cx);
        if !matches!(step, Navigation::Workspace(_)) {
            assert_ne!(terminal(cx), before, "the person navigated within \"Here\"");
        }
    }
    open.store(true, Ordering::Release);
    let deadline = Instant::now() + std::time::Duration::from_secs(5);
    while harness
        .manager
        .read_with(cx, |manager, _| manager.pending_core_directory.is_some())
    {
        assert!(Instant::now() < deadline, "the server answers");
        std::thread::sleep(std::time::Duration::from_millis(5));
        cx.run_until_parked();
    }

    assert_eq!(harness.local.submitted(), Vec::new());
    let active = harness.manager.read_with(cx, |manager, _| {
        manager.workspaces.active().name().to_owned()
    });
    (active, penguin_edits.submitted())
}

/// A server whose edits are still connecting holds the chosen directory until it reads its first
/// inventory, then takes the Workspace.
#[gpui::test]
fn new_remote_workspace_should_wait_for_the_machines_edits(cx: &mut TestAppContext) {
    use spaceterm_core::hierarchy::Mutation;

    let (harness, cx) = MultiMachineHarness::new(cx);
    let edits = Rc::new(crate::ui::workspaces::testing::ScriptedEdits::new(None));
    edits.set_connected(false);
    let (key, _) = harness.present_direct_edits("penguin", named_route("penguin"), &edits, cx);

    cx.update(|window, cx| {
        harness.manager.update(cx, |manager, cx| {
            manager.open_core_directory(key, String::new(), PathBuf::from("/srv/app"), window, cx);
        })
    });
    cx.run_until_parked();
    assert_eq!(
        edits.submitted(),
        Vec::new(),
        "nothing is asked of an unready server"
    );
    assert!(
        harness
            .manager
            .read_with(cx, |manager, _| manager.pending_core_directory.is_some())
    );

    edits.set_connected(true);
    edits.set_inventory(core_inventory(harness.next_revision(), &[]));
    cx.update(|window, cx| {
        harness
            .manager
            .update(cx, |manager, cx| manager.sync_workspaces(key, window, cx))
    });
    cx.run_until_parked();

    assert_eq!(
        edits.submitted(),
        vec![Mutation::CreateWorkspace {
            name: String::new(),
            directory: Some(PathBuf::from("/srv/app")),
            control: spaceterm_core::hierarchy::CreateControl::Creator,
        }]
    );
    assert!(
        harness
            .manager
            .read_with(cx, |manager, _| manager.pending_core_directory.is_none())
    );
    assert_eq!(harness.local.submitted(), Vec::new());
}

/// A server withdrawn while a chosen directory waits for its edits ends that request and says the
/// Workspace couldn't open, so a later connection never creates it unasked.
#[gpui::test]
fn new_remote_workspace_should_end_when_its_machine_is_withdrawn(cx: &mut TestAppContext) {
    let (harness, cx) = MultiMachineHarness::new(cx);
    let edits = Rc::new(crate::ui::workspaces::testing::ScriptedEdits::new(None));
    edits.set_connected(false);
    let (key, _) = harness.present_direct_edits("penguin", named_route("penguin"), &edits, cx);
    cx.update(|window, cx| {
        harness.manager.update(cx, |manager, cx| {
            manager.open_core_directory(key, String::new(), PathBuf::from("/srv/app"), window, cx);
        })
    });
    cx.run_until_parked();
    assert!(!cx.update(|window, cx| window_modal_is_open(window, cx)));

    cx.update(|window, cx| {
        harness.manager.update(cx, |manager, cx| {
            manager.withdraw_core_workspaces(key, window, cx);
        })
    });
    cx.run_until_parked();

    assert!(
        harness
            .manager
            .read_with(cx, |manager, _| manager.pending_core_directory.is_none())
    );
    assert!(cx.update(|window, cx| window_modal_is_open(window, cx)));
    assert_eq!(edits.submitted(), Vec::new());
}
