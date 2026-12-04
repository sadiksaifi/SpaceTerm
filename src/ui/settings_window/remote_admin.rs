//! Status and Remove Machine of a paired Machine from its Machines card.
//!
//! The card takes the CLI's steps over the Machine's service lane:
//! [`spaceterm_core::service::lane::admin`] settles what this desktop left pending, previews
//! the uninstall, and follows a confirmed one until it settles. A confirmation binds the
//! SpaceTerm Core's own preview, so the Core refuses an uninstall whose Terminal Sessions or
//! service changed since. Start and Stop stay on the Machine itself, because a stopped SpaceTerm
//! Core accepts no connection.
//!
//! Nothing here connects on its own: Check Now and Remove Machine each open a lane connection
//! only when the person asks. Each route keeps its work and its last outcome while this window
//! is open, so selecting another Machine and back shows them again.

use std::collections::HashMap;
use std::sync::Arc;

use gpui::{AnyWindowHandle, App, AppContext as _, Context, Global, SharedString, Task};
use spaceterm_core::service::lane::admin::{self, Preview, Verdict};
use spaceterm_core::service::lane::client::{LaneError, Outcome};
use spaceterm_core::service::lane::{CliLauncher, CliLink, LaneAction, LaneReceipt, LaneStatus};
use spaceterm_ui::{
    Alert, AlertIntent, AlertOutcome, ModalAction, ModalActionEmphasis, ModalActionIntent,
    ModalActionRole, ModalId,
};

use super::SettingsWindow;
use crate::command_line_tool::{Launcher, LauncherFiles, LinkOutcome, ToolFailure};
use crate::direct_connections::{DirectRouteId, DirectRouteStatus, RefusalReason};
use crate::machine_connection::{CoreError, MachineConnection};
use crate::ui::sidebar_window::form::CaptionTone;

pub(super) const RESTART_SELECTOR: &str = "settings-remote-server-restart";
pub(super) const REMOVE_SELECTOR: &str = "settings-remote-machine-remove";
pub(super) const CONFIRM_SELECTOR: &str = "settings-remote-server-confirm";
pub(super) const CANCEL_SELECTOR: &str = "settings-remote-server-cancel";

/// A change the person can ask of a paired Machine. Start and Stop run only on the Machine
/// itself.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Change {
    /// Uninstalls SpaceTerm Core on the machine, which revokes every pairing, then removes it
    /// here.
    Remove,
}

impl Change {
    pub(super) const fn label(self) -> &'static str {
        match self {
            Self::Remove => "Remove Machine\u{2026}",
        }
    }

    pub(super) const fn selector(self) -> &'static str {
        match self {
            Self::Remove => REMOVE_SELECTOR,
        }
    }
}

/// What the lane read of a paired server returned.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Reading {
    /// The server's Status, with its update facts.
    pub(crate) status: LaneStatus,
    /// Operations this desktop admitted earlier that this connection settled.
    pub(crate) settled: Vec<LaneReceipt>,
}

/// A preview the server issued, and what this connection settled first.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Prepared {
    pub(crate) preview: Preview,
    pub(crate) settled: Vec<LaneReceipt>,
}

/// How a confirmed change ended, and what its connection settled first.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Performed {
    pub(crate) outcome: Outcome,
    pub(crate) settled: Vec<LaneReceipt>,
}

/// Why a lane step didn't do what was asked. Each names a classification only.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RemoteFailure {
    /// SpaceTerm couldn't reach the server's service lane.
    Unreachable,
    /// The server's service or Terminal Sessions changed since its preview.
    Changed,
    /// Another service operation is underway on the server.
    Busy,
    /// The server holds as many unfinished operations as it can.
    Capacity,
    /// The server couldn't verify the release it fetched.
    Unverified,
    /// An earlier update on the server hasn't finished, so it takes no other.
    ActivationUnresolved,
    /// Processes that left their Terminal Sessions on the server would outlive its Stop, so
    /// nothing stopped. Only the person ends them.
    EscapedProcesses,
    /// The server refused this device's pairing.
    Refused,
    /// The server answered in a way this SpaceTerm doesn't read.
    Protocol,
    /// The machine's SpaceTerm Core is too old for the change.
    Unsupported,
    /// Any other refusal or failure.
    Failed,
}

impl RemoteFailure {
    /// The classification of a CLI contract code the lane or its ledger carries.
    pub(crate) fn of_code(code: &str) -> Self {
        match code {
            "unreachable" | "not_running" | "stopped" | "network_off" => Self::Unreachable,
            "changed" => Self::Changed,
            "service_busy" => Self::Busy,
            "capacity" => Self::Capacity,
            "candidate_unverified" => Self::Unverified,
            "activation_unresolved" => Self::ActivationUnresolved,
            "escaped_processes" => Self::EscapedProcesses,
            "authentication_refused"
            | "revoked"
            | "machine_identity_changed"
            | "wrong_machine"
            | "credential_unavailable"
            | "credential_interaction_required" => Self::Refused,
            "protocol_error" | "incompatible_protocol" => Self::Protocol,
            "unsupported" => Self::Unsupported,
            _ => Self::Failed,
        }
    }

