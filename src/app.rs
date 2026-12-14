use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::Arc;

use gpui::{
    App, AppContext, Bounds, TitlebarOptions, Window, WindowBounds, WindowOptions, actions, px,
    size,
};

use crate::platform::app_directories::AppDirectoryEnvironment;
use crate::platform::app_paths::AppPaths;
use crate::platform::application_menu::{
    ApplicationMenuAdapter, ApplicationMenuCommand, ApplicationMenuError,
};
use crate::platform::application_quit::{
    ApplicationQuitAdapter, ApplicationQuitDecision, ApplicationQuitHandler,
    ApplicationQuitRequest, QuitAnswer, QuitButtons, QuitPrompt, StatusAreaName,
};
use crate::platform::quit_policy::{QuitAction, RelaunchQuit};
use crate::ssh::command::OpenSshExecutable;
use crate::ssh::host_config::HostConfigFilesystem;
use crate::ssh::process::SshProcessAdapter;
use crate::ssh::startup_environment::StartupSshEnvironment;
use crate::terminal::{NativeServiceOrigin, NativeServiceStatus, SelectionCopy};
use crate::ui::{ChooseWorkspace, NewScratchWorkspace, WorkspaceManager};

#[derive(Debug, thiserror::Error)]
pub(crate) enum StartupDependenciesError {
    #[error("Home directory unavailable")]
    MissingHome,
    #[error("Home directory is not absolute")]
    RelativeHome,
    #[error("application paths are unavailable")]
    Paths,
}

pub(crate) struct StartupDependencies<A: SshProcessAdapter> {
    paths: Arc<AppPaths>,
    pub(crate) home_directory: PathBuf,
    ssh_environment: StartupSshEnvironment,
    executable: OpenSshExecutable,
    process_adapter: A,
    host_config_filesystem: Arc<dyn HostConfigFilesystem>,
}

impl<A: SshProcessAdapter> StartupDependencies<A> {
    pub(crate) fn core_context_paths(&self) -> Arc<AppPaths> {
        Arc::clone(&self.paths)
    }

    pub(crate) fn settings_storage(&self) -> Arc<dyn crate::settings::storage::SettingsStorage> {
        Arc::new(crate::settings::storage::ConfigSettingsStorage::new(
            Arc::clone(&self.paths),
        ))
    }
    #[cfg_attr(
        not(target_os = "macos"),
        allow(
            dead_code,
            reason = "only macOS composition creates a background image store"
        )
    )]
    pub(crate) fn background_image_store(
        &self,
        inspector: Arc<dyn crate::background_image::ImageInspector>,
    ) -> Arc<crate::background_image::BackgroundImageStore> {
        Arc::new(crate::background_image::BackgroundImageStore::new(
            Arc::clone(&self.paths),
            inspector,
        ))
    }
    /// The same file the settings storage reads and writes, as other programs open it.
    pub(crate) fn settings_file(
        &self,
    ) -> Rc<dyn crate::platform::settings_file::SettingsFileAccess> {
        Rc::new(crate::platform::settings_file::SystemSettingsFile::new(
            self.paths.directories().settings_file(),
            &self.home_directory,
        ))
    }
    pub(crate) fn capture(
        path_environment: AppDirectoryEnvironment,
        ssh_environment: StartupSshEnvironment,
        paths: AppPaths,
        executable: OpenSshExecutable,
        process_adapter: A,
        host_config_filesystem: Arc<dyn HostConfigFilesystem>,
    ) -> Result<Self, StartupDependenciesError> {
        let home_directory = path_environment
            .home
            .as_deref()
            .map(PathBuf::from)
            .ok_or(StartupDependenciesError::MissingHome)?;
        if !home_directory.is_absolute() {
            return Err(StartupDependenciesError::RelativeHome);
        }
        Ok(Self {
            paths: Arc::new(paths),
            home_directory,
            ssh_environment,
            executable,
            process_adapter,
            host_config_filesystem,
        })
    }

    /// The desktop's direct network connections. Construction has no effects: nothing reads
    /// saved routes, asks for a credential, or connects until the first Workspace Window opens.
    pub(crate) fn direct_machines(&self) -> crate::direct_connections::DirectConnections {
        crate::direct_connections::DirectConnections::with_credentials(
            crate::application_identity::ApplicationIdentity::current().directory_name(),
            Arc::new(spaceterm_client::records::PrivateRecords::new(Arc::new(
                crate::direct_connection_storage::DesktopRecordFile::new(Arc::clone(&self.paths)),
            ))),
            spaceterm_core::native_client::credentials::native(
                crate::application_identity::ApplicationIdentity::current().directory_name(),
            )
            .unwrap_or_else(|_| Arc::new(spaceterm_core::native_client::credentials::Unavailable)),
        )
    }

    /// Captures setup dependencies without contacting a server.
    pub(crate) fn ssh_setup_factory(
        &self,
        askpass: Arc<dyn crate::ssh::askpass::AskPassWindowFactory>,
        artifacts: Option<PathBuf>,
        direct: crate::direct_connections::DirectConnections,
    ) -> Rc<dyn crate::ui::ssh_setup::SshSetupFactory>
    where
        A: crate::ssh::provisioning::SshCoreBootstrap + Clone + 'static,
    {
        Rc::new(NativeSshSetupFactory {
            paths: Arc::clone(&self.paths),
            home: self.home_directory.clone(),
            startup: self.ssh_environment.clone(),
            executable: self.executable.clone(),
            adapter: self.process_adapter.clone(),
            filesystem: Arc::clone(&self.host_config_filesystem),
            askpass,
            artifacts,
            direct,
        })
    }
}

struct NativeSshSetupFactory<A: SshProcessAdapter> {
    paths: Arc<AppPaths>,
    home: PathBuf,
    startup: StartupSshEnvironment,
    executable: OpenSshExecutable,
    adapter: A,
    filesystem: Arc<dyn HostConfigFilesystem>,
    askpass: Arc<dyn crate::ssh::askpass::AskPassWindowFactory>,
    artifacts: Option<PathBuf>,
    direct: crate::direct_connections::DirectConnections,
}
impl<A> crate::ui::ssh_setup::SshSetupFactory for NativeSshSetupFactory<A>
where
    A: SshProcessAdapter + crate::ssh::provisioning::SshCoreBootstrap + Clone + 'static,
{
    fn backend(&self) -> Option<Arc<dyn crate::ssh::provisioning::SshSetupBackend>> {
        use crate::ssh::provisioning::{CoreArtifactCatalog, NativeSshSetup, NativeSshSetupConfig};
        Some(Arc::new(NativeSshSetup::new(
            NativeSshSetupConfig {
                paths: Arc::clone(&self.paths),
                home: self.home.clone(),
                startup: self.startup.clone(),
                executable: self.executable.clone(),
                adapter: self.adapter.clone(),
                filesystem: Arc::clone(&self.filesystem),
                bootstrap: Arc::new(self.adapter.clone()),
                artifacts: CoreArtifactCatalog::new(self.artifacts.clone()),
            },
            self.direct.clone(),
        )))
    }
    fn prompts(
        &self,
        window: &Window,
        cx: &mut App,
    ) -> Option<Arc<dyn crate::ssh::askpass::AskPassAttemptFactory>> {
        self.askpass.create(window, cx).ok()
    }
    fn hosts(&self) -> Arc<dyn crate::ui::ssh_setup::SshHostSource> {
        Arc::new(NativeSshHosts {
            filesystem: Arc::clone(&self.filesystem),
            roots: crate::ssh::host_config::HostConfigRoots {
                user: self.home.join(".ssh/config"),
                system: PathBuf::from("/etc/ssh/ssh_config"),
                home: self.home.clone(),
            },
        })
    }
}

struct NativeSshHosts {
    filesystem: Arc<dyn HostConfigFilesystem>,
    roots: crate::ssh::host_config::HostConfigRoots,
}

impl crate::ui::ssh_setup::SshHostSource for NativeSshHosts {
    fn hosts(&self) -> Vec<crate::domain::SshDestination> {
        crate::ssh::host_config::discover_ssh_hosts(
            self.filesystem.as_ref(),
            &self.roots,
            crate::ssh::host_config::HostDiscoveryLimits::default(),
        )
        .hosts
        .into_iter()
        .filter_map(|host| {
            crate::domain::SshDestination::new(host.alias().as_str().to_owned()).ok()
        })
        .collect()
    }
}

actions!(
    spaceterm,
    [
        ShowAboutApplication,
        OpenApplicationHelp,
        QuitApplication,
        QuitUninstalledApplication,
        CloseAllWindows,
        DismissApplication,
        HideApplication,
        HideOtherApplications,
        ShowAllApplications,
        MinimizeWindow,
        ZoomActiveWindow,
        BringAllWindowsToFront,
        ToggleFullScreen
    ]
);

pub(crate) fn init(
    cx: &mut App,
    application_menu: Rc<dyn ApplicationMenuAdapter>,
    application_quit: Rc<dyn ApplicationQuitAdapter>,
) -> Result<(), crate::platform::application_quit::ApplicationQuitError> {
    install_application_menu_actions(cx, Rc::clone(&application_menu));
    let quit_coordinator = install_application_quit(cx, Rc::clone(&application_quit))?;
    // GPUI otherwise exits on its own when the last window closes outside macOS, before the
    // client can stay in its status area. Only the client's quit policy below ends it.
    cx.set_quit_mode(gpui::QuitMode::Explicit);
    let quits = application_quit.last_window_policy()
        == crate::platform::application_quit::LastWindowPolicy::Quit;
    let adapter = application_quit.clone();
    let pending = Rc::new(std::cell::Cell::new(false));
    cx.on_window_closed(move |cx, id| {
        if let Some(index) = cx
            .default_global::<QuitPromptHosts>()
            .0
            .iter()
            .position(|host| *host == id)
        {
            cx.default_global::<QuitPromptHosts>().0.remove(index);
            return;
        }
        if cx.windows().is_empty() && !pending.replace(true) {
            let adapter = adapter.clone();
            let pending = pending.clone();
            cx.defer(move |cx| follow_last_window_policy(quits, adapter, pending, false, cx));
        }
    })
    .detach();
    // A real quit ends the view a closed window left. Only a closed window keeps one.
    cx.on_app_quit(|cx| {
        crate::ui::remembered_view::forget(cx);
        async {}
    })
    .detach();
    crate::ui::settings_window::init(cx);
    #[cfg(feature = "developer-tools")]
    crate::ui::developer_workbench::init(cx);
    crate::ui::updates::init(cx);
    cx.on_action(choose_workspace_from_global_action);
    cx.on_action(|_: &CloseAllWindows, cx| {
        // Window action dispatch temporarily owns its Window, so close after it returns.
        cx.defer(close_all_windows);
    });
    cx.on_action(move |_: &DismissApplication, cx| {
        let coordinator = Rc::clone(&quit_coordinator);
        // Window action dispatch temporarily owns its Window, so the choice reads every window
        // after it returns.
        cx.defer(move |cx| coordinator.dismiss(cx));
    });
    let uninstalled = Rc::clone(&application_quit);
    // Uninstall SpaceTerm removed SpaceTerm Core and the app, so no Terminal Session remains
    // for the quit warning to protect and the client exits at once.
    cx.on_action(move |_: &QuitUninstalledApplication, cx| {
        let application_quit = Rc::clone(&uninstalled);
        cx.defer(move |cx| application_quit.confirm_quit(cx));
    });
    cx.on_action(move |_: &QuitApplication, cx| {
        let application_quit = Rc::clone(&application_quit);
        // Window action dispatch temporarily owns its Window. Read all Workspace
        // close facts after that Window has returned to the application registry.
        cx.defer(move |cx| application_quit.request_quit(cx));
    });
    cx.on_action(|_: &HideApplication, cx| cx.hide());
    cx.on_action(|_: &HideOtherApplications, cx| cx.hide_other_apps());
    cx.on_action(|_: &ShowAllApplications, cx| cx.unhide_other_apps());
    cx.on_action(minimize_active_window);
    cx.on_action(toggle_active_window_full_screen);
    if let Err(error) = application_menu.install(cx) {
        eprintln!("failed to install the application menu: {error}");
    }
    application_menu.follow_chosen_commands(Rc::new(menu_command_chosen), cx);
    crate::keybindings::runtime::attach_application_menu(application_menu, cx);
    Ok(())
}

/// Follows the last-window policy once the client has no window and no regular window is opening.
/// A window still opening may keep the client reachable, so the policy waits until every one has
/// opened or failed to. `pending` stays set until the policy has run, so closes in between start
/// no second check. `waited` says whether the policy already waited for such a window.
fn follow_last_window_policy(
    quits: bool,
    adapter: Rc<dyn ApplicationQuitAdapter>,
    pending: Rc<std::cell::Cell<bool>>,
    waited: bool,
    cx: &mut App,
) {
    if cx.windows().is_empty() {
        let (waiting_adapter, waiting_pending) = (adapter.clone(), pending.clone());
        if crate::ui::window_opening::after_regular_windows_open(cx, move |cx| {
            follow_last_window_policy(quits, waiting_adapter, waiting_pending, true, cx);
        }) {
            return;
        }
    }
    pending.set(false);
    if !cx.windows().is_empty() {
        // A window that opened while the policy waited keeps the client windowed, so a Close
        // All Windows that closed the last window before it ends here.
        if waited {
            dismissal_cancelled(cx);
        }
        return;
    }
    if take_dismissal(cx) {
        crate::status_menu::show_in_dock(cx, false);
    }
    // A status item keeps a windowless client reachable. Without one, the client exits rather
    // than run where nothing can reach it.
    if quits && !crate::status_menu::available(cx) {
        adapter.request_quit(cx);
    }
}

/// A menu-bar command that activated another window settles its originating Workspace Window's
/// held restore. A command that keeps the same window active leaves the restore held.
pub(crate) fn menu_command_chosen(origin: gpui::AnyWindowHandle, cx: &mut App) {
    if open_active_window(cx).is_some_and(|active| active != origin)
        && let Some(window) = origin.downcast::<WorkspaceManager>()
    {
        let _ = window.update(cx, |manager, _, cx| manager.person_input(cx));
    }
}

fn choose_workspace_from_global_action(_: &ChooseWorkspace, cx: &mut App) {
    let Some(workspace) = workspace_windows(cx).into_iter().next() else {
        return;
    };
    cx.defer(move |cx| {
        if workspace
            .update(cx, |manager, window, cx| {
                window.activate_window();
                manager.open_workspace_switcher(window, cx);
            })
            .is_err()
        {
            eprintln!("failed to open the Workspace Switcher from a global action");
        }
    });
}

fn install_application_menu_actions(
    cx: &mut App,
    application_menu: Rc<dyn ApplicationMenuAdapter>,
) {
    let about = Rc::clone(&application_menu);
    cx.on_action(move |_: &ShowAboutApplication, cx| {
        // A host without a native About panel presents SpaceTerm's own.
        match about.perform(ApplicationMenuCommand::ShowAbout, cx) {
            Err(ApplicationMenuError::Unavailable) => crate::ui::about_window::open_or_activate(cx),
            Err(error) => eprintln!("failed to perform an application menu command: {error}"),
            Ok(()) => {}
        }
    });
    let help = Rc::clone(&application_menu);
    cx.on_action(move |_: &OpenApplicationHelp, cx| {
        perform_application_menu_command(help.as_ref(), ApplicationMenuCommand::OpenHelp, cx);
    });
    let zoom = Rc::clone(&application_menu);
    cx.on_action(move |_: &ZoomActiveWindow, cx| {
        perform_application_menu_command(
            zoom.as_ref(),
            ApplicationMenuCommand::ZoomActiveWindow,
            cx,
        );
    });
    cx.on_action(move |_: &BringAllWindowsToFront, cx| {
        perform_application_menu_command(
            application_menu.as_ref(),
            ApplicationMenuCommand::BringAllWindowsToFront,
            cx,
        );
    });
}

fn perform_application_menu_command(
    application_menu: &dyn ApplicationMenuAdapter,
    command: ApplicationMenuCommand,
    cx: &mut App,
) {
    if let Err(error) = application_menu.perform(command, cx) {
        eprintln!("failed to perform an application menu command: {error}");
    }
}

fn minimize_active_window(_: &MinimizeWindow, cx: &mut App) {
    let Some(active_window) = cx.active_window() else {
        return;
    };
    cx.defer(move |cx| {
        if active_window
            .update(cx, |_, window, _| window.minimize_window())
            .is_err()
        {
            eprintln!("failed to minimize the active SpaceTerm window");
        }
    });
}

fn toggle_active_window_full_screen(_: &ToggleFullScreen, cx: &mut App) {
    let Some(active_window) = cx.active_window() else {
        return;
    };
    cx.defer(move |cx| {
        if active_window
            .update(cx, |_, window, _| window.toggle_fullscreen())
            .is_err()
        {
            eprintln!("failed to toggle full screen for the active SpaceTerm window");
        }
    });
}

fn install_application_quit(
    cx: &mut App,
    adapter: Rc<dyn ApplicationQuitAdapter>,
) -> Result<Rc<ApplicationQuitCoordinator>, crate::platform::application_quit::ApplicationQuitError>
{
    let coordinator = Rc::new(ApplicationQuitCoordinator {
        adapter: Rc::downgrade(&adapter),
        state: RefCell::new(ApplicationQuitCoordinatorState::Idle),
        status_area: adapter.status_area_name(),
        relaunch: RefCell::default(),
        sessions: crate::local_startup::owned_foreground()
            .then(|| Arc::new(DevelopmentQuitSessions) as Arc<dyn QuitSessions>),
    });
    let handler = Rc::clone(&coordinator);
    let handler =
        ApplicationQuitHandler::new(cx, Rc::new(move |cx, request| handler.request(request, cx)));
    adapter.install(handler.clone())?;
    adapter.follow_termination_signals(&handler);
    Ok(coordinator)
}

#[derive(Clone)]
pub(crate) struct ApplicationQuitAfterSave {
    settle: Rc<ApplicationQuitSaveSettlement>,
}

type ApplicationQuitSaveSettlement = dyn Fn(&mut App, ApplicationQuitSaveOutcome);

impl ApplicationQuitAfterSave {
    pub(crate) fn new(settle: impl Fn(&mut App, ApplicationQuitSaveOutcome) + 'static) -> Self {
        Self {
            settle: Rc::new(settle),
        }
    }

    pub(crate) fn saved(&self, cx: &mut App) {
        (self.settle)(cx, ApplicationQuitSaveOutcome::Saved);
    }

