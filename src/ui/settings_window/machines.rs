//! Account-local server connection and service controls. Construction has no effects.
//! Presenting this section checks the existing server; explicit actions set up or start it.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui::prelude::*;
use gpui::{Context, SharedString, Task, Window};
use spaceterm_ui::{
    Alert, AlertIntent, AlertOutcome, ModalAction, ModalActionEmphasis, ModalActionIntent,
    ModalActionRole, ModalId,
};

use super::SettingsWindow;
use super::core_update::CoreUpdateControl;
use crate::application_identity::ApplicationIdentity;
pub(super) use crate::machine_connection::service::ServiceStartup;
use crate::machine_connection::service::{
    LingerAuthorization, RetainedInstallation, Service, ServiceStatus, control,
};
use crate::machine_connection::{AuthenticatedStatus, CoreError, MachineConnection};
use crate::ui::direct_access::DirectAccessControl;
use crate::ui::sidebar_window::form::CaptionTone;

pub(super) type CoreAnswer<'a, T> =
    std::pin::Pin<Box<dyn std::future::Future<Output = Result<T, CoreError>> + Send + 'a>>;

/// The blocking local server check the section runs on the background executor. The Workspace
/// Window sets up and starts the server; this row only reports how it answers.
pub(super) trait LocalCoreControl: Send + Sync {
    fn worktree_core(&self) -> Option<MachineConnection> {
        None
    }
    /// The server's direct network access, managed with this account's authority.
    fn direct_access(&self) -> Option<Arc<dyn DirectAccessControl>> {
        None
    }
    /// Connects using owning-account authority. Never creates an identity or starts a server.
    fn refresh(&self) -> CoreAnswer<'_, ConnectedCore>;
    fn lifetime(&self) -> CoreLifetime {
        CoreLifetime::Independent
    }
}

/// How long the local server runs relative to the SpaceTerm presenting it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum CoreLifetime {
    /// An installed service runs the server, which keeps running after SpaceTerm quits.
    Independent,
    /// The Development command owns a foreground server that ends, with its Terminal Sessions,
    /// when the run ends.
    DevelopmentRun,
}

/// The foreground server a source Development run owns. No service runs it and no update
/// replaces it, so it is offered without either.
pub(super) struct DevelopmentRunCore(pub(super) Arc<dyn LocalCoreControl>);

impl LocalCoreControl for DevelopmentRunCore {
    fn worktree_core(&self) -> Option<MachineConnection> {
        self.0.worktree_core()
    }
    fn direct_access(&self) -> Option<Arc<dyn DirectAccessControl>> {
        self.0.direct_access()
    }
    fn refresh(&self) -> CoreAnswer<'_, ConnectedCore> {
        self.0.refresh()
    }
    fn lifetime(&self) -> CoreLifetime {
        CoreLifetime::DevelopmentRun
    }
}

/// The Servers section's description while a Development run owns the local server.
pub(super) const DEVELOPMENT_RUN_DESCRIPTION: &str = "Machines run your Workspaces and their \
                                                       Terminal Sessions. This Development \
                                                       run\u{2019}s SpaceTerm Core ends when the run ends.";

impl LocalCoreControl for MachineConnection {
    fn worktree_core(&self) -> Option<MachineConnection> {
        Some(self.clone())
    }
    fn direct_access(&self) -> Option<Arc<dyn DirectAccessControl>> {
        Some(Arc::new(self.clone()))
    }
    fn refresh(&self) -> CoreAnswer<'_, ConnectedCore> {
        Box::pin(async move { MachineConnection::refresh(self).map(ConnectedCore::from) })
    }
}

/// What the section presents about an authenticated connection.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct ConnectedCore {
    pub(super) protocol_major: u16,
}

impl From<AuthenticatedStatus> for ConnectedCore {
    fn from(status: AuthenticatedStatus) -> Self {
        Self {
            protocol_major: status.work.major,
        }
    }
}

/// The blocking service operations the section runs on the background executor. Each returns the
/// service's status after the operation, so the row never presents a state it assumed.
pub(super) trait CoreServiceControl: Send + Sync {
    /// Reads the service. Never installs, starts, or stops anything.
    fn status(&self) -> CoreAnswer<'_, ServiceStatus>;
    /// Lists the verified server builds kept for this account. Never installs or starts anything.
    fn retained_installations(&self) -> Result<Vec<RetainedInstallation>, CoreError>;
    /// Installs the service from a verified retained server installation, keeping an approved
    /// runtime the service already uses.
    fn install(&self, installation: &Path) -> Result<ServiceStatus, CoreError>;
    fn start(&self) -> CoreAnswer<'_, ServiceStatus>;
    /// Stops a server that no Stop preview covers, and keeps it stopped until an explicit Start,
    /// only where that ends no Terminal Session: it finishes the native cleanup of a published
    /// Stop, or stops a service whose server does not run, checked under the service lock. A
    /// running server refuses with [`CoreError::Changed`]; it stops through its own preview.
    fn stop(&self) -> Result<ServiceStatus, CoreError>;
    /// Stops and removes the service. Workspaces and installations are kept.
    fn uninstall(&self) -> Result<ServiceStatus, CoreError>;
    /// When the service starts the server.
    fn startup(&self) -> ServiceStartup;
    /// Whether the account's services keep running after logout on a system that needs linger.
    /// Other systems return None.
    /// Reads the current policy without requesting authorization.
    fn linger(&self) -> Result<Option<bool>, CoreError>;
    /// Asks the operating system to let this account's services run at boot and after logout.
    /// Runs only from the person's confirmed authorization step. A cancelled or refused
    /// authorization returns an error and changes nothing.
    fn authorize_startup(&self) -> Result<(), CoreError>;
    /// Changes only whether the server starts on its own at login or boot. A deliberate Stop
    /// stays in force. Enabling it at boot may need [`Self::authorize_startup`] first.
    fn set_automatic_start(&self, enabled: bool) -> Result<ServiceStatus, CoreError>;
    /// Whether macOS keeps the service from running because its background item is off in Login
    /// Items. Reads only: it changes nothing. Every start refuses with
    /// [`CoreError::LoginItemOff`] meanwhile.
    fn background_item_off(&self) -> bool;
    /// Opens System Settings at Login Items, where the person turns SpaceTerm Core on. Call it
    /// on the event thread, so macOS brings System Settings forward.
    fn open_login_items(&self);
}

impl CoreServiceControl for Service {
    fn status(&self) -> CoreAnswer<'_, ServiceStatus> {
        Box::pin(async move { Service::status(self) })
    }

    fn retained_installations(&self) -> Result<Vec<RetainedInstallation>, CoreError> {
        Service::retained_installations(self)
    }

    fn install(&self, installation: &Path) -> Result<ServiceStatus, CoreError> {
        Service::install(self, installation)
    }

    fn start(&self) -> CoreAnswer<'_, ServiceStatus> {
        Box::pin(async move { Service::start(self) })
    }

    fn stop(&self) -> Result<ServiceStatus, CoreError> {
        Service::stop_offline(self)
    }

    fn uninstall(&self) -> Result<ServiceStatus, CoreError> {
        Service::uninstall(self)
    }

    fn startup(&self) -> ServiceStartup {
        Service::startup(self)
    }

    fn linger(&self) -> Result<Option<bool>, CoreError> {
        Service::linger(self)
    }

    fn authorize_startup(&self) -> Result<(), CoreError> {
        // The desktop asks through pkexec for the one fixed loginctl command, for this account
        // only. No SpaceTerm code runs as root.
        Service::enable_linger(self, LingerAuthorization::Desktop)
    }

    fn set_automatic_start(&self, enabled: bool) -> Result<ServiceStatus, CoreError> {
        Service::set_automatic_start(self, enabled)
    }

    fn background_item_off(&self) -> bool {
        Service::login_item_off(self)
    }

    fn open_login_items(&self) {
        crate::local_startup::open_login_items();
    }
}

/// The local server a Settings window presents, and the service that runs it where the platform
/// has one.
#[derive(Clone)]
pub(super) struct OfferedMachine {
    pub(super) connection: Result<Arc<dyn LocalCoreControl>, CoreError>,
    /// `None` omits the service row, which keeps the connection row's own Set Up and Start.
    pub(super) service: Option<Result<Arc<dyn CoreServiceControl>, CoreError>>,
    /// The server version and its update journey. `None` omits the version row.
    pub(super) update: Option<Arc<dyn CoreUpdateControl>>,
    /// This computer's command for the server's identity. `None` omits its row.
    pub(super) command_line_tool: Option<Arc<crate::command_line_tool::CommandLineTool>>,
    /// Uninstall SpaceTerm, offered only by an installed app. `None` omits its row.
    pub(super) removal: Option<Arc<dyn super::uninstall::SpaceTermRemoval>>,
}

/// The local server a Settings window presents. Every build offers one. `None` hides the Servers
/// section.
pub(super) type OfferedLocalMachine = Option<OfferedMachine>;

/// Resolves the running build's local server and its service. Resolution reads paths only: it
/// sets up, installs, starts, and connects to nothing.
pub(super) fn offered_local_machine(
    command_line_tool: Option<Arc<crate::command_line_tool::CommandLineTool>>,
) -> OfferedLocalMachine {
    let identity = ApplicationIdentity::current().directory_name();
    if crate::local_startup::owned_foreground() {
        return Some(OfferedMachine {
            connection: MachineConnection::for_identity(identity).map(|core| {
                Arc::new(DevelopmentRunCore(Arc::new(core))) as Arc<dyn LocalCoreControl>
            }),
            service: None,
            update: None,
            command_line_tool,
            removal: None,
        });
    }
    let resolved = Service::for_identity(identity);
    let removal = resolved.as_ref().ok().and_then(super::uninstall::installed);
    // Only a resolved service can report or replace its approved build.
    let update = resolved
        .as_ref()
        .ok()
        .map(|service| Arc::new(service.clone()) as Arc<dyn CoreUpdateControl>);
    let service = match resolved {
        // A platform without a service layer keeps the connection row's own workflow.
        Err(CoreError::Unsupported) => None,
        resolved => Some(resolved.map(|service| Arc::new(service) as Arc<dyn CoreServiceControl>)),
    };
    Some(OfferedMachine {
        connection: MachineConnection::for_identity(identity)
            .map(|core| Arc::new(core) as Arc<dyn LocalCoreControl>),
        service,
        update,
        command_line_tool,
        removal,
    })
}

/// What SpaceTerm last learned about the local server.
#[derive(Clone, Copy, Debug)]
pub(super) enum LocalCoreStatus {
    /// Nothing has been asked yet.
    NotChecked,
    /// A check awaits its result.
    Checking,
    Connected(ConnectedCore),
    Failed(CoreError),
}

/// The row's complete presentation, derived from status alone so every state reads one way.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct LocalCorePresentation {
    pub(super) state: &'static str,
    /// Names the state badge, so a test can tell each state apart by geometry.
    pub(super) state_selector: &'static str,
    pub(super) explanation: SharedString,
    pub(super) tone: CaptionTone,
    /// Whether the row offers Check Now.
    pub(super) check: bool,
    /// Whether a check is running. The row shows progress and withholds Check Now meanwhile.
    pub(super) working: bool,
}