    pub(crate) fn of_core(error: CoreError) -> Self {
        Self::of_code(spaceterm_core::service::lane_codes::code(&error))
    }

    pub(crate) fn of_lane(error: LaneError) -> Self {
        match error {
            LaneError::Code(code) => Self::of_code(&code),
            // Only an update check or install is answered this way, and the card asks for
            // neither.
            LaneError::BelowFloor(_) => Self::Protocol,
            LaneError::Core(error) => Self::of_core(error),
            LaneError::Interrupted | LaneError::Deadline => Self::Failed,
        }
    }

    /// What the card says about this failure of `name`.
    fn explanation(self, name: &str) -> String {
        match self {
            Self::Unreachable => {
                format!(
                    "SpaceTerm couldn\u{2019}t reach {name}. Check that it\u{2019}s running, then try again."
                )
            }
            Self::Changed => {
                format!("{name} changed after SpaceTerm asked, so nothing changed. Try again.")
            }
            Self::Busy => {
                format!("{name} is finishing another change. Try again once it\u{2019}s done.")
            }
            Self::Capacity => {
                format!("{name} holds too many unfinished changes. Try again later.")
            }
            Self::Unverified => {
                format!("{name} couldn\u{2019}t verify the update, so nothing changed.")
            }
            Self::ActivationUnresolved => format!(
                "An earlier update of {name} hasn\u{2019}t finished. Finish it on its own computer with \u{201C}spaceterm update\u{201D}."
            ),
            Self::EscapedProcesses => format!(
                "Processes that left their Terminal Sessions on {name} would keep SpaceTerm Core from going, so nothing changed. End them or restart {name}, then try again."
            ),
            Self::Refused => {
                format!("{name} didn\u{2019}t accept this device. Reconnect, then try again.")
            }
            Self::Protocol => {
                format!("{name} answered in a way SpaceTerm doesn\u{2019}t understand.")
            }
            Self::Unsupported => uninstall_unsupported(name),
            Self::Failed => format!("{name} couldn\u{2019}t finish the change."),
        }
    }
}

type ReadAnswer<'a> = std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<Reading, RemoteFailure>> + Send + 'a>,
>;

/// The blocking service-lane steps for one paired server, which the card runs on the background
/// executor. Each step opens its own lane connection and first settles what this desktop left
/// pending on it.
pub(crate) trait RemoteMachineControl: Send + Sync {
    /// Reads the server's Status and its update facts. Changes nothing.
    fn read(&self) -> ReadAnswer<'_>;
    /// Asks the Machine to preview `change`.
    fn prepare(&self, change: Change) -> Result<Prepared, RemoteFailure>;
    /// Executes a confirmed preview and follows it until it settles or its wait passes.
    fn perform(&self, preview: Preview) -> Result<Performed, RemoteFailure>;
    /// The Machine's Command Line Tool, which its SpaceTerm Core reads and links over the lane.
    fn command_line_tool(&self) -> Arc<dyn LauncherFiles>;
}

/// The steps over a paired server's own lane, with its pending operations kept beside this
/// desktop's other records for the route.
struct LaneControl {
    core: MachineConnection,
}

impl LaneControl {
    fn open(
        &self,
    ) -> Result<
        (
            spaceterm_core::service::lane::client::Lane,
            admin::PendingOperations,
            spaceterm_core::service::lane::client::Session,
            Vec<LaneReceipt>,
        ),
        RemoteFailure,
    > {
        let lane = self.core.service_lane().map_err(RemoteFailure::of_core)?;
        let pending = self
            .core
            .service_operations()
            .map_err(RemoteFailure::of_core)?;
        // A connection that fails after settling some leftovers reports only its failure here;
        // the card names one earlier operation at most.
        let (session, settled) = admin::open(
            &lane,
            &pending,
            std::time::Instant::now() + admin::REQUEST_LIMIT,
        )
        .map_err(|unopened| RemoteFailure::of_lane(unopened.error))?;
        Ok((lane, pending, session, settled))
    }
}

impl RemoteMachineControl for LaneControl {
    fn read(&self) -> ReadAnswer<'_> {
        Box::pin(async move {
            let (_, _, mut session, settled) = self.open()?;
            let status = admin::status(&mut session).map_err(RemoteFailure::of_lane)?;
            Ok(Reading { status, settled })
        })
    }

    fn prepare(&self, change: Change) -> Result<Prepared, RemoteFailure> {
        let (_, _, mut session, settled) = self.open()?;
        let preview = match change {
            Change::Remove => admin::preview(&mut session, LaneAction::Uninstall),
        }
        .map_err(RemoteFailure::of_lane)?;
        Ok(Prepared { preview, settled })
    }

    fn perform(&self, preview: Preview) -> Result<Performed, RemoteFailure> {
        let (lane, pending, session, settled) = self.open()?;
        let wait = admin::wait(&preview.action);
        let outcome = admin::execute(
            &lane,
            session,
            preview.action,
            preview.token,
            wait,
            &pending,
            &mut admin::Unshared,
            &mut || Ok(()),
            // A window that closes leaves the flow to finish on its own thread; nothing
            // interrupts it.
            &|| None,
        )
        .map_err(RemoteFailure::of_lane)?;
        Ok(Performed { outcome, settled })
    }

    fn command_line_tool(&self) -> Arc<dyn LauncherFiles> {
        Arc::new(LaneLauncherFiles {
            core: self.core.clone(),
        })
    }
}