    pub(crate) fn failed(&self, cx: &mut App) {
        (self.settle)(cx, ApplicationQuitSaveOutcome::Failed);
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ApplicationQuitSaveOutcome {
    Saved,
    Failed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ApplicationQuitCoordinatorState {
    Idle,
    Observing,
    Prompting,
    SessionEnding,
    WaitingForSettings,
    WaitingForUpdater,
    /// An approved update relaunch quits. [`RelaunchQuit`] holds how far it got.
    Relaunching,
    /// A termination signal ends the process: Settings save, then SpaceTerm quits.
    Terminating,
}

struct ApplicationQuitCoordinator {
    adapter: Weak<dyn ApplicationQuitAdapter>,
    state: RefCell<ApplicationQuitCoordinatorState>,
    status_area: StatusAreaName,
    /// The quit of the approved update relaunch.
    relaunch: RefCell<RelaunchQuit<crate::updates::RelaunchApproval>>,
    /// Source Development's foreground Server and its Terminal Sessions end with the client.
    /// An installed client exits while its independently supervised Server keeps running.
    sessions: Option<Arc<dyn QuitSessions>>,
}

/// Observes the run's authoritative live Sessions independently of open client windows.
trait QuitSessions: Send + Sync {
    fn observe(
        &self,
    ) -> Result<spaceterm_core::hierarchy::CloseInventory, spaceterm_core::CoreError>;
}

struct DevelopmentQuitSessions;

impl QuitSessions for DevelopmentQuitSessions {
    fn observe(
        &self,
    ) -> Result<spaceterm_core::hierarchy::CloseInventory, spaceterm_core::CoreError> {
        use spaceterm_core::{CoreError, MachineConnection};
        let identity = crate::application_identity::ApplicationIdentity::current().directory_name();
        let core = MachineConnection::for_identity(identity)?;
        // The server pushes the inventory when it admits the link.
        let (_, revision) = core.link()?.next_inventory(0)?;
        revision.inventory.close.clone().ok_or(CoreError::Protocol)
    }
}

/// The Terminal Sessions a quit would end, as the server reported them.
#[derive(Clone)]
struct ApplicationQuitSnapshot {
    sessions: Option<spaceterm_core::hierarchy::CloseInventory>,
}

impl ApplicationQuitSnapshot {
    /// Whether the person's approval of `self` still covers `current`: no Session started since.
    fn authorizes(&self, current: &Self) -> bool {
        match (&self.sessions, &current.sessions) {
            (None, None) => true,
            (Some(authorized), Some(current)) => {
                authorized.boot == current.boot
                    && current
                        .sessions
                        .iter()
                        .filter(|pane| pane.session.is_some())
                        .all(|pane| authorized.sessions.contains(pane))
            }
            _ => false,
        }
    }
}

impl ApplicationQuitCoordinator {
    /// Answers every quit request through [`RelaunchQuit`], the policy the macOS updater test
    /// runs against Sparkle.
    fn request(
        self: &Rc<Self>,
        request: ApplicationQuitRequest,
        cx: &mut App,
    ) -> ApplicationQuitDecision {
        let approval = crate::updates::relaunch_approval(cx);
        let action = self.relaunch.borrow_mut().request(request, approval);
        self.perform(action, approval, cx)
    }

    /// Performs the next step of a quit. An approved update relaunch closes no window and asks
    /// nothing: it saves Settings, hands the relaunch to the updater and quits once. A failed
    /// save fails the relaunch at once, so an ordinary quit afterwards installs the release
    /// without starting SpaceTerm again.
    fn perform(
        self: &Rc<Self>,
        action: QuitAction,
        approval: Option<crate::updates::RelaunchApproval>,
        cx: &mut App,
    ) -> ApplicationQuitDecision {
        // An open quit warning sees the changed state when answered and closes without acting.
        let relaunching = self.relaunch.borrow().active();
        let mut state = self.state.borrow_mut();
        if relaunching {
            *state = ApplicationQuitCoordinatorState::Relaunching;
        } else if *state == ApplicationQuitCoordinatorState::Relaunching {
            *state = ApplicationQuitCoordinatorState::Idle;
        }
        drop(state);
        match action {
            QuitAction::Proceed => {
                *self.state.borrow_mut() = ApplicationQuitCoordinatorState::SessionEnding;
                return ApplicationQuitDecision::Proceed;
            }
            QuitAction::Nothing => {}
            QuitAction::SaveSettings => {
                let coordinator = Rc::clone(self);
                // The native request is still being answered. Saving follows it.
                cx.defer(move |cx| {
                    crate::ui::settings_window::quit_when_saved(
                        cx,
                        ApplicationQuitAfterSave::new(move |cx, outcome| {
                            let approval = crate::updates::relaunch_approval(cx);
                            let action = coordinator
                                .relaunch
                                .borrow_mut()
                                .saved(outcome == ApplicationQuitSaveOutcome::Saved, approval);
                            coordinator.perform(action, approval, cx);
                        }),
                    );
                });
            }
            QuitAction::Release => {
                let coordinator = Rc::clone(self);
                // The save completion can run inside the Settings Window's update.
                cx.defer(move |cx| {
                    let approval = crate::updates::relaunch_approval(cx);
                    let updater_quits = approval
                        .is_some_and(|approval| crate::updates::release_relaunch(approval, cx));
                    let action = coordinator
                        .relaunch
                        .borrow_mut()
                        .released(updater_quits, approval);
                    coordinator.perform(action, approval, cx);
                });
            }
            QuitAction::Quit => {
                let coordinator = Rc::clone(self);
                cx.defer(move |cx| {
                    if crate::updates::relaunch_approval(cx).is_some()
                        && let Some(adapter) = coordinator.adapter.upgrade()
                    {
                        adapter.confirm_quit(cx);
                    }
                });
            }
            QuitAction::FailUnsaved => {
                if let Some(approval) = approval {
                    crate::updates::fail_unsaved_relaunch(approval, cx);
                }
            }
            QuitAction::Dismiss => self.dismiss_now(cx),
            QuitAction::Exit => self.exit_now(cx),
            QuitAction::Terminate => self.terminate(cx),
            QuitAction::FailUnsavedAndTerminate => {
                if let Some(approval) = approval {
                    crate::updates::fail_unsaved_relaunch(approval, cx);
                }
                self.terminate(cx);
            }
        }
        ApplicationQuitDecision::Cancel
    }

    /// The ordinary confirmed quit with no warning, for a termination signal: Settings save,
    /// the updater settles, then SpaceTerm quits once. The process ends even when Settings
    /// can't be saved, as the signal asks.
    fn terminate(self: &Rc<Self>, cx: &mut App) {
        if *self.state.borrow() == ApplicationQuitCoordinatorState::Terminating {
            return;
        }
        // An open quit warning sees the changed state when answered and closes without acting.
        *self.state.borrow_mut() = ApplicationQuitCoordinatorState::Terminating;
        let coordinator = Rc::clone(self);
        cx.defer(move |cx| {
            crate::ui::settings_window::quit_when_saved(
                cx,
                ApplicationQuitAfterSave::new(move |cx, _| {
                    let coordinator = Rc::clone(&coordinator);
                    // The save completion can run inside the Settings Window's update.
                    cx.defer(move |cx| {
                        let adapter = coordinator.adapter.clone();
                        let quit: crate::updates::ResumeQuit = Rc::new(move |cx| {
                            if let Some(adapter) = adapter.upgrade() {
                                adapter.confirm_quit(cx);
                            }
                        });
                        if !crate::updates::prepare_before_quit(cx, Rc::clone(&quit)) {
                            quit(cx);
                        }
                    });
                }),
            );
        });
    }

    fn ready(&self, cx: &App) -> bool {
        *self.state.borrow() == ApplicationQuitCoordinatorState::Idle
            && !application_holds_workspace_window_for_close(cx)
    }

    fn dismiss(self: &Rc<Self>, cx: &mut App) {
        self.request(ApplicationQuitRequest::Dismissal, cx);
    }

    /// Every actual user exit requires the quit warning, including an idle or windowless client.
    fn exit_now(self: &Rc<Self>, cx: &mut App) {
        if self.ready(cx) {
            self.observe(None, cx);
        }
    }

    fn dismiss_now(self: &Rc<Self>, cx: &mut App) {
        if !self.ready(cx) {
            return;
        }
        if crate::status_menu::available(cx) {
            close_all_windows(cx);
        } else {
            self.exit_now(cx);
        }
    }

    fn observe(self: &Rc<Self>, authorization: Option<ApplicationQuitSnapshot>, cx: &mut App) {
        let Some(sessions) = self.sessions.clone() else {
            self.review(
                authorization,
                ApplicationQuitSnapshot { sessions: None },
                cx,
            );
            return;
        };
        *self.state.borrow_mut() = ApplicationQuitCoordinatorState::Observing;
        let read = cx
            .background_executor()
            .spawn(async move { sessions.observe() });
        let coordinator = Rc::clone(self);
        cx.spawn(async move |cx| {
            let result = read.await;
            cx.update(|cx| {
                if *coordinator.state.borrow() != ApplicationQuitCoordinatorState::Observing {
                    return;
                }
                *coordinator.state.borrow_mut() = ApplicationQuitCoordinatorState::Idle;
                match result {
                    Ok(sessions) => {
                        let snapshot = ApplicationQuitSnapshot {
                            sessions: Some(sessions),
                        };
                        coordinator.review(authorization, snapshot, cx);
                    }
                    Err(_) => coordinator.observation_failed(cx),
                }
            });
        })
        .detach();
    }

    fn review(
        self: &Rc<Self>,
        authorization: Option<ApplicationQuitSnapshot>,
        current: ApplicationQuitSnapshot,
        cx: &mut App,
    ) {
        if application_holds_workspace_window_for_close(cx) {
            return;
        }
        if authorization
            .as_ref()
            .is_some_and(|authorization| authorization.authorizes(&current))
        {
            self.finish(current, cx);
        } else {
            self.present_confirmation(current, cx);
        }
    }

    fn observation_failed(self: &Rc<Self>, cx: &mut App) {
        let Some(adapter) = self.adapter.upgrade() else {
            return;
        };
        let notice = QuitPrompt {
            title: "Couldn\u{2019}t check Terminal Sessions".to_owned(),
            detail: "Reconnect to the development SpaceTerm Core, then try again.".to_owned(),
            buttons: QuitButtons::CancelOnly,
        };
        *self.state.borrow_mut() = ApplicationQuitCoordinatorState::Prompting;
        let presented = present_quit_prompt(adapter, notice, cx);
        let coordinator = Rc::clone(self);
        cx.spawn(async move |cx| {
            let Some((_, place)) = presented.await else {
                cx.update(|_| coordinator.prompt_unavailable());
                return;
            };
            cx.update(|cx| {
                if *coordinator.state.borrow() == ApplicationQuitCoordinatorState::Prompting {
                    *coordinator.state.borrow_mut() = ApplicationQuitCoordinatorState::Idle;
                    cancel_quit_prompt(place, cx);
                } else {
                    close_quit_prompt_host(place, cx);
                }
            });
        })
        .detach();
    }

    fn complete_after_settings_save(
        self: &Rc<Self>,
        authorization: Option<ApplicationQuitSnapshot>,
        outcome: ApplicationQuitSaveOutcome,
        cx: &mut App,
    ) {
        if *self.state.borrow() != ApplicationQuitCoordinatorState::WaitingForSettings {
            return;
        }
        if matches!(outcome, ApplicationQuitSaveOutcome::Failed) {
            *self.state.borrow_mut() = ApplicationQuitCoordinatorState::Idle;
            return;
        }
        // The save completion can run inside the Settings Window's update. Read and prompt
        // after that window returns to GPUI so a changed target can be confirmed there again.
        let coordinator = Rc::clone(self);
        cx.defer(move |cx| {
            if *coordinator.state.borrow() != ApplicationQuitCoordinatorState::WaitingForSettings {
                return;
            }
            *coordinator.state.borrow_mut() = ApplicationQuitCoordinatorState::Idle;
            if !application_holds_workspace_window_for_close(cx) {
                coordinator.observe(authorization, cx);
            }
        });
    }

    fn finish(self: &Rc<Self>, current: ApplicationQuitSnapshot, cx: &mut App) {
        let coordinator = Rc::clone(self);
        let updater_authorization = current.clone();
        if crate::updates::prepare_before_quit(
            cx,
            Rc::new(move |cx| {
                if *coordinator.state.borrow() != ApplicationQuitCoordinatorState::WaitingForUpdater
                {
                    return;
                }
                *coordinator.state.borrow_mut() = ApplicationQuitCoordinatorState::Idle;
                coordinator.wait_for_settings(Some(updater_authorization.clone()), cx);
            }),
        ) {
            *self.state.borrow_mut() = ApplicationQuitCoordinatorState::WaitingForUpdater;
            return;
        }
        if let Some(adapter) = self.adapter.upgrade() {
            adapter.confirm_quit(cx);
        }
    }

    fn wait_for_settings(
        self: &Rc<Self>,
        authorization: Option<ApplicationQuitSnapshot>,
        cx: &mut App,
    ) {
        *self.state.borrow_mut() = ApplicationQuitCoordinatorState::WaitingForSettings;
        let coordinator = Rc::clone(self);
        crate::ui::settings_window::quit_when_saved(
            cx,
            ApplicationQuitAfterSave::new(move |cx, outcome| {
                coordinator.complete_after_settings_save(authorization.clone(), outcome, cx);
            }),
        );
    }

    /// Nothing could present the quit warning, so the quit it asked about is not pending.
    fn prompt_unavailable(&self) {
        let mut state = self.state.borrow_mut();
        if *state == ApplicationQuitCoordinatorState::Prompting {
            *state = ApplicationQuitCoordinatorState::Idle;
        }
    }

    fn present_confirmation(self: &Rc<Self>, snapshot: ApplicationQuitSnapshot, cx: &mut App) {
        let mut state = self.state.borrow_mut();
        if *state != ApplicationQuitCoordinatorState::Idle {
            return;
        }
        *state = ApplicationQuitCoordinatorState::Prompting;
        drop(state);
        let Some(adapter) = self.adapter.upgrade() else {
            *self.state.borrow_mut() = ApplicationQuitCoordinatorState::Idle;
            return;
        };
        // Without a status area, quitting leaves nothing the warning could name.
        let status_area = crate::status_menu::available(cx).then_some(self.status_area);
        let restart = LocalRestart::current(cx);
        let prompt = quit_prompt(status_area, snapshot.sessions.as_ref(), restart.as_ref());
        let presented = present_quit_prompt(adapter, prompt, cx);
        let coordinator = Rc::clone(self);
        cx.spawn(async move |cx| {
            let Some((answer, place)) = presented.await else {
                cx.update(|_| coordinator.prompt_unavailable());
                return;
            };
            let confirmed = answer == Some(QuitAnswer::Quit);
            cx.update(|cx| {
                if *coordinator.state.borrow() != ApplicationQuitCoordinatorState::Prompting {
                    close_quit_prompt_host(place, cx);
                    return;
                }
                if confirmed {
                    close_quit_prompt_host(place, cx);
                    coordinator.wait_for_settings(Some(snapshot), cx);
                } else {
                    *coordinator.state.borrow_mut() = ApplicationQuitCoordinatorState::Idle;
                    cancel_quit_prompt(place, cx);
                }
            });
        })
        .detach();
    }
}

/// Temporary warning windows never trigger another last-window quit when they close.
#[derive(Default)]
struct QuitPromptHosts(Vec<gpui::WindowId>);
impl gpui::Global for QuitPromptHosts {}

/// Presents a quit warning without creating a Workspace or Terminal Session, for a windowless
/// client on a host that shows the warning only in a window.
struct QuitPromptHost;

impl gpui::Render for QuitPromptHost {
    fn render(&mut self, _: &mut Window, cx: &mut gpui::Context<Self>) -> impl gpui::IntoElement {
        use gpui::Styled as _;
        spaceterm_ui::ModalLayer::new(
            gpui::div()
                .size_full()
                .bg(crate::ui::appearance::gpui_color(
                    crate::ui::appearance::chrome(cx)
                        .colors
                        .title_bar_background,
                )),
        )
    }
}

const QUIT_PROMPT_HOST_WIDTH: f32 = 480.0;
const QUIT_PROMPT_HOST_HEIGHT: f32 = 280.0;

/// Opens a temporary window for a quit warning, then runs `opened` with it once it exists.
fn open_quit_prompt_host(
    cx: &mut App,
    opened: impl FnOnce(
        Result<gpui::WindowHandle<QuitPromptHost>, crate::ui::window_opening::WindowNotOpened>,
        &mut App,
    ) + 'static,
) {
    let title = crate::application_identity::ApplicationIdentity::current().display_name();
    let window_size = size(px(QUIT_PROMPT_HOST_WIDTH), px(QUIT_PROMPT_HOST_HEIGHT));
    let options = WindowOptions {
        app_id: window_application_id(),
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None,
            window_size,
            cx,
        ))),
        // The content draws the title bar area, as in every other SpaceTerm window, so the
        // window reads as one surface in either appearance.
        titlebar: Some(TitlebarOptions {
            title: Some(title.into()),
            appears_transparent: true,
            traffic_light_position: None,
        }),
        kind: gpui::WindowKind::Normal,
        is_resizable: false,
        is_minimizable: false,
        ..WindowOptions::default()
    };
    crate::ui::window_opening::open_temporary(
        cx,
        options,
        |window, cx| {
            // Registered as the window is made, so no close of it can count as the last one.
            cx.default_global::<QuitPromptHosts>()
                .0
                .push(window.window_handle().window_id());
            cx.new(|_| QuitPromptHost)
        },
        |host, cx| {
            if host.is_ok() {
                cx.activate(true);
            }
            opened(host, cx);
        },
    );
}

/// Where a quit warning appears.
#[derive(Clone, Copy)]
enum QuitPromptPlace {
    /// A sheet on one of the client's windows.
    Window,
    /// A temporary window opened for a windowless client.
    Host(gpui::WindowHandle<QuitPromptHost>),
    /// By itself, while the client has no window.
    Alone,
}

/// A quit warning's answer, and where it appeared.
type QuitPromptOutcome = Option<(Option<QuitAnswer>, QuitPromptPlace)>;

/// Asks `prompt` as a sheet on the front window. A windowless client asks it by itself, or in a
/// temporary window on a host that shows it only in a window. Resolves to None when nothing could
/// present it.
fn present_quit_prompt(
    adapter: Rc<dyn ApplicationQuitAdapter>,
    prompt: QuitPrompt,
    cx: &mut App,
) -> gpui::Task<QuitPromptOutcome> {
    if let Some(window) = open_active_window(cx).or_else(|| cx.windows().into_iter().next()) {
        return ask_quit_prompt(
            adapter.as_ref(),
            &prompt,
            window,
            QuitPromptPlace::Window,
            cx,
        );
    }
    if let Some(answer) = adapter.present_windowless_confirmation(&prompt, cx) {
        return cx.spawn(async move |_| Some((answer.await, QuitPromptPlace::Alone)));
    }
    let (asked, asking) = async_channel::bounded(1);
    open_quit_prompt_host(cx, move |host, cx| {
        let outcome = match host {
            Ok(host) => ask_quit_prompt(
                adapter.as_ref(),
                &prompt,
                host.into(),
                QuitPromptPlace::Host(host),
                cx,
            ),
            Err(_) => gpui::Task::ready(None),
        };
        let _ = asked.try_send(outcome);
    });
    cx.spawn(async move |_| asking.recv().await.ok()?.await)
}

/// Asks `prompt` as a sheet on `window`, which appears at `place`.
fn ask_quit_prompt(
    adapter: &dyn ApplicationQuitAdapter,
    prompt: &QuitPrompt,
    window: gpui::AnyWindowHandle,
    place: QuitPromptPlace,
    cx: &mut App,
) -> gpui::Task<QuitPromptOutcome> {
    // The menu bar item can ask while another app is in front, and a window made key there
    // receives no keys until the client takes the keyboard.
    adapter.take_keyboard(cx);
    let answer = window.update(cx, |_, window, cx| {
        window.activate_window();
        adapter.present_confirmation(prompt, window, cx)
    });
    match answer {
        Ok(answer) => cx.spawn(async move |_| Some((answer.await, place))),
        Err(_) => {
            cancel_quit_prompt(place, cx);
            gpui::Task::ready(None)
        }
    }
}

/// What launch reads and asks with before any SpaceTerm window opens.
pub(crate) struct LaunchGate {
    /// The desktop state root. None when its directories can't be resolved, which reads as
    /// unavailable storage.
    pub(crate) store: Option<Arc<spaceterm_core::migration::DirectoryStore>>,
    pub(crate) identity: &'static str,
    pub(crate) alerts: Rc<dyn crate::ui::data_reset::LaunchAlerts>,
    pub(crate) viewer: Option<Arc<dyn crate::file_viewer::FileViewer>>,
    /// The Stepping Stone release for data too old to update.
    pub(crate) floor: Option<&'static str>,
}

impl LaunchGate {
    fn for_host(host: &HostComposition) -> Self {
        Self {
            store: crate::migration::current_state_store(
                host.adapters.core_context_paths.directories(),
            ),
            identity: crate::application_identity::ApplicationIdentity::current().directory_name(),
            alerts: Rc::clone(&host.adapters.launch_alerts),
            viewer: host.adapters.file_viewer.clone(),
            floor: crate::migration::stepping_stone(),
        }
    }
}

/// Starts `launch` once the desktop state root reaches this build's generation. Data that waits
/// for a confirmed reset, that a newer SpaceTerm wrote, or storage that is unavailable is asked
/// about first in the platform's own dialog, and nothing reads or changes it until the person
/// decides: Reset, Try Again or Quit.
fn open_after_data_check(gate: Rc<LaunchGate>, launch: Rc<dyn Fn(&mut App)>, cx: &mut App) {
    use crate::migration::StateCheck;
    use crate::ui::data_reset::{self, LaunchChoice};
    let check = gate
        .store
        .as_ref()
        .map_or(StateCheck::Unavailable, |store| {
            crate::migration::check_state(store, gate.identity)
        });
    let Some(prompt) = data_reset::launch_prompt(&check, gate.floor) else {
        if let (StateCheck::Ready { reset }, Some(store)) = (check, gate.store.clone())
            && !reset.is_empty()
        {
            cx.set_global(data_reset::PendingNotice {
                reset,
                store,
                viewer: gate.viewer.clone(),
            });
        }
        launch(cx);
        return;
    };
    let answer = ask_launch_question(&gate, prompt, cx);
    cx.spawn(async move |cx| {
        let choice = answer.await;
        cx.update(|cx| {
            match choice {
                LaunchChoice::Quit => {
                    cx.quit();
                    return;
                }
                // A reset that fails shows what stands now on the next check.
                LaunchChoice::Reset => {
                    if let Some(store) = &gate.store {
                        crate::migration::reset_state(store, gate.identity);
                    }
                }
                LaunchChoice::TryAgain => {}
            }
            open_after_data_check(gate, launch, cx);
        });
    })
    .detach();
}

/// Asks `prompt`, the one place that chooses how: the platform's native dialog while no
/// SpaceTerm window exists, as before the first Workspace window opens, and otherwise
/// SpaceTerm's own alert on a window it already shows.
fn ask_launch_question(
    gate: &LaunchGate,
    prompt: crate::ui::data_reset::LaunchPrompt,
    cx: &mut App,
) -> gpui::Task<crate::ui::data_reset::LaunchChoice> {
    use crate::ui::data_reset::LaunchChoice;
    let Some(window) = cx.windows().into_iter().next() else {
        return gate.alerts.ask(prompt, cx);
    };
    let (answered, answers) = async_channel::bounded(1);
    let task = cx.spawn(async move |_| answers.recv().await.unwrap_or(LaunchChoice::Quit));
    let alert = crate::ui::data_reset::drawn_alert(&prompt);
    let unanswered = answered.clone();
    let presented = window.update(cx, |_, window, cx| {
        let question = cx.new(|_| LaunchQuestion);
        // The answer keeps the alert's owner alive until the person decides.
        let owner = question.clone();
        question.update(cx, |_, cx| {
            alert.present(window, cx, move |outcome, _| {
                drop(owner);
                let choice = match outcome {
                    spaceterm_ui::AlertOutcome::Activated { action_id, .. } => action_id,
                    _ => LaunchChoice::Quit,
                };
                let _ = answered.try_send(choice);
            })
        })
    });
    if !matches!(presented, Ok(Ok(_))) {
        let _ = unanswered.try_send(LaunchChoice::Quit);
    }
    task
}

/// Owns a launch question SpaceTerm draws on one of its windows.
struct LaunchQuestion;

/// Draws a [`crate::ui::data_reset::LaunchPrompt`] in a window of its own, for a desktop whose
/// toolkit offers no native application-modal dialog. The window follows the system appearance
/// through the launch window's default Settings.
#[cfg_attr(
    target_os = "macos",
    allow(dead_code, reason = "macOS asks with native alerts")
)]
pub(crate) struct WindowLaunchAlerts;

impl crate::ui::data_reset::LaunchAlerts for WindowLaunchAlerts {
    fn ask(
        &self,
        prompt: crate::ui::data_reset::LaunchPrompt,
        cx: &mut App,
    ) -> gpui::Task<crate::ui::data_reset::LaunchChoice> {
        use crate::ui::data_reset::LaunchChoice;
        let (answered, answers) = async_channel::bounded(1);
        let task = cx.spawn(async move |_| answers.recv().await.unwrap_or(LaunchChoice::Quit));
        open_quit_prompt_host(cx, move |window, cx| {
            // A window that did not open drops the sender, which answers Quit.
            let Ok(window) = window else {
                return;
            };
            let alert = crate::ui::data_reset::drawn_alert(&prompt);
            let unanswered = answered.clone();
            let presented = window.update(cx, |_, window_ref, cx| {
                alert.present(window_ref, cx, move |outcome, cx| {
                    let choice = match outcome {
                        spaceterm_ui::AlertOutcome::Activated { action_id, .. } => action_id,
                        _ => LaunchChoice::Quit,
                    };
                    close_quit_prompt_host(QuitPromptPlace::Host(window), cx);
                    let _ = answered.try_send(choice);
                })
            });
            if !matches!(presented, Ok(Ok(_))) {
                let _ = unanswered.try_send(LaunchChoice::Quit);
            }
        });
        task
    }
}

fn close_quit_prompt_host(place: QuitPromptPlace, cx: &mut App) {
    if let QuitPromptPlace::Host(host) = place {
        let _ = host.update(cx, |_, window, _| window.remove_window());
    }
}

/// Cancel must leave the client reachable if the status item disappeared. Reopen its normal
/// presentation before removing the warning host so no intermediate last-window close can quit.
fn cancel_quit_prompt(place: QuitPromptPlace, cx: &mut App) {
    let prompt = match place {
        QuitPromptPlace::Host(host) => Some(gpui::AnyWindowHandle::from(host)),
        QuitPromptPlace::Window | QuitPromptPlace::Alone => None,
    };
    let otherwise_windowless = move |cx: &App| {
        cx.windows()
            .into_iter()
            .all(|window| Some(window) == prompt)
    };
    if !crate::status_menu::available(cx) && otherwise_windowless(cx) {
        // Restoring also returns the client to the Dock, which keeps it reachable even when
        // no window opens. As with Open in the status item, activating also brings back a
        // client its warning hid.
        activate_default_window(cx, None, move |cx| {
            // If normal presentation is temporarily unavailable, retain the visible host rather
            // than leave a client that has neither a window nor a status item.
            if otherwise_windowless(cx) {
                if let QuitPromptPlace::Host(host) = place {
                    // The retained host is now the client's reachable window. Its next native
                    // close must follow normal last-window policy instead of being suppressed.
                    cx.default_global::<QuitPromptHosts>()
                        .0
                        .retain(|id| *id != host.window_id());
                }
                return;
            }
            close_quit_prompt_host(place, cx);
        });
        cx.activate(true);
        return;
    }
    close_quit_prompt_host(place, cx);
}

/// This Mac's SpaceTerm Core restarting while the person quits, which the quit warning names.
#[derive(Clone, Debug, PartialEq, Eq)]
struct LocalRestart {
    /// "This Mac" or "This Computer".
    machine: gpui::SharedString,
    /// The version it updates to, or None for a restart that changes no version.
    to: Option<String>,
}

impl LocalRestart {
    fn current(cx: &App) -> Option<Self> {
        use spaceterm_core::update::facts::Operation;
        let store = crate::updates::machines::store::MachineUpdates::global(cx)?;
        let store = store.read(cx);
        let update = store.machines().iter().find(|update| update.local)?;
        let to = match update.facts.as_ref()?.operation.as_ref()? {
            Operation::Restarting { to } => Some(to.to_string()),
            Operation::RestartingSameVersion => None,
            _ => return None,
        };
        Some(Self {
            machine: update.name.clone(),
            to,
        })
    }
}