/// Owns the offered server, the last status, and the pending operation.
pub(super) struct LocalMachineRow {
    control: Result<Arc<dyn LocalCoreControl>, CoreError>,
    /// The last result. A check keeps it in place until the check answers, so a refresh never
    /// makes a connected server read as disconnected.
    status: LocalCoreStatus,
    /// A check awaits its result.
    checking: bool,
    /// The Core changed after the running check began, so its answer is set aside and the
    /// connection is checked again once it ends.
    check_outdated: bool,
    /// Returns the background result to GPUI. Dropping the window drops it, and a late result then
    /// has nowhere to land.
    _operation: Option<Task<()>>,
}

impl LocalMachineRow {
    pub(super) fn worktree_core(&self) -> Option<MachineConnection> {
        self.control.as_ref().ok()?.worktree_core()
    }
    pub(super) fn direct_access(&self) -> Option<Arc<dyn DirectAccessControl>> {
        self.control.as_ref().ok()?.direct_access()
    }
    pub(super) fn new(control: Result<Arc<dyn LocalCoreControl>, CoreError>) -> Self {
        Self {
            control,
            status: LocalCoreStatus::NotChecked,
            checking: false,
            check_outdated: false,
            _operation: None,
        }
    }

    pub(super) fn lifetime(&self) -> CoreLifetime {
        self.control
            .as_ref()
            .map_or(CoreLifetime::Independent, |control| control.lifetime())
    }

    /// What SpaceTerm last learned about the server. A server that could not be resolved reads as
    /// that failure.
    pub(super) fn current_status(&self) -> LocalCoreStatus {
        match &self.control {
            Err(error) => LocalCoreStatus::Failed(*error),
            Ok(_) => self.status,
        }
    }

    pub(super) fn presentation(&self) -> LocalCorePresentation {
        let status = match &self.control {
            Err(error) => LocalCoreStatus::Failed(*error),
            Ok(_) => self.status,
        };
        let mut presentation = present(status);
        if let (CoreLifetime::DevelopmentRun, LocalCoreStatus::Connected(connection)) =
            (self.lifetime(), status)
        {
            presentation.explanation = format!(
                "Connected to the SpaceTerm Core this Development run owns. It ends with its Terminal \
                 Sessions when the run ends. Protocol version {}.",
                connection.protocol_major
            )
            .into();
        }
        // A server that could not be resolved offers no step: checking again resolves nothing.
        if self.control.is_err() {
            presentation.check = false;
        }
        presentation.working |= self.checking;
        presentation
    }
}

/// The presentation of one status.
pub(super) fn present(status: LocalCoreStatus) -> LocalCorePresentation {
    let guidance =
        |explanation: &'static str| (SharedString::new_static(explanation), CaptionTone::Guidance);
    let (state, state_selector, (explanation, tone), check, working) = match status {
        LocalCoreStatus::NotChecked => (
            "Not checked",
            "settings-local-server-state-not-checked",
            guidance("SpaceTerm checks SpaceTerm Core when you open this section."),
            true,
            false,
        ),
        LocalCoreStatus::Checking => (
            "Checking",
            "settings-local-server-state-working",
            guidance("Connecting to SpaceTerm Core…"),
            true,
            true,
        ),
        LocalCoreStatus::Connected(connection) => (
            "Connected",
            "settings-local-server-state-connected",
            (
                SharedString::from(format!(
                    "Connected to SpaceTerm Core for your account. Protocol version {}.",
                    connection.protocol_major
                )),
                CaptionTone::Guidance,
            ),
            true,
            false,
        ),
        LocalCoreStatus::Failed(error) => {
            let (state, state_selector, check) = failure(error);
            let explanation = match error {
                CoreError::NotSetUp => guidance(
                    "SpaceTerm sets up SpaceTerm Core for your account when its window opens. Only \
                     programs running as your account can connect to it.",
                ),
                CoreError::NotRunning => guidance(
                    "SpaceTerm Core is set up but not running. Start it below, or open a SpaceTerm \
                     window, to connect.",
                ),
                CoreError::AuthenticationRefused | CoreError::IncompatibleState => {
                    (SharedString::from(error.to_string()), CaptionTone::Error)
                }
                // The refusal is scoped to this connection. The server and its Terminal Sessions
                // keep running, and the Server row offers any verified update.
                CoreError::IncompatibleProtocol(_) => (
                    SharedString::new_static(INCOMPATIBLE_PROTOCOL),
                    CaptionTone::Error,
                ),
                CoreError::ActivationUnresolved => guidance(
                    "Choose Check Now to check whether the SpaceTerm Core update finished.",
                ),
                // Another service operation is still running. It is not a fault.
                CoreError::ServiceBusy => guidance(
                    "Another SpaceTerm Core operation is running. Choose Check Now when it finishes.",
                ),
                // A deliberate Stop is a state the person chose, not a fault.
                CoreError::Stopped => guidance(STOPPED_GUIDANCE),
                CoreError::LoginItemOff => guidance(
                    "Turn on SpaceTerm Core in System Settings > General > Login Items & \
                     Extensions.",
                ),
                CoreError::NotInstalled => {
                    guidance("Install the SpaceTerm Core service below to start it.")
                }
                // Only the service's explicit Start can ask for this authorization.
                CoreError::AuthorizationRequired => guidance(
                    "Choose Start SpaceTerm Core. Your computer asks for an administrator password.",
                ),
                _ => (SharedString::from(error.to_string()), CaptionTone::Error),
            };
            (state, state_selector, explanation, check, false)
        }
    };
    LocalCorePresentation {
        state,
        state_selector,
        explanation,
        tone,
        check,
        working,
    }
}

/// The badge, its selector, and whether checking again can tell anything new.
fn failure(error: CoreError) -> (&'static str, &'static str, bool) {
    match error {
        CoreError::NotSetUp => ("Not set up", "settings-local-server-state-not-set-up", true),
        CoreError::NotRunning => (
            "Not running",
            "settings-local-server-state-not-running",
            true,
        ),
        CoreError::StartupFailed => (
            "Not started",
            "settings-local-server-state-startup-failed",
            true,
        ),
        // Only the service's explicit Start or Install reverses these, so checking again says
        // nothing new.
        CoreError::Stopped => ("Stopped", "settings-local-server-state-stopped", false),
        // The person turns it on outside SpaceTerm, so a check can find it on.
        CoreError::LoginItemOff => (
            "Off in Login Items",
            "settings-local-server-state-login-item-off",
            true,
        ),
        CoreError::NotInstalled => (
            "Not installed",
            "settings-local-server-state-not-installed",
            false,
        ),
        // Unreadable or unsafe storage and a refused or incompatible server can change outside
        // SpaceTerm, so the row offers another check.
        CoreError::StorageUnavailable | CoreError::ServiceUnavailable => (
            "Unavailable",
            "settings-local-server-state-unavailable",
            true,
        ),
        // Another service operation outlasted the admission wait. A check waits for it again.
        CoreError::ServiceBusy => ("Busy", "settings-local-server-state-busy", true),
        CoreError::UnsafeStorage => (
            "Unsafe storage",
            "settings-local-server-state-unsafe-storage",
            true,
        ),
        CoreError::AuthenticationRefused => {
            ("Refused", "settings-local-server-state-refused", true)
        }
        CoreError::IncompatibleProtocol(_) => (
            "Incompatible",
            "settings-local-server-state-incompatible",
            true,
        ),
        // Only a fresh SpaceTerm process uses its replaced installation's server package, so
        // checking again from this one says nothing new.
        CoreError::CandidateChanged => (
            "Relaunch SpaceTerm",
            "settings-local-server-state-candidate-changed",
            false,
        ),
        CoreError::IncompatibleState => (
            "Incompatible state",
            "settings-local-server-state-incompatible-state",
            true,
        ),
        // A reset or a Stepping Stone install happens outside this row.
        CoreError::DataResetRequired => (
            "Needs reset",
            "settings-local-server-state-data-reset-required",
            true,
        ),
        CoreError::Protocol => (
            "Protocol error",
            "settings-local-server-state-protocol-error",
            true,
        ),
        // Terminal Session refusals reach this row only through a check, which another check
        // answers afresh.
        CoreError::Controlled => ("In use", "settings-local-server-state-controlled", true),
        CoreError::SessionUnavailable | CoreError::StaleControl => (
            "Unavailable",
            "settings-local-server-state-session-unavailable",
            true,
        ),
        CoreError::DirectoryUnavailable => (
            "Directory unavailable",
            "settings-local-server-state-directory-unavailable",
            true,
        ),
        CoreError::Unsupported => (
            "Unsupported",
            "settings-local-server-state-unsupported",
            true,
        ),
        CoreError::RuntimeUnavailable => (
            "Runtime unavailable",
            "settings-local-server-state-runtime-unavailable",
            true,
        ),
        // Only another SpaceTerm build includes a server package, so checking again from this
        // one says nothing new.
        CoreError::CandidateMissing => (
            "Not included",
            "settings-local-server-state-candidate-missing",
            false,
        ),
        CoreError::AuthorizationRequired => (
            "Authorization required",
            "settings-local-server-state-authorization-required",
            false,
        ),
        CoreError::CleanupUnresolved => (
            "Cleanup unresolved",
            "settings-local-server-state-cleanup-unresolved",
            true,
        ),
        // Processes that left their Terminal Sessions kept a Restart or Uninstall from
        // stopping anything. A check reads whether the person ended them.
        CoreError::EscapedProcesses => (
            "Processes remain",
            "settings-local-server-state-escaped-processes",
            true,
        ),
        // The server is holding shared edit outcomes for clients that have not acknowledged
        // them. Another check reports whether they have since.
        CoreError::Capacity => ("At capacity", "settings-local-server-state-capacity", true),
        // Another surface changed the service after a confirmation was prepared. A check reads
        // its current state before the person asks again.
        CoreError::Changed => ("Changed", "settings-local-server-state-changed", true),
        // A direct network refusal reaches this row only through a check, which another check
        // answers afresh.
        CoreError::Direct(_) => ("Refused", "settings-local-server-state-direct", true),
        // An update the person confirmed has not resolved, so the server admits no connection
        // until the update resolves. A check reports whether it has since.
        CoreError::ActivationUnresolved => (
            "Update unfinished",
            "settings-local-server-state-update-unfinished",
            true,
        ),
    }
}

/// Why this client refused a server with no protocol major in common. Neither side's release
/// number says which one is older, so the wording names no side.
pub(crate) const INCOMPATIBLE_PROTOCOL: &str =
    "SpaceTerm and this SpaceTerm Core are incompatible.";

/// The connection row's guidance once the person has stopped the server. A stopped server stays
/// stopped through account login and computer startup alike, until an explicit Start or the
/// person's own launch of SpaceTerm.
const STOPPED_GUIDANCE: &str = "Opening SpaceTerm starts it again.";