/// A paired Machine's Command Line Tool over its service lane. Each read and each change opens
/// its own lane connection, so a change that follows a read dials again and a route the person
/// disconnected meanwhile sends no change.
struct LaneLauncherFiles {
    core: MachineConnection,
}

impl LaneLauncherFiles {
    /// Runs `step` over a new lane connection, classifying its failure with `classify`.
    fn call<T>(
        &self,
        step: impl FnOnce(&mut spaceterm_core::service::lane::client::Session) -> Result<T, LaneError>,
        classify: fn(LaneError) -> ToolFailure,
    ) -> Result<T, ToolFailure> {
        let lane = self
            .core
            .service_lane()
            .map_err(|error| tool_failure(LaneError::Core(error)))?;
        let mut session = lane
            .session_by(std::time::Instant::now() + admin::REQUEST_LIMIT)
            .map_err(tool_failure)?;
        step(&mut session).map_err(classify)
    }
}

impl LauncherFiles for LaneLauncherFiles {
    fn read(&self) -> Result<Launcher, ToolFailure> {
        Ok(match self.call(admin::command_line_tool, tool_failure)? {
            CliLauncher::Missing => Launcher::Missing,
            CliLauncher::Linked => Launcher::Installed,
            CliLauncher::Stale => Launcher::Stale,
            CliLauncher::Outdated => Launcher::Outdated,
            CliLauncher::Foreign => Launcher::OtherLink,
            CliLauncher::NotLink => Launcher::OtherFile,
            CliLauncher::Blocked => Launcher::Blocked,
        })
    }

    fn link(&self) -> Result<LinkOutcome, ToolFailure> {
        Ok(
            match self.call(admin::install_command_line_tool, change_failure)? {
                CliLink::Linked => LinkOutcome::Linked,
                CliLink::Kept => LinkOutcome::Kept,
                CliLink::Blocked => LinkOutcome::Blocked,
            },
        )
    }

    fn unlink(&self) -> Result<(), ToolFailure> {
        self.call(admin::uninstall_command_line_tool, change_failure)
    }
}

/// The classification of a launcher change that failed after its connection opened. The Core
/// changes the launcher before it replies, so only its own refusal, or a request this
/// connection's version lacks, proves nothing changed. A lost reply leaves the change
/// unconfirmed.
fn change_failure(error: LaneError) -> ToolFailure {
    match error {
        LaneError::Code(_) | LaneError::BelowFloor(_) | LaneError::Core(CoreError::Unsupported) => {
            tool_failure(error)
        }
        LaneError::Core(_) | LaneError::Interrupted | LaneError::Deadline => ToolFailure::Unread,
    }
}

/// The Command Line Tool's classification of a lane failure.
fn tool_failure(error: LaneError) -> ToolFailure {
    if let LaneError::Code(code) = &error {
        match code.as_str() {
            "unsafe_storage" => return ToolFailure::UnsafeStorage,
            "storage_unavailable" => return ToolFailure::StorageUnavailable,
            _ => {}
        }
    }
    match RemoteFailure::of_lane(error) {
        RemoteFailure::Unreachable => ToolFailure::Unreachable,
        RemoteFailure::Refused => ToolFailure::Refused,
        RemoteFailure::Unsupported => ToolFailure::Unsupported,
        RemoteFailure::Busy => ToolFailure::Busy,
        RemoteFailure::Unverified => ToolFailure::Unverified,
        RemoteFailure::Changed
        | RemoteFailure::Capacity
        | RemoteFailure::ActivationUnresolved
        | RemoteFailure::EscapedProcesses
        | RemoteFailure::Protocol
        | RemoteFailure::Failed => ToolFailure::Failed,
    }
}

/// Builds the lane steps for a paired server's connection.
pub(crate) type ControlSource =
    Arc<dyn Fn(MachineConnection) -> Arc<dyn RemoteMachineControl> + Send + Sync>;

struct InstalledSource(ControlSource);
impl Global for InstalledSource {}

/// Makes `source` the desktop's way to reach a paired Machine's service lane. Without it, a
/// paired Machine's card reads no Status, its Restart is unavailable, and Remove Machine only
/// removes the Machine here.
pub(crate) fn install(source: ControlSource, cx: &mut App) {
    cx.set_global(InstalledSource(source));
}