/// `status_area` names where the client shows its status item, or None when the session shows
/// none. `restart` names This Mac's Core restart, whose Terminal Sessions already ended, so the
/// warning claims none keep running.
fn quit_prompt(
    status_area: Option<StatusAreaName>,
    sessions: Option<&spaceterm_core::hierarchy::CloseInventory>,
    restart: Option<&LocalRestart>,
) -> QuitPrompt {
    let name = crate::application_identity::ApplicationIdentity::current().display_name();
    let count = sessions.map_or(0, |sessions| {
        sessions
            .sessions
            .iter()
            .filter(|pane| pane.session.is_some())
            .count()
    });
    let restarting = restart.map(|restart| match &restart.to {
        Some(to) => format!(
            "SpaceTerm Core on {} is updating to {to} and keeps running after {name} quits.",
            restart.machine
        ),
        None => format!(
            "SpaceTerm Core on {} is restarting and keeps running after {name} quits.",
            restart.machine
        ),
    });
    let detail = match (sessions, count, status_area.map(StatusAreaName::phrase)) {
        (None, _, place) if restarting.is_some() => {
            let restarting = restarting.unwrap_or_default();
            match place {
                Some(place) => format!("{name} leaves the {place}. {restarting}"),
                None => restarting,
            }
        }
        (None, _, Some(place)) => format!(
            "{name} leaves the {place}. Your Terminal Sessions keep running, so everything is where you left it."
        ),
        (None, _, None) => {
            "Your Terminal Sessions keep running, so everything is where you left it.".to_owned()
        }
        (Some(_), 0, Some(place)) => format!(
            "{name} leaves the {place} and stops its development SpaceTerm Core. No Terminal Sessions are running."
        ),
        (Some(_), 0, None) => {
            "Quitting stops this development build's SpaceTerm Core. No Terminal Sessions are running.".to_owned()
        }
        (Some(_), 1, _) => "This development build runs its own SpaceTerm Core. Quitting ends its 1 Terminal Session and stops its running commands.".to_owned(),
        (Some(_), count, _) => format!(
            "This development build runs its own SpaceTerm Core. Quitting ends its {count} Terminal Sessions and stops their running commands."
        ),
    };
    QuitPrompt {
        title: format!("Quit {name}?"),
        detail,
        buttons: if count > 0 {
            QuitButtons::DestructiveQuit
        } else {
            QuitButtons::Quit
        },
    }
}

fn application_holds_workspace_window_for_close(cx: &App) -> bool {
    workspace_windows(cx).iter().any(|window| {
        window
            .read(cx)
            .is_ok_and(WorkspaceManager::holds_window_for_close)
    })
}

/// What runs once a Workspace Window opened or failed to.
type WorkspaceWindowOpened =
    Box<dyn FnOnce(Result<gpui::WindowHandle<WorkspaceManager>, RuntimeError>, &mut App)>;

/// Opens a Workspace Window, then runs `opened` once it exists or failed to open.
pub(crate) fn open(
    cx: &mut App,
    host: &HostComposition,
    opened: impl FnOnce(Result<gpui::WindowHandle<WorkspaceManager>, RuntimeError>, &mut App) + 'static,
) {
    open_launching(cx, host, crate::ui::LaunchIntent::Passive, Box::new(opened));
}

/// Opens the Workspace Window, whose launch of this computer's SpaceTerm Core runs for `intent`,
/// then runs `opened` once it exists or failed to open.
fn open_launching(
    cx: &mut App,
    host: &HostComposition,
    intent: crate::ui::LaunchIntent,
    opened: WorkspaceWindowOpened,
) {
    let adapters = crate::ui::WorkspaceManagerAdapters {
        local_filesystem: host.adapters.local_filesystem.clone(),
        key_input: Rc::clone(&host.adapters.key_input),
        accessibility: Rc::clone(&host.adapters.accessibility),
        native_services: host.adapters.native_services.clone(),
        lifecycle: crate::ui::pane_lifecycle::PaneLifecycleDependencies {
            permission_setup: host.permission_setup.get().cloned(),
            ..host.adapters.lifecycle.clone()
        },
        directory_selection: Rc::new(crate::directory_selection::GpuiDirectorySelection),
        window_drag: host.window_movement.create(),
        local_core: host.adapters.local_core.clone().launching(intent),
        core_directories: crate::ui::directory_picker::owning_core_directories(),
    };
    let home_directory = host.home_directory.clone();
    let default_sidebar = cx
        .try_global::<crate::ui::appearance_runtime::AppearanceRuntime>()
        .map(|runtime| runtime.settings.snapshot().candidate.sidebar.default_state)
        .unwrap_or_default();
    let ssh_setup = host.adapters.ssh_setup.clone();
    let direct_machines = host.adapters.direct_machines.clone();
    // A window reopened while the client kept running presents the view the last one left.
    let remembered = crate::ui::remembered_view::take_workspace_window(cx);
    let mut options = workspace_window_options(host, cx);
    let placement = remembered
        .as_ref()
        .and_then(|view| view.placement.as_ref())
        .map(|placement| placement.apply(&mut options, cx));
    let services = host.services.clone();
    let build = move |window: &mut Window, cx: &mut App| {
        if let Some(placement) = placement {
            placement.finish(window);
        }
        // Both enrollment methods publish into this paired connection registry.
        crate::ui::direct_machines::install(direct_machines.clone(), cx);
        // Paired server cards stop, restart and update each server over its service lane.
        crate::ui::settings_window::remote_admin::install(
            crate::ui::settings_window::remote_admin::lane_source(),
            cx,
        );
        // The Settings window supplies prompts for each explicit setup attempt.
        crate::ui::ssh_setup::install(ssh_setup.clone(), cx);
        // Resuming is quiet: a route or unpair that needs a credential prompt waits for Resume.
        if let Some(direct) = crate::ui::direct_machines::installed(cx) {
            direct.resume_retained();
        }
        let workspace_manager = cx.new(|cx| {
            WorkspaceManager::new_with_adapters(
                home_directory,
                adapters,
                default_sidebar,
                window,
                cx,
            )
        });
        workspace_manager.update(cx, |workspace_manager, cx| {
            workspace_manager.focus(window, cx);
            if let Some(view) = remembered {
                workspace_manager.restore_remembered(view, window, cx);
            }
        });
        let close_manager = workspace_manager.downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            close_manager
                .update(cx, |manager, cx| manager.should_close_window(window, cx))
                .unwrap_or(true)
        });
        if let Some(services) = &services
            && let Err(error) = services.install(
                window,
                Rc::new(WorkspaceServicesEndpoint {
                    app: cx.to_async(),
                    window: window.window_handle(),
                    owner: workspace_manager.downgrade(),
                }),
            )
        {
            eprintln!("failed to install the Services responder: {error}");
        }
        workspace_manager
    };
    crate::ui::window_opening::open(cx, options, build, move |window, cx| {
        let window = window.map_err(|_| RuntimeError::WindowOpen);
        if window.is_ok() {
            cx.activate(true);
        }
        opened(window, cx);
    });
}

fn workspace_window_options(host: &HostComposition, cx: &App) -> WindowOptions {
    let appearance = crate::ui::appearance::chrome(cx);
    let workspace_titlebar_height = crate::ui::WorkspaceFrame::for_appearance(appearance, cx)
        .top_chrome_height(appearance.top_height());
    let workspace_traffic_light_position = host
        .window_frame
        .workspace_traffic_light_position(workspace_titlebar_height);
    let bounds = Bounds::centered(None, size(px(900.0), px(580.0)), cx);
    host.window_chrome.options(
        crate::platform::window_chrome::WindowRole::Workspace,
        WindowOptions {
            app_id: window_application_id(),
            window_background: crate::ui::appearance_runtime::window_background(cx),
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(480.0), px(260.0))),
            titlebar: host
                .window_chrome
                .titlebar
                .as_ref()
                .map(|titlebar| TitlebarOptions {
                    title: titlebar.title.clone(),
                    appears_transparent: titlebar.appears_transparent,
                    traffic_light_position: workspace_traffic_light_position
                        .or(titlebar.traffic_light_position),
                }),
            // The Workspace chrome moves the window through its own drag regions. AppKit must not
            // also move it from the titlebar strip, where a Tab press starts a Tab drag.
            app_owns_titlebar_drag: true,
            ..WindowOptions::default()
        },
        cx,
    )
}
/// The host's active window while it is still open. A host can keep naming a window the client
/// already closed, such as the window that asked the previous quit question.
fn open_active_window(cx: &App) -> Option<gpui::AnyWindowHandle> {
    cx.active_window()
        .filter(|active| cx.windows().contains(active))
}

/// Every live Workspace window, resolved at call time from GPUI's own registry. A Settings window
/// is never counted.
fn workspace_windows(cx: &App) -> Vec<gpui::WindowHandle<WorkspaceManager>> {
    cx.windows()
        .into_iter()
        .filter_map(|window| window.downcast::<WorkspaceManager>())
        .collect()
}

/// Close All Windows was chosen and its windows are still closing. Once none remains, the
/// client leaves the Dock and stays in the menu bar.
#[derive(Default)]
struct Dismissal(bool);
impl gpui::Global for Dismissal {}

fn take_dismissal(cx: &mut App) -> bool {
    std::mem::take(&mut cx.default_global::<Dismissal>().0)
}

/// A window refused to close, so the client stays windowed.
pub(crate) fn dismissal_cancelled(cx: &mut App) {
    cx.default_global::<Dismissal>().0 = false;
}

/// Closes every window the way its own close button does, so a window that asks first still
/// asks. The client keeps running with its status item; it neither quits nor stops the server.
fn close_all_windows(cx: &mut App) {
    cx.default_global::<Dismissal>().0 = true;
    for window in cx.windows() {
        if let Some(workspace) = window.downcast::<WorkspaceManager>() {
            let _ = workspace.update(cx, |manager, window, cx| {
                manager.request_window_close(window, cx);
            });
        } else if !crate::ui::settings_window::request_window_close(window, cx) {
            let _ = window.update(cx, |_, window, _| window.remove_window());
        }
    }
    // With nothing to close, the client is menu-only once no regular window is opening.
    if cx.windows().is_empty() {
        settle_dismissal(cx);
    }
}

/// Makes a client that Close All Windows left windowless menu-only. A regular window still
/// opening decides first: one that opens keeps the client windowed and ends the dismissal.
fn settle_dismissal(cx: &mut App) {
    if crate::ui::window_opening::after_regular_windows_open(cx, settle_dismissal) {
        return;
    }
    if !cx.windows().is_empty() {
        dismissal_cancelled(cx);
    } else if take_dismissal(cx) {
        crate::status_menu::show_in_dock(cx, false);
    }
}

/// Returns a menu-only client to the Dock before it presents a window again.
pub(crate) fn leave_menu_only(cx: &mut App) {
    dismissal_cancelled(cx);
    crate::status_menu::show_in_dock(cx, true);
}

/// Opens the default Workspace Window unless one is open or opening, then runs `then` once one
/// exists or failed to open.
fn restore_default_window(
    cx: &mut App,
    host: &HostComposition,
    then: impl FnOnce(&mut App) + 'static,
) {
    if !workspace_windows(cx).is_empty() {
        then(cx);
        return;
    }
    if crate::ui::window_opening::is_opening::<WorkspaceManager>(cx) {
        crate::ui::window_opening::after_opening::<WorkspaceManager>(cx, move |_, cx| then(cx));
        return;
    }
    open(cx, host, move |opened, cx| {
        if let Err(error) = opened {
            eprintln!("failed to restore the default SpaceTerm window: {error}");
        }
        then(cx);
    });
}

struct DefaultWorkspaceWindowHost(Rc<HostComposition>);
impl gpui::Global for DefaultWorkspaceWindowHost {}

/// Reopening belongs to application lifecycle, including when only Settings remains open. Brings
/// the front Workspace Window forward with the activation `token`, opening the default one when
/// none is open, then runs `then` once that is done or the window failed to open.
pub(crate) fn activate_default_window(
    cx: &mut App,
    token: Option<&str>,
    then: impl FnOnce(&mut App) + 'static,
) {
    leave_menu_only(cx);
    let token = token.map(str::to_owned);
    let activate = move |cx: &mut App| {
        if let Some(handle) = crate::ui::updates::front_workspace_window(cx) {
            let _ = handle.update(cx, |_, window, _| {
                if let Some(token) = &token {
                    window.activate_window_with_token(token);
                } else {
                    window.activate_window();
                }
            });
        }
        then(cx);
    };
    match cx
        .try_global::<DefaultWorkspaceWindowHost>()
        .map(|host| host.0.clone())
    {
        Some(host) => restore_default_window(cx, &host, activate),
        None => activate(cx),
    }
}

fn install_headless_window_actions(cx: &mut App, host: Rc<HostComposition>) {
    cx.set_global(DefaultWorkspaceWindowHost(host.clone()));
    cx.on_action(move |_: &NewScratchWorkspace, cx| {
        new_scratch_workspace_without_window(cx, &host)
    });
}

/// New Scratch Workspace with no Workspace Window opens one that creates the Workspace, unlike
/// opening SpaceTerm, which only presents this client's attached Workspaces.
fn new_scratch_workspace_without_window(cx: &mut App, host: &HostComposition) {
    if !workspace_windows(cx).is_empty() {
        return;
    }
    leave_menu_only(cx);
    let create = |window: gpui::WindowHandle<WorkspaceManager>, cx: &mut App| {
        let _ = window.update(cx, |manager, window, cx| {
            manager.create_workspace_when_presented(window, cx);
        });
    };
    if crate::ui::window_opening::after_opening(cx, move |window, cx| {
        if let Ok(window) = window {
            create(window, cx);
        }
    }) {
        return;
    }
    open(cx, host, move |opened, cx| match opened {
        Ok(window) => create(window, cx),
        Err(error) => eprintln!("failed to open a SpaceTerm window for a new Workspace: {error}"),
    });
}

#[cfg_attr(
    not(target_os = "macos"),
    allow(
        dead_code,
        reason = "only a desktop Services Adapter calls back into the Workspace"
    )
)]
#[derive(Clone)]
struct WorkspaceServicesEndpoint {
    app: gpui::AsyncApp,
    window: gpui::AnyWindowHandle,
    owner: gpui::WeakEntity<WorkspaceManager>,
}

impl crate::terminal::native_services::services::ServiceEndpoint for WorkspaceServicesEndpoint {
    fn status(&self) -> NativeServiceStatus {
        self.app
            .update(|cx| {
                self.window.update(cx, |root, window, cx| {
                    let Ok(manager) = root.downcast::<WorkspaceManager>() else {
                        return NativeServiceStatus::default();
                    };
                    if manager.entity_id() != self.owner.entity_id() {
                        return NativeServiceStatus::default();
                    }
                    manager.update(cx, |manager, cx| manager.native_service_status(window, cx))
                })
            })
            .ok()
            .unwrap_or_default()
    }

    fn selection(&self, origin: NativeServiceOrigin) -> Option<SelectionCopy> {
        self.app
            .update(|cx| {
                self.window.update(cx, |root, window, cx| {
                    let Ok(manager) = root.downcast::<WorkspaceManager>() else {
                        return None;
                    };
                    if manager.entity_id() != self.owner.entity_id() {
                        return None;
                    }
                    manager.update(cx, |manager, cx| {
                        manager.native_service_selection(origin, window, cx)
                    })
                })
            })
            .ok()
            .flatten()
    }

    fn insert_text(&self, origin: NativeServiceOrigin, text: String) -> bool {
        self.app
            .update(|cx| {
                self.window.update(cx, |root, window, cx| {
                    let Ok(manager) = root.downcast::<WorkspaceManager>() else {
                        return false;
                    };
                    if manager.entity_id() != self.owner.entity_id() {
                        return false;
                    }
                    manager.update(cx, |manager, cx| {
                        manager.insert_native_service_text(origin, text, window, cx)
                    })
                })
            })
            .ok()
            .unwrap_or(false)
    }
}

/// The desktop application identifier every Operating-System Window carries, which Wayland
/// and X11 desktop shells match against the installed desktop entry.
pub(crate) fn window_application_id() -> Option<String> {
    Some(
        crate::application_identity::ApplicationIdentity::current()
            .application_id()
            .to_owned(),
    )
}

/// Application-scoped capabilities shared by every Operating-System Window.
#[derive(Clone)]
pub(crate) struct ApplicationCapabilities {
    pub(crate) updates: Rc<dyn crate::updates::UpdateAdapter>,
    /// Reports each Machine's SpaceTerm Core updates. None installs no Machine updates.
    pub(crate) machine_updates: Option<Rc<dyn crate::updates::machines::MachineUpdatesAdapter>>,
    /// Shows the daily overdue update notifications. None shows none.
    pub(crate) update_reminders: Option<Rc<dyn crate::updates::reminders::UpdateReminderAdapter>>,
    pub(crate) application_menu: Rc<dyn ApplicationMenuAdapter>,
    pub(crate) desktop_events: Rc<dyn crate::platform::desktop_events::DesktopEventAdapter>,
    pub(crate) application_quit: Rc<dyn ApplicationQuitAdapter>,
    pub(crate) selected_files: Arc<dyn crate::platform::selected_file::SelectedFileOpener>,
    /// Shows a folder in the file manager, such as where a reset put earlier files. None shows
    /// nothing.
    pub(crate) file_viewer: Option<Arc<dyn crate::file_viewer::FileViewer>>,
    /// Asks the launch questions about retained data before any SpaceTerm window opens.
    pub(crate) launch_alerts: Rc<dyn crate::ui::data_reset::LaunchAlerts>,
    /// Opens and watches the settings file the person edits in their own editor.
    pub(crate) settings_file: Rc<dyn crate::platform::settings_file::SettingsFileAccess>,
    pub(crate) local_filesystem: crate::platform::local_filesystem::LocalFilesystemAuthority,
    pub(crate) key_input: Rc<dyn crate::terminal::TerminalKeyInputAdapterFactory>,
    pub(crate) accessibility:
        Rc<dyn crate::platform::terminal_accessibility::TerminalAccessibilityAdapterFactory>,
    pub(crate) native_services: crate::terminal::native_services::NativeServiceAdapters,
    pub(crate) lifecycle: crate::ui::pane_lifecycle::PaneLifecycleDependencies,
    /// Reads and requests the microphone and camera grants programs in a Terminal Session inherit.
    pub(crate) capture_access: Option<Rc<dyn crate::platform::capture_access::CaptureAccess>>,
    /// The desktop's own notification authorization, which the Privacy section presents.
    pub(crate) notification_access:
        Option<Rc<dyn crate::platform::notification_access::NotificationAccess>>,
    /// Reads and recovers the System Permissions programs in a Terminal Session inherit.
    pub(crate) permission_access:
        Option<Rc<dyn crate::platform::permission_access::PermissionAccess>>,
    /// Docks the Setup Guide on System Settings' window during a Permission Setup.
    pub(crate) setup_guide: Option<Arc<dyn crate::platform::setup_guide_host::SetupGuideHost>>,
    /// Reaches the Zed extension registry when the person browses it for Terminal Themes.
    pub(crate) theme_registry: Arc<dyn crate::theme_registry::RegistryTransport>,
    /// Runs git and the GitHub CLI for Repository Status.
    pub(crate) repository_status:
        Option<crate::ui::repository_status_store::RepositoryStatusAdapters>,
    /// Keeps the Background Image copies where Workspace windows can present one.
    pub(crate) background_images: Option<Arc<crate::background_image::BackgroundImageStore>>,
    /// Launches and presents the account-local SpaceTerm Server in the Workspace Window.
    pub(crate) local_core: crate::ui::LocalCoreAdapters,
    /// Supplies temporary SSH provisioning to Add Server.
    pub(crate) ssh_setup: Rc<dyn crate::ui::ssh_setup::SshSetupFactory>,
    /// The desktop's direct network connections, installed by its first Workspace Window.
    pub(crate) direct_machines: crate::direct_connections::DirectConnections,
    /// Private presentation context, independent of saved connection authority and Settings.
    pub(crate) core_context_paths: Arc<AppPaths>,
    /// Reads and installs this build's command for Settings. `None` omits its row.
    pub(crate) command_line_tool: Option<Arc<crate::command_line_tool::CommandLineTool>>,
    /// Answers `spaceterm open` and `spaceterm show` from this account. `None` listens nowhere,
    /// as when another desktop of this identity already listens.
    pub(crate) desktop_channel: Option<Arc<dyn crate::desktop_channel::DesktopChannelEndpoint>>,
}

/// The startup-supplied file opener available to explicit local file selections.
pub(crate) struct SelectedFileAccess(
    pub(crate) Arc<dyn crate::platform::selected_file::SelectedFileOpener>,
);

impl gpui::Global for SelectedFileAccess {}

/// Complete constructor wiring. This value defines no platform operations.
pub(crate) struct HostCompositionParts {
    pub(crate) profile: crate::desktop_profile::DesktopProfile,
    pub(crate) home_directory: PathBuf,
    pub(crate) adapters: ApplicationCapabilities,
    pub(crate) services:
        Option<Rc<dyn crate::platform::services_registration::ServicesRegistration>>,
    pub(crate) window_movement: Rc<dyn crate::platform::window_movement::WindowMovementFactory>,
    pub(crate) window_frame: crate::platform::window_frame::WindowFrameGeometry,
    pub(crate) window_chrome: crate::platform::window_chrome::WindowChrome,
}
/// Installs the host's native status item once the application runs. Window movement serves any
/// window the status item opens.
pub(crate) type StatusMenuInstaller =
    fn(&mut App, Rc<dyn crate::platform::window_movement::WindowMovementFactory>);

pub(crate) struct HostComposition {
    modal_prompts: bool,
    profile: crate::desktop_profile::DesktopProfile,
    home_directory: PathBuf,
    adapters: ApplicationCapabilities,
    services: Option<Rc<dyn crate::platform::services_registration::ServicesRegistration>>,
    window_movement: Rc<dyn crate::platform::window_movement::WindowMovementFactory>,
    window_frame: crate::platform::window_frame::WindowFrameGeometry,
    window_chrome: crate::platform::window_chrome::WindowChrome,
    appearance: Option<(
        Arc<dyn crate::settings::storage::SettingsStorage>,
        Rc<dyn crate::platform::appearance::AppearancePlatform>,
    )>,
    /// Shows the native status item beside the client's windows, where the host has one.
    status_menu: Option<StatusMenuInstaller>,
    /// The application's one Permission Setup, created once the application runs when the host
    /// composes permission access and a Setup Guide.
    permission_setup:
        std::cell::OnceCell<gpui::Entity<crate::ui::permission_setup::PermissionSetup>>,
}
impl HostComposition {
    pub(crate) fn with_status_menu(mut self, install: StatusMenuInstaller) -> Self {
        self.status_menu = Some(install);
        self
    }
    pub(crate) fn with_modal_prompts(mut self, enabled: bool) -> Self {
        self.modal_prompts = enabled;
        self
    }
    pub(crate) fn with_appearance(
        mut self,
        storage: Arc<dyn crate::settings::storage::SettingsStorage>,
        platform: Rc<dyn crate::platform::appearance::AppearancePlatform>,
    ) -> Self {
        self.appearance = Some((storage, platform));
        self
    }
    pub(crate) fn new(
        parts: HostCompositionParts,
    ) -> Result<Self, crate::desktop_profile::DesktopProfileError> {
        use crate::desktop_profile::DesktopProfileError;
        if !parts.home_directory.is_absolute() {
            return Err(DesktopProfileError::InvalidCombination);
        }
        if parts
            .window_chrome
            .titlebar
            .as_ref()
            .is_some_and(|titlebar| {
                titlebar.traffic_light_position.is_some() && !titlebar.appears_transparent
            })
        {
            return Err(DesktopProfileError::InvalidCombination);
        }
        Ok(Self {
            modal_prompts: false,
            profile: parts.profile,
            home_directory: parts.home_directory,
            adapters: parts.adapters,
            services: parts.services,
            window_movement: parts.window_movement,
            window_frame: parts.window_frame,
            window_chrome: parts.window_chrome,
            appearance: None,
            status_menu: None,
            permission_setup: std::cell::OnceCell::new(),
        })
    }
}
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub(crate) enum RuntimeError {
    #[error("UI initialization failed")]
    Initialization,
    #[error("Window creation failed")]
    WindowOpen,
}

#[derive(Debug, thiserror::Error)]
enum LaunchError {
    #[error("{0}")]
    Dependencies(StartupDependenciesError),
    #[error("{0}")]
    Desktop(crate::desktop_profile::DesktopProfileError),
    #[error("{0}")]
    Runtime(RuntimeError),
}