pub(super) const SERVICE_CHECK_SELECTOR: &str = "settings-server-service-check";
pub(super) const INSTALL_SELECTOR: &str = "settings-server-service-install";
/// Prefixes each build in Install's menu, followed by its position.
pub(super) const INSTALL_CHOICE_SELECTOR: &str = "settings-server-service-install-choice";
pub(super) const START_SERVICE_SELECTOR: &str = "settings-server-service-start";
pub(super) const OPEN_LOGIN_ITEMS_SELECTOR: &str = "settings-server-service-open-login-items";
pub(super) const STOP_SELECTOR: &str = "settings-server-service-stop";
pub(super) const RESTART_SELECTOR: &str = "settings-server-service-restart";
pub(super) const UNINSTALL_SELECTOR: &str = "settings-server-service-uninstall";
pub(super) const STOP_CONFIRM_SELECTOR: &str = "settings-server-stop-confirm";
pub(super) const STOP_CANCEL_SELECTOR: &str = "settings-server-stop-cancel";
pub(super) const RESTART_CONFIRM_SELECTOR: &str = "settings-server-restart-confirm";
pub(super) const RESTART_CANCEL_SELECTOR: &str = "settings-server-restart-cancel";
pub(super) const UNINSTALL_CONFIRM_SELECTOR: &str = "settings-server-uninstall-confirm";
pub(super) const UNINSTALL_CANCEL_SELECTOR: &str = "settings-server-uninstall-cancel";
pub(super) const AUTHORIZE_INSTALL_SELECTOR: &str = "settings-server-service-authorize-install";
pub(super) const AUTHORIZE_START_SELECTOR: &str = "settings-server-service-authorize-start";
pub(super) const AUTHORIZE_CONFIRM_SELECTOR: &str = "settings-server-authorize-confirm";
pub(super) const AUTHORIZE_CANCEL_SELECTOR: &str = "settings-server-authorize-cancel";

/// The step a person can take from the service row.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ServiceAction {
    /// Reads the service again.
    Check,
    /// Installs and starts the service from a verified server build the person names. With several
    /// builds, the step is a menu of them.
    Install,
    Start,
    Stop,
    Restart,
    Uninstall,
    /// Explains startup authorization, asks the operating system for it, then installs the build
    /// whose installation it refused.
    AuthorizeInstall,
    /// Explains startup authorization, asks the operating system for it, then starts the server.
    AuthorizeStart,
    /// Opens System Settings at Login Items, where the person turns SpaceTerm Core back on. It
    /// changes nothing itself.
    OpenLoginItems,
}

impl ServiceAction {
    /// The button label. Start and Stop use the names the person knows the actions by. Actions
    /// that ask first end in an ellipsis.
    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Check => "Check Now",
            Self::Install => "Install",
            Self::Start => "Start SpaceTerm Core",
            Self::Stop => "Stop SpaceTerm Core\u{2026}",
            Self::Restart => "Restart SpaceTerm Core\u{2026}",
            Self::Uninstall => "Uninstall",
            Self::AuthorizeInstall => "Authorize and Install\u{2026}",
            Self::AuthorizeStart => "Authorize and Start\u{2026}",
            Self::OpenLoginItems => "Open Login Items",
        }
    }

    pub(super) const fn selector(self) -> &'static str {
        match self {
            Self::Check => SERVICE_CHECK_SELECTOR,
            Self::Install => INSTALL_SELECTOR,
            Self::Start => START_SERVICE_SELECTOR,
            Self::Stop => STOP_SELECTOR,
            Self::Restart => RESTART_SELECTOR,
            Self::Uninstall => UNINSTALL_SELECTOR,
            Self::AuthorizeInstall => AUTHORIZE_INSTALL_SELECTOR,
            Self::AuthorizeStart => AUTHORIZE_START_SELECTOR,
            Self::OpenLoginItems => OPEN_LOGIN_ITEMS_SELECTOR,
        }
    }

    /// The element identity of the slot the button occupies. Install, Start, Stop, Check, and the
    /// authorization steps share the leading slot, so keyboard focus stays on it when one replaces
    /// another.
    pub(super) const fn slot(self) -> &'static str {
        match self {
            Self::Check
            | Self::Install
            | Self::Start
            | Self::Stop
            | Self::AuthorizeInstall
            | Self::AuthorizeStart
            | Self::OpenLoginItems => "settings-server-service-primary",
            Self::Restart => "settings-server-service-secondary",
            Self::Uninstall => "settings-server-service-removal",
        }
    }

    /// What the button does beyond its name, for assistive technology. Install names its build
    /// where the row renders it.
    pub(super) const fn consequence(self) -> Option<&'static str> {
        match self {
            Self::Stop => Some("Ends SpaceTerm Core\u{2019}s Terminal Sessions."),
            Self::Restart => Some("Ends SpaceTerm Core\u{2019}s Terminal Sessions."),
            Self::Uninstall => Some("Removes the service."),
            Self::AuthorizeInstall => {
                Some("Requires an administrator password to install and start SpaceTerm Core.")
            }
            Self::AuthorizeStart => {
                Some("Requires an administrator password to start SpaceTerm Core.")
            }
            Self::OpenLoginItems => Some("Opens System Settings."),
            Self::Check | Self::Install | Self::Start => None,
        }
    }

    /// Whether the action changes the service. A check only reads it.
    const fn changes_service(self) -> bool {
        !matches!(self, Self::Check | Self::OpenLoginItems)
    }

    /// The progress badge and caption. Installing keeps a Stop the person chose, so it starts the
    /// server only when `stopped` is false.
    pub(crate) const fn progress(self, stopped: bool) -> (&'static str, &'static str) {
        match self {
            Self::Check => ("Checking", "Reading the service\u{2026}"),
            Self::Install if stopped => (
                "Installing",
                "Installing SpaceTerm Core without starting it\u{2026}",
            ),
            Self::Install => (
                "Installing",
                "Installing and starting SpaceTerm Core\u{2026}",
            ),
            Self::Start => ("Starting", "Starting SpaceTerm Core\u{2026}"),
            Self::Stop => (
                "Stopping",
                "Stopping SpaceTerm Core and ending its Terminal Sessions\u{2026}",
            ),
            Self::Restart => (
                "Restarting",
                "Restarting SpaceTerm Core. Its Terminal Sessions end\u{2026}",
            ),
            Self::Uninstall => ("Uninstalling", "Stopping and removing the service\u{2026}"),
            Self::AuthorizeInstall | Self::AuthorizeStart => (
                "Authorizing",
                "Waiting for administrator authorization\u{2026}",
            ),
            // Opening Login Items runs on the event thread and never waits.
            Self::OpenLoginItems => ("Opening", "Opening Login Items\u{2026}"),
        }
    }
}

/// The Install or Start the service refused until the person authorizes startup at boot. The
/// authorization step retries only this request, and only after the person confirms it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum AuthorizedRequest {
    /// Installs and starts the named verified build.
    Install(PathBuf),
    /// Starts the installed server. A Restart refused after stopping retries as Start.
    Start,
}

impl AuthorizedRequest {
    /// The step it replaces and the authorization step that takes its place.
    const fn steps(&self) -> (ServiceAction, ServiceAction) {
        match self {
            Self::Install(_) => (ServiceAction::Install, ServiceAction::AuthorizeInstall),
            Self::Start => (ServiceAction::Start, ServiceAction::AuthorizeStart),
        }
    }
}

/// A request waiting for startup authorization.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct PendingAuthorization {
    pub(super) request: AuthorizedRequest,
    /// Whether the person already tried and the operating system's prompt was cancelled, refused,
    /// or timed out.
    pub(super) declined: bool,
}

/// The alert that asks before Stop, Restart, or Uninstall, in the wording every control surface
/// shows: it names this build's server and says every client's Terminal Sessions end.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct ServiceConfirmation {
    id: &'static str,
    pub(super) title: &'static str,
    pub(super) message: SharedString,
    pub(super) detail: SharedString,
    pub(super) confirm: &'static str,
    confirm_selector: &'static str,
    cancel_selector: &'static str,
}

impl ServiceConfirmation {
    /// The confirmation for one action, or `None` for an action that needs none. Uninstalling a
    /// server that is not running ends no Terminal Session, and the message says so. The detail
    /// names the platform's startup, since a stopped or uninstalled server misses it.
    pub(super) fn for_action(
        action: ServiceAction,
        running: bool,
        startup: ServiceStartup,
    ) -> Option<Self> {
        let (id, control, confirm_selector, cancel_selector) = match action {
            ServiceAction::Stop => (
                "settings-server-stop",
                control::Action::Stop,
                STOP_CONFIRM_SELECTOR,
                STOP_CANCEL_SELECTOR,
            ),
            ServiceAction::Restart => (
                "settings-server-restart",
                control::Action::Restart,
                RESTART_CONFIRM_SELECTOR,
                RESTART_CANCEL_SELECTOR,
            ),
            ServiceAction::Uninstall => (
                "settings-server-uninstall",
                control::Action::Uninstall,
                UNINSTALL_CONFIRM_SELECTOR,
                UNINSTALL_CANCEL_SELECTOR,
            ),
            ServiceAction::Check
            | ServiceAction::Install
            | ServiceAction::Start
            | ServiceAction::AuthorizeInstall
            | ServiceAction::AuthorizeStart
            | ServiceAction::OpenLoginItems => return None,
        };
        let wording = control::Wording::local(control, running, startup);
        Some(Self {
            id,
            title: wording.title(),
            message: wording.message().into(),
            detail: wording.detail().into(),
            confirm: wording.confirm_label(),
            confirm_selector,
            cancel_selector,
        })
    }
}

/// The alert that explains startup authorization before the operating system asks for an
/// administrator password. Cancel takes initial focus, and cancelling here or in the operating
/// system's prompt changes nothing.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct AuthorizationPrompt {
    pub(crate) title: &'static str,
    pub(crate) message: &'static str,
    pub(crate) detail: &'static str,
    pub(crate) confirm: &'static str,
}

impl AuthorizationPrompt {
    /// The prompt for one waiting request. `build` names the build Install installs.
    pub(crate) fn for_request(request: &AuthorizedRequest, _build: Option<&str>) -> Self {
        let confirm = match request {
            AuthorizedRequest::Install(_) => "Authorize and Install",
            AuthorizedRequest::Start => "Authorize and Start",
        };
        Self {
            title: "Run SpaceTerm Core at Startup?",
            message: "Enter an administrator password so your account\u{2019}s services keep running after you log out.",
            detail: "This applies to every service your account runs and stays on if you uninstall SpaceTerm Core.",
            confirm,
        }
    }
}

/// Where the service stands, read from its status.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ServicePhase {
    NotInstalled,
    Running,
    /// The person stopped it. It stays stopped until an explicit Start.
    Stopped,
    /// Installed and not stopped by the person, yet not running, such as after a crash.
    NotRunning,
    /// Installed and not running because the person turned SpaceTerm Core off in Login Items.
    /// Only they turn it back on, there.
    TurnedOff,
}

impl ServicePhase {
    /// A running process wins over a recorded Stop, since the process is what ends Sessions.
    pub(crate) fn of(status: ServiceStatus) -> Self {
        if !status.installed {
            Self::NotInstalled
        } else if status.running {
            Self::Running
        } else if status.stopped {
            Self::Stopped
        } else {
            Self::NotRunning
        }
    }