/// The lane steps the desktop takes in production.
pub(crate) fn lane_source() -> ControlSource {
    Arc::new(|core| Arc::new(LaneControl { core }) as Arc<dyn RemoteMachineControl>)
}

pub(super) fn installed(cx: &App) -> Option<ControlSource> {
    cx.try_global::<InstalledSource>()
        .map(|installed| Arc::clone(&installed.0))
}

/// The change a settled receipt names. The card performs only Remove Machine's uninstall, and
/// names the others only as an earlier operation a connection settled.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum Act {
    Stop,
    Restart,
    NetworkAccess,
    Uninstall,
}

impl Act {
    fn of(action: &LaneAction) -> Self {
        match action {
            LaneAction::Stop => Self::Stop,
            LaneAction::Restart => Self::Restart,
            LaneAction::Network { .. } => Self::NetworkAccess,
            LaneAction::Uninstall => Self::Uninstall,
        }
    }

    /// The noun an earlier operation is named by.
    const fn noun(&self) -> &'static str {
        match self {
            Self::Stop => "stop",
            Self::Restart => "restart",
            Self::NetworkAccess => "Network Access change",
            Self::Uninstall => "uninstall",
        }
    }
}

/// What the client observed of a dispatched change.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum Settlement {
    Done,
    Failed(RemoteFailure),
    NotPerformed,
    /// Nothing proves whether the change happened.
    Uncertain,
    /// The Machine closed the lane. For an uninstall the lane client reports this only after a
    /// receipt showed the helper launched; see [`uninstall_started`].
    Shutdown,
}

impl Settlement {
    fn of(verdict: Verdict) -> Self {
        match verdict {
            Verdict::Done => Self::Done,
            Verdict::Failed(code) => Self::Failed(
                code.as_deref()
                    .map_or(RemoteFailure::Failed, RemoteFailure::of_code),
            ),
            Verdict::NotPerformed => Self::NotPerformed,
            Verdict::Uncertain => Self::Uncertain,
            Verdict::Shutdown => Self::Shutdown,
        }
    }
}

/// What the card says until the person asks something else of the server.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum Ended {
    /// Nothing was dispatched: the read, preview or execution was refused.
    Refused(RemoteFailure),
    /// The confirmed uninstall ran this far. Remove Machine is the card's only change.
    Changed(Settlement),
}

/// The step underway on one paired server.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum Work {
    Reading,
    Preparing(Change),
    /// The confirmation is open.
    Confirming,
    /// The confirmed uninstall is underway.
    Removing,
}

#[derive(Default)]
struct RouteAdmin {
    status: Option<LaneStatus>,
    /// The connection and its link generation when `status` was read. A reconnect
    /// may reach a server that restarted or updated since, so a reading belongs to that link.
    read_over: Option<(MachineConnection, u64)>,
    work: Option<Work>,
    ended: Option<Ended>,
    /// The last earlier operation a connection settled, until the person asks something else.
    earlier: Option<(Act, Settlement)>,
    _task: Option<Task<()>>,
}

/// Each paired server's lane work and its last outcome in this window.
#[derive(Default)]
pub(super) struct RemoteAdministration {
    routes: HashMap<DirectRouteId, RouteAdmin>,
}

/// Remove Machine's confirmation of one preview. Its detail states what ends on the machine.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct RemoteConfirmation {
    pub(super) title: &'static str,
    pub(super) message: String,
    pub(super) detail: String,
    pub(super) confirm: String,
}

/// The ⋯ menu's note above a Remove Machine that the machine's Core is too old for.
pub(super) const REMOVAL_NEEDS_UPDATE: &str = "Needs a newer SpaceTerm Core";

/// Why Remove Machine can't uninstall SpaceTerm Core on the machine named `name`.
fn uninstall_unsupported(name: &str) -> String {
    format!("Remove Machine needs a newer SpaceTerm Core on {name}. Update it first.")
}

/// Whether a Core whose service lane speaks `lane_major` uninstalls itself over the lane.
fn uninstalls(lane_major: u16) -> bool {
    use spaceterm_core::protocol::capability::{Capabilities, Capability, Unavailable};
    use spaceterm_core::protocol::version::ProtocolVersion;
    Capabilities::new(
        Err(Unavailable::NotConnected),
        Ok(ProtocolVersion {
            major: lane_major,
            minor: 0,
        }),
    )
    .check(Capability::Uninstall)
    .is_ok()
}

/// Remove Machine's confirmation for the machine named `name`, whose preview named
/// `ends_sessions` Terminal Sessions that end.
pub(super) fn confirmation(name: &str, ends_sessions: u32) -> RemoteConfirmation {
    RemoteConfirmation {
        title: "Remove Machine",
        message: format!("Remove {name}?"),
        detail: match ends_sessions {
            0 => format!("This will uninstall SpaceTerm Core on {name} and unpair it."),
            1 => format!(
                "This will uninstall SpaceTerm Core on {name}, close your 1 running session \
                 there, and unpair it."
            ),
            count => format!(
                "This will uninstall SpaceTerm Core on {name}, close your {count} running \
                 sessions there, and unpair it."
            ),
        },
        confirm: "Remove".to_owned(),
    }
}