/// The host supplies only its composition constructor after helper dispatch has declined.
pub(crate) fn launch<A: SshProcessAdapter>(
    startup: Result<StartupDependencies<A>, StartupDependenciesError>,
    compose: impl FnOnce(
        StartupDependencies<A>,
    ) -> Result<HostComposition, crate::desktop_profile::DesktopProfileError>,
) -> i32 {
    let result = startup
        .map_err(LaunchError::Dependencies)
        .and_then(|startup| compose(startup).map_err(LaunchError::Desktop))
        .and_then(|host| run(host).map_err(LaunchError::Runtime));
    match result {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("failed to start SpaceTerm: {error}");
            2
        }
    }
}

pub(crate) fn run(host: HostComposition) -> Result<(), RuntimeError> {
    let failure = Rc::new(std::cell::Cell::new(None));
    let reported_failure = Rc::clone(&failure);
    let host = Rc::new(host);
    let reopened_host = Rc::clone(&host);
    let application = gpui_platform::application().with_assets(spaceterm_ui::EmbeddedAssets);
    // Platform callbacks may precede initial Workspace creation. Hold one transient delivery
    // until startup finishes, then use the same sheet as every explicit Add Server entry.
    let (invitations, pending_invitations) = async_channel::bounded(1);
    if let Some(link) = crate::invitation_links::from_arguments(std::env::args_os().skip(1)) {
        let _ = invitations.try_send(link);
    }
    application.on_open_urls(move |urls| {
        if let Some(link) = urls
            .into_iter()
            .find(|url| crate::invitation_links::is_pairing_link(url))
        {
            let _ = invitations.try_send(link);
        }
    });
    let pending_invitations = Rc::new(RefCell::new(Some(pending_invitations)));
    let desktop_channel = Rc::new(RefCell::new(host.adapters.desktop_channel.clone()));
    application.on_reopen(move |cx| {
        leave_menu_only(cx);
        restore_default_window(cx, &reopened_host, |_| {});
    });
    application.run(move |cx| {
        // Read while AppKit finishes launching, before any later event replaces it.
        let intent = if crate::platform::launched_at_login() {
            crate::ui::LaunchIntent::Passive
        } else {
            crate::ui::LaunchIntent::Foreground
        };
        if crate::local_startup::leave_disk_image() {
            cx.quit();
            return;
        }
        // Only presentation starts before the desktop state root reaches this build's
        // generation. Nothing reads or changes that state until the person decides.
        if let Err(error) = initialize_launch_window(cx, &host) {
            reported_failure.set(Some(error));
            cx.quit();
            return;
        }
        let gate = Rc::new(LaunchGate::for_host(&host));
        let launch: Rc<dyn Fn(&mut App)> = Rc::new(move |cx: &mut App| {
            if let Err(error) = initialize_admitted(cx, &host) {
                reported_failure.set(Some(error));
                cx.quit();
                return;
            }
            install_headless_window_actions(cx, Rc::clone(&host));
            if let Some(install) = host.status_menu {
                install(cx, Rc::clone(&host.window_movement));
            }
            // Workspaces open at once. The update service checks in the background and installs
            // nothing until the person chooses Relaunch.
            let reported_failure = Rc::clone(&reported_failure);
            let desktop_channel = Rc::clone(&desktop_channel);
            let pending_invitations = Rc::clone(&pending_invitations);
            let counters = Arc::clone(&host.adapters.lifecycle.counters);
            open_initial_workspace(cx, &host, intent, move |workspace, cx| {
                if let Err(error) = workspace {
                    reported_failure.set(Some(error));
                    cx.quit();
                    return;
                }
                if let Some(endpoint) = desktop_channel.borrow_mut().take() {
                    crate::ui::serve_desktop_requests(
                        endpoint,
                        crate::application_identity::ApplicationIdentity::current()
                            .directory_name(),
                        counters,
                        cx,
                    );
                }
                if let Some(receiver) = pending_invitations.borrow_mut().take() {
                    cx.spawn(async move |cx| {
                        while let Ok(link) = receiver.recv().await {
                            cx.update(|cx| {
                                leave_menu_only(cx);
                                crate::ui::settings_window::open_add_machine(Some(link), None, cx);
                            });
                        }
                    })
                    .detach();
                }
            });
        });
        open_after_data_check(gate, launch, cx);
    });
    failure.get().map_or(Ok(()), Err)
}

#[cfg(test)]
pub(crate) fn initialize_application(
    cx: &mut App,
    host: &HostComposition,
) -> Result<(), RuntimeError> {
    initialize_launch_window(cx, host)?;
    initialize_admitted(cx, host)
}

/// Starts only what the launch window needs before the desktop state root is admitted: window
/// chrome, the keymap, fonts and controls in the default appearance. It reads no retained data,
/// Settings included, and installs no application action.
fn initialize_launch_window(cx: &mut App, host: &HostComposition) -> Result<(), RuntimeError> {
    // A launch question's own window may close before any other opens. Only Quit ends SpaceTerm.
    cx.set_quit_mode(gpui::QuitMode::Explicit);
    if host.modal_prompts {
        crate::ui::application_prompt::install(cx);
    }
    cx.set_global(host.window_frame);
    cx.set_global(host.window_chrome.clone());
    host.window_chrome.install_controls(cx);
    // Native menu construction reads the keymap; install both before Settings I/O and fonts.
    let keymap = host.profile.install(cx);
    crate::keybindings::runtime::install(keymap, cx);
    gpui::BorrowAppContext::update_global::<crate::desktop_profile::DesktopPresentation, _>(
        cx,
        |presentation, cx| {
            presentation.refresh(cx);
        },
    );
    crate::ui::appearance_runtime::register_fonts(cx).map_err(|_| RuntimeError::Initialization)?;
    // Default Settings follow the system appearance, so the launch window matches it without
    // reading the retained Settings.
    if let Some((_, platform)) = &host.appearance {
        let defaults = crate::settings::Settings::load(Arc::new(LaunchDefaults));
        crate::ui::appearance_runtime::install(defaults, Rc::clone(platform), cx)
            .map_err(|_| RuntimeError::Initialization)?;
    }
    crate::ui::initialize_controls(cx).map_err(|_| RuntimeError::Initialization)?;
    install_launch_menu(cx, &host.adapters.application_menu);
    Ok(())
}

/// Marks the launch window's menu as the one in use, until admission installs the full one.
struct LaunchMenu;

impl gpui::Global for LaunchMenu {}

/// The launch window's Settings: the defaults in the Auto Appearance Mode, so the window follows
/// the system appearance, with nothing read or written.
struct LaunchDefaults;

impl crate::settings::storage::SettingsStorage for LaunchDefaults {
    fn quarantine(&self) -> Result<(), crate::settings::storage::StorageError> {
        Err(crate::settings::storage::StorageError::Unavailable)
    }
    fn read(
        &self,
    ) -> Result<
        Option<crate::platform::secure_filesystem::PrivateFileSnapshot>,
        crate::settings::storage::StorageError,
    > {
        let mut document = crate::settings::SettingsDocument::default();
        document.appearance.mode = crate::appearance::AppearanceMode::Auto;
        let bytes = crate::settings::export_settings(&document)
            .map_err(|_| crate::settings::storage::StorageError::Unavailable)?;
        Ok(Some(
            crate::platform::secure_filesystem::PrivateFileSnapshot {
                bytes: bytes.into_bytes(),
                identity: crate::platform::secure_filesystem::SecureEntryIdentity::from_opaque(()),
            },
        ))
    }
    fn write(
        &self,
        _: &[u8],
        _: Option<&crate::platform::secure_filesystem::SecureEntryIdentity>,
    ) -> Result<crate::settings::storage::StorageCommit, crate::settings::storage::StorageError>
    {
        Err(crate::settings::storage::StorageError::Unavailable)
    }
}

/// The launch window's About, Hide and Quit. Quit ends SpaceTerm at once: nothing has opened
/// yet that a quit warning protects. Admission's `init` registers the full handlers later, and
/// a later handler takes the action first.
fn install_launch_menu(cx: &mut App, application_menu: &Rc<dyn ApplicationMenuAdapter>) {
    // GPUI's global dispatch runs every listener of an action while no window is active, so
    // these stay registered but answer only until admission retires the launch menu.
    cx.set_global(LaunchMenu);
    let about = Rc::clone(application_menu);
    cx.on_action(move |_: &ShowAboutApplication, cx| {
        if !cx.has_global::<LaunchMenu>() {
            return;
        }
        if let Err(error) = about.perform(ApplicationMenuCommand::ShowAbout, cx)
            && error != ApplicationMenuError::Unavailable
        {
            eprintln!("failed to perform an application menu command: {error}");
        }
    });
    cx.on_action(|_: &DismissApplication, cx| {
        if cx.has_global::<LaunchMenu>() {
            cx.quit();
        }
    });
    cx.on_action(|_: &HideApplication, cx| {
        if cx.has_global::<LaunchMenu>() {
            cx.hide();
        }
    });
    cx.on_action(|_: &HideOtherApplications, cx| {
        if cx.has_global::<LaunchMenu>() {
            cx.hide_other_apps();
        }
    });
    cx.on_action(|_: &ShowAllApplications, cx| {
        if cx.has_global::<LaunchMenu>() {
            cx.unhide_other_apps();
        }
    });
    if let Err(error) = application_menu.install_launch(cx) {
        eprintln!("failed to install the launch menu: {error}");
    }
}

/// Starts the rest once the desktop state root is admitted: the update services and their
/// presentation, Machine updates, the presentation context, application actions and menus,
/// and the retained Settings with the appearance they choose.
fn initialize_admitted(cx: &mut App, host: &HostComposition) -> Result<(), RuntimeError> {
    // The launch menu's handlers stop answering, so a Quit with no window follows the quit
    // policy instead of ending SpaceTerm at once.
    if cx.has_global::<LaunchMenu>() {
        cx.remove_global::<LaunchMenu>();
    }
    // The update presentation that `init` installs subscribes to these services.
    crate::updates::ApplicationUpdates::install(Rc::clone(&host.adapters.updates), cx);
    if let Some(machines) = &host.adapters.machine_updates {
        crate::updates::machines::store::MachineUpdates::install(Rc::clone(machines), cx);
        crate::ui::follow_local_core_runs(cx);
    }
    if let Some(reminders) = &host.adapters.update_reminders {
        crate::updates::reminders::UpdateReminders::install(Rc::clone(reminders), cx);
    }
    cx.set_global(SelectedFileAccess(Arc::clone(
        &host.adapters.selected_files,
    )));
    if let Some(services) = &host.services
        && let Err(error) = services.register()
    {
        eprintln!("failed to register Services: {error}");
    }
    #[cfg(feature = "developer-tools")]
    crate::ui::developer_workbench::configure_window_chrome(Rc::clone(&host.window_movement), cx);
    crate::ui::about_window::configure_window_chrome(Rc::clone(&host.window_movement), cx);
    crate::ui::settings_window::configure_core_context(
        Arc::clone(&host.adapters.core_context_paths),
        cx,
    );
    if let Some(tool) = &host.adapters.command_line_tool {
        crate::ui::settings_window::configure_command_line_tool(Arc::clone(tool), cx);
    }
    if let (Some(access), Some(guide)) =
        (&host.adapters.permission_access, &host.adapters.setup_guide)
    {
        let setup = crate::ui::permission_setup::PermissionSetup::create(
            Rc::clone(access),
            Arc::clone(guide),
            cx,
        );
        let _ = host.permission_setup.set(setup);
    }
    crate::ui::settings_window::configure_window_chrome(
        Rc::clone(&host.window_movement),
        crate::ui::settings_window::PermissionCapabilities {
            capture: host.adapters.capture_access.clone(),
            system_permissions: host.adapters.permission_access.clone(),
            notifications: host.adapters.notification_access.clone(),
            permission_setup: host.permission_setup.get().cloned(),
        },
        crate::theme_registry::ZedThemeRegistry::new(Arc::clone(&host.adapters.theme_registry)),
        cx,
    );
    host.adapters.desktop_events.install(cx);
    init(
        cx,
        Rc::clone(&host.adapters.application_menu),
        Rc::clone(&host.adapters.application_quit),
    )
    .map_err(|_| RuntimeError::Initialization)?;
    if let Some((storage, platform)) = &host.appearance {
        let settings = crate::settings::Settings::load(Arc::clone(storage));
        let service = cx.global::<crate::updates::UpdateService>().0.clone();
        service.update(cx, |updates, _| updates.attach_settings(settings.clone()));
        crate::ui::appearance_runtime::install(settings.clone(), Rc::clone(platform), cx)
            .map_err(|_| RuntimeError::Initialization)?;
        // The launch window's controls drew the default appearance. Install the chosen one.
        crate::ui::appearance_runtime::refresh(cx).map_err(|_| RuntimeError::Initialization)?;
        crate::keybindings::runtime::follow(&settings, cx);
        let followed = settings.clone();
        host.adapters.lifecycle.attention.follow_notifications(
            settings.subscribe(),
            move || {
                followed
                    .snapshot()
                    .candidate
                    .notifications
                    .terminal_attention
            },
            cx,
        );
        crate::ui::settings_file::SettingsFile::install(
            settings.clone(),
            Rc::clone(&host.adapters.settings_file),
            cx,
        );
        if let Some(adapters) = &host.adapters.repository_status {
            crate::ui::repository_status_store::install(&settings, adapters.clone(), cx);
        }
        if let Some(store) = &host.adapters.background_images {
            crate::ui::background_image_runtime::install(settings.clone(), Arc::clone(store), cx);
        }
    }
    Ok(())
}

/// Initializes the application in a test, opens its launch Workspace Window, and returns the
/// window once GPUI created it.
#[cfg(test)]
pub(crate) fn start_application(
    cx: &mut gpui::TestAppContext,
    host: &HostComposition,
) -> gpui::WindowHandle<WorkspaceManager> {
    cx.update(|cx| initialize_application(cx, host))
        .expect("the application initializes");
    opened_workspace_window(cx, |cx, opened| {
        open_initial_workspace(cx, host, crate::ui::LaunchIntent::Foreground, opened);
    })
}

/// Opens a Workspace Window in a test and returns it once GPUI created it.
#[cfg(test)]
pub(crate) fn open_workspace_window(
    cx: &mut gpui::TestAppContext,
    host: &HostComposition,
) -> gpui::WindowHandle<WorkspaceManager> {
    opened_workspace_window(cx, |cx, opened| open(cx, host, opened))
}

/// Runs `open` and drives the test executor until the Workspace Window it requested opened.
#[cfg(test)]
fn opened_workspace_window(
    cx: &mut gpui::TestAppContext,
    open: impl FnOnce(
        &mut App,
        Box<dyn FnOnce(Result<gpui::WindowHandle<WorkspaceManager>, RuntimeError>, &mut App)>,
    ),
) -> gpui::WindowHandle<WorkspaceManager> {
    let opened = Rc::new(std::cell::Cell::new(None));
    let result = Rc::clone(&opened);
    cx.update(|cx| open(cx, Box::new(move |window, _| result.set(Some(window)))));
    cx.run_until_parked();
    opened
        .take()
        .expect("the Workspace Window request finished")
        .expect("the Workspace Window opens")
}

/// Opens the window of SpaceTerm's own launch, then runs `opened` once it exists or failed to
/// open. A person who opens SpaceTerm wants their shell, so its launch starts a SpaceTerm Core
/// they stopped. One macOS opens at login leaves the Stop.
fn open_initial_workspace(
    cx: &mut App,
    host: &HostComposition,
    intent: crate::ui::LaunchIntent,
    opened: impl FnOnce(Result<gpui::WindowHandle<WorkspaceManager>, RuntimeError>, &mut App) + 'static,
) {
    open_launching(
        cx,
        host,
        intent,
        Box::new(move |workspace, cx| {
            if let Ok(workspace) = workspace {
                crate::ui::settings_recovery::offer_at_launch(workspace, cx);
                crate::ui::data_reset::offer_notice(workspace, cx);
                #[cfg(feature = "developer-tools")]
                crate::ui::developer_workbench::open_at_launch(cx);
            }
            opened(workspace, cx);
        }),
    );
}

#[cfg(test)]
mod tests {
    use gpui::{ClipboardItem, TestAppContext};

    use super::*;
    use crate::platform::application_quit::testing::AskingOnWindow;
    use crate::terminal::testing::{TestTerminalSessionFactory, TestTerminalSessionRecords};
    use crate::terminal::{SelectionCopy, TerminalSessionFactory, WorkspaceTerminalSessionFactory};
    use crate::ui::TerminalPane;

    fn application_menu() -> Rc<dyn ApplicationMenuAdapter> {
        Rc::new(
            crate::platform::application_menu::testing::RecordingApplicationMenuAdapter::default(),
        )
    }

    fn application_quit() -> Rc<dyn ApplicationQuitAdapter> {
        Rc::new(
            crate::platform::application_quit::testing::RecordingApplicationQuitAdapter::default(),
        )
    }

    #[test]
    fn installed_quit_warning_says_terminal_sessions_keep_running() {
        let name = crate::application_identity::ApplicationIdentity::current().display_name();
        for (status_area, place) in [
            (StatusAreaName::MenuBar, "menu bar"),
            (StatusAreaName::StatusArea, "status area"),
        ] {
            let prompt = quit_prompt(Some(status_area), None, None);
            assert_eq!(prompt.title, format!("Quit {name}?"));
            assert_eq!(
                prompt.detail,
                format!(
                    "{name} leaves the {place}. Your Terminal Sessions keep running, so everything is where you left it."
                )
            );
            assert_eq!(prompt.buttons, QuitButtons::Quit);
        }
    }

    #[test]
    fn quit_warning_without_a_status_area_names_no_place_to_leave() {
        let prompt = quit_prompt(None, None, None);
        assert_eq!(
            prompt.detail,
            "Your Terminal Sessions keep running, so everything is where you left it."
        );
        let idle = quit_prompt(None, Some(&quit_sessions(1, &[None])), None);
        assert_eq!(
            idle.detail,
            "Quitting stops this development build's SpaceTerm Core. No Terminal Sessions are running."
        );
    }

    #[test]
    fn development_quit_warning_counts_the_terminal_sessions_it_ends() {
        let name = crate::application_identity::ApplicationIdentity::current().display_name();
        let idle = quit_prompt(
            Some(StatusAreaName::MenuBar),
            Some(&quit_sessions(1, &[None])),
            None,
        );
        assert_eq!(
            idle.detail,
            format!(
                "{name} leaves the menu bar and stops its development SpaceTerm Core. No Terminal Sessions are running."
            )
        );
        assert_eq!(
            idle.buttons,
            QuitButtons::Quit,
            "quitting ends no Terminal Session"
        );
        let status_area_idle = quit_prompt(
            Some(StatusAreaName::StatusArea),
            Some(&quit_sessions(1, &[None])),
            None,
        );
        assert_eq!(
            status_area_idle.detail,
            format!(
                "{name} leaves the status area and stops its development SpaceTerm Core. No Terminal Sessions are running."
            )
        );
        let one = quit_prompt(
            Some(StatusAreaName::MenuBar),
            Some(&quit_sessions(1, &[Some(1)])),
            None,
        );
        assert_eq!(
            one.detail,
            "This development build runs its own SpaceTerm Core. Quitting ends its 1 Terminal Session and stops its running commands."
        );
        assert_eq!(one.buttons, QuitButtons::DestructiveQuit);
    }

    /// A client whose status item is showing and that has no window open.
    fn windowless_client(
        cx: &mut TestAppContext,
    ) -> Rc<crate::platform::application_quit::testing::RecordingApplicationQuitAdapter> {
        let quit = Rc::new(
            crate::platform::application_quit::testing::RecordingApplicationQuitAdapter::default(),
        );
        cx.update(crate::ui::init).unwrap();
        cx.update(|cx| {
            init(cx, application_menu(), quit.clone()).unwrap();
            crate::status_menu::set_available(cx, true);
        });
        quit
    }

    #[gpui::test]
    fn windowless_dismissal_is_silent_and_actual_exit_always_asks(cx: &mut TestAppContext) {
        let quit = windowless_client(cx);
        quit.simulate_native_request(ApplicationQuitRequest::Dismissal);
        cx.run_until_parked();
        assert!(!cx.has_pending_prompt());
        assert!(cx.update(|cx| cx.windows().is_empty()));
        for answer in ["Cancel", "Quit"] {
            quit.simulate_native_request(ApplicationQuitRequest::Exit);
            cx.run_until_parked();
            let (title, _) = cx
                .pending_prompt()
                .expect("even an idle client confirms exit");
            let name = crate::application_identity::ApplicationIdentity::current().display_name();
            assert_eq!(title, format!("Quit {name}?"));
            let windows = cx.update(|cx| cx.windows());
            assert_eq!(windows.len(), 1);
            assert!(windows[0].downcast::<WorkspaceManager>().is_none());
            cx.simulate_prompt_answer(answer);
            cx.run_until_parked();
            assert!(cx.update(|cx| cx.windows().is_empty()));
        }
        assert_eq!(quit.confirmations(), 1);
    }

    /// A termination signal, such as the one `brew uninstall` sends, is the person or the system
    /// ending the process: it saves and quits once with no warning, and a warning already open
    /// closes without acting.
    #[gpui::test]
    fn a_termination_signal_quits_once_without_a_warning(cx: &mut TestAppContext) {
        let (quit, _) = windowless_client_asking_alone(cx);
        assert_eq!(
            quit.simulate_native_request(ApplicationQuitRequest::Terminate),
            ApplicationQuitDecision::Cancel,
            "the quit follows the signal, outside any native request"
        );
        quit.simulate_native_request(ApplicationQuitRequest::Terminate);
        cx.run_until_parked();
        assert!(quit.windowless_prompts().is_empty());
        assert!(!cx.has_pending_prompt());
        assert_eq!(quit.confirmations(), 1);
    }

    #[gpui::test]
    fn a_termination_signal_closes_an_open_quit_warning(cx: &mut TestAppContext) {
        let (quit, _) = windowless_client_asking_alone(cx);
        quit.simulate_native_request(ApplicationQuitRequest::Exit);
        cx.run_until_parked();
        assert_eq!(quit.windowless_prompts().len(), 1);
        quit.simulate_native_request(ApplicationQuitRequest::Terminate);
        cx.run_until_parked();
        assert_eq!(quit.confirmations(), 1);
        quit.answer_windowless(Some(QuitAnswer::Quit));
        cx.run_until_parked();
        assert_eq!(
            quit.confirmations(),
            1,
            "the open warning closes without acting"
        );
    }

    /// A windowless client whose status item is showing, on a host that asks the warning by
    /// itself. The returned list records each change to its Dock presence.
    fn windowless_client_asking_alone(
        cx: &mut TestAppContext,
    ) -> (
        Rc<crate::platform::application_quit::testing::RecordingApplicationQuitAdapter>,
        Rc<RefCell<Vec<bool>>>,
    ) {
        let quit = Rc::new(
            crate::platform::application_quit::testing::RecordingApplicationQuitAdapter::presenting_windowless(
                crate::platform::application_quit::LastWindowPolicy::KeepRunning,
            ),
        );
        let dock = Rc::new(RefCell::new(Vec::new()));
        cx.update(crate::ui::init).unwrap();
        cx.update(|cx| {
            init(cx, application_menu(), quit.clone()).unwrap();
            let recorded = Rc::clone(&dock);
            crate::status_menu::set_dock(
                cx,
                Rc::new(move |visible| recorded.borrow_mut().push(visible)),
            );
            crate::status_menu::set_available(cx, true);
        });
        (quit, dock)
    }

    #[gpui::test]
    fn windowless_exit_asks_by_itself_and_stays_in_the_menu_bar(cx: &mut TestAppContext) {
        let (quit, dock) = windowless_client_asking_alone(cx);
        let name = crate::application_identity::ApplicationIdentity::current().display_name();
        // A modal loop that ends without a button answers nothing, as Cancel does.
        for answer in [Some(QuitAnswer::Cancel), None, Some(QuitAnswer::Quit)] {
            quit.simulate_native_request(ApplicationQuitRequest::Exit);
            cx.run_until_parked();
            let prompts = quit.windowless_prompts();
            assert_eq!(prompts.len(), 1, "even an idle client confirms exit");
            assert_eq!(prompts[0].title, format!("Quit {name}?"));
            assert_eq!(prompts[0].buttons, QuitButtons::Quit);
            assert!(!cx.has_pending_prompt());
            assert!(
                cx.update(|cx| cx.windows().is_empty()),
                "asking opens no window"
            );
            quit.answer_windowless(answer);
            cx.run_until_parked();
            assert!(cx.update(|cx| cx.windows().is_empty()), "{answer:?}");
        }
        assert_eq!(quit.confirmations(), 1, "only Quit exits");
        assert!(dock.borrow().is_empty(), "the client never joins the Dock");
    }