    /// Where the service stands, read from its status and its Login Items state. A running
    /// process wins here too.
    pub(crate) fn observed(status: ServiceStatus, background_item_off: bool) -> Self {
        match Self::of(status) {
            Self::Stopped | Self::NotRunning if background_item_off => Self::TurnedOff,
            phase => phase,
        }
    }

    /// The steps offered from this phase, in the order the row shows them.
    pub(crate) fn actions(self) -> &'static [ServiceAction] {
        use ServiceAction as Action;
        match self {
            Self::NotInstalled => &[Action::Install],
            Self::Running => &[Action::Stop, Action::Restart, Action::Uninstall],
            Self::Stopped | Self::NotRunning => &[Action::Start, Action::Uninstall],
            Self::TurnedOff => &[Action::OpenLoginItems, Action::Uninstall],
        }
    }
}

/// The service row's complete presentation, derived from its state alone.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct ServicePresentation {
    pub(super) state: &'static str,
    /// Names the state badge, so a test can tell each state apart by geometry.
    pub(super) state_selector: &'static str,
    pub(super) explanation: SharedString,
    pub(super) tone: CaptionTone,
    /// The steps the row offers, in order.
    pub(super) actions: Vec<ServiceAction>,
    /// The builds Install offers while the service is not installed. Install is a button for one
    /// build and a menu for several.
    pub(super) install_choices: Vec<InstallChoice>,
    /// The action awaiting its result. The row shows progress and withholds its steps meanwhile.
    pub(super) working: Option<ServiceAction>,
    /// The refused request the row's authorization step retries, while the service still offers
    /// it.
    pub(super) authorization: Option<PendingAuthorization>,
}

/// A verified server build Install can install, named by its version and source commit.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct InstallChoice {
    pub(super) label: SharedString,
    description_label: SharedString,
    directory: PathBuf,
}

impl InstallChoice {
    /// The verified build's directory, which Install installs.
    pub(super) fn directory(&self) -> &Path {
        &self.directory
    }

    /// Names each build by version and abbreviated commit. Two builds of one commit and version
    /// also name their package, so no two choices read alike.
    pub(super) fn of(installations: &[RetainedInstallation]) -> Vec<Self> {
        let named = |installation: &RetainedInstallation| {
            let commit = installation.commit.get(..7).unwrap_or(&installation.commit);
            format!("{} ({commit}", installation.version)
        };
        installations
            .iter()
            .map(|installation| {
                let name = named(installation);
                let ambiguous = installations
                    .iter()
                    .filter(|other| named(other) == name)
                    .count()
                    > 1;
                let package = installation
                    .directory
                    .file_name()
                    .and_then(|digest| digest.to_str())
                    .and_then(|digest| digest.get(..8));
                let label = match package {
                    Some(package) if ambiguous => format!("{name}, {package})"),
                    _ => format!("{name})"),
                };
                let commit = installation.commit.get(..7).unwrap_or(&installation.commit);
                let description_label = match package {
                    Some(package) if ambiguous => format!(
                        "Version {} (commit {commit}, package {package})",
                        installation.version
                    ),
                    _ => format!("Version {} (commit {commit})", installation.version),
                };
                Self {
                    label: label.into(),
                    description_label: description_label.into(),
                    directory: installation.directory.clone(),
                }
            })
            .collect()
    }
}

/// What the service row last learned and what it is doing.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) struct ServiceState {
    /// When the platform's service starts the server.
    pub(super) startup: ServiceStartup,
    /// The last status read. `None` until the first read succeeds, or after a read failed.
    pub(super) status: Option<ServiceStatus>,
    /// The read failure, or the admitted failure retained until the next change.
    pub(super) failure: Option<CoreError>,
    /// The verified builds found with the last status read that showed no installed service.
    pub(super) installations: Vec<RetainedInstallation>,
    pub(super) working: Option<ServiceAction>,
    /// The Install or Start refused for want of startup authorization, until the next action.
    pub(super) authorization: Option<PendingAuthorization>,
    /// Whether the last read found SpaceTerm Core turned off in Login Items.
    pub(super) background_item_off: bool,
}

impl ServiceState {
    /// Where the service stands as of the last read. `None` until a read succeeds.
    pub(super) fn phase(&self) -> Option<ServicePhase> {
        self.status
            .map(|status| ServicePhase::observed(status, self.background_item_off))
    }
}

/// The presentation of one service state. A failed operation keeps the badge and steps of the
/// status read after it, so the row says what is true now and why the operation did not finish.
/// A request refused for want of startup authorization instead offers the step that authorizes
/// and retries it.
pub(super) fn present_service(state: ServiceState) -> ServicePresentation {
    let guidance = |text: &'static str| (SharedString::new_static(text), CaptionTone::Guidance);
    let phase = state.phase();
    // A Stop the person chose outlasts Uninstall, and installing again keeps it.
    let stopped = state.status.is_some_and(|status| status.stopped);
    let install_choices = if phase == Some(ServicePhase::NotInstalled) {
        InstallChoice::of(&state.installations)
    } else {
        Vec::new()
    };
    // The authorization applies only while the service still offers the step it replaces, and
    // Install only while its build is still listed.
    let authorization = state.authorization.filter(|pending| {
        let (step, _) = pending.request.steps();
        let listed = match &pending.request {
            AuthorizedRequest::Install(directory) => install_choices
                .iter()
                .any(|choice| &choice.directory == directory),
            AuthorizedRequest::Start => true,
        };
        listed && phase.is_some_and(|phase| phase.actions().contains(&step))
    });
    let at_boot = state.startup == ServiceStartup::AtBoot;
    let (badge, state_selector, (explanation, tone)) = match (phase, state.failure, &authorization)
    {
        (None, None, _) => (
            "Not checked",
            "settings-server-service-state-not-checked",
            guidance("SpaceTerm reads the service when you open this section."),
        ),
        // A Stop that published its intent but could not confirm its cleanup. Only another
        // explicit Stop retries it; nothing offered here starts the server again.
        (None, Some(CoreError::CleanupUnresolved), _) => (
            "Cleanup unresolved",
            "settings-server-service-state-cleanup-unresolved",
            (
                SharedString::new_static(
                    "Terminal Session end unconfirmed. Choose Stop SpaceTerm Core to try again.",
                ),
                CaptionTone::Warning,
            ),
        ),
        (None, Some(error), _) => (
            "Unknown",
            "settings-server-service-state-unknown",
            (SharedString::from(error.to_string()), CaptionTone::Error),
        ),
        (Some(phase), _, Some(pending)) => (
            "Authorization required",
            "settings-server-service-state-authorization-required",
            authorization_caption(pending, phase),
        ),
        (Some(phase), failure, None) => {
            let (badge, selector, caption) = match phase {
                ServicePhase::NotInstalled => (
                    "Not installed",
                    "settings-server-service-state-not-installed",
                    match install_choices.as_slice() {
                        [] => guidance(
                            "No verified SpaceTerm Core package is available. Use the SpaceTerm \
                             Core installer command to keep a signed package for this account, then choose \
                             Check Now.",
                        ),
                        // Installing a stopped server starts nothing, so it needs no
                        // authorization on either platform.
                        [only] if stopped => (
                            SharedString::from(format!(
                                "{} is verified and ready to install. You stopped SpaceTerm Core. \
                                 Installing keeps it stopped until you start it. No \
                                 administrator password is needed.",
                                only.description_label
                            )),
                            CaptionTone::Guidance,
                        ),
                        [only] if at_boot => (
                            SharedString::from(format!(
                                "{} is verified and ready to install. SpaceTerm Core then starts for \
                                 your account when the computer starts and keeps running after \
                                 you log out or quit SpaceTerm. If your computer needs an administrator \
                                 password to allow that, SpaceTerm asks you first.",
                                only.description_label
                            )),
                            CaptionTone::Guidance,
                        ),
                        [only] => (
                            SharedString::from(format!(
                                "{} is verified and ready to install. SpaceTerm Core then runs for \
                                 your account whenever you\u{2019}re logged in, even after \
                                 SpaceTerm quits. No administrator password is needed.",
                                only.description_label
                            )),
                            CaptionTone::Guidance,
                        ),
                        _ if stopped => guidance(
                            "Choose a verified SpaceTerm Core version from Install. You stopped SpaceTerm \
                             Core. Installing keeps it stopped until you start it. No \
                             administrator password is needed.",
                        ),
                        _ if at_boot => guidance(
                            "Choose a verified SpaceTerm Core version from Install. It starts for your \
                             account when the computer starts and keeps running after you log \
                             out or quit SpaceTerm. If your computer needs an administrator password to \
                             allow that, SpaceTerm asks you first.",
                        ),
                        _ => guidance(
                            "Choose a verified SpaceTerm Core version from Install. It runs for your \
                             account whenever you\u{2019}re logged in, even after SpaceTerm \
                             quits. No administrator password is needed.",
                        ),
                    },
                ),
                ServicePhase::Running => (
                    "Running",
                    "settings-server-service-state-running",
                    // The status does not report lingering, which can be turned off outside
                    // SpaceTerm, so only surviving SpaceTerm's quit is promised outright.
                    guidance(if at_boot {
                        "SpaceTerm Core keeps running after SpaceTerm quits. While lingering stays \
                         on for your account, it also starts when the computer starts and keeps \
                         running after you log out."
                    } else {
                        "SpaceTerm Core starts when you log in and keeps running after SpaceTerm \
                         quits."
                    }),
                ),
                ServicePhase::Stopped => (
                    "Stopped",
                    "settings-server-service-state-stopped",
                    guidance(STOPPED_GUIDANCE),
                ),
                // Turning SpaceTerm Core off was the person's choice, so nothing warns.
                ServicePhase::TurnedOff => (
                    "Off in Login Items",
                    "settings-server-service-state-login-item-off",
                    guidance(
                        "SpaceTerm Core is off in Login Items. Turn it on in System Settings \
                         to connect.",
                    ),
                ),
                ServicePhase::NotRunning => (
                    "Not running",
                    "settings-server-service-state-not-running",
                    (
                        SharedString::new_static(
                            "SpaceTerm Core is installed but not running. Start it to connect.",
                        ),
                        CaptionTone::Warning,
                    ),
                ),
            };
            let caption = failure.map_or(caption, |error| {
                (SharedString::from(error.to_string()), CaptionTone::Error)
            });
            (badge, selector, caption)
        }
    };
    let actions = match (phase, state.failure) {
        (Some(phase), _) => phase.actions().to_vec(),
        (None, Some(CoreError::CleanupUnresolved)) => {
            vec![ServiceAction::Stop, ServiceAction::Check]
        }
        (None, _) => vec![ServiceAction::Check],
    };
    // The authorization step takes the place of the Install or Start it retries.
    let actions = match &authorization {
        Some(pending) => {
            let (step, authorize) = pending.request.steps();
            actions
                .into_iter()
                .map(|action| if action == step { authorize } else { action })
                .collect()
        }
        None => actions,
    };
    // Without a verified build, Install has nothing to install. Another check finds a build the
    // person has since kept.
    let actions = if phase == Some(ServicePhase::NotInstalled) && install_choices.is_empty() {
        vec![ServiceAction::Check]
    } else {
        actions
    };
    let (label, explanation, tone) = match state.working {
        Some(action) => {
            let (label, explanation) = action.progress(stopped);
            (
                label,
                SharedString::new_static(explanation),
                CaptionTone::Guidance,
            )
        }
        None => (badge, explanation, tone),
    };
    ServicePresentation {
        state: label,
        state_selector,
        explanation,
        tone,
        actions,
        install_choices,
        working: state.working,
        authorization,
    }
}