/// What the card says about `ended` on the server named `name`, and in which tone.
pub(super) fn ended_message(name: &str, ended: &Ended) -> (String, CaptionTone) {
    match ended {
        Ended::Refused(failure) => (failure.explanation(name), CaptionTone::Error),
        // The machine closed the lane before it confirmed the change, so only the machine itself
        // can read the outcome.
        Ended::Changed(Settlement::Shutdown) => (
            format!(
                "{name} closed its connection before it confirmed its uninstall, so SpaceTerm \
                 can\u{2019}t confirm it finished."
            ),
            CaptionTone::Warning,
        ),
        // A removed machine leaves the list, so this reads only should its removal here fail.
        Ended::Changed(Settlement::Done) => (
            format!("SpaceTerm Core was uninstalled on {name}."),
            CaptionTone::Guidance,
        ),
        Ended::Changed(Settlement::Uncertain) => (
            format!(
                "SpaceTerm couldn\u{2019}t confirm whether {name} finished its uninstall. Check \
                 Now asks {name} again."
            ),
            CaptionTone::Warning,
        ),
        Ended::Changed(Settlement::NotPerformed) => (
            format!("{name} didn\u{2019}t uninstall SpaceTerm Core, so nothing changed."),
            CaptionTone::Warning,
        ),
        Ended::Changed(Settlement::Failed(failure)) => {
            let reason = match failure {
                RemoteFailure::Failed => String::new(),
                failure => format!(" {}", failure.explanation(name)),
            };
            (
                format!("{name} couldn\u{2019}t uninstall SpaceTerm Core.{reason}"),
                CaptionTone::Error,
            )
        }
    }
}

/// What the card says about an earlier operation a connection settled.
fn earlier_message(name: &str, act: &Act, settlement: &Settlement) -> (String, CaptionTone) {
    let noun = act.noun();
    match settlement {
        Settlement::Done => (
            format!("SpaceTerm confirmed that an earlier {noun} of {name} finished."),
            CaptionTone::Guidance,
        ),
        // A settled receipt is never a shutdown, which only a lost lane reports.
        Settlement::Uncertain | Settlement::Shutdown => (
            format!("{name} couldn\u{2019}t confirm whether an earlier {noun} finished."),
            CaptionTone::Warning,
        ),
        Settlement::NotPerformed => (
            format!("An earlier {noun} of {name} didn\u{2019}t run."),
            CaptionTone::Warning,
        ),
        Settlement::Failed(_) => (
            format!("An earlier {noun} of {name} didn\u{2019}t finish."),
            CaptionTone::Error,
        ),
    }
}

/// The last settled receipt, as the card names it.
fn earlier(settled: &[LaneReceipt]) -> Option<(Act, Settlement)> {
    let receipt = settled.last()?;
    Some((
        Act::of(&receipt.action),
        Settlement::of(admin::receipt_verdict(receipt)),
    ))
}

/// Whether `outcome` proves Remove Machine's uninstall started. Once its helper starts, the Core
/// answers nothing more, so the evidence is a receipt that its helper launched followed by the
/// closed lane, or a receipt that it finished. Admission alone proves nothing: a helper that
/// failed to launch leaves the Core installed and paired.
fn uninstall_started(outcome: &Outcome) -> bool {
    match outcome {
        Outcome::Settled { .. } => settlement(outcome) == Settlement::Done,
        // The lane ends an uninstall this way only after its helper launched.
        Outcome::Shutdown { boot, .. } => !boot.is_empty(),
        // An admitted uninstall whose helper may never have launched leaves the Core paired.
        Outcome::Unconfirmed { .. } => false,
    }
}

/// What a finished flow established about the uninstall.
fn settlement(outcome: &Outcome) -> Settlement {
    Settlement::of(admin::verdict(outcome))
}

impl SettingsWindow {
    fn remote(&self, route: &DirectRouteId) -> Option<&RouteAdmin> {
        self.remote_admin.routes.get(route)
    }

    fn remote_mut(&mut self, route: DirectRouteId) -> &mut RouteAdmin {
        self.remote_admin.routes.entry(route).or_default()
    }

    /// The lane steps for `route`'s current connection, when the desktop reaches paired
    /// servers' lanes and holds a connection to this one.
    fn remote_control(
        &self,
        route: &DirectRouteId,
        cx: &App,
    ) -> Option<(Arc<dyn RemoteMachineControl>, MachineConnection)> {
        let source = installed(cx)?;
        let core = self.direct_routes.as_ref()?.connections.core(route)?;
        Some((source(core.clone()), core))
    }