    /// This Mac's Machine update, restarting into `to` while it runs `running`.
    fn this_mac(
        running: &str,
        restarting_to: Option<&str>,
    ) -> crate::updates::machines::MachineUpdate {
        use spaceterm_core::protocol::capability::{Capabilities, Capability};
        use spaceterm_core::update::facts::{
            Operation, Platform, UpdateCheck, UpdateFacts, Version,
        };
        crate::updates::machines::MachineUpdate {
            detailed: None,
            machine: [1; 32],
            name: "This Mac".into(),
            local: true,
            link: crate::updates::machines::MachineLink::Connected,
            facts: Some(UpdateFacts {
                revision: 1,
                platform: Platform::MacosArm64,
                running: Version::parse(running).unwrap(),
                pending: None,
                sessions: 0,
                operation: restarting_to.map(|to| Operation::Restarting {
                    to: Version::parse(to).unwrap(),
                }),
                check: UpdateCheck::Succeeded {
                    at: crate::updates::now(),
                },
                skipped: None,
                last_failure: None,
            }),
            boot: None,
            capabilities: Capabilities::fake(&Capability::ALL),
            push: None,
            bundled: None,
            failed_push: None,
            asked: None,
        }
    }

    /// A confirmed quit during This Mac's Core update quits at once. The warning says the Core
    /// keeps running, and the quit does not wait for the restart to finish.
    #[gpui::test]
    fn a_quit_during_this_macs_core_update_quits_at_once(cx: &mut TestAppContext) {
        use crate::updates::machines::{MachineUpdatesAdapter, MachineUpdatesEvent};
        let updates = Rc::new(crate::updates::testing::RecordingAdapter::available());
        let machines = Rc::new(crate::updates::machines::testing::ScriptedMachines::default());
        cx.update(|cx| {
            crate::updates::ApplicationUpdates::install(updates.clone(), cx);
            crate::updates::machines::store::MachineUpdates::install(
                Rc::clone(&machines) as Rc<dyn MachineUpdatesAdapter>,
                cx,
            );
        });
        // The update check the Machine store starts finds nothing.
        updates.emit(crate::updates::UpdateEvent::UpToDate);
        updates.emit(crate::updates::UpdateEvent::Finished);
        let (quit, _) = windowless_client_asking_alone(cx);
        machines.emit(MachineUpdatesEvent::Machines(vec![this_mac(
            "0.8.0",
            Some("0.9.0"),
        )]));
        cx.run_until_parked();

        quit.simulate_native_request(ApplicationQuitRequest::Exit);
        cx.run_until_parked();
        let prompts = quit.windowless_prompts();
        assert!(
            prompts[0]
                .detail
                .contains("SpaceTerm Core on This Mac is updating to 0.9.0"),
            "{prompts:?}"
        );
        quit.answer_windowless(Some(QuitAnswer::Quit));
        cx.run_until_parked();
        assert_eq!(
            quit.confirmations(),
            1,
            "the quit does not wait for the restart"
        );
    }

    /// The coordinator takes the keyboard before it makes the window key and presents the
    /// warning on it, because the menu bar item can ask while another app is in front.
    const ASKING_ON_A_WINDOW: [AskingOnWindow; 2] =
        [AskingOnWindow::TookKeyboard, AskingOnWindow::Presented];

    #[gpui::test]
    fn exit_with_a_window_open_asks_on_that_window(cx: &mut TestAppContext) {
        let (quit, dock) = windowless_client_asking_alone(cx);
        cx.add_window(|_, _| gpui::EmptyView);
        for answer in ["Cancel", "Quit"] {
            quit.simulate_native_request(ApplicationQuitRequest::Exit);
            cx.run_until_parked();
            assert!(
                cx.has_pending_prompt(),
                "the warning is a sheet on the window"
            );
            assert_eq!(quit.take_asking_on_window(), ASKING_ON_A_WINDOW);
            assert!(quit.windowless_prompts().is_empty());
            assert_eq!(
                cx.update(|cx| cx.windows().len()),
                1,
                "no other window opens"
            );
            cx.simulate_prompt_answer(answer);
            cx.run_until_parked();
            assert_eq!(cx.update(|cx| cx.windows().len()), 1);
        }
        assert_eq!(quit.confirmations(), 1);
        assert!(dock.borrow().is_empty());
    }

    #[gpui::test]
    fn windowless_development_quit_reports_an_unavailable_reading_by_itself(
        cx: &mut TestAppContext,
    ) {
        let (quit, dock) = windowless_client_asking_alone(cx);
        let coordinator =
            development_coordinator(&quit, vec![Err(spaceterm_core::CoreError::NotRunning)]);
        cx.update(|cx| coordinator.request(ApplicationQuitRequest::Exit, cx));
        cx.run_until_parked();
        let prompts = quit.windowless_prompts();
        assert_eq!(prompts.len(), 1);
        assert_eq!(prompts[0].title, "Couldn\u{2019}t check Terminal Sessions");
        assert_eq!(prompts[0].buttons, QuitButtons::CancelOnly);
        assert!(cx.update(|cx| cx.windows().is_empty()));
        quit.answer_windowless(Some(QuitAnswer::Cancel));
        cx.run_until_parked();
        assert_eq!(
            *coordinator.state.borrow(),
            ApplicationQuitCoordinatorState::Idle
        );
        assert_eq!(quit.confirmations(), 0);
        assert!(cx.update(|cx| cx.windows().is_empty()));
        assert!(dock.borrow().is_empty());
    }

    #[gpui::test]
    fn development_notice_on_a_window_takes_the_keyboard_first(cx: &mut TestAppContext) {
        let (quit, _) = windowless_client_asking_alone(cx);
        cx.add_window(|_, _| gpui::EmptyView);
        let coordinator =
            development_coordinator(&quit, vec![Err(spaceterm_core::CoreError::NotRunning)]);
        cx.update(|cx| coordinator.request(ApplicationQuitRequest::Exit, cx));
        cx.run_until_parked();
        assert_eq!(
            cx.pending_prompt().unwrap().0,
            "Couldn\u{2019}t check Terminal Sessions"
        );
        assert!(quit.windowless_prompts().is_empty());
        assert_eq!(quit.take_asking_on_window(), ASKING_ON_A_WINDOW);
        cx.simulate_prompt_answer("Cancel");
        cx.run_until_parked();
        assert_eq!(cx.update(|cx| cx.windows().len()), 1);
    }

    type QuitReading = Result<spaceterm_core::hierarchy::CloseInventory, spaceterm_core::CoreError>;

    struct ScriptedQuitSessions(std::sync::Mutex<std::collections::VecDeque<QuitReading>>);
    impl QuitSessions for ScriptedQuitSessions {
        fn observe(&self) -> QuitReading {
            self.0
                .lock()
                .unwrap()
                .pop_front()
                .expect("unexpected server observation")
        }
    }

    fn development_quit_coordinator(
        cx: &mut TestAppContext,
        readings: Vec<QuitReading>,
    ) -> (
        Rc<ApplicationQuitCoordinator>,
        Rc<crate::platform::application_quit::testing::RecordingApplicationQuitAdapter>,
    ) {
        let quit = windowless_client(cx);
        (development_coordinator(&quit, readings), quit)
    }

    fn development_coordinator(
        quit: &Rc<crate::platform::application_quit::testing::RecordingApplicationQuitAdapter>,
        readings: Vec<QuitReading>,
    ) -> Rc<ApplicationQuitCoordinator> {
        let adapter: Rc<dyn ApplicationQuitAdapter> = quit.clone();
        Rc::new(ApplicationQuitCoordinator {
            adapter: Rc::downgrade(&adapter),
            state: RefCell::new(ApplicationQuitCoordinatorState::Idle),
            status_area: StatusAreaName::MenuBar,
            relaunch: RefCell::default(),
            sessions: Some(Arc::new(ScriptedQuitSessions(std::sync::Mutex::new(
                readings.into(),
            )))),
        })
    }

    fn quit_sessions(
        boot: u8,
        sessions: &[Option<u8>],
    ) -> spaceterm_core::hierarchy::CloseInventory {
        use spaceterm_core::hierarchy::{CloseInventory, ConfirmedPane};
        CloseInventory {
            boot: [boot; 32],
            sessions: sessions
                .iter()
                .enumerate()
                .map(|(index, session)| ConfirmedPane {
                    id: [index as u8 + 1; 32],
                    session: session.map(|id| [id; 32]),
                })
                .collect(),
            controls: Vec::new(),
        }
    }

    #[gpui::test]
    fn development_quit_counts_live_core_sessions_without_windows(cx: &mut TestAppContext) {
        let sessions = quit_sessions(1, &[Some(1), None, Some(3), Some(4)]);
        let (coordinator, quit) =
            development_quit_coordinator(cx, vec![Ok(sessions.clone()), Ok(sessions)]);
        assert!(cx.update(|cx| workspace_windows(cx).is_empty()));
        cx.update(|cx| coordinator.request(ApplicationQuitRequest::Exit, cx));
        cx.run_until_parked();
        let (_, detail) = cx
            .pending_prompt()
            .expect("server-owned work confirms without windows");
        assert_eq!(
            detail,
            "This development build runs its own SpaceTerm Core. Quitting ends its 3 Terminal Sessions and stops their running commands."
        );
        cx.simulate_prompt_answer("Quit");
        cx.run_until_parked();
        assert_eq!(quit.confirmations(), 1);
        assert!(cx.update(|cx| workspace_windows(cx).is_empty()));
    }

    #[gpui::test]
    fn development_quit_rechecks_hidden_sessions_after_confirmation(cx: &mut TestAppContext) {
        for changed in [quit_sessions(1, &[Some(2)]), quit_sessions(2, &[Some(1)])] {
            let (coordinator, quit) = development_quit_coordinator(
                cx,
                vec![Ok(quit_sessions(1, &[Some(1)])), Ok(changed)],
            );
            cx.update(|cx| coordinator.request(ApplicationQuitRequest::Exit, cx));
            cx.run_until_parked();
            cx.simulate_prompt_answer("Quit");
            cx.run_until_parked();
            assert!(
                cx.has_pending_prompt(),
                "a replacement or restarted server needs fresh approval"
            );
            assert_eq!(quit.confirmations(), 0);
            cx.simulate_prompt_answer("Cancel");
            cx.run_until_parked();
        }
    }

    #[gpui::test]
    fn development_quit_fails_safely_when_core_observation_fails(cx: &mut TestAppContext) {
        for readings in [
            vec![Err(spaceterm_core::CoreError::NotRunning)],
            vec![
                Ok(quit_sessions(1, &[])),
                Err(spaceterm_core::CoreError::NotRunning),
            ],
        ] {
            let initial_succeeds = readings.len() > 1;
            let (coordinator, quit) = development_quit_coordinator(cx, readings);
            cx.update(|cx| coordinator.request(ApplicationQuitRequest::Exit, cx));
            cx.run_until_parked();
            if initial_succeeds {
                cx.simulate_prompt_answer("Quit");
                cx.run_until_parked();
            }
            assert_eq!(
                cx.pending_prompt().unwrap().0,
                "Couldn\u{2019}t check Terminal Sessions"
            );
            assert_eq!(quit.confirmations(), 0);
            cx.simulate_prompt_answer("Cancel");
            cx.run_until_parked();
            assert_eq!(
                *coordinator.state.borrow(),
                ApplicationQuitCoordinatorState::Idle
            );
        }
    }

    #[gpui::test]
    fn system_session_end_never_prompts_even_during_another_quit(cx: &mut TestAppContext) {
        let quit = windowless_client(cx);
        quit.simulate_native_request(ApplicationQuitRequest::Exit);
        cx.run_until_parked();
        assert_eq!(
            quit.simulate_native_request(ApplicationQuitRequest::SessionEnd),
            ApplicationQuitDecision::Proceed
        );
        cx.simulate_prompt_answer("Quit");
        cx.run_until_parked();
        assert_eq!(quit.confirmations(), 0);
    }

    #[gpui::test]
    fn last_window_policy_waits_for_all_windows_and_requests_quit_once(cx: &mut TestAppContext) {
        struct Quit(std::cell::Cell<usize>);
        impl ApplicationQuitAdapter for Quit {
            fn last_window_policy(&self) -> crate::platform::application_quit::LastWindowPolicy {
                crate::platform::application_quit::LastWindowPolicy::Quit
            }
            fn install(
                &self,
                _: ApplicationQuitHandler,
            ) -> Result<(), crate::platform::application_quit::ApplicationQuitError> {
                Ok(())
            }
            fn request_quit(&self, _: &mut App) {
                self.0.set(self.0.get() + 1);
            }
            fn confirm_quit(&self, _: &mut App) {}
        }
        let quit = Rc::new(Quit(std::cell::Cell::new(0)));
        cx.update(crate::ui::init).unwrap();
        cx.update(|cx| init(cx, application_menu(), quit.clone()).unwrap());
        let first = cx.add_window(|_, _| gpui::EmptyView);
        let second = cx.add_window(|_, _| gpui::EmptyView);
        cx.update(|cx| {
            first
                .update(cx, |_, window, _| window.remove_window())
                .unwrap();
        });
        cx.run_until_parked();
        assert_eq!(quit.0.get(), 0);
        cx.update(|cx| {
            second
                .update(cx, |_, window, _| window.remove_window())
                .unwrap();
        });
        cx.run_until_parked();
        assert_eq!(quit.0.get(), 1);
    }

    #[gpui::test]
    fn quit_cancel_keeps_a_window_reachable_when_restoration_is_unavailable(
        cx: &mut TestAppContext,
    ) {
        let quit = Rc::new(crate::platform::application_quit::testing::RecordingApplicationQuitAdapter::with_last_window_policy(
            crate::platform::application_quit::LastWindowPolicy::Quit,
        ));
        cx.update(crate::ui::init).unwrap();
        cx.update(|cx| init(cx, application_menu(), quit.clone()).unwrap());
        quit.simulate_native_request(ApplicationQuitRequest::Exit);
        cx.run_until_parked();
        assert!(cx.has_pending_prompt());
        cx.simulate_prompt_answer("Cancel");
        cx.run_until_parked();
        assert!(!cx.has_pending_prompt());
        let window = cx.update(|cx| {
            assert_eq!(
                cx.windows().len(),
                1,
                "an unavailable normal window cannot leave the client unreachable"
            );
            cx.windows()[0]
        });
        cx.update(|cx| {
            window
                .update(cx, |_, window, _| window.remove_window())
                .unwrap()
        });
        cx.run_until_parked();
        assert!(
            cx.has_pending_prompt(),
            "closing the retained window still follows quit policy"
        );
        assert_eq!(quit.confirmations(), 0);
        cx.simulate_prompt_answer("Cancel");
        cx.run_until_parked();
        assert_eq!(cx.update(|cx| cx.windows().len()), 1);
    }

    /// Counts quit requests under one last-window policy.
    struct CountingQuit {
        policy: crate::platform::application_quit::LastWindowPolicy,
        requests: std::cell::Cell<usize>,
    }

    impl ApplicationQuitAdapter for CountingQuit {
        fn last_window_policy(&self) -> crate::platform::application_quit::LastWindowPolicy {
            self.policy
        }
        fn install(
            &self,
            _: ApplicationQuitHandler,
        ) -> Result<(), crate::platform::application_quit::ApplicationQuitError> {
            Ok(())
        }
        fn request_quit(&self, _: &mut App) {
            self.requests.set(self.requests.get() + 1);
        }
        fn confirm_quit(&self, _: &mut App) {}
    }

    /// Starts a windowless client under `policy` that records its quit requests and every change
    /// of its Dock presence. `status_area` says whether its status item is shown.
    fn client_with_dock(
        policy: crate::platform::application_quit::LastWindowPolicy,
        status_area: bool,
        cx: &mut TestAppContext,
    ) -> (Rc<CountingQuit>, Rc<RefCell<Vec<bool>>>) {
        let quit = Rc::new(CountingQuit {
            policy,
            requests: std::cell::Cell::new(0),
        });
        let dock = Rc::new(RefCell::new(Vec::new()));
        cx.update(crate::ui::init).unwrap();
        cx.update(|cx| {
            init(cx, application_menu(), quit.clone()).unwrap();
            let recorded = Rc::clone(&dock);
            crate::status_menu::set_dock(
                cx,
                Rc::new(move |visible| recorded.borrow_mut().push(visible)),
            );
            crate::status_menu::set_available(cx, status_area);
        });
        (quit, dock)
    }

    fn close_all_windows_with(
        policy: crate::platform::application_quit::LastWindowPolicy,
        status_area: bool,
        cx: &mut TestAppContext,
    ) -> (Rc<CountingQuit>, Rc<RefCell<Vec<bool>>>) {
        let (quit, dock) = client_with_dock(policy, status_area, cx);
        cx.add_window(|_, _| gpui::EmptyView);
        cx.add_window(|_, _| gpui::EmptyView);
        cx.update(|cx| cx.dispatch_action(&CloseAllWindows));
        cx.run_until_parked();
        assert!(cx.update(|cx| cx.windows().is_empty()));
        (quit, dock)
    }

    /// Starts a client that only its windows can reach, with one window open, and returns its
    /// quit requests and that window.
    fn client_without_status_item(
        cx: &mut TestAppContext,
    ) -> (Rc<CountingQuit>, gpui::WindowHandle<gpui::EmptyView>) {
        let quit = Rc::new(CountingQuit {
            policy: crate::platform::application_quit::LastWindowPolicy::Quit,
            requests: std::cell::Cell::new(0),
        });
        cx.update(crate::ui::init).unwrap();
        cx.update(|cx| {
            init(cx, application_menu(), quit.clone()).unwrap();
            crate::status_menu::set_available(cx, false);
        });
        (quit, cx.add_window(|_, _| gpui::EmptyView))
    }

    /// Opens a regular window, then runs `opened` with it once it exists.
    fn open_regular_window(
        cx: &mut App,
        opened: impl FnOnce(gpui::WindowHandle<gpui::EmptyView>, &mut App) + 'static,
    ) {
        crate::ui::window_opening::open(
            cx,
            WindowOptions::default(),
            |_, cx| cx.new(|_| gpui::EmptyView),
            move |window, cx| opened(window.unwrap(), cx),
        );
    }

    #[gpui::test]
    fn closing_the_last_window_while_another_opens_keeps_the_client(cx: &mut TestAppContext) {
        let (quit, window) = client_without_status_item(cx);
        // Both inputs arrive before GPUI runs the open, as in one batch of native events.
        cx.update(|cx| {
            open_regular_window(cx, |_, _| {});
            window
                .update(cx, |_, window, _| window.remove_window())
                .unwrap();
        });
        cx.run_until_parked();
        assert_eq!(quit.requests.get(), 0);
        assert_eq!(cx.update(|cx| cx.windows().len()), 1);
    }

    #[gpui::test]
    fn closing_the_last_window_quits_once_the_opening_window_leaves_none(cx: &mut TestAppContext) {
        let (quit, window) = client_without_status_item(cx);
        cx.update(|cx| {
            open_regular_window(cx, |opened, cx| {
                let _ = opened.update(cx, |_, window, _| window.remove_window());
            });
            window
                .update(cx, |_, window, _| window.remove_window())
                .unwrap();
        });
        cx.run_until_parked();
        assert!(cx.update(|cx| cx.windows().is_empty()));
        assert_eq!(quit.requests.get(), 1);
    }

    #[gpui::test]
    fn losing_the_status_item_while_a_window_opens_keeps_the_client(cx: &mut TestAppContext) {
        let (quit, _) = client_with_dock(
            crate::platform::application_quit::LastWindowPolicy::KeepRunning,
            true,
            cx,
        );
        // Both arrive before GPUI runs the open, as in one batch of native events.
        cx.update(|cx| {
            open_regular_window(cx, |_, _| {});
            crate::status_menu::set_available(cx, false);
        });
        cx.run_until_parked();
        assert_eq!(quit.requests.get(), 0);
        assert_eq!(cx.update(|cx| cx.windows().len()), 1);
    }

    #[gpui::test]
    fn losing_the_status_item_quits_once_the_opening_window_leaves_none(cx: &mut TestAppContext) {
        let (quit, _) = client_with_dock(
            crate::platform::application_quit::LastWindowPolicy::KeepRunning,
            true,
            cx,
        );
        cx.update(|cx| {
            open_regular_window(cx, |opened, cx| {
                let _ = opened.update(cx, |_, window, _| window.remove_window());
            });
            crate::status_menu::set_available(cx, false);
        });
        cx.run_until_parked();
        assert!(cx.update(|cx| cx.windows().is_empty()));
        assert_eq!(quit.requests.get(), 1);
    }

    #[gpui::test]
    fn close_all_windows_while_a_window_opens_keeps_the_client_windowed(cx: &mut TestAppContext) {
        let (quit, dock) = client_with_dock(
            crate::platform::application_quit::LastWindowPolicy::KeepRunning,
            true,
            cx,
        );
        let opened = Rc::new(RefCell::new(None));
        cx.update(|cx| {
            let opened = Rc::clone(&opened);
            open_regular_window(cx, move |window, _| *opened.borrow_mut() = Some(window));
            cx.dispatch_action(&CloseAllWindows);
        });
        cx.run_until_parked();
        assert_eq!(
            *dock.borrow(),
            [] as [bool; 0],
            "the window that opened keeps the Dock"
        );

        // Closing that window later is an ordinary close, not the earlier Close All Windows.
        let window = opened.borrow_mut().take().unwrap();
        cx.update(|cx| {
            window
                .update(cx, |_, window, _| window.remove_window())
                .unwrap();
        });
        cx.run_until_parked();
        assert_eq!(*dock.borrow(), [] as [bool; 0]);
        assert_eq!(quit.requests.get(), 0);
    }

    #[gpui::test]
    fn a_window_that_opens_after_close_all_windows_closed_the_last_one_keeps_the_client_windowed(
        cx: &mut TestAppContext,
    ) {
        let (quit, dock) = client_with_dock(
            crate::platform::application_quit::LastWindowPolicy::KeepRunning,
            true,
            cx,
        );
        let window = cx.add_window(|_, _| gpui::EmptyView);
        // Close All Windows asked the window to close, and it closes later, as a Workspace Window
        // does once its warning is answered. Meanwhile another window starts opening.
        cx.update(|cx| cx.default_global::<Dismissal>().0 = true);
        let opened = Rc::new(RefCell::new(None));
        cx.update(|cx| {
            let opened = Rc::clone(&opened);
            open_regular_window(cx, move |window, _| *opened.borrow_mut() = Some(window));
            window
                .update(cx, |_, window, _| window.remove_window())
                .unwrap();
        });
        cx.run_until_parked();
        assert_eq!(cx.update(|cx| cx.windows().len()), 1);
        assert_eq!(
            *dock.borrow(),
            [] as [bool; 0],
            "the window that opened keeps the Dock"
        );

        // Closing that window later is an ordinary close, not the earlier Close All Windows.
        let window = opened.borrow_mut().take().unwrap();
        cx.update(|cx| {
            window
                .update(cx, |_, window, _| window.remove_window())
                .unwrap();
        });
        cx.run_until_parked();
        assert_eq!(*dock.borrow(), [] as [bool; 0]);
        assert_eq!(quit.requests.get(), 0);
    }

    #[gpui::test]
    fn close_all_windows_leaves_the_dock_once_the_opening_window_leaves_none(
        cx: &mut TestAppContext,
    ) {
        let (_, dock) = client_with_dock(
            crate::platform::application_quit::LastWindowPolicy::KeepRunning,
            true,
            cx,
        );
        cx.update(|cx| {
            open_regular_window(cx, |opened, cx| {
                let _ = opened.update(cx, |_, window, _| window.remove_window());
            });
            cx.dispatch_action(&CloseAllWindows);
        });
        cx.run_until_parked();
        assert!(cx.update(|cx| cx.windows().is_empty()));
        assert_eq!(*dock.borrow(), [false]);
    }