/// Why the row asks for startup authorization, what is true meanwhile, and the step that
/// continues.
fn authorization_caption(
    pending: &PendingAuthorization,
    phase: ServicePhase,
) -> (SharedString, CaptionTone) {
    let (_, step) = pending.request.steps();
    let step = step.label().trim_end_matches('\u{2026}');
    let message = match (pending.declined, phase) {
        (true, ServicePhase::NotInstalled | ServicePhase::Stopped | ServicePhase::TurnedOff) => {
            format!("Authorization didn\u{2019}t finish. Choose {step} to try again.")
        }
        (true, ServicePhase::NotRunning | ServicePhase::Running) => {
            format!("Choose {step} to try again.")
        }
        (false, ServicePhase::NotInstalled | ServicePhase::Stopped | ServicePhase::TurnedOff) => {
            format!("Choose {step} to run SpaceTerm Core at startup.")
        }
        (false, ServicePhase::NotRunning | ServicePhase::Running) => {
            format!("Choose {step} to continue.")
        }
    };
    (message.into(), CaptionTone::Warning)
}

/// A change to automatic start and why the last one didn't take effect.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct AutomaticStart {
    pub(super) working: bool,
    pub(super) failure: Option<CoreError>,
    /// What the change underway asks for, which the switch shows until the service answers.
    pub(super) requested: Option<bool>,
}

/// Presents the offered service and owns passive reads.
pub(super) struct MachineServiceRow {
    pub(super) control: Result<Arc<dyn CoreServiceControl>, CoreError>,
    pub(super) state: ServiceState,
    pub(super) automatic_start: AutomaticStart,
    /// A change to automatic start the person asked for while a read or an earlier change ran,
    /// and the window that asked. It follows once the service is idle.
    queued_automatic_start: Option<(bool, gpui::AnyWindowHandle)>,
    /// Whether the service started the server on its own as of the last read that could tell,
    /// kept while a later read fails.
    last_confirmed_automatic_start: Option<bool>,
    /// Start SpaceTerm Core was chosen while a read ran. It follows once the reads finish, if they still
    /// offer it.
    start_requested: bool,
    /// The service changed outside Settings while a read ran. That read may have observed the
    /// service before the change, so its answer is set aside and the service is read again.
    read_outdated: bool,
    /// The window owns passive reads; admitted changes belong to LocalCoreOperations.
    _operation: Option<Task<()>>,
}

impl MachineServiceRow {
    pub(super) fn new(control: Result<Arc<dyn CoreServiceControl>, CoreError>) -> Self {
        let startup = control
            .as_ref()
            .map_or_else(|_| ServiceStartup::default(), |control| control.startup());
        Self {
            control,
            state: ServiceState {
                startup,
                ..ServiceState::default()
            },
            automatic_start: AutomaticStart::default(),
            queued_automatic_start: None,
            last_confirmed_automatic_start: None,
            start_requested: false,
            read_outdated: false,
            _operation: None,
        }
    }

    /// Whether the service starts the server on its own, as it last confirmed: the latest read,
    /// or the read before it while the latest one failed. `None` while no service is installed or
    /// none was ever read.
    fn confirmed_automatic_start(&self) -> Option<bool> {
        match self.state.status {
            Some(status) => status.installed.then_some(status.enabled),
            None => self.last_confirmed_automatic_start,
        }
    }

    /// Whether the service starts the server on its own, as the switch shows it: a change the
    /// person asked for, until the service answers it, otherwise what the service confirmed.
    pub(super) fn automatic_start_shown(&self) -> Option<bool> {
        self.confirmed_automatic_start().map(|reported| {
            self.queued_automatic_start
                .map(|(enabled, _)| enabled)
                .or(self.automatic_start.requested)
                .unwrap_or(reported)
        })
    }

    /// What the last status read explains, while nothing but a passive read runs. A check
    /// keeps the card's footnote as it was; another action's progress replaces it.
    pub(super) fn settled_explanation(&self) -> Option<(SharedString, CaptionTone)> {
        if self
            .state
            .working
            .is_some_and(|action| action != ServiceAction::Check)
        {
            return None;
        }
        let presentation = match &self.control {
            Err(error) => present_service(ServiceState {
                failure: Some(*error),
                ..ServiceState::default()
            }),
            Ok(_) => present_service(ServiceState {
                working: None,
                ..self.state.clone()
            }),
        };
        Some((presentation.explanation, presentation.tone))
    }

    pub(super) fn presentation(&self) -> ServicePresentation {
        match &self.control {
            // A service that could not be resolved offers no step: reading again resolves nothing.
            Err(error) => {
                let mut presentation = present_service(ServiceState {
                    failure: Some(*error),
                    ..ServiceState::default()
                });
                presentation.actions.clear();
                presentation
            }
            Ok(_) => present_service(self.state.clone()),
        }
    }

    /// Whether an operation that changes the service is running.
    fn changing(&self) -> bool {
        self.state
            .working
            .is_some_and(ServiceAction::changes_service)
    }
}

fn perform_service_operation(
    control: &dyn CoreServiceControl,
    action: ServiceAction,
    installation: Option<PathBuf>,
    startup: ServiceStartup,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = ServiceState> + Send + '_>> {
    Box::pin(async move {
        use ServiceAction as Action;
        let authorizing = matches!(action, Action::AuthorizeInstall | Action::AuthorizeStart);
        let retry = installation.clone();
        let outcome = match (action, installation.as_deref()) {
            (Action::Install, Some(installation)) => control.install(installation),
            (Action::Install, None) => Err(CoreError::RuntimeUnavailable),
            (Action::Check | Action::OpenLoginItems, _) => control.status().await,
            (Action::Start, _) => control.start().await,
            (Action::Stop, _) => control.stop(),
            (Action::Restart, _) => unreachable!("restarts require the shared Machine preview"),
            (Action::Uninstall, _) => control.uninstall(),
            (Action::AuthorizeInstall | Action::AuthorizeStart, _) => {
                match control.authorize_startup() {
                    Ok(()) => control.status().await,
                    Err(error) => Err(error),
                }
            }
        };
        let authorized = authorizing && outcome.is_ok();
        // The service refuses to start what the person turned off in Login Items. The row reads
        // the service and offers Login Items instead, so the refusal is no failure.
        let turned_off = matches!(outcome, Err(CoreError::LoginItemOff));
        let (status, failure) = match outcome {
            Ok(status) => (Some(status), None),
            Err(CoreError::LoginItemOff) => (control.status().await.ok(), None),
            Err(error) if action == Action::Check => (None, Some(error)),
            Err(error) => (control.status().await.ok(), Some(error)),
        };
        // Listing verifies each build and never installs or starts one. An installed service
        // offers no Install, so it lists nothing.
        let (installations, failure) = match status {
            Some(status) if !status.installed => match control.retained_installations() {
                Ok(installations) => (installations, failure),
                Err(error) => (Vec::new(), failure.or(Some(error))),
            },
            _ => (Vec::new(), failure),
        };
        // A request that would start the server waits for authorization. A Restart refused
        // after stopping continues as Start, which is what the person asked for.
        let request = match (failure, action) {
            (
                Some(CoreError::AuthorizationRequired),
                Action::Install | Action::AuthorizeInstall,
            ) => installation.map(AuthorizedRequest::Install),
            (
                Some(CoreError::AuthorizationRequired),
                Action::Start | Action::Restart | Action::AuthorizeStart,
            ) => Some(AuthorizedRequest::Start),
            _ => None,
        };
        let state = ServiceState {
            startup,
            status,
            failure,
            installations,
            working: None,
            authorization: request.map(|request| PendingAuthorization {
                request,
                declined: authorizing,
            }),
            background_item_off: turned_off || control.background_item_off(),
        };
        if authorized {
            // Authorization continues only the request the person approved, including its exact build.
            if let Some(installation) = retry {
                if state
                    .installations
                    .iter()
                    .any(|listed| listed.directory == installation)
                {
                    return perform_service_operation(
                        control,
                        Action::Install,
                        Some(installation),
                        startup,
                    )
                    .await;
                }
            } else {
                return perform_service_operation(control, Action::Start, None, startup).await;
            }
        }
        state
    })
}