    /// Whether `route` can take a lane step now: SpaceTerm holds a connection to it that is
    /// connected, or that the server refused only for want of a protocol in common, which the
    /// lane still speaks.
    pub(super) fn remote_ready(&self, route: &DirectRouteId, cx: &App) -> bool {
        self.remote_reachable(route, cx)
            && self.remote(route).is_none_or(|admin| admin.work.is_none())
    }

    /// Whether `route` is connected, or refused only for want of a work protocol in common,
    /// which the service lane still speaks.
    pub(super) fn remote_lane_answers(&self, route: &DirectRouteId) -> bool {
        let status = self.remote_route_status(route);
        matches!(
            status,
            Some(
                DirectRouteStatus::Connected
                    | DirectRouteStatus::Refused(RefusalReason::Incompatible)
            )
        )
    }

    /// The lane steps for `route` over the handle whose service lane answers, which SpaceTerm
    /// keeps also while the Core refuses this desktop's work protocol. `None` while the route's
    /// lane doesn't answer.
    pub(super) fn remote_lane(
        &self,
        route: &DirectRouteId,
        cx: &App,
    ) -> Option<(Arc<dyn RemoteMachineControl>, MachineConnection)> {
        if !self.remote_lane_answers(route) {
            return None;
        }
        let source = installed(cx)?;
        let core = self.direct_routes.as_ref()?.connections.service(route)?;
        Some((source(core.clone()), core))
    }

    /// `route`'s connection status now.
    pub(super) fn remote_route_status(&self, route: &DirectRouteId) -> Option<DirectRouteStatus> {
        self.saved_direct_machines()
            .into_iter()
            .find(|(saved, _, _)| saved == route)
            .map(|(_, status, _)| status)
    }

    /// The handle `route`'s service lane answers on now, if SpaceTerm holds one.
    pub(super) fn remote_lane_handle(&self, route: &DirectRouteId) -> Option<MachineConnection> {
        self.direct_routes.as_ref()?.connections.service(route)
    }

    /// Whether SpaceTerm reaches `route`'s service lane over a connection it holds, whatever
    /// the card is doing.
    pub(super) fn remote_reachable(&self, route: &DirectRouteId, cx: &App) -> bool {
        self.remote_lane_answers(route)
            && installed(cx).is_some()
            && self
                .direct_routes
                .as_ref()
                .is_some_and(|rows| rows.connections.core(route).is_some())
    }

    /// The step underway on `route`, if any.
    pub(super) fn remote_work(&self, route: &DirectRouteId) -> Option<&Work> {
        self.remote(route)?.work.as_ref()
    }

    /// `route`'s lane work, with a reading only while SpaceTerm's connection is still the link
    /// it was read over. Once the connection is replaced or reconnects, the facts it observes
    /// take precedence.
    fn current_reading(&self, route: &DirectRouteId) -> Option<&RouteAdmin> {
        let admin = self.remote(route)?;
        let (read_over, link) = admin.read_over.as_ref()?;
        let current = self.direct_routes.as_ref()?.connections.core(route)?;
        (read_over.same_handle(&current) && *link == current.link_generation()).then_some(admin)
    }

    /// Why Remove Machine can't uninstall SpaceTerm Core on `route` over its lane, once a reading
    /// or a refusal has shown its Core lacks the capability, as the ⋯ menu notes it above the
    /// entry. The card's footnote says the full sentence after a refusal.
    pub(super) fn remote_removal_blocked(&self, route: &DirectRouteId) -> Option<SharedString> {
        let read_too_old = self
            .current_reading(route)
            .and_then(|admin| admin.status.as_ref())
            .is_some_and(|status| !uninstalls(status.lane_major));
        let refused = matches!(
            self.remote(route).and_then(|admin| admin.ended.as_ref()),
            Some(Ended::Refused(RemoteFailure::Unsupported))
        );
        (read_too_old || refused).then(|| REMOVAL_NEEDS_UPDATE.into())
    }