    #[gpui::test]
    fn close_all_windows_leaves_the_dock_and_keeps_the_client_running(cx: &mut TestAppContext) {
        let (quit, dock) = close_all_windows_with(
            crate::platform::application_quit::LastWindowPolicy::KeepRunning,
            true,
            cx,
        );
        assert_eq!(quit.requests.get(), 0);
        assert_eq!(*dock.borrow(), [false]);

        // Opening SpaceTerm again returns the same client to the Dock.
        cx.update(|cx| activate_default_window(cx, None, |_| {}));
        assert_eq!(*dock.borrow(), [false, true]);
    }

    #[gpui::test]
    fn close_all_windows_keeps_a_client_its_status_item_can_reach(cx: &mut TestAppContext) {
        let (quit, _) = close_all_windows_with(
            crate::platform::application_quit::LastWindowPolicy::Quit,
            true,
            cx,
        );
        assert_eq!(quit.requests.get(), 0);
    }

    #[gpui::test]
    fn close_all_windows_exits_a_client_no_status_item_can_reach(cx: &mut TestAppContext) {
        let (quit, _) = close_all_windows_with(
            crate::platform::application_quit::LastWindowPolicy::Quit,
            false,
            cx,
        );
        assert_eq!(quit.requests.get(), 1);
    }

    #[gpui::test]
    fn losing_the_status_area_exits_only_a_windowless_client(cx: &mut TestAppContext) {
        let quit = Rc::new(
            crate::platform::application_quit::testing::RecordingApplicationQuitAdapter::default(),
        );
        cx.update(crate::ui::init).unwrap();
        cx.update(|cx| init(cx, application_menu(), quit.clone()).unwrap());
        let window = cx.add_window(|_, _| gpui::EmptyView);
        cx.update(|cx| crate::status_menu::set_available(cx, true));
        cx.update(|cx| crate::status_menu::set_available(cx, false));
        cx.run_until_parked();
        // A window still reaches the client, and a status-area host can return.
        assert_eq!(quit.requests(), 0);

        cx.update(|cx| crate::status_menu::set_available(cx, true));
        cx.update(|cx| {
            window
                .update(cx, |_, window, _| window.remove_window())
                .unwrap();
        });
        cx.run_until_parked();
        assert_eq!(
            quit.requests(),
            0,
            "the status item reaches a windowless client"
        );
        cx.update(|cx| crate::status_menu::set_available(cx, false));
        cx.run_until_parked();
        assert_eq!(quit.requests(), 1, "nothing reaches the client any more");
        assert!(
            cx.has_pending_prompt(),
            "status loss still needs exit approval"
        );
        cx.simulate_prompt_answer("Cancel");
        cx.run_until_parked();
        assert!(!cx.has_pending_prompt());
        assert_eq!(quit.confirmations(), 0);
    }

    /// Once Uninstall SpaceTerm removed SpaceTerm Core, no Terminal Session remains to warn
    /// about, so its Quit exits at once.
    #[gpui::test]
    fn quitting_after_uninstall_exits_without_asking(cx: &mut TestAppContext) {
        let quit = Rc::new(
            crate::platform::application_quit::testing::RecordingApplicationQuitAdapter::default(),
        );
        cx.update(crate::ui::init).unwrap();
        cx.update(|cx| init(cx, application_menu(), quit.clone()).unwrap());

        cx.update(|cx| cx.dispatch_action(&QuitUninstalledApplication));
        cx.run_until_parked();

        assert!(!cx.has_pending_prompt(), "Quit asks nothing again");
        assert_eq!(quit.confirmations(), 1);
    }

    #[gpui::test]
    fn native_copy_command_dispatches_semantic_copy_to_the_terminal(cx: &mut TestAppContext) {
        cx.update(crate::ui::init)
            .expect("UI initialization should succeed");
        cx.update(|cx| init(cx, application_menu(), application_quit()).unwrap());
        let records = TestTerminalSessionRecords::default();
        let session_factory: Rc<dyn TerminalSessionFactory> = Rc::new(
            TestTerminalSessionFactory::new(records.clone()).with_selection_copy_response(Ok(
                Some(SelectionCopy {
                    plain_text: "native command copy".into(),
                    html: None,
                }),
            )),
        );
        let session_factory = WorkspaceTerminalSessionFactory::new_core(session_factory);
        let (pane, cx) =
            cx.add_window_view(|window, cx| TerminalPane::new(session_factory, window, cx));
        cx.update(|window, cx| {
            window.activate_window();
            pane.update(cx, |pane, cx| pane.focus(window, cx));
        });
        cx.run_until_parked();
        cx.write_to_clipboard(ClipboardItem::new_string("stale clipboard".to_owned()));

        cx.simulate_keystrokes("cmd-c");
        cx.run_until_parked();

        assert_eq!(
            cx.read_from_clipboard().and_then(|item| item.text()),
            Some("native command copy".to_owned())
        );
    }

    #[gpui::test]
    fn native_application_actions_should_dispatch_through_the_application_menu_adapter(
        cx: &mut TestAppContext,
    ) {
        let menu = Rc::new(
            crate::platform::application_menu::testing::RecordingApplicationMenuAdapter::default(),
        );
        let adapter: Rc<dyn ApplicationMenuAdapter> = menu.clone();
        cx.update(crate::ui::init).unwrap();
        cx.update(|cx| init(cx, adapter, application_quit()).unwrap());

        cx.update(|cx| {
            cx.dispatch_action(&ShowAboutApplication);
            cx.dispatch_action(&OpenApplicationHelp);
            cx.dispatch_action(&ZoomActiveWindow);
            cx.dispatch_action(&BringAllWindowsToFront);
        });

        assert_eq!(
            menu.commands(),
            [
                ApplicationMenuCommand::ShowAbout,
                ApplicationMenuCommand::OpenHelp,
                ApplicationMenuCommand::ZoomActiveWindow,
                ApplicationMenuCommand::BringAllWindowsToFront,
            ]
        );
    }
}

#[cfg(test)]
mod runtime_tests {
    use super::*;
    use crate::platform::services_registration::{ServicesRegistration, ServicesRegistrationError};
    use crate::platform::window_movement::{
        OperatingSystemWindowDragPlatform, RecordingOperatingSystemWindowDragPlatform,
        WindowMovementFactory,
    };
    use crate::terminal::TerminalSessionFactory;
    use crate::terminal::native_services::services::ServiceEndpoint;
    use std::cell::RefCell;

    #[derive(Default)]
    struct RecordingServices {
        calls: RefCell<Vec<&'static str>>,
        endpoints: RefCell<Vec<Rc<dyn ServiceEndpoint>>>,
        windows: RefCell<Vec<gpui::AnyWindowHandle>>,
    }
    impl ServicesRegistration for RecordingServices {
        fn register(&self) -> Result<(), ServicesRegistrationError> {
            self.calls.borrow_mut().push("register");
            Ok(())
        }
        fn install(
            &self,
            window: &gpui::Window,
            endpoint: Rc<dyn ServiceEndpoint>,
        ) -> Result<(), ServicesRegistrationError> {
            assert_eq!(self.calls.borrow().first(), Some(&"register"));
            self.calls.borrow_mut().push("install");
            self.windows.borrow_mut().push(window.window_handle());
            self.endpoints.borrow_mut().push(endpoint);
            Ok(())
        }
    }
    #[derive(Default)]
    struct RecordingMovement(RefCell<Vec<Rc<dyn OperatingSystemWindowDragPlatform>>>);
    impl WindowMovementFactory for RecordingMovement {
        fn create(&self) -> Rc<dyn OperatingSystemWindowDragPlatform> {
            let movement: Rc<dyn OperatingSystemWindowDragPlatform> =
                Rc::new(RecordingOperatingSystemWindowDragPlatform::default());
            self.0.borrow_mut().push(Rc::clone(&movement));
            movement
        }
    }
    /// Opens no selected file.
    struct NoSelectedFiles;
    impl crate::platform::selected_file::SelectedFileOpener for NoSelectedFiles {
        fn open(
            &self,
            _: &std::path::Path,
        ) -> Result<std::fs::File, crate::platform::selected_file::SelectedFileOpenError> {
            Err(crate::platform::selected_file::SelectedFileOpenError)
        }
    }
    /// Delivers no native desktop callbacks.
    struct NoDesktopEvents;
    impl crate::platform::desktop_events::DesktopEventAdapter for NoDesktopEvents {
        fn install(&self, _: &mut App) {}
    }
    struct NoSshSetup;
    impl crate::ui::ssh_setup::SshSetupFactory for NoSshSetup {
        fn backend(&self) -> Option<Arc<dyn crate::ssh::provisioning::SshSetupBackend>> {
            None
        }
        fn prompts(
            &self,
            _: &gpui::Window,
            _: &mut gpui::App,
        ) -> Option<Arc<dyn crate::ssh::askpass::AskPassAttemptFactory>> {
            None
        }
        fn hosts(&self) -> Arc<dyn crate::ui::ssh_setup::SshHostSource> {
            Arc::new(Self)
        }
    }
    impl crate::ui::ssh_setup::SshHostSource for NoSshSetup {
        fn hosts(&self) -> Vec<crate::domain::SshDestination> {
            Vec::new()
        }
    }

    fn parts(
        services: Rc<RecordingServices>,
        movement: Rc<RecordingMovement>,
    ) -> HostCompositionParts {
        let session_factory: Rc<dyn TerminalSessionFactory> = Rc::new(
            crate::terminal::testing::TestTerminalSessionFactory::new(Default::default()),
        );
        HostCompositionParts {
            profile: crate::desktop_profile::testing_profile(spaceterm_ui::TextDirection::LeftToRight),
            home_directory: std::env::temp_dir(),
            adapters: ApplicationCapabilities {
                updates: Rc::new(crate::updates::testing::RecordingAdapter::default()),
                machine_updates: None,
                update_reminders: None,
                selected_files: Arc::new(NoSelectedFiles),
                file_viewer: None,
                launch_alerts: Rc::new(WindowLaunchAlerts),
                settings_file: Rc::new(
                    crate::platform::settings_file::testing::RecordingSettingsFile::default(),
                ),
                application_menu: Rc::new(
                    crate::platform::application_menu::testing::RecordingApplicationMenuAdapter::default(),
                ),
                desktop_events: Rc::new(NoDesktopEvents),
                application_quit: Rc::new(
                    crate::platform::application_quit::testing::RecordingApplicationQuitAdapter::default(),
                ),
                local_filesystem: crate::platform::local_filesystem::LocalFilesystemAuthority::testing(),
                key_input: Rc::new(crate::terminal::GpuiTerminalKeyInputAdapterFactory::default()),
                accessibility: Rc::new(crate::platform::terminal_accessibility::testing::RecordingAccessibilityFactory::default()),
                native_services: crate::terminal::native_services::testing::adapters(),
                lifecycle: crate::ui::pane_lifecycle::PaneLifecycleDependencies::testing(),
                capture_access: None,
                notification_access: None,
                permission_access: None,
                setup_guide: None,
                theme_registry: Arc::new(crate::theme_registry::testing::MemoryTransport::default()),
                repository_status: None,
                background_images: None,
                local_core: crate::ui::launch_testing::presenting(session_factory),
                ssh_setup: Rc::new(NoSshSetup),
                direct_machines: crate::direct_connections::tests::connected_routes(&[]).0,
                core_context_paths: Arc::new(crate::platform::testing::resolve_app_paths(
                    &crate::platform::app_directories::AppDirectoryEnvironment { home: Some("/test/home".into()), ..Default::default() }, Some("/test/runtime".into()), 104,
                    Arc::new(crate::platform::testing::RecordingFilesystem::default()),
                ).unwrap()),
                command_line_tool: None,
                desktop_channel: None,
            },
            services: Some(services),
            window_movement: movement,
            window_frame: crate::platform::window_frame::WindowFrameGeometry::default(),
            window_chrome: crate::platform::window_chrome::WindowChrome::native(None),
        }
    }
    #[test]
    fn invalid_composition_has_only_closed_failure_classification() {
        let mut invalid_directory = parts(Rc::default(), Rc::default());
        invalid_directory.home_directory = "sensitive-relative-value".into();
        let mut invalid_titlebar = parts(Rc::default(), Rc::default());
        invalid_titlebar.window_chrome =
            crate::platform::window_chrome::WindowChrome::native(Some(gpui::TitlebarOptions {
                traffic_light_position: Some(gpui::point(gpui::px(1.0), gpui::px(1.0))),
                appears_transparent: false,
                ..gpui::TitlebarOptions::default()
            }));
        for parts in [invalid_directory, invalid_titlebar] {
            let error = HostComposition::new(parts).err().unwrap();
            assert_eq!(
                error,
                crate::desktop_profile::DesktopProfileError::InvalidCombination
            );
            assert_eq!(
                error.to_string(),
                "desktop policy and capabilities disagree"
            );
        }
    }
    #[gpui::test]
    fn runtime_registers_once_and_installs_distinct_exact_window_endpoints(
        cx: &mut gpui::TestAppContext,
    ) {
        let services = Rc::new(RecordingServices::default());
        let movement = Rc::new(RecordingMovement::default());
        let host = HostComposition::new(parts(Rc::clone(&services), Rc::clone(&movement))).unwrap();
        let first = start_application(cx, &host);
        let second = open_workspace_window(cx, &host);
        cx.run_until_parked();
        assert_eq!(*services.calls.borrow(), ["register", "install", "install"]);
        assert!(*services.windows.borrow() == [first.into(), second.into()]);
        assert!(!Rc::ptr_eq(
            &movement.0.borrow()[0],
            &movement.0.borrow()[1]
        ));
        cx.update(|cx| {
            first
                .update(cx, |manager, _, cx| {
                    manager.assert_application_capabilities(&host.adapters, cx)
                })
                .unwrap();
            second
                .update(cx, |manager, _, cx| {
                    manager.assert_application_capabilities(&host.adapters, cx)
                })
                .unwrap();
            first
                .update(cx, |_, window, _| window.remove_window())
                .unwrap();
        });
        cx.run_until_parked();
        assert_eq!(
            services.endpoints.borrow()[0].status(),
            NativeServiceStatus::default()
        );
        assert!(cx.update(|cx| second.update(cx, |_, _, _| ()).is_ok()));
    }

    #[gpui::test]
    fn the_first_workspace_window_after_launch_opens_windowed_at_the_default_size(
        cx: &mut gpui::TestAppContext,
    ) {
        let host = host_with_settings();
        let window = start_application(cx, &host);
        cx.run_until_parked();

        let is_maximized = cx.update(|cx| {
            window
                .update(cx, |_, window, _| window.is_maximized())
                .unwrap()
        });
        assert!(!is_maximized, "the workspace window should open windowed");

        let initial_size = cx.update(|cx| {
            window
                .update(cx, |_, window, _| window.window_bounds().get_bounds().size)
                .unwrap()
        });
        assert_eq!(initial_size, size(px(900.0), px(580.0)));
    }

    #[gpui::test]
    fn a_workspace_window_reopened_after_closing_returns_where_it_was(
        cx: &mut gpui::TestAppContext,
    ) {
        let host = host_with_settings();
        let window = start_application(cx, &host);
        cx.run_until_parked();
        let moved = Bounds {
            origin: gpui::point(px(120.0), px(90.0)),
            size: size(px(1100.0), px(720.0)),
        };
        let bounds = |window: gpui::WindowHandle<WorkspaceManager>,
                      cx: &mut gpui::TestAppContext| {
            window
                .update(cx, |_, window, _| window.window_bounds())
                .unwrap()
        };
        let close = |window: gpui::WindowHandle<WorkspaceManager>,
                     cx: &mut gpui::TestAppContext| {
            window
                .update(cx, |manager, window, cx| {
                    manager.request_window_close(window, cx)
                })
                .unwrap();
            cx.run_until_parked();
            assert!(cx.update(|cx| workspace_windows(cx).is_empty()));
        };
        window
            .update(cx, |_, window, _| window.set_bounds(moved, None))
            .unwrap();
        close(window, cx);

        let reopened = open_workspace_window(cx, &host);
        cx.run_until_parked();
        assert_eq!(bounds(reopened, cx), WindowBounds::Windowed(moved));

        // A real quit drops the view, so the next launch opens at the default size again.
        close(reopened, cx);
        cx.update(crate::ui::remembered_view::forget);
        let relaunched = open_workspace_window(cx, &host);
        cx.run_until_parked();
        assert_eq!(
            bounds(relaunched, cx).get_bounds().size,
            size(px(900.0), px(580.0))
        );
    }

    #[gpui::test]
    fn workspace_window_should_leave_titlebar_moves_to_its_drag_regions(
        cx: &mut gpui::TestAppContext,
    ) {
        let host = host_with_settings();
        start_application(cx, &host);
        let options = cx.update(|cx| workspace_window_options(&host, cx));

        assert!(options.app_owns_titlebar_drag);
    }

    #[gpui::test]
    fn new_workspace_action_should_restore_window_and_create_a_workspace_when_headless(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::terminal::testing::{TestTerminalSessionFactory, TestTerminalSessionRecords};

        let records = TestTerminalSessionRecords::default();
        let services = Rc::new(RecordingServices::default());
        let mut wiring = parts(Rc::clone(&services), Rc::default());
        wiring.adapters.local_core = crate::ui::launch_testing::presenting(Rc::new(
            TestTerminalSessionFactory::new(records.clone()),
        ));
        let host = Rc::new(HostComposition::new(wiring).unwrap());
        let original = start_application(cx, &host);
        cx.update(|cx| install_headless_window_actions(cx, Rc::clone(&host)));
        cx.run_until_parked();
        cx.update(|cx| {
            original
                .update(cx, |_, window, _| window.remove_window())
                .unwrap();
        });
        cx.run_until_parked();

        assert!(cx.update(|cx| cx.is_action_available(&NewScratchWorkspace)));
        cx.update(|cx| cx.dispatch_action(&NewScratchWorkspace));
        cx.run_until_parked();

        // The restored window presents the server's Default Workspace and creates the one New
        // Workspace asked for.
        cx.update(|cx| {
            let restored = cx.windows()[0].downcast::<WorkspaceManager>().unwrap();
            assert_eq!(restored.read(cx).unwrap().workspace_count(), 2);
        });

        assert_eq!(
            (
                cx.windows().len(),
                records.session_count(),
                services.calls.borrow().clone(),
            ),
            (1, 1, vec!["register", "install", "install"]),
            "the provisional Workspace starts no Terminal Session before server admission"
        );
    }

    #[gpui::test]
    fn default_window_restoration_should_not_duplicate_an_existing_window(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::terminal::testing::{TestTerminalSessionFactory, TestTerminalSessionRecords};

        let records = TestTerminalSessionRecords::default();
        let services = Rc::new(RecordingServices::default());
        let mut wiring = parts(Rc::clone(&services), Rc::default());
        wiring.adapters.local_core = crate::ui::launch_testing::presenting(Rc::new(
            TestTerminalSessionFactory::new(records.clone()),
        ));
        let host = HostComposition::new(wiring).unwrap();
        start_application(cx, &host);
        cx.update(|cx| restore_default_window(cx, &host, |_| {}));
        cx.run_until_parked();

        assert_eq!(
            (
                cx.windows().len(),
                records.session_count(),
                services.calls.borrow().clone(),
            ),
            (1, 1, vec!["register", "install"])
        );
    }

    fn host_with_settings() -> Rc<HostComposition> {
        Rc::new(
            HostComposition::new(parts(Rc::default(), Rc::default()))
                .unwrap()
                .with_appearance(
                    Arc::new(crate::settings::storage::testing::MemoryStorage::default()),
                    Rc::new(
                        crate::platform::appearance::testing::RecordingAppearancePlatform::default(
                        ),
                    ),
                ),
        )
    }

    fn host_with_storage(
        storage: Arc<crate::settings::storage::testing::MemoryStorage>,
    ) -> HostComposition {
        HostComposition::new(parts(Rc::default(), Rc::default()))
            .unwrap()
            .with_appearance(
                storage,
                Rc::new(
                    crate::platform::appearance::testing::RecordingAppearancePlatform::default(),
                ),
            )
    }

    #[test]
    fn the_launch_window_reads_no_settings_and_admission_presents_updates() {
        let cx = crate::ui::appearance_runtime::font_catalog_test_app();
        let menu = Rc::new(
            crate::platform::application_menu::testing::RecordingApplicationMenuAdapter::default(),
        );
        let mut launch_parts = parts(Rc::default(), Rc::default());
        launch_parts.adapters.application_menu = Rc::clone(&menu) as Rc<dyn ApplicationMenuAdapter>;
        // Unreadable retained Settings show whether anything read them.
        let storage = Arc::new(crate::settings::storage::testing::MemoryStorage::default());
        storage.corrupt();
        let host = HostComposition::new(launch_parts).unwrap().with_appearance(
            storage,
            Rc::new(crate::platform::appearance::testing::RecordingAppearancePlatform::default()),
        );
        cx.update(|cx| {
            initialize_launch_window(cx, &host).unwrap();
            assert_eq!(
                (menu.launch_installs(), menu.installs()),
                (1, 0),
                "the launch window has its own About, Hide and Quit menu"
            );
            let status = |cx: &App| {
                cx.global::<crate::ui::appearance_runtime::AppearanceRuntime>()
                    .settings
                    .snapshot()
                    .status
            };
            assert_eq!(
                status(cx),
                None,
                "the launch window uses default Settings and reads no retained ones"
            );
            assert!(!cx.has_global::<crate::updates::UpdateService>());
            initialize_admitted(cx, &host).unwrap();
            assert_eq!(status(cx), Some(crate::settings::SettingsError::Invalid));
            assert!(
                crate::ui::updates::presenting(cx),
                "the update presentation subscribes once the services exist"
            );
        });
    }

    #[test]
    fn startup_registers_bundled_terminal_fonts_before_catalog_discovery() {
        let cx = crate::ui::appearance_runtime::font_catalog_test_app();
        let host = host_with_settings();
        cx.update(|cx| {
            initialize_application(cx, &host).unwrap();
            assert_eq!(
                crate::ui::appearance_runtime::current(cx)
                    .terminal
                    .typography
                    .regular
                    .primary_family,
                "SpaceTerm Default"
            );
        });
    }