impl SettingsWindow {
    /// Checks the connection on the background executor. One check runs at a time, and none
    /// while the service is changing: its result checks the connection afresh.
    pub(super) fn check_local_core(&mut self, cx: &mut Context<Self>) {
        if self.core_changing() {
            return;
        }
        let Some(row) = &mut self.local_core else {
            return;
        };
        if row.checking {
            return;
        }
        let Ok(control) = &row.control else {
            return;
        };
        let control = Arc::clone(control);
        row.checking = true;
        // Only a server never checked has nothing to show meanwhile.
        if matches!(row.status, LocalCoreStatus::NotChecked) {
            row.status = LocalCoreStatus::Checking;
        }
        let result = cx.background_spawn(async move { control.refresh().await });
        row._operation = Some(cx.spawn(async move |settings, cx| {
            let result = result.await;
            let _ = settings.update(cx, |settings, cx| {
                if let Some(row) = &mut settings.local_core {
                    row.checking = false;
                    // An answer from before the Core changed describes nothing current.
                    if std::mem::take(&mut row.check_outdated) {
                        settings.check_local_core(cx);
                        cx.notify();
                        return;
                    }
                    row.status = match result {
                        Ok(connection) => LocalCoreStatus::Connected(connection),
                        Err(error) => LocalCoreStatus::Failed(error),
                    };
                }
                settings.continue_requested_start(cx);
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// The description under a section's heading. A Development run's server ends with the run,
    /// so the Servers section never says its server keeps running after SpaceTerm quits.
    pub(super) fn section_description(
        &self,
        section: super::SettingsSectionId,
        cx: &gpui::App,
    ) -> &'static str {
        let development_run = self
            .local_core
            .as_ref()
            .is_some_and(|row| row.lifetime() == CoreLifetime::DevelopmentRun);
        if section == super::SettingsSectionId::Machines && development_run {
            DEVELOPMENT_RUN_DESCRIPTION
        } else {
            section.description(crate::desktop_profile::DesktopPresentation::get(cx))
        }
    }

    pub(super) fn local_core_presentation(&self) -> Option<LocalCorePresentation> {
        self.local_core.as_ref().map(LocalMachineRow::presentation)
    }

    pub(super) fn core_service_presentation(&self) -> Option<ServicePresentation> {
        self.core_service
            .as_ref()
            .map(MachineServiceRow::presentation)
    }

    /// Whether the service row can take `action` now. One service action runs at a time, and a
    /// change waits for the connection row to finish. A change to automatic start owns the row's
    /// task until it finishes, so even a passive read waits; the change reports the status.
    fn core_service_ready(&self, action: ServiceAction) -> bool {
        // One server operation runs at a time across the Servers rows.
        let others_working = self.local_core_working()
            || self
                .core_update
                .as_ref()
                .is_some_and(|row| row.state.working.is_some());
        self.core_service.as_ref().is_some_and(|row| {
            row.control.is_ok()
                && row.state.working.is_none()
                && !row.automatic_start.working
                && !(action.changes_service() && others_working)
        })
    }

    /// Whether the service or version row is running a step that may change the server. The
    /// connection is checked afresh when it finishes.
    pub(super) fn core_changing(&self) -> bool {
        self.core_service
            .as_ref()
            .is_some_and(MachineServiceRow::changing)
    }

    /// Checks the connection after the Core changed outside Settings. A check already running may
    /// have reached it before the change, so its answer is set aside and the connection is
    /// checked again once it ends.
    pub(super) fn recheck_local_core(&mut self, cx: &mut Context<Self>) {
        if let Some(row) = &mut self.local_core
            && row.checking
        {
            row.check_outdated = true;
            return;
        }
        self.check_local_core(cx);
    }

    /// Whether the connection row has an action running.
    pub(super) fn local_core_working(&self) -> bool {
        self.local_core.as_ref().is_some_and(|row| row.checking)
    }

    /// Reads the service as the section comes into view. A running action keeps its place.
    pub(super) fn check_core_service(&mut self, cx: &mut Context<Self>) {
        self.run_core_service(ServiceAction::Check, cx);
    }

    /// Reads the service after it changed outside Settings. A read already running may have seen
    /// it before the change, so its answer is set aside and the service is read again once it
    /// ends.
    pub(super) fn reread_core_service(&mut self, cx: &mut Context<Self>) {
        if let Some(row) = &mut self.core_service
            && row.state.working == Some(ServiceAction::Check)
        {
            row.read_outdated = true;
            return;
        }
        self.check_core_service(cx);
    }

    /// Runs one action from the service row. Install installs the one verified build the row
    /// names; several builds are chosen from Install's menu instead. Stop, Restart, Uninstall, and
    /// the authorization steps ask for confirmation first, so they need a window.
    pub(super) fn request_core_service(
        &mut self,
        action: ServiceAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.core_service_ready(action) {
            // Start chosen while the Servers rows only read waits for them, as Update does.
            if action == ServiceAction::Start && self.core_only_reading() {
                if let Some(row) = &mut self.core_service {
                    row.start_requested = true;
                }
                cx.notify();
            }
            return;
        }
        if action == ServiceAction::Restart {
            self.request_machine_restart(
                &super::machine_list::MachineChoice::Local,
                window.window_handle(),
                cx,
            );
            return;
        }
        // A SpaceTerm Core that may run stops through its own preview of the exact Terminal
        // Sessions that end, with its receipt, its Stopping announcement and its wait through
        // another operation, as the menu bar and the CLI stop it. That includes a Core whose
        // last read was unresolved cleanup, while its lane answers. Only a Core that no longer
        // runs uses the service manager here, and the service refuses that Stop as changed
        // when the Core runs again by then.
        let not_running = self
            .core_service
            .as_ref()
            .and_then(|row| row.state.status)
            .is_some_and(|status| !status.running);
        if action == ServiceAction::Stop
            && !not_running
            && let Some(update) =
                self.machine_update(&super::machine_list::MachineChoice::Local, cx)
            && matches!(
                update.link,
                crate::updates::machines::MachineLink::Connected
                    | crate::updates::machines::MachineLink::Incompatible(_)
            )
        {
            self.perform_update_command(
                crate::updates::state::Command::Machine(
                    update.machine,
                    crate::updates::machines::MachineAction::Stop,
                ),
                window.window_handle(),
                cx,
            );
            return;
        }
        match action {
            ServiceAction::Check | ServiceAction::Start => self.run_core_service(action, cx),
            // Settings reads the service again when the person comes back to this window.
            ServiceAction::OpenLoginItems => {
                if let Some(Ok(control)) = self.core_service.as_ref().map(|row| &row.control) {
                    control.open_login_items();
                }
            }
            ServiceAction::Install => {
                let choices = self
                    .core_service_presentation()
                    .map(|presentation| presentation.install_choices)
                    .unwrap_or_default();
                if let [only] = choices.as_slice() {
                    self.install_core_service(only.directory.clone(), cx);
                }
            }
            ServiceAction::Stop | ServiceAction::Restart | ServiceAction::Uninstall => {
                self.confirm_core_service(action, window, cx);
            }
            ServiceAction::AuthorizeInstall | ServiceAction::AuthorizeStart => {
                self.confirm_startup_authorization(action, window, cx);
            }
        }
    }

    /// Whether the Servers rows are only reading the server, with nothing underway that changes
    /// it.
    fn core_only_reading(&self) -> bool {
        let service_reads = self.core_service.as_ref().is_some_and(|row| {
            row.control.is_ok()
                && row
                    .state
                    .working
                    .is_none_or(|action| action == ServiceAction::Check)
        });
        let update_reads = self.core_update.as_ref().is_none_or(|row| {
            row.state
                .working
                .is_none_or(|step| step == super::core_update::UpdateStep::Check)
        });
        service_reads && update_reads
    }

    /// Starts the server once the reads that held Start SpaceTerm Core back finish, if the service still
    /// offers it. A read that found it running or couldn't read the service drops the request.
    pub(super) fn continue_requested_start(&mut self, cx: &mut Context<Self>) {
        let requested = self
            .core_service
            .as_ref()
            .is_some_and(|row| row.start_requested);
        if !requested || !self.core_service_ready(ServiceAction::Start) {
            return;
        }
        if let Some(row) = &mut self.core_service {
            row.start_requested = false;
        }
        let offered = self
            .core_service_presentation()
            .is_some_and(|presentation| presentation.actions.contains(&ServiceAction::Start));
        if offered {
            self.run_core_service(ServiceAction::Start, cx);
        }
    }

    /// Runs an action that needs no installation. Stop, Restart, and Uninstall run only after the
    /// person confirms.
    pub(super) fn run_core_service(&mut self, action: ServiceAction, cx: &mut Context<Self>) {
        debug_assert!(!matches!(
            action,
            ServiceAction::Install
                | ServiceAction::AuthorizeInstall
                | ServiceAction::AuthorizeStart
        ));
        self.run_service_operation(action, None, cx);
    }

    /// Asks the operating system for startup authorization, then retries the request it refused.
    /// Runs only after the person confirms the explanation, and only for the request the row
    /// still offers to authorize.
    pub(super) fn authorize_core_startup(&mut self, action: ServiceAction, cx: &mut Context<Self>) {
        let Some(pending) = self
            .core_service_presentation()
            .and_then(|presentation| presentation.authorization)
        else {
            return;
        };
        let (_, step) = pending.request.steps();
        if step != action {
            return;
        }
        let installation = match pending.request {
            AuthorizedRequest::Install(installation) => Some(installation),
            AuthorizedRequest::Start => None,
        };
        self.run_service_operation(action, installation, cx);
    }

    /// Turns automatic start on or off for this account's server. On a desktop that starts it at
    /// boot, turning it on may need lingering, which SpaceTerm explains and asks for first; only
    /// the person's confirmation asks the operating system for a password.
    pub(super) fn set_local_automatic_start(
        &mut self,
        enabled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.change_automatic_start(enabled, false, window.window_handle(), cx);
    }

    fn change_automatic_start(
        &mut self,
        enabled: bool,
        authorize: bool,
        window: gpui::AnyWindowHandle,
        cx: &mut Context<Self>,
    ) {
        let Some(row) = self.core_service.as_mut() else {
            return;
        };
        let Ok(control) = row.control.as_ref().map(Arc::clone) else {
            return;
        };
        if row.automatic_start.working || row.state.working.is_some() {
            // A read or an earlier change finishes first. The switch shows the change meanwhile,
            // and the change follows once the service answers. Other work changes the service,
            // so it takes no change.
            if !authorize
                && (row.automatic_start.working || row.state.working == Some(ServiceAction::Check))
            {
                row.queued_automatic_start = Some((enabled, window));
                cx.notify();
            }
            return;
        }
        row.queued_automatic_start = None;
        row.automatic_start = AutomaticStart {
            working: true,
            failure: None,
            requested: Some(enabled),
        };
        let changed = cx.background_spawn(async move {
            if authorize {
                control.authorize_startup()?;
            }
            control.set_automatic_start(enabled)
        });
        row._operation = Some(cx.spawn(async move |settings, cx| {
            let changed = changed.await;
            let _ = settings.update(cx, |settings, cx| {
                let Some(row) = settings.core_service.as_mut() else {
                    return;
                };
                row.automatic_start.working = false;
                row.automatic_start.requested = None;
                match changed {
                    Ok(status) => row.state.status = Some(status),
                    // Only the person's confirmation asks for a password, once per change.
                    Err(CoreError::AuthorizationRequired) if enabled && !authorize => {
                        settings.confirm_automatic_start_authorization(window, cx);
                    }
                    Err(error) => row.automatic_start.failure = Some(error),
                }
                settings.continue_automatic_start(cx);
                settings.continue_requested_start(cx);
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Makes the automatic start change the person asked for while a read or an earlier change
    /// ran, once the service is idle. A read that couldn't confirm the service drops it, so the
    /// switch returns to what the service last reported.
    fn continue_automatic_start(&mut self, cx: &mut Context<Self>) {
        let Some(row) = self.core_service.as_mut() else {
            return;
        };
        if row.automatic_start.working || row.state.working.is_some() {
            return;
        }
        let Some((enabled, window)) = row.queued_automatic_start.take() else {
            return;
        };
        // Only the latest read's own status admits the change. An earlier operation's failure
        // it still shows doesn't make the read fail.
        let reported = row
            .state
            .status
            .filter(|status| status.installed)
            .map(|status| status.enabled);
        if reported.is_some_and(|reported| reported != enabled) {
            self.change_automatic_start(enabled, false, window, cx);
        }
        cx.notify();
    }

    /// Explains lingering before the operating system asks for an administrator password, so the
    /// server can start at boot. Cancelling leaves automatic start off. The alert opens once the
    /// current update finishes, since the answer that needs it arrives inside one.
    fn confirm_automatic_start_authorization(
        &mut self,
        handle: gpui::AnyWindowHandle,
        cx: &mut Context<Self>,
    ) {
        let owner = cx.weak_entity();
        cx.defer(move |cx| {
            let presenting = owner.clone();
            let _ = handle.update(cx, move |_, window, cx| {
                // An alert belongs to the entity presenting it, so Settings presents it.
                let _ = presenting.update(cx, |_, cx| {
                    let result = Alert::new(
                        ModalId::new("settings-server-auto-start-authorize"),
                        "Start SpaceTerm Core at Boot?",
                        "Start SpaceTerm Core at Boot?",
                        "Enter an administrator password so your account\u{2019}s services start at boot.",
                        vec![
                            ModalAction::new(
                                true,
                                "Authorize",
                                ModalActionRole::Affirmative,
                                AUTHORIZE_CONFIRM_SELECTOR,
                            )
                            .with_emphasis(ModalActionEmphasis::Prominent),
                            ModalAction::new(
                                false,
                                "Cancel",
                                ModalActionRole::Cancel,
                                AUTHORIZE_CANCEL_SELECTOR,
                            ),
                        ],
                    )
                    .intent(AlertIntent::Warning)
                    .detail("This applies to every service your account runs.")
                    .present(window, cx, move |outcome, cx| {
                        if !matches!(
                            outcome,
                            AlertOutcome::Activated {
                                action_id: true,
                                ..
                            }
                        ) {
                            return;
                        }
                        let _ = owner.update(cx, |settings, cx| {
                            settings.change_automatic_start(true, true, handle, cx);
                        });
                    });
                    if result.is_err() {
                        eprintln!("failed to present the automatic start authorization");
                    }
                });
            });
        });
    }

    /// Installs the build the person chose. Only a build the last read verified and listed is
    /// installed, so a choice from a menu the row has since replaced does nothing.
    pub(super) fn install_core_service(&mut self, installation: PathBuf, cx: &mut Context<Self>) {
        let listed = self.core_service.as_ref().is_some_and(|row| {
            row.state
                .installations
                .iter()
                .any(|listed| listed.directory == installation)
        });
        if listed {
            self.run_service_operation(ServiceAction::Install, Some(installation), cx);
        }
    }

    /// Runs one service operation on the background executor, then reads the service again when
    /// the operation failed, so the row presents the status that is true afterwards. While no
    /// service is installed, it also lists the verified builds Install can offer. Only one runs at
    /// a time, and a change waits for the connection row to finish.
    ///
    /// An Install, Start, or Restart refused for want of startup authorization waits for the
    /// person's authorization step. That step asks the operating system, and only when it
    /// succeeds does it retry the refused request. Nothing else asks for authorization.
    fn run_service_operation(
        &mut self,
        action: ServiceAction,
        installation: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        if !self.core_service_ready(action) {
            return;
        }
        let Some(row) = &mut self.core_service else {
            return;
        };
        let Ok(control) = &row.control else {
            return;
        };
        let control = Arc::clone(control);
        let startup = row.state.startup;
        row.state.working = Some(action);
        row.state.failure = None;
        let prior_failure = self.local_operations.read(cx).service_failure;
        let result = cx.background_spawn(async move {
            let mut state =
                perform_service_operation(control.as_ref(), action, installation, startup).await;
            if action == ServiceAction::Check {
                state.failure = prior_failure.or(state.failure);
            }
            state
        });
        if action.changes_service() {
            let state = row.state.clone();
            self.local_operations
                .update(cx, |owner, cx| owner.run_service(state, result, cx));
        } else {
            row._operation = Some(cx.spawn(async move |settings, cx| {
                let state = result.await;
                let _ = settings.update(cx, |settings, cx| {
                    // An answer from before an outside change describes nothing current.
                    if let Some(row) = &mut settings.core_service
                        && std::mem::take(&mut row.read_outdated)
                    {
                        row.state.working = None;
                        settings.check_core_service(cx);
                        cx.notify();
                        return;
                    }
                    settings
                        .local_operations
                        .update(cx, |owner, _| owner.service = Some(state.clone()));
                    if let Some(row) = &mut settings.core_service {
                        // A read that fails keeps the setting the service last confirmed.
                        let confirmed = row.confirmed_automatic_start();
                        row.state = state;
                        row.last_confirmed_automatic_start = confirmed;
                    }
                    settings.continue_automatic_start(cx);
                    settings.continue_requested_start(cx);
                    cx.notify();
                });
            }));
        }
        cx.notify();
    }

    /// Explains what startup authorization changes before the operating system asks for an
    /// administrator password. Cancel takes initial focus and Return does nothing, so only an
    /// explicit choice continues. Cancelling leaves everything as it is.
    fn confirm_startup_authorization(
        &mut self,
        action: ServiceAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(presentation) = self.core_service_presentation() else {
            return;
        };
        let Some(pending) = presentation.authorization else {
            return;
        };
        let build = match &pending.request {
            AuthorizedRequest::Install(directory) => presentation
                .install_choices
                .iter()
                .find(|choice| &choice.directory == directory)
                .map(|choice| choice.label.clone()),
            AuthorizedRequest::Start => None,
        };
        let prompt = AuthorizationPrompt::for_request(&pending.request, build.as_deref());
        let owner = cx.weak_entity();
        let result = Alert::new(
            ModalId::new("settings-server-authorize"),
            prompt.title,
            prompt.title,
            prompt.message,
            vec![
                ModalAction::new(
                    true,
                    prompt.confirm,
                    ModalActionRole::Affirmative,
                    AUTHORIZE_CONFIRM_SELECTOR,
                )
                .with_emphasis(ModalActionEmphasis::Prominent),
                ModalAction::new(
                    false,
                    "Cancel",
                    ModalActionRole::Cancel,
                    AUTHORIZE_CANCEL_SELECTOR,
                ),
            ],
        )
        .intent(AlertIntent::Warning)
        .detail(prompt.detail)
        .present(window, cx, move |outcome, cx| {
            if !matches!(
                outcome,
                AlertOutcome::Activated {
                    action_id: true,
                    ..
                }
            ) {
                return;
            }
            let _ = owner.update(cx, |settings, cx| {
                settings.authorize_core_startup(action, cx);
            });
        });
        if result.is_err() {
            eprintln!("failed to present the SpaceTerm Core startup authorization");
        }
    }

    /// Asks before an action that ends the server's Terminal Sessions or removes the service.
    /// Cancel is the default, so Return and Escape both leave the server as it is.
    fn confirm_core_service(
        &mut self,
        action: ServiceAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(state) = self.core_service.as_ref().map(|row| &row.state) else {
            return;
        };
        let running = state.phase() == Some(ServicePhase::Running);
        let Some(confirmation) = ServiceConfirmation::for_action(action, running, state.startup)
        else {
            return;
        };
        let owner = cx.weak_entity();
        let result = Alert::new(
            ModalId::new(confirmation.id),
            confirmation.title,
            confirmation.message.clone(),
            confirmation.detail.clone(),
            vec![
                ModalAction::new(
                    true,
                    confirmation.confirm,
                    ModalActionRole::Affirmative,
                    confirmation.confirm_selector,
                )
                .with_intent(ModalActionIntent::Destructive)
                .with_emphasis(ModalActionEmphasis::Prominent),
                ModalAction::new(
                    false,
                    "Cancel",
                    ModalActionRole::Cancel,
                    confirmation.cancel_selector,
                ),
            ],
        )
        .intent(AlertIntent::Critical)
        .present(window, cx, move |outcome, cx| {
            if !matches!(
                outcome,
                AlertOutcome::Activated {
                    action_id: true,
                    ..
                }
            ) {
                return;
            }
            let _ = owner.update(cx, |settings, cx| settings.run_core_service(action, cx));
        });
        if result.is_err() {
            eprintln!("failed to present the SpaceTerm Core service confirmation");
        }
    }
}

/// A local server whose answers a test sets and whose operations it counts.
#[cfg(test)]
pub(super) mod testing {
    use std::sync::Arc;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use std::path::{Path, PathBuf};

    use super::{ConnectedCore, CoreAnswer, CoreServiceControl, LocalCoreControl, ServiceStartup};
    use crate::machine_connection::CoreError;
    use crate::machine_connection::service::{RetainedInstallation, ServiceStatus};

    /// A scripted boundary answer that stays pending until its owner releases it.
    pub(in crate::ui::settings_window) struct HeldAnswer<T> {
        started: async_channel::Receiver<()>,
        released: async_channel::Sender<T>,
    }

    pub(in crate::ui::settings_window) struct PendingAnswer<T> {
        started: async_channel::Sender<()>,
        released: async_channel::Receiver<T>,
    }

    impl<T> HeldAnswer<T> {
        pub(in crate::ui::settings_window) fn new() -> (Self, PendingAnswer<T>) {
            let (start, started) = async_channel::bounded(1);
            let (released, answer) = async_channel::bounded(1);
            (
                Self { started, released },
                PendingAnswer {
                    started: start,
                    released: answer,
                },
            )
        }

        pub(in crate::ui::settings_window) fn wait_started(&self, cx: &gpui::TestAppContext) {
            cx.foreground_executor()
                .clone()
                .block_test(self.started.recv())
                .expect("the boundary read starts");
        }

        pub(in crate::ui::settings_window) fn release(self, answer: T) {
            assert!(
                self.released.try_send(answer).is_ok(),
                "the operation is still waiting"
            );
        }
    }

    impl<T> PendingAnswer<T> {
        pub(in crate::ui::settings_window) async fn receive(self) -> T {
            self.started
                .send(())
                .await
                .expect("test observes the start");
            self.released
                .recv()
                .await
                .expect("test releases the answer")
        }
    }

    /// A server whose answers the test sets and whose operations it counts.
    pub(in crate::ui::settings_window) struct ScriptedCore {
        refresh: Mutex<Result<ConnectedCore, CoreError>>,
        refreshes: AtomicUsize,
        pending_refresh: Mutex<Option<PendingAnswer<Result<ConnectedCore, CoreError>>>>,
    }

    impl ScriptedCore {
        pub(in crate::ui::settings_window) fn new(
            refresh: Result<ConnectedCore, CoreError>,
        ) -> Arc<Self> {
            Arc::new(Self {
                refresh: Mutex::new(refresh),
                refreshes: AtomicUsize::new(0),
                pending_refresh: Mutex::default(),
            })
        }

        pub(in crate::ui::settings_window) fn hold_refresh(
            &self,
        ) -> HeldAnswer<Result<ConnectedCore, CoreError>> {
            let (held, pending) = HeldAnswer::new();
            *self.pending_refresh.lock().unwrap() = Some(pending);
            held
        }

        pub(in crate::ui::settings_window) fn answer_refresh(
            &self,
            result: Result<ConnectedCore, CoreError>,
        ) {
            *self.refresh.lock().expect("refresh answer") = result;
        }

        pub(in crate::ui::settings_window) fn refreshes(&self) -> usize {
            self.refreshes.load(Ordering::SeqCst)
        }
    }

    impl LocalCoreControl for ScriptedCore {
        fn refresh(&self) -> CoreAnswer<'_, ConnectedCore> {
            Box::pin(async move {
                self.refreshes.fetch_add(1, Ordering::SeqCst);
                let pending = self.pending_refresh.lock().unwrap().take();
                if let Some(pending) = pending {
                    return pending.receive().await;
                }
                *self.refresh.lock().expect("refresh answer")
            })
        }
    }

    /// One operation a [`ScriptedService`] received.
    #[derive(Clone, Debug, Eq, PartialEq)]
    pub(in crate::ui::settings_window) enum ServiceCall {
        Status,
        RetainedInstallations,
        Install(PathBuf),
        Start,
        Stop,
        Uninstall,
        AuthorizeStartup,
        SetAutomaticStart(bool),
        OpenLoginItems,
    }

    /// What the operating system's authorization prompt does when the service asks.
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub(in crate::ui::settings_window) enum Prompt {
        /// The person enters an administrator password, and the account's lingering turns on.
        Approve,
        /// The person dismisses the prompt, and nothing changes.
        Cancel,
    }

    /// A service that changes its status as a real one would, refuses what the test tells it to,
    /// and records every operation.
    pub(in crate::ui::settings_window) struct ScriptedService {
        status: Mutex<Result<ServiceStatus, CoreError>>,
        pending_start: Mutex<Option<PendingAnswer<Result<ServiceStatus, CoreError>>>>,
        /// The verified builds the service lists, or why it cannot.
        installations: Mutex<Result<Vec<RetainedInstallation>, CoreError>>,
        /// The refusal the next changing operation returns, leaving the status unchanged.
        refusal: Mutex<Option<CoreError>>,
        startup: ServiceStartup,
        /// Whether the account may run services at boot and after logout. An account service refuses
        /// to start the server until it may.
        authorized: Mutex<bool>,
        prompt: Mutex<Prompt>,
        calls: Mutex<Vec<ServiceCall>>,
        /// What the next status read answers, as a read the service began before a later change
        /// would, ahead of what the service reports now.
        earlier: Mutex<Option<Result<ServiceStatus, CoreError>>>,
        /// Whether the person turned SpaceTerm Core off in Login Items.
        background_item_off: Mutex<bool>,
    }

    impl ScriptedService {
        pub(in crate::ui::settings_window) fn new(
            status: Result<ServiceStatus, CoreError>,
        ) -> Arc<Self> {
            Self::with_startup(status, ServiceStartup::AtLogin)
        }

        /// An account service on an account whose lingering is off, so starting the
        /// server waits for startup authorization.
        pub(in crate::ui::settings_window) fn with_boot_startup(
            status: Result<ServiceStatus, CoreError>,
        ) -> Arc<Self> {
            Self::with_startup(status, ServiceStartup::AtBoot)
        }

        fn with_startup(
            status: Result<ServiceStatus, CoreError>,
            startup: ServiceStartup,
        ) -> Arc<Self> {
            Arc::new(Self {
                status: Mutex::new(status),
                pending_start: Mutex::default(),
                installations: Mutex::new(Ok(vec![retained("1.4.0", 'a')])),
                refusal: Mutex::new(None),
                startup,
                // A LaunchAgent needs no authorization to start.
                authorized: Mutex::new(startup == ServiceStartup::AtLogin),
                prompt: Mutex::new(Prompt::Approve),
                calls: Mutex::new(Vec::new()),
                earlier: Mutex::new(None),
                background_item_off: Mutex::new(false),
            })
        }

        /// Turns SpaceTerm Core off or on in Login Items, as the person does in System
        /// Settings. macOS stops a running server it turns off.
        pub(in crate::ui::settings_window) fn turn_off_in_login_items(&self, off: bool) {
            *self.background_item_off.lock().expect("background item") = off;
            if off {
                let mut status = self.status.lock().expect("status");
                if let Ok(status) = &mut *status {
                    status.running = false;
                }
            }
        }

        pub(in crate::ui::settings_window) fn hold_start(
            &self,
        ) -> HeldAnswer<Result<ServiceStatus, CoreError>> {
            let (held, pending) = HeldAnswer::new();
            *self.pending_start.lock().unwrap() = Some(pending);
            held
        }

        /// Changes what the service reports, as the operating system would.
        pub(in crate::ui::settings_window) fn report(
            &self,
            status: Result<ServiceStatus, CoreError>,
        ) {
            *self.status.lock().expect("status") = status;
        }

        /// Makes the next status read answer what the service reports now, even after a later
        /// change, as a read that began before the change does.
        pub(in crate::ui::settings_window) fn read_before_change(&self) {
            let now = *self.status.lock().expect("status");
            *self.earlier.lock().expect("earlier") = Some(now);
        }

        /// Sets what the next authorization prompt does.
        pub(in crate::ui::settings_window) fn answer_prompt(&self, prompt: Prompt) {
            *self.prompt.lock().expect("prompt") = prompt;
        }

        pub(in crate::ui::settings_window) fn keep(
            &self,
            installations: Result<Vec<RetainedInstallation>, CoreError>,
        ) {
            *self.installations.lock().expect("installations") = installations;
        }

        pub(in crate::ui::settings_window) fn refuse_next(&self, error: CoreError) {
            *self.refusal.lock().expect("refusal") = Some(error);
        }

        pub(in crate::ui::settings_window) fn calls(&self) -> Vec<ServiceCall> {
            self.calls.lock().expect("calls").clone()
        }

        /// The operations that changed or tried to change the service, without reads.
        pub(in crate::ui::settings_window) fn changes(&self) -> Vec<ServiceCall> {
            self.calls()
                .into_iter()
                .filter(|call| {
                    !matches!(
                        call,
                        ServiceCall::Status
                            | ServiceCall::RetainedInstallations
                            | ServiceCall::OpenLoginItems
                    )
                })
                .collect()
        }

        fn change(
            &self,
            call: ServiceCall,
            next: impl FnOnce(ServiceStatus) -> ServiceStatus,
        ) -> Result<ServiceStatus, CoreError> {
            self.calls.lock().expect("calls").push(call);
            if let Some(error) = self.refusal.lock().expect("refusal").take() {
                return Err(error);
            }
            let mut status = self.status.lock().expect("status");
            let changed = next((*status).unwrap_or(not_installed()));
            // The service starts nothing that is off in Login Items.
            if changed.running && *self.background_item_off.lock().expect("background item") {
                return Err(CoreError::LoginItemOff);
            }
            // Starting needs authorization first, and a refused start changes nothing.
            if changed.running && !*self.authorized.lock().expect("authorized") {
                return Err(CoreError::AuthorizationRequired);
            }
            *status = Ok(changed);
            Ok(changed)
        }
    }

    impl CoreServiceControl for ScriptedService {
        fn linger(&self) -> Result<Option<bool>, CoreError> {
            Ok((self.startup == ServiceStartup::AtBoot)
                .then(|| *self.authorized.lock().expect("authorized")))
        }

        fn status(&self) -> CoreAnswer<'_, ServiceStatus> {
            Box::pin(async move {
                self.calls.lock().expect("calls").push(ServiceCall::Status);
                if let Some(earlier) = self.earlier.lock().expect("earlier").take() {
                    return earlier;
                }
                *self.status.lock().expect("status")
            })
        }

        fn retained_installations(&self) -> Result<Vec<RetainedInstallation>, CoreError> {
            self.calls
                .lock()
                .expect("calls")
                .push(ServiceCall::RetainedInstallations);
            self.installations.lock().expect("installations").clone()
        }

        fn install(&self, installation: &Path) -> Result<ServiceStatus, CoreError> {
            // Installing keeps a recorded Stop, as the service does.
            self.change(ServiceCall::Install(installation.to_owned()), |status| {
                if status.stopped {
                    ServiceStatus {
                        installed: true,
                        ..status
                    }
                } else {
                    running()
                }
            })
        }

        fn start(&self) -> CoreAnswer<'_, ServiceStatus> {
            Box::pin(async move {
                let pending = self.pending_start.lock().unwrap().take();
                if let Some(pending) = pending {
                    self.calls.lock().unwrap().push(ServiceCall::Start);
                    let answer = pending.receive().await;
                    self.report(answer);
                    return answer;
                }
                self.change(ServiceCall::Start, |_| running())
            })
        }

        fn stop(&self) -> Result<ServiceStatus, CoreError> {
            self.change(ServiceCall::Stop, |_| stopped())
        }

        fn uninstall(&self) -> Result<ServiceStatus, CoreError> {
            // Uninstalling stops the server first and keeps that Stop, as the service does.
            self.change(ServiceCall::Uninstall, |_| uninstalled())
        }

        fn startup(&self) -> ServiceStartup {
            self.startup
        }

        fn background_item_off(&self) -> bool {
            *self.background_item_off.lock().expect("background item")
        }

        fn open_login_items(&self) {
            self.calls
                .lock()
                .expect("calls")
                .push(ServiceCall::OpenLoginItems);
        }

        fn authorize_startup(&self) -> Result<(), CoreError> {
            self.calls
                .lock()
                .expect("calls")
                .push(ServiceCall::AuthorizeStartup);
            match *self.prompt.lock().expect("prompt") {
                Prompt::Approve => {
                    *self.authorized.lock().expect("authorized") = true;
                    Ok(())
                }
                Prompt::Cancel => Err(CoreError::AuthorizationRequired),
            }
        }

        fn set_automatic_start(&self, enabled: bool) -> Result<ServiceStatus, CoreError> {
            self.calls
                .lock()
                .expect("calls")
                .push(ServiceCall::SetAutomaticStart(enabled));
            if let Some(error) = self.refusal.lock().expect("refusal").take() {
                return Err(error);
            }
            // This fixture requires authorization for starting at boot.
            if enabled
                && self.startup == ServiceStartup::AtBoot
                && !*self.authorized.lock().expect("authorized")
            {
                return Err(CoreError::AuthorizationRequired);
            }
            let mut status = self.status.lock().expect("status");
            let changed = ServiceStatus {
                enabled,
                ..(*status).unwrap_or(not_installed())
            };
            *status = Ok(changed);
            Ok(changed)
        }
    }

    /// A verified build kept for this account, whose 40-digit commit repeats `digit`.
    pub(in crate::ui::settings_window) fn retained(
        version: &str,
        digit: char,
    ) -> RetainedInstallation {
        let digest: String = std::iter::repeat_n(digit, 64).collect();
        RetainedInstallation {
            directory: PathBuf::from("/retained/server/installations").join(digest),
            version: version.to_owned(),
            commit: std::iter::repeat_n(digit, 40).collect(),
        }
    }

    pub(in crate::ui::settings_window) const fn not_installed() -> ServiceStatus {
        ServiceStatus {
            installed: false,
            enabled: false,
            running: false,
            stopped: false,
        }
    }

    /// Uninstalled, which records a Stop that installing again keeps.
    pub(in crate::ui::settings_window) const fn uninstalled() -> ServiceStatus {
        ServiceStatus {
            stopped: true,
            ..not_installed()
        }
    }

    pub(in crate::ui::settings_window) const fn running() -> ServiceStatus {
        ServiceStatus {
            installed: true,
            enabled: true,
            running: true,
            stopped: false,
        }
    }

    /// Stopped by the person, which disables automatic startup.
    pub(in crate::ui::settings_window) const fn stopped() -> ServiceStatus {
        ServiceStatus {
            installed: true,
            enabled: false,
            running: false,
            stopped: true,
        }
    }

    /// Installed and not stopped by the person, yet not running.
    pub(in crate::ui::settings_window) const fn not_running() -> ServiceStatus {
        ServiceStatus {
            installed: true,
            enabled: true,
            running: false,
            stopped: false,
        }
    }

    /// An authenticated server speaking `protocol_major`.
    pub(in crate::ui::settings_window) const fn connected(protocol_major: u16) -> ConnectedCore {
        ConnectedCore { protocol_major }
    }
}

#[cfg(test)]
#[path = "machines_tests.rs"]
pub(super) mod tests;