    /// The verb of a change underway on `route`, which the Server row names under its label.
    pub(super) fn remote_operation(&self, route: &DirectRouteId) -> Option<&'static str> {
        match self.remote_work(route)? {
            Work::Removing => Some("Removing\u{2026}"),
            Work::Reading | Work::Preparing(_) | Work::Confirming => None,
        }
    }

    /// Whether a read or a short preview of `route` is underway, which the state shows as
    /// Checking.
    pub(super) fn remote_reading(&self, route: &DirectRouteId) -> bool {
        matches!(self.remote_work(route), Some(Work::Reading))
    }

    /// The change underway on `route`, as the Server row names it once it runs long.
    pub(super) fn remote_progress(&self, route: &DirectRouteId) -> Option<SharedString> {
        match self.remote_work(route)? {
            Work::Removing => Some("Uninstalling SpaceTerm Core\u{2026}".into()),
            Work::Reading | Work::Preparing(_) | Work::Confirming => None,
        }
    }

    /// What `route`'s card explains about its last lane step, if anything.
    pub(super) fn remote_message(
        &self,
        route: &DirectRouteId,
        name: &str,
    ) -> Option<(SharedString, CaptionTone)> {
        let admin = self.remote(route)?;
        if let Some(ended) = &admin.ended {
            let (text, tone) = ended_message(name, ended);
            return Some((text.into(), tone));
        }
        if let Some((act, settlement)) = admin.earlier.as_ref() {
            let (text, tone) = earlier_message(name, act, settlement);
            return Some((text.into(), tone));
        }
        // A reading that shows a Core too old to uninstall itself says why Remove Machine is
        // unavailable.
        self.remote_removal_blocked(route)
            .map(|_| (uninstall_unsupported(name).into(), CaptionTone::Guidance))
    }

    /// Reads `route`'s Status and update check over its lane, as Check Now asks.
    pub(super) fn read_remote(&mut self, route: DirectRouteId, cx: &mut Context<Self>) {
        if !self.remote_ready(&route, cx) {
            return;
        }
        let Some((control, core)) = self.remote_control(&route, cx) else {
            return;
        };
        // Taken before the read, so a link that changes while it runs leaves it stale.
        let read_over = (core.clone(), core.link_generation());
        let task = cx.spawn(async move |settings, cx| {
            let read = cx
                .background_spawn(async move { control.read().await })
                .await;
            let _ = settings.update(cx, |settings, cx| {
                let admin = settings.remote_mut(route);
                admin.work = None;
                match read {
                    Ok(reading) => {
                        admin.status = Some(reading.status);
                        admin.read_over = Some(read_over);
                        admin.earlier = earlier(&reading.settled);
                    }
                    Err(failure) => admin.ended = Some(Ended::Refused(failure)),
                }
                cx.notify();
            });
        });
        let admin = self.remote_mut(route);
        admin.work = Some(Work::Reading);
        admin.ended = None;
        admin.earlier = None;
        admin._task = Some(task);
        cx.notify();
    }

    /// Asks `route`'s server to preview `change`, then asks the person to confirm exactly what
    /// the server previewed, in the Settings window `window`.
    pub(super) fn request_remote_change(
        &mut self,
        route: DirectRouteId,
        change: Change,
        window: AnyWindowHandle,
        cx: &mut Context<Self>,
    ) {
        if !self.remote_ready(&route, cx) {
            return;
        }
        let Some((control, _)) = self.remote_control(&route, cx) else {
            return;
        };
        let task = cx.spawn(async move |settings, cx| {
            let prepared = cx
                .background_spawn(async move { control.prepare(change) })
                .await;
            let _ = settings.update(cx, |settings, cx| {
                let admin = settings.remote_mut(route);
                match prepared {
                    Ok(prepared) => {
                        admin.earlier = earlier(&prepared.settled);
                        admin.work = Some(Work::Confirming);
                        settings.confirm_remote(route, prepared.preview, window, cx);
                    }
                    Err(failure) => {
                        admin.work = None;
                        admin.ended = Some(Ended::Refused(failure));
                    }
                }
                cx.notify();
            });
        });
        let admin = self.remote_mut(route);
        admin.work = Some(Work::Preparing(change));
        admin.ended = None;
        admin.earlier = None;
        admin._task = Some(task);
        cx.notify();
    }

    /// Asks before the previewed change. Cancel is the default, so Return and Escape leave the
    /// server as it is; the unused preview expires on the server.
    fn confirm_remote(
        &mut self,
        route: DirectRouteId,
        preview: Preview,
        window: AnyWindowHandle,
        cx: &mut Context<Self>,
    ) {
        let name = self.machine_name(&super::machine_list::MachineChoice::Direct(route));
        let confirmation = confirmation(&name, preview.effects.ends_sessions);
        let owner = cx.weak_entity();
        let entity = cx.entity();
        // The preview arrived outside any window update, so the alert is presented through the
        // Settings window it belongs to.
        cx.defer(move |cx| {
            let presented = window.update(cx, |_, window, cx| {
                entity.update(cx, |_, cx| {
                    let alert = Alert::new(
                        ModalId::new("settings-remote-server-change"),
                        confirmation.title,
                        confirmation.message.clone(),
                        confirmation.detail.clone(),
                        vec![
                            ModalAction::new(
                                true,
                                confirmation.confirm.clone(),
                                ModalActionRole::Affirmative,
                                CONFIRM_SELECTOR,
                            )
                            .with_intent(ModalActionIntent::Destructive)
                            .with_emphasis(ModalActionEmphasis::Prominent),
                            ModalAction::new(
                                false,
                                "Cancel",
                                ModalActionRole::Cancel,
                                CANCEL_SELECTOR,
                            ),
                        ],
                    )
                    .intent(AlertIntent::Critical);
                    let result = alert.present(window, cx, move |outcome, cx| {
                        let confirmed = matches!(
                            outcome,
                            AlertOutcome::Activated {
                                action_id: true,
                                ..
                            }
                        );
                        let _ = owner.update(cx, |settings, cx| {
                            settings.remote_mut(route).work = None;
                            if confirmed {
                                settings.perform_remote(route, preview, cx);
                            }
                            cx.notify();
                        });
                    });
                    if result.is_err() {
                        eprintln!("failed to present the paired machine change confirmation");
                    }
                    result.is_ok()
                })
            });
            // An alert that could not be presented asks nothing, so the card is free again.
            if !presented.unwrap_or(false) {
                entity.update(cx, |settings, cx| {
                    settings.remote_mut(route).work = None;
                    cx.notify();
                });
            }
        });
    }

    /// Executes the change the person confirmed and follows it until it settles. The server
    /// refuses it if what its preview observed has changed.
    fn perform_remote(&mut self, route: DirectRouteId, preview: Preview, cx: &mut Context<Self>) {
        let Some((control, _)) = self.remote_control(&route, cx) else {
            let admin = self.remote_mut(route);
            admin.ended = Some(Ended::Refused(RemoteFailure::Unreachable));
            return;
        };
        let task = cx.spawn(async move |settings, cx| {
            let performed = cx
                .background_spawn(async move { control.perform(preview) })
                .await;
            let _ = settings.update(cx, |settings, cx| {
                let removed = matches!(
                    &performed,
                    Ok(performed) if uninstall_started(&performed.outcome)
                );
                if removed {
                    // The Core's uninstall started, which revokes every pairing, so the machine
                    // leaves this computer too. Anything less keeps the route, its key and the
                    // pending operation, so a later check can settle it.
                    settings.remote_admin.routes.remove(&route);
                    settings.forget_machine(route, cx);
                    return;
                }
                let admin = settings.remote_mut(route);
                admin.work = None;
                match performed {
                    Ok(performed) => {
                        admin.earlier = earlier(&performed.settled);
                        admin.ended = Some(Ended::Changed(settlement(&performed.outcome)));
                        // The server changed, so what the last read said no longer holds.
                        admin.status = None;
                        admin.read_over = None;
                    }
                    Err(failure) => admin.ended = Some(Ended::Refused(failure)),
                }
                cx.notify();
            });
        });
        let admin = self.remote_mut(route);
        admin.work = Some(Work::Removing);
        admin.ended = None;
        admin._task = Some(task);
        cx.notify();
    }
}