    fn click(selector: &'static str, cx: &mut gpui::VisualTestContext) {
        let bounds = cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} should be painted"));
        cx.simulate_click(bounds.center(), gpui::Modifiers::none());
        cx.run_until_parked();
    }

    #[gpui::test]
    fn launch_offers_settings_recovery_once_for_malformed_settings(cx: &mut gpui::TestAppContext) {
        let storage = Arc::new(crate::settings::storage::testing::MemoryStorage::default());
        storage.corrupt();
        let host = host_with_storage(storage.clone());
        let workspace = start_application(cx, &host);
        let cx = &mut gpui::VisualTestContext::from_window(workspace.into(), cx);
        cx.run_until_parked();
        assert!(cx.update(|window, cx| spaceterm_ui::window_modal_is_open(window, cx)));

        click("modal-action-settings-recovery-reset", cx);

        assert!(!cx.update(|window, cx| spaceterm_ui::window_modal_is_open(window, cx)));
        assert_eq!(
            storage.backup().as_deref(),
            Some(crate::settings::storage::testing::CORRUPT_DOCUMENT)
        );
        assert!(storage.document().is_some());
        let status = cx.update(|_, cx| {
            cx.global::<crate::ui::appearance_runtime::AppearanceRuntime>()
                .settings
                .snapshot()
                .status
        });
        assert_eq!(status, None);
        // Only launch asks. A reopened Workspace window does not repeat the prompt.
        let reopened = open_workspace_window(cx, &host);
        let cx = &mut gpui::VisualTestContext::from_window(reopened.into(), cx);
        cx.run_until_parked();
        assert!(!cx.update(|window, cx| spaceterm_ui::window_modal_is_open(window, cx)));
    }

    #[gpui::test]
    fn the_first_workspace_window_after_launch_opens_its_sidebar_in_the_default_state(
        cx: &mut gpui::TestAppContext,
    ) {
        let mut document = crate::settings::SettingsDocument::default();
        document.sidebar.default_state = crate::settings::sidebar::SidebarState::Collapsed;
        let host = host_with_storage(
            crate::settings::storage::testing::MemoryStorage::with_document(&document),
        );
        let workspace = start_application(cx, &host);
        cx.run_until_parked();
        let sidebar_visible = |workspace: gpui::WindowHandle<WorkspaceManager>,
                               cx: &mut gpui::TestAppContext| {
            workspace
                .read_with(cx, |manager, cx| manager.sidebar_visible(cx))
                .unwrap()
        };
        assert!(!sidebar_visible(workspace, cx));
        {
            let cx = &mut gpui::VisualTestContext::from_window(workspace.into(), cx);
            let root = cx.debug_bounds("workspace-manager").unwrap();
            let content = cx.debug_bounds("tab-manager-content").unwrap();
            assert_eq!(
                content.origin.x, root.origin.x,
                "the first Tab lays out without the collapsed sidebar"
            );
        }

        cx.update(|cx| {
            let settings = &cx
                .global::<crate::ui::appearance_runtime::AppearanceRuntime>()
                .settings;
            let committed = settings.snapshot().committed;
            let mut expanded = (*committed).clone();
            expanded.sidebar.default_state = crate::settings::sidebar::SidebarState::Expanded;
            settings
                .update_committed(committed.revision, expanded)
                .unwrap()
                .run()
                .unwrap();
        });
        cx.run_until_parked();
        assert!(
            !sidebar_visible(workspace, cx),
            "an open window keeps its sidebar when the default changes"
        );
        let close = |workspace: gpui::WindowHandle<WorkspaceManager>,
                     cx: &mut gpui::TestAppContext| {
            workspace
                .update(cx, |manager, window, cx| {
                    manager.request_window_close(window, cx)
                })
                .unwrap();
            cx.run_until_parked();
        };

        // Reopening while the client keeps running presents the sidebar the window left.
        close(workspace, cx);
        let reopened = open_workspace_window(cx, &host);
        cx.run_until_parked();
        assert!(!sidebar_visible(reopened, cx));

        // After a real quit, the next launch's window follows Settings again.
        close(reopened, cx);
        cx.update(crate::ui::remembered_view::forget);
        let relaunched = open_workspace_window(cx, &host);
        cx.run_until_parked();
        assert!(sidebar_visible(relaunched, cx));
    }

    #[gpui::test]
    fn settings_recovery_can_be_declined_without_changing_the_file(cx: &mut gpui::TestAppContext) {
        use crate::settings::storage::SettingsStorage as _;
        let storage = Arc::new(crate::settings::storage::testing::MemoryStorage::default());
        storage.corrupt();
        let host = host_with_storage(storage.clone());
        let workspace = start_application(cx, &host);
        let cx = &mut gpui::VisualTestContext::from_window(workspace.into(), cx);
        cx.run_until_parked();

        click("modal-action-settings-recovery-not-now", cx);

        assert!(!cx.update(|window, cx| spaceterm_ui::window_modal_is_open(window, cx)));
        assert_eq!(storage.backup(), None);
        assert_eq!(
            storage.read().unwrap().unwrap().bytes,
            crate::settings::storage::testing::CORRUPT_DOCUMENT
        );
        assert_eq!(storage.writes(), 0);
        let status = cx.update(|_, cx| {
            cx.global::<crate::ui::appearance_runtime::AppearanceRuntime>()
                .settings
                .snapshot()
                .status
        });
        assert!(status.is_some_and(crate::settings::SettingsError::is_malformed));
    }

    #[gpui::test]
    fn launch_does_not_offer_recovery_for_settings_it_cannot_safely_replace(
        cx: &mut gpui::TestAppContext,
    ) {
        let storage = Arc::new(crate::settings::storage::testing::MemoryStorage::default());
        storage.fail_reads(Some(crate::settings::storage::StorageError::Unsafe));
        let host = host_with_storage(storage);
        let workspace = start_application(cx, &host);
        let cx = &mut gpui::VisualTestContext::from_window(workspace.into(), cx);
        cx.run_until_parked();

        assert!(!cx.update(|window, cx| spaceterm_ui::window_modal_is_open(window, cx)));
    }

    #[gpui::test]
    fn launch_does_not_offer_recovery_for_settings_from_a_newer_spaceterm(
        cx: &mut gpui::TestAppContext,
    ) {
        let mut newer = serde_json::to_value(crate::settings::SettingsDocument::default()).unwrap();
        let version = newer["schema_version"].as_u64().unwrap();
        newer["schema_version"] = serde_json::json!(version + 1);
        let storage = crate::settings::storage::testing::MemoryStorage::with_bytes(
            serde_json::to_vec(&newer).unwrap(),
        );
        let host = host_with_storage(storage);
        let workspace = start_application(cx, &host);
        let cx = &mut gpui::VisualTestContext::from_window(workspace.into(), cx);
        cx.run_until_parked();

        assert!(!cx.update(|window, cx| spaceterm_ui::window_modal_is_open(window, cx)));
    }

    /// A launch opens its Workspaces while the update check it started is still pending, and a
    /// release the check finds installs nothing, however old or prepared it is.
    #[gpui::test]
    fn a_launch_opens_workspaces_while_the_update_check_is_pending(cx: &mut gpui::TestAppContext) {
        use crate::updates::{UpdateEvent, UpdateService, UpdateState};
        let updates = Rc::new(crate::updates::testing::RecordingAdapter::available());
        let mut host = host_with_settings();
        Rc::get_mut(&mut host).unwrap().adapters.updates = updates.clone();
        cx.update(|cx| initialize_application(cx, &host).unwrap());
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(1));
        cx.run_until_parked();
        let service = cx.update(|cx| cx.global::<UpdateService>().0.clone());
        assert_eq!(updates.checks.get(), 1);
        assert_eq!(
            service.read_with(cx, |updates, _| updates.state().clone()),
            UpdateState::Checking
        );

        cx.update(|cx| {
            open_initial_workspace(
                cx,
                &host,
                crate::ui::LaunchIntent::Foreground,
                |opened, _| {
                    opened.unwrap();
                },
            );
        });
        cx.run_until_parked();
        assert_eq!(cx.update(|cx| workspace_windows(cx).len()), 1);

        updates.emit(UpdateEvent::ReleaseMetadata {
            published_at: crate::updates::now() - 2 * crate::updates::policy::DAY,
            prepared: true,
        });
        updates.emit(UpdateEvent::Available("0.1.1".into()));
        updates.emit(UpdateEvent::Ready);
        cx.run_until_parked();
        assert_eq!(updates.installations.get(), 0);
        assert_eq!(cx.update(|cx| workspace_windows(cx).len()), 1);
    }

    #[gpui::test]
    fn startup_installs_menu_with_shortcuts_before_reading_settings(cx: &mut gpui::TestAppContext) {
        use crate::platform::application_menu::ApplicationMenuError;
        use crate::platform::secure_filesystem::{PrivateFileSnapshot, SecureEntryIdentity};
        use crate::settings::storage::{SettingsStorage, StorageCommit, StorageError};
        use gpui::Action as _;
        use std::sync::atomic::{AtomicBool, Ordering};

        #[derive(Clone, Default)]
        struct StartupProbe(Arc<AtomicBool>);

        impl ApplicationMenuAdapter for StartupProbe {
            fn install(&self, cx: &mut App) -> Result<(), ApplicationMenuError> {
                let shortcut = gpui::Keystroke::parse("cmd-q").unwrap();
                assert!(
                    cx.all_bindings_for_input(&[shortcut])
                        .iter()
                        .any(|binding| { binding.action().name() == DismissApplication.name() })
                );
                assert!(cx.is_action_available(&crate::ui::settings_window::OpenSettings));
                self.0.store(true, Ordering::SeqCst);
                Ok(())
            }

            fn perform(
                &self,
                _: ApplicationMenuCommand,
                _: &mut App,
            ) -> Result<(), ApplicationMenuError> {
                Err(ApplicationMenuError::Unavailable)
            }
        }

        impl SettingsStorage for StartupProbe {
            fn quarantine(&self) -> Result<(), crate::settings::storage::StorageError> {
                Err(crate::settings::storage::StorageError::Unavailable)
            }
            fn read(&self) -> Result<Option<PrivateFileSnapshot>, StorageError> {
                assert!(
                    self.0.load(Ordering::SeqCst),
                    "native menu installation must precede Settings I/O"
                );
                Ok(None)
            }

            fn write(
                &self,
                _: &[u8],
                _: Option<&SecureEntryIdentity>,
            ) -> Result<StorageCommit, StorageError> {
                Err(StorageError::Unavailable)
            }
        }

        let probe = StartupProbe::default();
        let mut wiring = parts(Rc::default(), Rc::default());
        wiring.adapters.application_menu = Rc::new(probe.clone());
        let host = HostComposition::new(wiring).unwrap().with_appearance(
            Arc::new(probe),
            Rc::new(crate::platform::appearance::testing::RecordingAppearancePlatform::default()),
        );
        start_application(cx, &host);
    }

    #[gpui::test]
    fn opening_settings_twice_presents_one_window(cx: &mut gpui::TestAppContext) {
        let host = host_with_settings();
        start_application(cx, &host);
        cx.run_until_parked();

        cx.update(|cx| cx.dispatch_action(&crate::ui::settings_window::OpenSettings));
        cx.run_until_parked();
        cx.update(|cx| cx.dispatch_action(&crate::ui::settings_window::OpenSettings));
        cx.run_until_parked();

        assert_eq!(cx.update(|cx| cx.windows().len()), 2);
        assert_eq!(cx.update(|cx| workspace_windows(cx).len()), 1);
        let settings_window = cx.update(|cx| {
            cx.windows()
                .into_iter()
                .find_map(|window| window.downcast::<crate::ui::settings_window::SettingsWindow>())
                .expect("Settings window")
        });
        let mut settings_cx = gpui::VisualTestContext::from_window(settings_window.into(), cx);
        assert_eq!(
            settings_cx.window_title().as_deref(),
            Some("Settings"),
            "transparent client chrome must retain the native window identity"
        );
    }

    #[gpui::test]
    fn density_preview_should_reposition_open_workspace_and_settings_traffic_lights(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::appearance::ChromeDensity;
        use crate::platform::window_frame::{TrafficLightPlacement, WindowFrameGeometry};
        use crate::settings::SettingsDocument;
        use gpui::{point, px};

        let geometry = WindowFrameGeometry::new(Some(16.0))
            .with_outer_edge_width(1.0)
            .with_traffic_lights(
                TrafficLightPlacement::new(point(px(15.5), px(14.0)), px(41.0), px(78.0)),
                TrafficLightPlacement::new(point(px(12.0), px(11.0)), px(36.0), px(78.0)),
            );
        let mut wiring = parts(Rc::default(), Rc::default());
        wiring.window_frame = geometry;
        let host = HostComposition::new(wiring).unwrap().with_appearance(
            Arc::new(crate::settings::storage::testing::MemoryStorage::default()),
            Rc::new(crate::platform::appearance::testing::RecordingAppearancePlatform::default()),
        );
        let workspace = start_application(cx, &host);
        cx.run_until_parked();
        cx.update(|cx| cx.dispatch_action(&crate::ui::settings_window::OpenSettings));
        cx.run_until_parked();
        let settings_window = cx.update(|cx| {
            cx.windows()
                .into_iter()
                .find_map(|window| window.downcast::<crate::ui::settings_window::SettingsWindow>())
                .expect("Settings window")
        });

        assert_eq!(
            (
                cx.traffic_light_position_updates(workspace.into()),
                cx.traffic_light_position_updates(settings_window.into()),
            ),
            (
                vec![point(px(15.5), px(14.0))],
                vec![point(px(12.0), px(11.0))],
            )
        );

        let settings = cx.update(|cx| {
            cx.global::<crate::ui::appearance_runtime::AppearanceRuntime>()
                .settings
                .clone()
        });
        let token = settings.begin_preview(0).unwrap();
        let mut candidate = SettingsDocument::default();
        candidate.appearance.window.density = ChromeDensity::Comfortable;
        settings.update_preview(&token, candidate).unwrap();
        cx.run_until_parked();
        let (workspace_expected, settings_expected) = cx.update(|cx| {
            let appearance = crate::ui::appearance::chrome(cx);
            let workspace_height = crate::ui::WorkspaceFrame::for_appearance(appearance, cx)
                .top_chrome_height(appearance.top_height());
            (
                geometry
                    .workspace_traffic_light_position(workspace_height)
                    .unwrap(),
                geometry
                    .sidebar_window_traffic_light_position(appearance.top_height())
                    .unwrap(),
            )
        });

        assert_eq!(
            (
                cx.traffic_light_position_updates(workspace.into()),
                cx.traffic_light_position_updates(settings_window.into()),
            ),
            (
                vec![point(px(15.5), px(14.0)), workspace_expected],
                vec![point(px(12.0), px(11.0)), settings_expected],
            )
        );
    }

    #[gpui::test]
    fn choose_workspace_without_focused_content_does_not_redispatch(cx: &mut gpui::TestAppContext) {
        assert_choose_workspace_without_focused_content(cx, false);
    }

    #[gpui::test]
    fn choose_workspace_from_settings_without_target_focus_does_not_redispatch(
        cx: &mut gpui::TestAppContext,
    ) {
        assert_choose_workspace_without_focused_content(cx, true);
    }

    fn assert_choose_workspace_without_focused_content(
        cx: &mut gpui::TestAppContext,
        from_settings: bool,
    ) {
        let host = host_with_settings();
        let workspace = start_application(cx, &host);
        cx.run_until_parked();
        cx.update(|cx| {
            workspace
                .update(cx, |_, window, cx| window.blur(cx))
                .unwrap();
        });
        if from_settings {
            cx.update(|cx| cx.dispatch_action(&crate::ui::settings_window::OpenSettings));
            cx.run_until_parked();
        }
        let fallback_visits = Rc::new(std::cell::Cell::new(0));
        let observed_visits = Rc::clone(&fallback_visits);
        cx.update(|cx| {
            // Global bubble listeners run newest first. Allow the real fallback once, but
            // stop a second dispatch so a regression fails rather than hanging the executor.
            cx.on_action(move |_: &ChooseWorkspace, cx| {
                let visits = observed_visits.get() + 1;
                observed_visits.set(visits);
                if visits == 1 {
                    cx.propagate();
                }
            });
            cx.dispatch_action(&ChooseWorkspace);
        });
        cx.run_until_parked();

        assert_eq!(
            fallback_visits.get(),
            1,
            "Workspace fallback must not redispatch itself"
        );
        assert!(cx.update(|cx| {
            workspace
                .update(cx, |_, window, cx| {
                    window.is_window_active() && spaceterm_ui::window_combo_box_is_open(window, cx)
                })
                .unwrap()
        }));
    }

    #[gpui::test]
    fn choose_workspace_action_should_open_the_switcher_from_settings(
        cx: &mut gpui::TestAppContext,
    ) {
        let host = host_with_settings();
        let workspace = start_application(cx, &host);
        cx.run_until_parked();
        cx.update(|cx| cx.dispatch_action(&crate::ui::settings_window::OpenSettings));
        cx.run_until_parked();

        cx.update(|cx| cx.dispatch_action(&crate::ui::ChooseWorkspace));
        cx.run_until_parked();

        assert_eq!(
            cx.update(|cx| {
                workspace
                    .update(cx, |_, window, cx| {
                        (
                            window.is_window_active(),
                            spaceterm_ui::window_combo_box_is_open(window, cx),
                        )
                    })
                    .unwrap()
            }),
            (true, true)
        );
    }

    #[gpui::test]
    fn a_settings_window_does_not_stand_in_for_a_workspace_window(cx: &mut gpui::TestAppContext) {
        let host = host_with_settings();
        let workspace = start_application(cx, &host);
        cx.update(|cx| install_headless_window_actions(cx, Rc::clone(&host)));
        cx.run_until_parked();
        cx.update(|cx| cx.dispatch_action(&crate::ui::settings_window::OpenSettings));
        cx.run_until_parked();

        // Close the only Workspace window while Settings stays open.
        cx.update(|cx| {
            workspace
                .update(cx, |_, window, _| window.remove_window())
                .unwrap();
        });
        cx.run_until_parked();
        assert_eq!(cx.update(|cx| cx.windows().len()), 1);
        assert!(cx.update(|cx| workspace_windows(cx).is_empty()));

        // Both paths that restore a Workspace must still fire.
        cx.update(|cx| cx.dispatch_action(&NewScratchWorkspace));
        cx.run_until_parked();
        assert_eq!(cx.update(|cx| workspace_windows(cx).len()), 1);

        cx.update(|cx| {
            workspace_windows(cx)[0]
                .update(cx, |_, window, _| window.remove_window())
                .unwrap();
        });
        cx.run_until_parked();
        cx.update(|cx| restore_default_window(cx, &host, |_| {}));
        cx.run_until_parked();

        assert_eq!(cx.update(|cx| workspace_windows(cx).len()), 1);
    }

    #[gpui::test]
    fn last_window_quit_cancel_restores_workspace_window(cx: &mut gpui::TestAppContext) {
        windowless_quit_cancel_restores_workspace_window(cx, false, false);
    }

    #[gpui::test]
    fn status_area_loss_quit_cancel_restores_workspace_window(cx: &mut gpui::TestAppContext) {
        windowless_quit_cancel_restores_workspace_window(cx, true, false);
    }

    #[gpui::test]
    fn last_window_quit_cancel_restores_workspace_window_after_asking_alone(
        cx: &mut gpui::TestAppContext,
    ) {
        windowless_quit_cancel_restores_workspace_window(cx, false, true);
    }

    #[gpui::test]
    fn status_area_loss_quit_cancel_restores_workspace_window_after_asking_alone(
        cx: &mut gpui::TestAppContext,
    ) {
        windowless_quit_cancel_restores_workspace_window(cx, true, true);
    }

    fn windowless_quit_cancel_restores_workspace_window(
        cx: &mut gpui::TestAppContext,
        lose_status_area: bool,
        asks_alone: bool,
    ) {
        use crate::platform::application_quit::{LastWindowPolicy, testing};
        let quit = Rc::new(if asks_alone {
            testing::RecordingApplicationQuitAdapter::presenting_windowless(LastWindowPolicy::Quit)
        } else {
            testing::RecordingApplicationQuitAdapter::with_last_window_policy(
                LastWindowPolicy::Quit,
            )
        });
        let mut host = host_with_settings();
        let adapters = &mut Rc::get_mut(&mut host).unwrap().adapters;
        adapters.application_quit = quit.clone();
        adapters.local_core = crate::ui::launch_testing::unanswered();
        let original = start_application(cx, &host);
        cx.update(|cx| {
            install_headless_window_actions(cx, Rc::clone(&host));
            crate::status_menu::set_available(cx, lose_status_area);
        });
        cx.run_until_parked();
        cx.update(|cx| {
            original
                .update(cx, |_, window, _| window.remove_window())
                .unwrap()
        });
        cx.run_until_parked();
        if lose_status_area {
            assert!(!cx.has_pending_prompt());
            cx.update(|cx| crate::status_menu::set_available(cx, false));
            cx.run_until_parked();
        }
        if asks_alone {
            assert_eq!(quit.windowless_prompts().len(), 1);
            assert!(cx.update(|cx| cx.windows().is_empty()));
            quit.answer_windowless(Some(QuitAnswer::Cancel));
        } else {
            assert!(cx.has_pending_prompt());
            cx.update(|cx| {
                assert!(
                    workspace_windows(cx).is_empty(),
                    "displaying the warning creates no Workspace Window"
                );
                assert_eq!(cx.windows().len(), 1);
                assert!(cx.windows()[0].downcast::<QuitPromptHost>().is_some());
            });
            assert_eq!(quit.confirmations(), 0);
            cx.simulate_prompt_answer("Cancel");
        }
        cx.run_until_parked();
        assert!(
            !cx.has_pending_prompt() && quit.windowless_prompts().is_empty(),
            "Cancel must not start another quit"
        );
        cx.update(|cx| {
            let restored = workspace_windows(cx);
            assert_eq!(
                restored.len(),
                1,
                "Cancel restores reachable presentation without a status item"
            );
            assert_eq!(
                cx.windows().len(),
                1,
                "the temporary warning host closes after restoration"
            );
            assert_ne!(restored[0], original);
            assert!(
                restored[0]
                    .update(cx, |_, window, _| window.is_window_active())
                    .unwrap()
            );
        });
        assert_eq!(quit.requests(), 1);
        assert_eq!(quit.confirmations(), 0);
    }

    #[gpui::test]
    fn application_and_dock_quit_close_core_windows_without_a_dialog(
        cx: &mut gpui::TestAppContext,
    ) {
        let quit = Rc::new(
            crate::platform::application_quit::testing::RecordingApplicationQuitAdapter::default(),
        );
        let host = {
            let mut wiring = parts(Rc::default(), Rc::default());
            wiring.adapters.application_quit = quit.clone();
            HostComposition::new(wiring).unwrap()
        };
        start_application(cx, &host);
        cx.run_until_parked();
        cx.update(|cx| crate::status_menu::set_available(cx, true));
        for dock in [false, true] {
            if dock {
                open_workspace_window(cx, &host);
                cx.run_until_parked();
                quit.simulate_native_request(ApplicationQuitRequest::Dismissal);
            } else {
                cx.update(|cx| cx.dispatch_action(&DismissApplication));
            }
            cx.run_until_parked();
            assert!(!cx.has_pending_prompt());
            assert!(cx.update(|cx| cx.windows().is_empty()));
            assert_eq!(quit.confirmations(), 0);
        }
    }

    /// The updater's quit request after an approved Relaunch is that relaunch. It closes no
    /// window, asks nothing and confirms the quit once, whether it arrives as the Quit Apple Event
    /// Sparkle sends, as the exit request a self-updating archive makes, or as Command-Q. Once the
    /// relaunch fails, the same requests follow ADR 0049 again.
    #[gpui::test]
    fn an_approved_relaunch_quits_once_without_dismissal_or_warning(cx: &mut gpui::TestAppContext) {
        let (updates, quit, service) = relaunch_fixture(cx);
        service.update(cx, |updates, cx| updates.relaunch(cx));
        assert_eq!(updates.installations.get(), 1);

        assert_eq!(
            quit.simulate_native_request(ApplicationQuitRequest::Dismissal),
            ApplicationQuitDecision::Cancel
        );
        cx.update(|cx| quit.request_quit(cx));
        cx.update(|cx| cx.dispatch_action(&DismissApplication));
        cx.run_until_parked();
        assert!(!cx.has_pending_prompt());
        assert_eq!(cx.update(|cx| workspace_windows(cx).len()), 1);
        assert_eq!(quit.confirmations(), 1);

        updates.emit(crate::updates::UpdateEvent::Failed(
            crate::updates::UpdateError::Installation,
        ));
        cx.run_until_parked();
        quit.simulate_native_request(ApplicationQuitRequest::Dismissal);
        cx.run_until_parked();
        assert!(!cx.has_pending_prompt());
        assert!(cx.update(|cx| cx.windows().is_empty()));
        assert_eq!(quit.confirmations(), 1);
    }

    /// A relaunch that has not quit SpaceTerm after 30 seconds fails. With every window closed,
    /// SpaceTerm opens no window and no alert, because only a refused click alerts unasked: the
    /// SpaceTerm row reads "Couldn't relaunch", and its Try Again quits through the relaunch with
    /// no quit warning.
    #[gpui::test]
    fn a_failed_relaunch_waits_in_the_row_and_try_again_quits(cx: &mut gpui::TestAppContext) {
        let (_, quit, service) = relaunch_fixture(cx);
        cx.update(|cx| cx.dispatch_action(&DismissApplication));
        cx.run_until_parked();
        assert!(cx.update(|cx| cx.windows().is_empty()));
        service.update(cx, |updates, cx| updates.relaunch(cx));
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(30));
        cx.run_until_parked();

        assert!(cx.update(|cx| cx.windows().is_empty()), "no window opens");
        assert!(!cx.has_pending_prompt());
        assert_eq!(
            quit.confirmations(),
            1,
            "the relaunch confirmed its quit, and SpaceTerm kept running"
        );
        let row = cx.update(|cx| crate::updates::state::current(cx).app_row());
        assert_eq!(
            row.status.as_deref(),
            Some(crate::updates::copy::rows::RELAUNCH_FAILED)
        );
        let action = row.action.expect("the failed relaunch offers Try Again");
        assert_eq!(action.label.as_ref(), "Try Again");
        cx.update(|cx| {
            crate::ui::updates::commands::perform(
                action.command,
                crate::ui::updates::commands::Presenter::Front,
                cx,
            );
        });
        cx.run_until_parked();
        assert!(!cx.has_pending_prompt());
        assert_eq!(quit.confirmations(), 2);
    }

    /// On macOS the updater asks to quit only once SpaceTerm has saved Settings and released the
    /// relaunch. SpaceTerm quits once on that request and on no earlier one.
    #[gpui::test]
    fn a_released_relaunch_quits_on_the_updater_request(cx: &mut gpui::TestAppContext) {
        let (updates, quit, service) = relaunch_fixture(cx);
        updates.releases_itself.set(true);
        service.update(cx, |updates, cx| updates.relaunch(cx));
        cx.run_until_parked();
        assert_eq!(updates.releases.get(), 1, "Settings saved, then released");
        assert_eq!(
            quit.confirmations(),
            0,
            "the updater asks to quit by itself"
        );

        assert_eq!(
            quit.simulate_native_request(ApplicationQuitRequest::Dismissal),
            ApplicationQuitDecision::Cancel
        );
        cx.run_until_parked();
        assert_eq!(quit.confirmations(), 1);
        quit.simulate_native_request(ApplicationQuitRequest::Dismissal);
        cx.update(|cx| quit.request_quit(cx));
        cx.run_until_parked();
        assert_eq!(quit.confirmations(), 1, "the relaunch quits once");
        assert!(!cx.has_pending_prompt());
        assert_eq!(cx.update(|cx| workspace_windows(cx).len()), 1);
    }

    /// Once the updater holds the relaunch, SpaceTerm can't take it back: any quit relaunches.
    /// A relaunch that then runs out of time reports the failure, and the updater's late quit
    /// request or the person's next quit still quits once for that relaunch, never through the
    /// dismissal or the quit warning.
    #[gpui::test]
    fn a_released_relaunch_that_times_out_still_quits_as_the_relaunch(
        cx: &mut gpui::TestAppContext,
    ) {
        let (updates, quit, service) = relaunch_fixture(cx);
        updates.releases_itself.set(true);
        service.update(cx, |updates, cx| updates.relaunch(cx));
        cx.run_until_parked();
        assert_eq!(updates.releases.get(), 1);
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(30));
        cx.run_until_parked();
        assert_eq!(
            service.read_with(cx, |updates, _| updates.state().clone()),
            crate::updates::UpdateState::Failed {
                error: crate::updates::UpdateError::Relaunch
            }
        );

        assert_eq!(
            quit.simulate_native_request(ApplicationQuitRequest::Dismissal),
            ApplicationQuitDecision::Cancel
        );
        cx.run_until_parked();
        assert_eq!(
            quit.confirmations(),
            1,
            "the late request quits for the relaunch"
        );
        assert!(!cx.has_pending_prompt());
        assert_eq!(cx.update(|cx| workspace_windows(cx).len()), 1);
    }

    /// A termination signal that arrives during an approved relaunch must still end the process.
    /// When the relaunch's Settings save fails, the relaunch fails and SpaceTerm quits anyway,
    /// once, with no warning.
    #[gpui::test]
    fn a_termination_signal_during_a_relaunch_save_quits_when_the_save_fails(
        cx: &mut gpui::TestAppContext,
    ) {
        let storage = Arc::new(crate::settings::storage::testing::MemoryStorage::default());
        let (_, quit, service) = relaunch_fixture_storing_in(storage.clone(), cx);
        cx.update(|cx| cx.dispatch_action(&crate::ui::settings_window::OpenSettings));
        cx.run_until_parked();
        let settings_window = cx.update(|cx| {
            cx.windows()
                .into_iter()
                .find_map(|window| window.downcast::<crate::ui::settings_window::SettingsWindow>())
                .expect("Settings window")
        });
        let mut settings_cx = gpui::VisualTestContext::from_window(settings_window.into(), cx);
        click("settings-density-comfortable", &mut settings_cx);
        storage.fail_writes(Some(crate::settings::storage::StorageError::Unavailable));

        // Two signals arrive after Relaunch began its Settings save and before it finishes.
        let signalled = Rc::clone(&quit);
        cx.update(|cx| {
            service.update(cx, |updates, cx| updates.relaunch(cx));
            cx.defer(move |cx| {
                cx.defer(move |cx| {
                    for _ in 0..2 {
                        signalled.simulate_request(ApplicationQuitRequest::Terminate, cx);
                    }
                });
            });
        });
        cx.run_until_parked();
        assert_eq!(
            service.read_with(cx, |updates, _| updates.state().clone()),
            crate::updates::UpdateState::Failed {
                error: crate::updates::UpdateError::SettingsUnsaved
            }
        );
        let name = crate::application_identity::ApplicationIdentity::current().display_name();
        assert_ne!(
            cx.pending_prompt().map(|(title, _)| title),
            Some(format!("Quit {name}?")),
            "the signal asks nothing"
        );
        assert_eq!(quit.confirmations(), 1, "the signal still ends the process");
    }

    /// The quit warning during This Mac's Core update claims no Terminal Session keeps running:
    /// the update just ended them.
    #[test]
    fn the_quit_warning_during_this_macs_core_update_names_the_update() {
        let name = crate::application_identity::ApplicationIdentity::current().display_name();
        let updating = LocalRestart {
            machine: "This Mac".into(),
            to: Some("0.12.0".to_owned()),
        };
        let prompt = quit_prompt(Some(StatusAreaName::MenuBar), None, Some(&updating));
        assert_eq!(
            prompt.detail,
            format!(
                "{name} leaves the menu bar. SpaceTerm Core on This Mac is updating to 0.12.0 and keeps running after {name} quits."
            )
        );
        assert_eq!(prompt.buttons, QuitButtons::Quit);
        let restarting = LocalRestart {
            machine: "This Mac".into(),
            to: None,
        };
        assert_eq!(
            quit_prompt(None, None, Some(&restarting)).detail,
            format!(
                "SpaceTerm Core on This Mac is restarting and keeps running after {name} quits."
            )
        );
    }

    /// A windowed client with its status item and a downloaded update ready to install.
    fn relaunch_fixture(
        cx: &mut gpui::TestAppContext,
    ) -> (
        Rc<crate::updates::testing::RecordingAdapter>,
        Rc<crate::platform::application_quit::testing::RecordingApplicationQuitAdapter>,
        gpui::Entity<crate::updates::ApplicationUpdates>,
    ) {
        relaunch_fixture_storing_in(Arc::default(), cx)
    }

    /// [`relaunch_fixture`] with Settings kept in `storage`.
    fn relaunch_fixture_storing_in(
        storage: Arc<crate::settings::storage::testing::MemoryStorage>,
        cx: &mut gpui::TestAppContext,
    ) -> (
        Rc<crate::updates::testing::RecordingAdapter>,
        Rc<crate::platform::application_quit::testing::RecordingApplicationQuitAdapter>,
        gpui::Entity<crate::updates::ApplicationUpdates>,
    ) {
        let updates = Rc::new(crate::updates::testing::RecordingAdapter::available());
        let quit = Rc::new(
            crate::platform::application_quit::testing::RecordingApplicationQuitAdapter::default(),
        );
        let mut host = Rc::new(host_with_storage(storage));
        let adapters = &mut Rc::get_mut(&mut host).unwrap().adapters;
        adapters.updates = updates.clone();
        adapters.application_quit = quit.clone();
        adapters.local_core = crate::ui::launch_testing::unanswered();
        start_application(cx, &host);
        cx.update(|cx| {
            install_headless_window_actions(cx, Rc::clone(&host));
            crate::status_menu::set_available(cx, true);
        });
        let service = cx.update(|cx| cx.global::<crate::updates::UpdateService>().0.clone());
        service.update(cx, |updates, cx| updates.check(false, cx));
        updates.emit(crate::updates::UpdateEvent::Available("0.1.1".into()));
        updates.emit(crate::updates::UpdateEvent::Ready);
        cx.run_until_parked();
        (updates, quit, service)
    }

    /// Answers each launch question from a script and records what it was asked. `before`
    /// runs before each answer, as the person fixing storage before Try Again does.
    struct ScriptedLaunchAlerts {
        asked: RefCell<Vec<&'static str>>,
        answers: RefCell<std::collections::VecDeque<crate::ui::data_reset::LaunchChoice>>,
        before: Box<dyn Fn()>,
    }

    impl crate::ui::data_reset::LaunchAlerts for ScriptedLaunchAlerts {
        fn ask(
            &self,
            prompt: crate::ui::data_reset::LaunchPrompt,
            _: &mut App,
        ) -> gpui::Task<crate::ui::data_reset::LaunchChoice> {
            self.asked.borrow_mut().push(prompt.title);
            (self.before)();
            gpui::Task::ready(
                self.answers
                    .borrow_mut()
                    .pop_front()
                    .unwrap_or(crate::ui::data_reset::LaunchChoice::Quit),
            )
        }
    }

    /// A desktop state root in a scratch directory, and every file under it with its bytes.
    struct LaunchRoot(std::path::PathBuf);

    impl LaunchRoot {
        fn new(name: &str) -> Self {
            Self(spaceterm_core::migration::fixtures::scratch(name))
        }
        fn store(&self) -> Arc<spaceterm_core::migration::DirectoryStore> {
            Arc::new(crate::migration::state_store(
                self.0.join("data"),
                self.0.join("state"),
                self.0.join("core"),
            ))
        }
        fn write(&self, path: &str, bytes: &[u8]) {
            use spaceterm_core::migration::{Area, Store};
            self.store().write(Area::Root, path, bytes).unwrap();
        }
        fn files(&self) -> std::collections::BTreeMap<std::path::PathBuf, Vec<u8>> {
            let mut found = std::collections::BTreeMap::new();
            let mut pending = vec![self.0.clone()];
            while let Some(directory) = pending.pop() {
                for entry in std::fs::read_dir(&directory).unwrap() {
                    let path = entry.unwrap().path();
                    if path.is_dir() {
                        pending.push(path);
                    } else {
                        found.insert(path.clone(), std::fs::read(&path).unwrap());
                    }
                }
            }
            found
        }
    }

    impl Drop for LaunchRoot {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Runs the launch check of `root` with `alerts` and returns how often it opened the
    /// Workspaces.
    fn launch_with(
        cx: &mut gpui::TestAppContext,
        root: &LaunchRoot,
        alerts: Rc<ScriptedLaunchAlerts>,
    ) -> usize {
        let launched = Rc::new(std::cell::Cell::new(0));
        let counted = Rc::clone(&launched);
        let gate = Rc::new(LaunchGate {
            store: Some(root.store()),
            identity: "spaceterm-development",
            alerts,
            viewer: None,
            floor: Some("1.1.0"),
        });
        cx.update(|cx| {
            open_after_data_check(gate, Rc::new(move |_| counted.set(counted.get() + 1)), cx);
        });
        cx.run_until_parked();
        launched.get()
    }

    fn scripted(
        answers: &[crate::ui::data_reset::LaunchChoice],
        before: impl Fn() + 'static,
    ) -> Rc<ScriptedLaunchAlerts> {
        Rc::new(ScriptedLaunchAlerts {
            asked: RefCell::default(),
            answers: RefCell::new(answers.iter().copied().collect()),
            before: Box::new(before),
        })
    }

    #[gpui::test]
    fn a_launch_question_quit_opens_nothing_and_changes_no_file(cx: &mut gpui::TestAppContext) {
        use crate::ui::data_reset::LaunchChoice;
        for (marker, title) in [
            ("99", "Saved Data From a Newer SpaceTerm"),
            ("0", "SpaceTerm Can\u{2019}t Read Some Saved Data"),
        ] {
            let root = LaunchRoot::new("launch-quit");
            root.write(
                "generation.json",
                format!("{{\"generation\":{marker}}}").as_bytes(),
            );
            root.write(
                "core/desktop/client.json",
                br#"{"format":"account-local-1"}"#,
            );
            root.write("core/desktop/view.json", br#"{"old":true}"#);
            let before = root.files();
            let alerts = scripted(&[LaunchChoice::Quit], || {});
            assert_eq!(launch_with(cx, &root, Rc::clone(&alerts)), 0);
            assert_eq!(*alerts.asked.borrow(), [title]);
            assert_eq!(root.files(), before, "Quit leaves the root unchanged");
        }
    }

    /// A view that only hosts modals, as any SpaceTerm window can.
    struct ModalHost;

    impl gpui::Render for ModalHost {
        fn render(
            &mut self,
            _: &mut Window,
            _: &mut gpui::Context<Self>,
        ) -> impl gpui::IntoElement {
            use gpui::Styled as _;
            spaceterm_ui::ModalLayer::new(gpui::div().size_full())
        }
    }

    #[gpui::test]
    fn a_launch_question_uses_the_native_dialog_only_while_no_window_exists(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::ui::data_reset::LaunchChoice;
        let root = LaunchRoot::new("launch-native");
        root.write("generation.json", br#"{"generation":99}"#);
        let alerts = scripted(&[LaunchChoice::Quit], || {});
        assert_eq!(launch_with(cx, &root, Rc::clone(&alerts)), 0);
        assert_eq!(
            alerts.asked.borrow().len(),
            1,
            "no window: the native dialog asks"
        );

        cx.update(crate::ui::init).unwrap();
        let window = cx.add_window(|_, _| ModalHost);
        let alerts = scripted(&[LaunchChoice::Quit], || {});
        assert_eq!(launch_with(cx, &root, Rc::clone(&alerts)), 0);
        assert!(
            alerts.asked.borrow().is_empty(),
            "a SpaceTerm window: the native dialog never asks"
        );
        assert!(
            window
                .update(cx, |_, window, cx| spaceterm_ui::window_modal_is_open(
                    window, cx
                ))
                .unwrap(),
            "SpaceTerm's own alert asks on that window"
        );
    }

    #[gpui::test]
    fn a_confirmed_reset_and_a_successful_try_again_open_the_workspaces(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::ui::data_reset::LaunchChoice;
        let root = LaunchRoot::new("launch-reset");
        root.write("generation.json", br#"{"generation":0}"#);
        root.write(
            "core/desktop/client.json",
            br#"{"format":"account-local-1"}"#,
        );
        let alerts = scripted(&[LaunchChoice::Reset], || {});
        assert_eq!(launch_with(cx, &root, Rc::clone(&alerts)), 1);
        assert_eq!(alerts.asked.borrow().len(), 1);
        assert!(
            root.0
                .join("data/reset/gen-0/core/desktop/client.json")
                .exists()
        );

        // A file where the data directory belongs is storage the root can't open. Try Again
        // finds the private directory that replaced it.
        let root = LaunchRoot::new("launch-unavailable");
        spaceterm_core::Directory::open(&root.0, true).unwrap();
        let data = root.0.join("data");
        std::fs::write(&data, b"").unwrap();
        let alerts = scripted(&[LaunchChoice::TryAgain], move || {
            std::fs::remove_file(&data).unwrap();
            spaceterm_core::Directory::open(&data, true).unwrap();
        });
        assert_eq!(launch_with(cx, &root, Rc::clone(&alerts)), 1);
        assert_eq!(
            *alerts.asked.borrow(),
            ["SpaceTerm Can\u{2019}t Reach Its Saved Data"]
        );
    }

    /// ADR 0049: with the status item showing, Quit from the app menu with no window open leaves
    /// SpaceTerm in the menu bar. The launch window's own Quit no longer answers once admitted.
    #[gpui::test]
    fn app_menu_quit_with_no_window_keeps_spaceterm_in_the_menu_bar(cx: &mut gpui::TestAppContext) {
        let quit = Rc::new(
            crate::platform::application_quit::testing::RecordingApplicationQuitAdapter::default(),
        );
        let menu = Rc::new(
            crate::platform::application_menu::testing::RecordingApplicationMenuAdapter::default(),
        );
        let host = {
            let mut wiring = parts(Rc::default(), Rc::default());
            wiring.adapters.application_quit = quit.clone();
            wiring.adapters.application_menu = Rc::clone(&menu) as Rc<dyn ApplicationMenuAdapter>;
            HostComposition::new(wiring).unwrap()
        };
        start_application(cx, &host);
        cx.run_until_parked();
        cx.update(|cx| crate::status_menu::set_available(cx, true));
        cx.update(|cx| cx.dispatch_action(&DismissApplication));
        cx.run_until_parked();
        assert!(cx.update(|cx| cx.windows().is_empty()));
        // With no window, GPUI's global dispatch reaches every listener of an action. The test
        // platform's quit does nothing, so About, which the launch menu also answers, shows
        // whether the launch window's handlers still act.
        cx.update(|cx| {
            cx.dispatch_action(&DismissApplication);
            cx.dispatch_action(&ShowAboutApplication);
        });
        cx.run_until_parked();
        assert!(cx.update(|cx| cx.windows().is_empty()));
        assert_eq!(quit.confirmations(), 0, "SpaceTerm stays in the menu bar");
        assert_eq!(
            menu.commands(),
            [crate::platform::application_menu::ApplicationMenuCommand::ShowAbout],
            "only the full menu answers once launch admitted the data"
        );
        assert!(!cx.update(|cx| cx.has_global::<LaunchMenu>()));
    }

    #[gpui::test]
    fn window_dispatched_quit_asks_before_quitting(cx: &mut gpui::TestAppContext) {
        let quit = Rc::new(
            crate::platform::application_quit::testing::RecordingApplicationQuitAdapter::default(),
        );
        let mut host = host_with_settings();
        Rc::get_mut(&mut host).unwrap().adapters.application_quit = quit.clone();
        Rc::get_mut(&mut host).unwrap().adapters.local_core =
            crate::ui::launch_testing::unanswered();
        let workspace = start_application(cx, &host);

        cx.update(|cx| {
            workspace
                .update(cx, |_, window, cx| {
                    window.dispatch_action(Box::new(QuitApplication), cx);
                })
                .unwrap();
        });
        cx.run_until_parked();
        assert!(
            cx.has_pending_prompt(),
            "a quit the Workspace Window dispatches asks first"
        );
        assert_eq!(quit.confirmations(), 0);
        cx.simulate_prompt_answer("Cancel");
        cx.run_until_parked();
        assert!(cx.update(|cx| workspace.read(cx).is_ok()));
        assert_eq!(quit.confirmations(), 0);
    }

    #[gpui::test]
    fn a_settings_only_window_leaves_application_quit_unblocked(cx: &mut gpui::TestAppContext) {
        let quit = Rc::new(
            crate::platform::application_quit::testing::RecordingApplicationQuitAdapter::default(),
        );
        let mut host = host_with_settings();
        Rc::get_mut(&mut host).unwrap().adapters.application_quit = quit.clone();
        Rc::get_mut(&mut host).unwrap().adapters.local_core =
            crate::ui::launch_testing::unanswered();
        let workspace = start_application(cx, &host);
        cx.update(|cx| cx.dispatch_action(&crate::ui::settings_window::OpenSettings));
        cx.run_until_parked();
        cx.update(|cx| cx.dispatch_action(&QuitApplication));
        cx.run_until_parked();
        assert!(cx.has_pending_prompt());
        cx.simulate_prompt_answer("Cancel");
        cx.run_until_parked();
        assert_eq!(quit.confirmations(), 0);

        cx.update(|cx| {
            workspace
                .update(cx, |_, window, _| window.remove_window())
                .unwrap();
        });
        cx.run_until_parked();

        // A Settings-only client still confirms exit, then saves Settings and finishes.
        assert_eq!(cx.update(|cx| cx.windows().len()), 1);
        // TestAppContext does not deliver another App action with only Settings open. The native
        // adapter invokes the same installed quit coordinator and records its deferred decision.
        assert_eq!(
            quit.simulate_native_request(ApplicationQuitRequest::Exit),
            ApplicationQuitDecision::Cancel
        );
        cx.run_until_parked();
        assert!(cx.has_pending_prompt());
        cx.simulate_prompt_answer("Quit");
        cx.run_until_parked();
        assert!(!cx.has_pending_prompt());
        assert_eq!(quit.requests(), 2);
        assert_eq!(quit.confirmations(), 1);
    }

    #[gpui::test]
    fn cancelling_quit_keeps_the_ready_update_available(cx: &mut gpui::TestAppContext) {
        let adapter = Rc::new(crate::updates::testing::RecordingAdapter::available());
        let mut host = host_with_settings();
        Rc::get_mut(&mut host).unwrap().adapters.updates = adapter.clone();
        Rc::get_mut(&mut host).unwrap().adapters.local_core =
            crate::ui::launch_testing::unanswered();
        let _workspace = start_application(cx, &host);
        let service = cx.update(|cx| cx.global::<crate::updates::UpdateService>().0.clone());
        service.update(cx, |updates, cx| updates.check(false, cx));
        adapter.emit(crate::updates::UpdateEvent::Available("0.1.1".into()));
        adapter.emit(crate::updates::UpdateEvent::Ready);
        cx.run_until_parked();
        cx.update(|cx| cx.dispatch_action(&QuitApplication));
        cx.run_until_parked();
        assert!(cx.has_pending_prompt());
        cx.simulate_prompt_answer("Cancel");
        cx.run_until_parked();
        assert_eq!(adapter.deferred_installs.get(), 0);
        assert_eq!(adapter.cancellations.get(), 0);
        assert!(service.read_with(cx, |updates, _| matches!(
            updates.state(),
            crate::updates::UpdateState::Ready { .. }
        )));
    }

    #[gpui::test]
    fn application_quit_suppresses_repeated_requests_while_settings_are_saving(
        cx: &mut gpui::TestAppContext,
    ) {
        let adapter: Rc<dyn ApplicationQuitAdapter> = Rc::new(
            crate::platform::application_quit::testing::RecordingApplicationQuitAdapter::default(),
        );
        let coordinator = Rc::new(ApplicationQuitCoordinator {
            adapter: Rc::downgrade(&adapter),
            state: RefCell::new(ApplicationQuitCoordinatorState::WaitingForSettings),
            status_area: StatusAreaName::MenuBar,
            relaunch: RefCell::default(),
            sessions: None,
        });

        let decision = cx.update(|cx| coordinator.request(ApplicationQuitRequest::Dismissal, cx));

        assert_eq!(decision, ApplicationQuitDecision::Cancel);
        assert!(!cx.has_pending_prompt());
    }

    #[gpui::test]
    fn application_quit_returns_to_idle_after_settings_save_failure(cx: &mut gpui::TestAppContext) {
        let adapter: Rc<dyn ApplicationQuitAdapter> = Rc::new(
            crate::platform::application_quit::testing::RecordingApplicationQuitAdapter::default(),
        );
        let coordinator = Rc::new(ApplicationQuitCoordinator {
            adapter: Rc::downgrade(&adapter),
            state: RefCell::new(ApplicationQuitCoordinatorState::WaitingForSettings),
            status_area: StatusAreaName::MenuBar,
            relaunch: RefCell::default(),
            sessions: None,
        });

        cx.update(|cx| {
            coordinator.complete_after_settings_save(None, ApplicationQuitSaveOutcome::Failed, cx);
        });

        assert_eq!(
            *coordinator.state.borrow(),
            ApplicationQuitCoordinatorState::Idle
        );
    }

    #[cfg(all(test, target_os = "macos", feature = "native-tests"))]
    mod macos_adapter_tests {
        include!("platform/macos_adapter_tests/traffic_lights.rs");
    }
}