#[cfg(test)]
pub(super) mod testing {
    use std::sync::Mutex;

    use super::*;

    /// Lane steps whose answers a test sets and whose requests it records.
    pub(in crate::ui::settings_window) struct ScriptedRemote {
        pub(in crate::ui::settings_window) read: Mutex<Result<Reading, RemoteFailure>>,
        pub(in crate::ui::settings_window) prepare: Mutex<Result<Prepared, RemoteFailure>>,
        pub(in crate::ui::settings_window) perform: Mutex<Result<Performed, RemoteFailure>>,
        pub(in crate::ui::settings_window) prepared: Mutex<Vec<Change>>,
        pub(in crate::ui::settings_window) performed: Mutex<Vec<Preview>>,
        /// The Machine's Command Line Tool.
        pub(in crate::ui::settings_window) launcher:
            Arc<crate::command_line_tool::testing::ScriptedFiles>,
    }

    impl ScriptedRemote {
        pub(in crate::ui::settings_window) fn new() -> Arc<Self> {
            Arc::new(Self {
                read: Mutex::new(Err(RemoteFailure::Unreachable)),
                prepare: Mutex::new(Err(RemoteFailure::Unreachable)),
                perform: Mutex::new(Err(RemoteFailure::Unreachable)),
                prepared: Mutex::default(),
                performed: Mutex::default(),
                launcher: crate::command_line_tool::testing::ScriptedFiles::new(Ok(
                    Launcher::Missing,
                )),
            })
        }

        /// Makes this the desktop's lane steps for every paired server.
        pub(in crate::ui::settings_window) fn install(self: &Arc<Self>, cx: &mut App) {
            let scripted = Arc::clone(self);
            install(
                Arc::new(move |_| Arc::clone(&scripted) as Arc<dyn RemoteMachineControl>),
                cx,
            );
        }
    }

    impl RemoteMachineControl for ScriptedRemote {
        fn read(&self) -> ReadAnswer<'_> {
            Box::pin(async move { self.read.lock().unwrap().clone() })
        }

        fn prepare(&self, change: Change) -> Result<Prepared, RemoteFailure> {
            self.prepared.lock().unwrap().push(change);
            self.prepare.lock().unwrap().clone()
        }

        fn perform(&self, preview: Preview) -> Result<Performed, RemoteFailure> {
            self.performed.lock().unwrap().push(preview);
            self.perform.lock().unwrap().clone()
        }

        fn command_line_tool(&self) -> Arc<dyn LauncherFiles> {
            Arc::clone(&self.launcher) as Arc<dyn LauncherFiles>
        }
    }
}

#[cfg(test)]
#[path = "remote_admin_tests.rs"]
mod tests;
