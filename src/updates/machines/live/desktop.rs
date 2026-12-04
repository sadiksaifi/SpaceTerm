//! The desktop's [`Sources`]: This Mac's or This Computer's account Core through the service
//! manager and the account-local lane, and each paired Machine, across every Saved Connection to
//! it, from the direct connection registry through its own service lane.
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use spaceterm_core::protocol::capability::Unavailable;
use spaceterm_core::protocol::version::{self as protocol, Incompatible, ProtocolVersion};
use spaceterm_core::service::control::Controller;
use spaceterm_core::service::lane::admin;
use spaceterm_core::service::lane::client::{self as lane_client, LaneError, Session};
use spaceterm_core::service::lane::{LaneAction, LaneReply, LaneRequest, WAIT_FACTS_LIMIT};
use spaceterm_core::service::{Service, ServiceStatus};

use super::{
    Changed, ExecuteReport, Known, LaneChange, Machine, MachineLane, Observed, Reach, Sources,
    Watching, failure_of_code,
};
use crate::direct_connections::{
    DirectConnections, DirectRouteId, DirectRouteStatus, RefusalReason,
};
use crate::machine_connection::{CoreError, MachineConnection};
use crate::updates::machines::{ActionFailure, MachineId, MachineUpdatesError, ServiceOperation};
use crate::updates::push::{self, EmbeddedCore};

/// How long `WaitFacts` may take beyond the Core's own limit before the lane gives up.
const WAIT_MARGIN: Duration = Duration::from_secs(10);
/// The thread a cancellable long poll's lane I/O runs on.
const WAIT_IO: &str = "spaceterm-machine-wait";

#[cfg(target_os = "macos")]
const THIS_MACHINE: &str = "This Mac";
#[cfg(not(target_os = "macos"))]
const THIS_MACHINE: &str = "This Computer";

pub(crate) struct DesktopSources {
    /// The account Core's service and its lane handle. None when the identity has no service
    /// paths.
    local: Option<(Controller, MachineConnection)>,
    /// The desktop build's identity, whose ledger confirms a local Stop once its lane closed.
    identity: String,
    direct: DirectConnections,
}

impl DesktopSources {
    /// The Machines of the desktop build `identity` and its paired routes. Nothing is read
    /// until [`Sources::known`] or [`Sources::watch`].
    pub(crate) fn new(identity: &str, direct: DirectConnections) -> Self {
        let local = Service::for_identity(identity)
            .ok()
            .zip(MachineConnection::for_identity(identity).ok())
            .map(|(service, core)| (Controller::new(service), core));
        Self {
            local,
            identity: identity.to_owned(),
            direct,
        }
    }
}

impl Sources for DesktopSources {
    fn known(&self) -> Vec<Known> {
        let mut known = Vec::new();
        if let Some((controller, core)) = &self.local {
            let installed = controller.status().is_ok_and(|status| status.installed);
            if installed && let Ok(id) = core.machine_id() {
                let core = core.clone();
                let identity = self.identity.clone();
                known.push(Known {
                    id,
                    name: THIS_MACHINE.into(),
                    local: true,
                    machine: Arc::new(LocalMachine {
                        ledger: Some(identity.clone()),
                        service: Arc::new(controller.clone()),
                        connect: Arc::new(move || {
                            let lane = CoreLane::local(core.clone(), identity.clone());
                            let work = lane.work()?;
                            Ok((Arc::new(lane) as Arc<dyn MachineLane>, work))
                        }),
                    }),
                });
            }
        }
        let mut routes: Vec<(MachineId, String, DirectRouteId)> = self
            .direct
            .routes()
            .into_iter()
            .filter_map(|(route, _)| {
                let saved = self.direct.route(&route)?;
                Some((saved.paired.pin.core, saved.label, route))
            })
            .collect();
        routes.sort_by(|a, b| a.1.cmp(&b.1).then(a.2.cmp(&b.2)));
        known.extend(paired_machines(&self.direct, routes));
        known
    }

    fn watch(&self, changed: Changed) -> Result<Watching, MachineUpdatesError> {
        let routes = self.direct.subscribe();
        let followed = {
            let routes = routes.clone();
            let changed = Arc::clone(&changed);
            std::thread::Builder::new()
                .name("spaceterm-machine-routes".into())
                .spawn(move || {
                    while routes.recv_blocking().is_ok() {
                        if !changed() {
                            break;
                        }
                    }
                })
        };
        if followed.is_err() {
            self.direct.close_subscription(&routes);
            return Err(MachineUpdatesError::Unavailable);
        }
        let mut watching = DesktopWatching {
            direct: self.direct.clone(),
            routes,
            service: None,
        };
        if let Some((controller, _)) = &self.local {
            let directories = controller
                .state_directories()
                .map(std::path::Path::to_path_buf)
                .to_vec();
            let process = controller.clone();
            let service = super::service_changes::follow(
                crate::platform::service_watch,
                directories,
                move || process.core_process().ok().flatten(),
                move || changed(),
            )
            .map_err(|_| MachineUpdatesError::Unavailable)?;
            watching.service = Some(service);
        }
        Ok(Box::new(watching))
    }
}

/// The desktop's watches, which end when dropped: the route subscription closes, which ends
/// its thread's wait, and the service watch's stop pipe closes.
struct DesktopWatching {
    direct: DirectConnections,
    routes: async_channel::Receiver<()>,
    service: Option<super::service_changes::Following>,
}

impl Drop for DesktopWatching {
    fn drop(&mut self) {
        self.direct.close_subscription(&self.routes);
    }
}

/// One Machine per Machine ID, named for the first of its routes in `routes`' order.
fn paired_machines(
    direct: &DirectConnections,
    routes: Vec<(MachineId, String, DirectRouteId)>,
) -> Vec<Known> {
    let mut known: Vec<(MachineId, String, Vec<DirectRouteId>)> = Vec::new();
    for (id, label, route) in routes {
        match known.iter_mut().find(|(known, _, _)| *known == id) {
            Some((_, _, routes)) => routes.push(route),
            None => known.push((id, label, vec![route])),
        }
    }
    known
        .into_iter()
        .map(|(id, label, routes)| Known {
            id,
            name: label.into(),
            local: false,
            machine: Arc::new(PairedMachine {
                routes: Arc::new(RegistryRoutes(direct.clone())),
                ids: routes,
            }),
        })
        .collect()
}

/// What This Mac's or This Computer's service manager reports and does.
pub(crate) trait LocalService: Send + Sync {
    fn status(&self) -> Result<ServiceStatus, CoreError>;
    fn start(&self) -> Result<(), CoreError>;
}

impl LocalService for Controller {
    fn status(&self) -> Result<ServiceStatus, CoreError> {
        Controller::status(self)
    }

    fn start(&self) -> Result<(), CoreError> {
        Controller::start(self).map(drop)
    }
}

/// Opens the local Core's lane and learns whether it shares a work major.
type Connect = Arc<
    dyn Fn() -> Result<(Arc<dyn MachineLane>, Result<(), Incompatible>), ActionFailure>
        + Send
        + Sync,
>;

/// This Mac's or This Computer's account Core.
pub(crate) struct LocalMachine {
    pub(crate) service: Arc<dyn LocalService>,
    pub(crate) connect: Connect,
    /// The desktop build's identity, whose ledger records a Stop's outcome after its Core
    /// exited.
    pub(crate) ledger: Option<String>,
}

impl Machine for LocalMachine {
    fn reach(&self) -> Reach {
        match self.service.status() {
            // A deliberately stopped Core is read from the service manager alone.
            Ok(status) if status.installed && status.stopped => Reach::Stopped,
            Ok(status) if status.installed => match (self.connect)() {
                Ok((lane, work)) => Reach::Lane {
                    lane,
                    work,
                    refused: false,
                },
                Err(ActionFailure::Unavailable(Unavailable::ClientTooOld)) => {
                    Reach::Incompatible(Incompatible::CallerTooOld)
                }
                Err(ActionFailure::Unavailable(Unavailable::CoreTooOld)) => {
                    Reach::Incompatible(Incompatible::ListenerTooOld)
                }
                Err(_) => Reach::Offline,
            },
            Err(CoreError::IncompatibleState) => Reach::Incompatible(Incompatible::CallerTooOld),
            Err(CoreError::IncompatibleProtocol(incompatible)) => Reach::Incompatible(incompatible),
            _ => Reach::Offline,
        }
    }

    fn start(&self) -> Result<(), ActionFailure> {
        self.service.start().map_err(|error| core_failure(&error))
    }

    /// The account-local lane has no backoff: every reach dials again.
    fn retry(&self) {}

    /// The account-local lane needs no connection: every reach dials it.
    fn connect(&self) {}

    fn connecting(&self) -> bool {
        false
    }

    fn resolve_offline(&self, operation: &str) -> Option<Result<(), ActionFailure>> {
        let identity = self.ledger.as_deref()?;
        Some(ledger_outcome(identity, operation))
    }
}

/// What the ledger of the build `identity` records about `operation` now. `Unconfirmed` while it
/// has not settled, or the ledger is unreadable or busy.
fn ledger_outcome(identity: &str, operation: &str) -> Result<(), ActionFailure> {
    use spaceterm_core::service::operations::{Ledger, OperationId, State};
    let id = OperationId::parse(operation).ok_or(ActionFailure::Unconfirmed)?;
    let state = Ledger::open(identity)
        .and_then(|ledger| ledger.resolve_now(&id))
        .ok()
        .flatten()
        .map(|record| record.state);
    match state {
        Some(State::Done) => Ok(()),
        Some(State::Failed { code, detail }) => {
            Err(failure_of_code(detail.as_deref().unwrap_or(&code)))
        }
        Some(State::NotPerformed(_)) => Err(ActionFailure::Failed),
        _ => Err(ActionFailure::Unconfirmed),
    }
}

/// What the route registry reports about one Saved Connection.
pub(crate) trait Routes: Send + Sync {
    fn status(&self, route: &DirectRouteId) -> Option<DirectRouteStatus>;
    /// A handle whose service lane answers, while the route is connected or the Core refuses
    /// only this desktop's work protocol.
    fn lane(&self, route: &DirectRouteId) -> Option<Arc<dyn RouteLane>>;
    /// Tries the route again now, without the backoff its earlier failures earned.
    fn retry_now(&self, route: &DirectRouteId);
    /// Connects the saved route, marking it active, as the person's Connect does.
    fn connect(&self, route: &DirectRouteId);
    /// The outcome of `operation` the route's own Client Identity kept when any surface of this
    /// desktop acknowledged its receipt, read from this computer without connecting. None when
    /// it kept none or its record can't be read.
    fn kept(&self, route: &DirectRouteId, operation: &str) -> Option<Result<(), ActionFailure>>;
}

/// A route's service lane, and the work version its Core offered at admission.
pub(crate) trait RouteLane: MachineLane {
    fn offered_work(&self) -> Result<ProtocolVersion, ActionFailure>;
}

struct RegistryRoutes(DirectConnections);

impl Routes for RegistryRoutes {
    fn status(&self, route: &DirectRouteId) -> Option<DirectRouteStatus> {
        self.0.status(route)
    }

    fn lane(&self, route: &DirectRouteId) -> Option<Arc<dyn RouteLane>> {
        Some(Arc::new(CoreLane::paired(self.0.service(route)?, *route)))
    }

    fn kept(&self, route: &DirectRouteId, operation: &str) -> Option<Result<(), ActionFailure>> {
        let pending = self.0.storage(route)?.service_operations().ok()?;
        let receipt = pending
            .kept_by(operation, Instant::now() + admin::REQUEST_LIMIT)
            .ok()??;
        Some(receipt_outcome(&receipt))
    }

    fn retry_now(&self, route: &DirectRouteId) {
        self.0.retry_now(route);
    }

    fn connect(&self, route: &DirectRouteId) {
        self.0.connect(route);
    }
}

/// A paired Machine, reached through whichever of its Saved Connections answers now.
pub(crate) struct PairedMachine {
    pub(crate) routes: Arc<dyn Routes>,
    /// Its routes, in the order they are tried.
    pub(crate) ids: Vec<DirectRouteId>,
}

impl Machine for PairedMachine {
    fn reach(&self) -> Reach {
        // A connected route shares the work major. Only when none does is a route whose Core
        // refuses this desktop's work protocol used, over the service lane alone.
        let connected = self
            .ids
            .iter()
            .filter(|route| self.routes.status(route) == Some(DirectRouteStatus::Connected))
            .find_map(|route| self.routes.lane(route));
        if let Some(lane) = connected {
            return Reach::Lane {
                lane: lane as Arc<dyn MachineLane>,
                work: Ok(()),
                refused: false,
            };
        }
        let incompatible = self
            .ids
            .iter()
            .filter(|route| {
                self.routes.status(route)
                    == Some(DirectRouteStatus::Refused(RefusalReason::Incompatible))
            })
            .find_map(|route| self.routes.lane(route));
        let Some(lane) = incompatible else {
            return Reach::Offline;
        };
        match lane.offered_work() {
            Ok(offered) => Reach::Lane {
                work: work_with(offered),
                lane: lane as Arc<dyn MachineLane>,
                refused: true,
            },
            Err(ActionFailure::Unavailable(Unavailable::ClientTooOld)) => {
                Reach::Incompatible(Incompatible::CallerTooOld)
            }
            Err(ActionFailure::Unavailable(Unavailable::CoreTooOld)) => {
                Reach::Incompatible(Incompatible::ListenerTooOld)
            }
            Err(_) => Reach::Offline,
        }
    }

    fn start(&self) -> Result<(), ActionFailure> {
        // A paired Core is started on its own computer.
        Err(ActionFailure::Failed)
    }

    fn retry(&self) {
        for route in &self.ids {
            self.routes.retry_now(route);
        }
    }

    /// Connects each route the person could Connect or Resume on the Machine card. A connected
    /// or connecting route is left as it is, and a route its Core revoked or refused as
    /// incompatible offers no connection.
    fn connect(&self) {
        for route in &self.ids {
            match self.routes.status(route) {
                Some(
                    DirectRouteStatus::Connected
                    | DirectRouteStatus::Connecting
                    | DirectRouteStatus::Refused(
                        RefusalReason::Revoked | RefusalReason::Incompatible,
                    ),
                )
                | None => {}
                Some(DirectRouteStatus::Reconnecting) => self.routes.retry_now(route),
                Some(_) => self.routes.connect(route),
            }
        }
    }

    /// Only the route that admitted `operation` answers for it: first from the outcome its
    /// Client Identity kept, which needs no connection, then from the Core over that route
    /// alone. Another route to the same Core is another Client Identity, so its answer is never
    /// taken for this one.
    fn resolve(&self, operation: &ServiceOperation) -> Result<(), ActionFailure> {
        let Some(route) = operation.route().filter(|route| self.ids.contains(route)) else {
            return Err(ActionFailure::Unconfirmed);
        };
        if let Some(outcome) = self.routes.kept(route, operation.id()) {
            return outcome;
        }
        match self.routes.lane(route) {
            Some(lane) => lane.resolve(operation.id()),
            None => Err(ActionFailure::Unconfirmed),
        }
    }

    fn connecting(&self) -> bool {
        self.ids.iter().any(|route| {
            matches!(
                self.routes.status(route),
                Some(
                    DirectRouteStatus::Connecting
                        | DirectRouteStatus::Reconnecting
                        | DirectRouteStatus::Connected
                )
            )
        })
    }
}

/// Whether this desktop shares a work major with a Core that listens with `offered`, and if
/// not, which side is too old. This is the negotiation the Core runs at work admission.
pub(crate) fn work_with(offered: ProtocolVersion) -> Result<(), Incompatible> {
    let mine: Vec<ProtocolVersion> = std::iter::once(protocol::WORK)
        .chain(protocol::PREVIOUS_WORK)
        .collect();
    protocol::negotiate(&mine, offered).map(drop)
}

/// One Core's service lane through its [`MachineConnection`].
struct CoreLane {
    core: MachineConnection,
    /// The connection the latest read answered on, reused by the next `WaitFacts`.
    session: Mutex<Option<Session>>,
    /// The identity of this computer's own Core, whose ledger records a Stop's outcome once the
    /// Core closed the lane. None for a paired Machine, which never stops over its lane.
    ledger: Option<String>,
    /// The paired route the lane reaches the Core through. None for the account-local lane.
    route: Option<DirectRouteId>,
}

/// How often a local Stop reads its ledger record while it waits for the outcome.
const LEDGER_POLL: Duration = Duration::from_millis(250);

impl CoreLane {
    fn new(core: MachineConnection) -> Self {
        Self {
            core,
            session: Mutex::new(None),
            ledger: None,
            route: None,
        }
    }

    /// A paired Core reached through `route`.
    fn paired(core: MachineConnection, route: DirectRouteId) -> Self {
        Self {
            route: Some(route),
            ..Self::new(core)
        }
    }

    /// This computer's own Core, of the build `identity`.
    fn local(core: MachineConnection, identity: String) -> Self {
        Self {
            ledger: Some(identity),
            ..Self::new(core)
        }
    }

    /// The outcome of the Stop `operation`, once SpaceTerm Core closed its lane: the helper
    /// records it in the ledger after the Core exited. A closed lane alone proves nothing about
    /// native cleanup, so without a terminal record by `deadline` the outcome stays unconfirmed.
    fn confirm_stop(&self, operation: &str, deadline: Instant) -> Result<(), ActionFailure> {
        let Some(identity) = &self.ledger else {
            return Err(ActionFailure::Unconfirmed);
        };
        loop {
            match ledger_outcome(identity, operation) {
                Err(ActionFailure::Unconfirmed) if Instant::now() + LEDGER_POLL < deadline => {
                    std::thread::sleep(LEDGER_POLL);
                }
                outcome => return outcome,
            }
        }
    }

    fn open(&self) -> Result<Session, ActionFailure> {
        self.core
            .service_lane()
            .and_then(|lane| lane.session())
            .map_err(|error| core_failure(&error))
    }

    /// Whether the Core shares a work major with this desktop, from its admission Offer.
    fn work(&self) -> Result<Result<(), Incompatible>, ActionFailure> {
        self.offered_work().map(work_with)
    }

    fn kept(&self) -> Result<Session, ActionFailure> {
        let kept = self
            .session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        match kept {
            Some(session) => Ok(session),
            None => self.open(),
        }
    }

    fn keep(&self, session: Session) {
        *self.session.lock().unwrap_or_else(|e| e.into_inner()) = Some(session);
    }
}

/// Whether `session`'s Core answers the detailed update facts.
fn detailed(session: &Session) -> bool {
    session.selected().minor >= spaceterm_core::update::facts::MINOR_DETAILED_FACTS
}

fn facts_of(reply: LaneReply) -> Result<Observed, ActionFailure> {
    match reply {
        LaneReply::Facts { boot, facts } => {
            facts.validate().map_err(|_| ActionFailure::Failed)?;
            Ok(Observed {
                boot,
                facts: *facts,
                detailed: None,
            })
        }
        LaneReply::DetailedFacts { boot, detailed } => {
            detailed.validate().map_err(|_| ActionFailure::Failed)?;
            Ok(Observed {
                boot,
                facts: detailed.facts.clone(),
                detailed: Some(*detailed),
            })
        }
        _ => Err(ActionFailure::Failed),
    }
}

impl RouteLane for CoreLane {
    /// Admits a lane session, kept for the next read, so the Core's Offer is current.
    fn offered_work(&self) -> Result<ProtocolVersion, ActionFailure> {
        let session = self.kept()?;
        self.keep(session);
        self.core
            .core_versions()
            .map(|versions| versions.work)
            .ok_or(ActionFailure::Failed)
    }
}

impl MachineLane for CoreLane {
    fn facts(&self) -> Result<Observed, ActionFailure> {
        let mut session = self.kept()?;
        let request = if detailed(&session) {
            LaneRequest::DetailedFacts {}
        } else {
            LaneRequest::Facts {}
        };
        let reply = session
            .call(&request, Instant::now() + admin::REQUEST_LIMIT)
            .map_err(lane_failure)?;
        let observed = facts_of(reply)?;
        self.keep(session);
        Ok(observed)
    }

    fn wait_facts(
        &self,
        boot: &str,
        revision: u64,
        stale: &dyn Fn() -> bool,
    ) -> Result<Observed, ActionFailure> {
        let mut session = self.kept()?;
        let (boot, revision) = (boot.to_owned(), revision);
        let request = if detailed(&session) {
            LaneRequest::WaitDetailedFacts { boot, revision }
        } else {
            LaneRequest::WaitFacts { boot, revision }
        };
        let fixed = Instant::now() + WAIT_FACTS_LIMIT + WAIT_MARGIN;
        // The request runs on its own thread, so a change the sources report abandons it at
        // once. An abandoned request ends at its own deadline, and its connection with it.
        let (session, reply) = lane_client::within(
            WAIT_IO,
            &|| Some(if stale() { Instant::now() } else { fixed }),
            move || {
                let reply = session.call(&request, fixed);
                (session, reply)
            },
        )
        .ok_or(ActionFailure::Unreachable)?;
        let observed = facts_of(reply.map_err(lane_failure)?)?;
        self.keep(session);
        Ok(observed)
    }

    fn check(&self) -> Result<(), ActionFailure> {
        let mut session = self.kept()?;
        let reply = session
            .call(&LaneRequest::Check, Instant::now() + admin::STAGE_LIMIT)
            .map_err(lane_failure)?;
        facts_of(reply)?;
        self.keep(session);
        Ok(())
    }

    fn install(
        &self,
        build: Option<&EmbeddedCore>,
    ) -> Result<spaceterm_core::update::facts::UpdateFacts, ActionFailure> {
        let mut session = self.open()?;
        match build {
            Some(build) => push::push(&mut session, build, &mut |_, _| {}),
            None => match admin::install_from_feed(&mut session) {
                Ok((_, facts)) => Ok(facts),
                Err(LaneError::Code(code)) if code == "version_skipped" => Err(self
                    .facts()
                    .ok()
                    .and_then(|observed| observed.facts.skipped?.release())
                    .map_or(ActionFailure::Failed, ActionFailure::SteppingStoneSkipped)),
                Err(error) => Err(lane_failure(error)),
            },
        }
    }

    fn preview(
        &self,
        change: LaneChange,
        waiting: &(dyn Fn(bool) + Sync),
    ) -> Result<admin::Preview, ActionFailure> {
        let action = match change {
            LaneChange::Restart => LaneAction::Restart,
            LaneChange::Stop => LaneAction::Stop,
        };
        let lane = self
            .core
            .service_lane()
            .map_err(|error| core_failure(&error))?;
        let session = lane.session().map_err(|error| core_failure(&error))?;
        // Another operation, such as an update check, may hold SpaceTerm Core for a while. The
        // preview waits for it quietly rather than refusing at once.
        admin::preview_when_ready(
            &lane,
            session,
            action,
            Instant::now() + admin::BUSY_WAIT,
            &|| None,
            &mut |began| waiting(began),
        )
        .map(|(_, preview)| preview)
        .map_err(lane_failure)
    }

    /// Check Status reads the outcome any surface of this desktop kept for this Machine's route
    /// when it acknowledged the receipt, including Settings, before it asks the Core.
    fn route(&self) -> Option<DirectRouteId> {
        self.route
    }

    fn resolve(&self, operation: &str) -> Result<(), ActionFailure> {
        let Some(id) = spaceterm_core::service::operations::OperationId::parse(operation) else {
            return Err(ActionFailure::Unconfirmed);
        };
        let lane = self
            .core
            .service_lane()
            .map_err(|_| ActionFailure::Unconfirmed)?;
        let pending = self
            .core
            .service_operations()
            .map_err(|_| ActionFailure::Unconfirmed)?;
        match admin::check(&lane, &pending, &id, Instant::now() + admin::REQUEST_LIMIT) {
            Ok(lane_client::Leftover::Settled(receipt)) => receipt_outcome(&receipt),
            _ => Err(ActionFailure::Unconfirmed),
        }
    }

    fn execute(
        &self,
        preview: admin::Preview,
        report: &mut ExecuteReport,
        waiting: &(dyn Fn(bool) + Sync),
    ) -> Result<(), ActionFailure> {
        let wait = admin::wait(&preview.action);
        // One absolute deadline covers the wait for another operation, the action's settlement
        // and, for a Stop, confirming its native cleanup afterwards.
        let deadline = Instant::now() + admin::BUSY_WAIT + wait;
        let lane = self.core.service_lane_by(deadline).map_err(lane_failure)?;
        let pending = self
            .core
            .service_operations_by(deadline)
            .map_err(lane_failure)?;
        // Opening acknowledged these receipts, so their outcomes go to the surfaces that ask, even
        // when the connection failed after acknowledging them.
        let opened = admin::open(&lane, &pending, deadline);
        let settled = match &opened {
            Ok((_, settled)) => settled.as_slice(),
            Err(unopened) => unopened.settled.as_slice(),
        };
        report.settled = settled
            .iter()
            .map(|receipt| (receipt.operation.clone(), receipt_outcome(receipt)))
            .collect();
        let (session, _) = opened.map_err(|unopened| lane_failure(unopened.error))?;
        // The flow finishes on its own thread whatever the desktop does meanwhile, including
        // closing the window that asked. It waits for another operation that holds SpaceTerm
        // Core under the same approval, which SpaceTerm Core refuses as changed when what it
        // affects changed meanwhile.
        let outcome = admin::execute_approved(
            &lane,
            session,
            preview.action,
            preview.token,
            deadline,
            wait,
            &pending,
            &mut admin::Unshared,
            &mut || Ok(()),
            &|| None,
            &mut |began| waiting(began),
        )
        .map_err(lane_failure)?;
        report.operation = Some(match &outcome {
            lane_client::Outcome::Shutdown { operation, .. }
            | lane_client::Outcome::Unconfirmed { operation, .. } => operation.clone(),
            lane_client::Outcome::Settled { receipt, .. } => receipt.operation.clone(),
        });
        match (admin::verdict(&outcome), outcome) {
            (admin::Verdict::Done, _) => Ok(()),
            (admin::Verdict::Shutdown, lane_client::Outcome::Shutdown { operation, .. }) => {
                self.confirm_stop(&operation, deadline)
            }
            (admin::Verdict::Failed(Some(code)), _) => Err(failure_of_code(&code)),
            (admin::Verdict::Failed(None) | admin::Verdict::NotPerformed, _) => {
                Err(ActionFailure::Failed)
            }
            (admin::Verdict::Shutdown | admin::Verdict::Uncertain, _) => {
                Err(ActionFailure::Unconfirmed)
            }
        }
    }
}

/// What a settled receipt says about its operation.
fn receipt_outcome(
    receipt: &spaceterm_core::service::lane::LaneReceipt,
) -> Result<(), ActionFailure> {
    match admin::receipt_verdict(receipt) {
        admin::Verdict::Done => Ok(()),
        admin::Verdict::Failed(Some(code)) => Err(failure_of_code(&code)),
        admin::Verdict::Failed(None) | admin::Verdict::NotPerformed => Err(ActionFailure::Failed),
        admin::Verdict::Uncertain | admin::Verdict::Shutdown => Err(ActionFailure::Unconfirmed),
    }
}

fn core_failure(error: &CoreError) -> ActionFailure {
    match error {
        CoreError::IncompatibleProtocol(incompatible) => {
            return ActionFailure::Unavailable(match incompatible {
                Incompatible::CallerTooOld => Unavailable::ClientTooOld,
                Incompatible::ListenerTooOld => Unavailable::CoreTooOld,
            });
        }
        CoreError::IncompatibleState => {
            return ActionFailure::Unavailable(Unavailable::ClientTooOld);
        }
        _ => {}
    }
    failure_of_code(spaceterm_core::service::lane_codes::code(error))
}

fn lane_failure(error: LaneError) -> ActionFailure {
    match error {
        LaneError::Code(code) => failure_of_code(&code),
        // The Machine's facts changed since the push was offered.
        LaneError::BelowFloor(_) => ActionFailure::Changed,
        LaneError::Core(error) => core_failure(&error),
        // Neither was sent: the desktop sets no interrupt, and a deadline that passed first
        // dispatched nothing.
        LaneError::Interrupted | LaneError::Deadline => ActionFailure::Failed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use crate::updates::machines::live::Observed;

    struct Service(ServiceStatus);

    impl LocalService for Service {
        fn status(&self) -> Result<ServiceStatus, CoreError> {
            Ok(self.0)
        }

        fn start(&self) -> Result<(), CoreError> {
            Ok(())
        }
    }

    /// A lane that answers nothing and whose Core offered work major `major`.
    struct Lane {
        major: u16,
        /// The route the lane reaches its Core through, and each route whose Core Check Status
        /// asked, in order.
        route: Option<(DirectRouteId, Arc<Mutex<Vec<DirectRouteId>>>)>,
    }

    impl MachineLane for Lane {
        fn facts(&self) -> Result<Observed, ActionFailure> {
            Err(ActionFailure::Unreachable)
        }
        fn wait_facts(
            &self,
            _: &str,
            _: u64,
            _: &dyn Fn() -> bool,
        ) -> Result<Observed, ActionFailure> {
            Err(ActionFailure::Unreachable)
        }
        fn check(&self) -> Result<(), ActionFailure> {
            Ok(())
        }
        fn install(
            &self,
            _: Option<&EmbeddedCore>,
        ) -> Result<spaceterm_core::update::facts::UpdateFacts, ActionFailure> {
            Err(ActionFailure::Unreachable)
        }
        fn preview(
            &self,
            _: LaneChange,
            _: &(dyn Fn(bool) + Sync),
        ) -> Result<admin::Preview, ActionFailure> {
            Err(ActionFailure::Unreachable)
        }
        fn execute(
            &self,
            _: admin::Preview,
            _: &mut ExecuteReport,
            _: &(dyn Fn(bool) + Sync),
        ) -> Result<(), ActionFailure> {
            Ok(())
        }
        /// The Core answers that the operation was done.
        fn resolve(&self, _: &str) -> Result<(), ActionFailure> {
            let (route, asked) = self.route.as_ref().ok_or(ActionFailure::Unconfirmed)?;
            asked.lock().unwrap().push(*route);
            Ok(())
        }
        fn route(&self) -> Option<DirectRouteId> {
            self.route.as_ref().map(|(route, _)| *route)
        }
    }

    impl RouteLane for Lane {
        fn offered_work(&self) -> Result<ProtocolVersion, ActionFailure> {
            Ok(ProtocolVersion {
                major: self.major,
                minor: 0,
            })
        }
    }

    fn local(status: ServiceStatus, dialed: &Arc<AtomicUsize>) -> LocalMachine {
        let dialed = Arc::clone(dialed);
        LocalMachine {
            ledger: None,
            service: Arc::new(Service(status)),
            connect: Arc::new(move || {
                dialed.fetch_add(1, Ordering::SeqCst);
                Ok((
                    Arc::new(Lane {
                        major: 1,
                        route: None,
                    }) as Arc<dyn MachineLane>,
                    Ok(()),
                ))
            }),
        }
    }

    #[test]
    fn a_service_1_2_core_answers_the_facts_inside_its_detailed_facts() {
        use spaceterm_core::update::facts::{Platform, UpdateCheck, UpdateFacts, Version};
        let facts = UpdateFacts {
            revision: 3,
            platform: Platform::LinuxX86_64,
            running: Version::parse("0.11.4").unwrap(),
            pending: None,
            sessions: 2,
            operation: None,
            check: UpdateCheck::Never,
            skipped: None,
            last_failure: None,
        };
        let detailed = spaceterm_core::update::DetailedUpdateFacts {
            facts: facts.clone(),
            continuation: None,
            working: 1,
            restart: None,
        };
        let observed = facts_of(LaneReply::DetailedFacts {
            boot: "b1".into(),
            detailed: Box::new(detailed.clone()),
        })
        .unwrap();
        assert_eq!(observed.facts, facts);
        assert_eq!(observed.detailed, Some(detailed.clone()));
        let older = facts_of(LaneReply::Facts {
            boot: "b1".into(),
            facts: Box::new(facts),
        })
        .unwrap();
        assert_eq!(older.detailed, None);
        // More working Terminal Sessions than live ones break the bound.
        let inflated = spaceterm_core::update::DetailedUpdateFacts {
            working: 3,
            ..detailed
        };
        assert_eq!(
            facts_of(LaneReply::DetailedFacts {
                boot: "b1".into(),
                detailed: Box::new(inflated),
            }),
            Err(ActionFailure::Failed)
        );
    }

    #[test]
    fn incompatible_local_admission_keeps_the_update_direction() {
        for (failure, expected) in [
            (CoreError::IncompatibleState, Incompatible::CallerTooOld),
            (
                CoreError::IncompatibleProtocol(Incompatible::CallerTooOld),
                Incompatible::CallerTooOld,
            ),
            (
                CoreError::IncompatibleProtocol(Incompatible::ListenerTooOld),
                Incompatible::ListenerTooOld,
            ),
        ] {
            let machine = LocalMachine {
                ledger: None,
                service: Arc::new(Service(ServiceStatus {
                    installed: true,
                    enabled: true,
                    running: true,
                    stopped: false,
                })),
                connect: Arc::new(move || Err(core_failure(&failure))),
            };
            assert!(matches!(machine.reach(), Reach::Incompatible(actual) if actual == expected));
        }
    }

    struct OffInLoginItems;

    impl LocalService for OffInLoginItems {
        fn status(&self) -> Result<ServiceStatus, CoreError> {
            Ok(ServiceStatus {
                installed: true,
                enabled: true,
                running: false,
                stopped: true,
            })
        }

        fn start(&self) -> Result<(), CoreError> {
            Err(CoreError::LoginItemOff)
        }
    }

    /// The menu bar's Start reaches the service, which refuses a Core off in Login Items. The
    /// refusal stays typed, so the menu can open Login Items instead of reporting a failure.
    #[test]
    fn a_start_refused_by_login_items_stays_that_failure() {
        let machine = LocalMachine {
            ledger: None,
            service: Arc::new(OffInLoginItems),
            connect: Arc::new(|| Err(ActionFailure::Unreachable)),
        };
        assert_eq!(machine.start(), Err(ActionFailure::LoginItemOff));
    }

    /// A deliberately stopped local Core reads Stopped from the service manager and is never
    /// dialed; a running one is.
    #[test]
    fn a_stopped_local_core_is_read_from_the_service_manager_without_connecting() {
        let dialed = Arc::new(AtomicUsize::new(0));
        let stopped = local(
            ServiceStatus {
                installed: true,
                enabled: true,
                running: false,
                stopped: true,
            },
            &dialed,
        );
        assert!(matches!(stopped.reach(), Reach::Stopped));
        assert_eq!(dialed.load(Ordering::SeqCst), 0);

        let running = local(
            ServiceStatus {
                installed: true,
                enabled: true,
                running: true,
                stopped: false,
            },
            &dialed,
        );
        assert!(matches!(running.reach(), Reach::Lane { .. }));
        assert_eq!(dialed.load(Ordering::SeqCst), 1);
    }

    #[derive(Default)]
    struct FakeRoutes {
        routes: Vec<(DirectRouteId, DirectRouteStatus, Option<u16>)>,
        /// Each route `retry_now` was called for, in order.
        retried: Mutex<Vec<DirectRouteId>>,
        /// Each route `connect` was called for, in order.
        connected: Mutex<Vec<DirectRouteId>>,
        /// The outcome each route's own Client Identity kept, by operation.
        kept: Vec<(DirectRouteId, &'static str, Result<(), ActionFailure>)>,
        /// Each route whose Core Check Status asked, in order.
        asked: Arc<Mutex<Vec<DirectRouteId>>>,
    }

    impl Routes for FakeRoutes {
        fn status(&self, route: &DirectRouteId) -> Option<DirectRouteStatus> {
            self.routes
                .iter()
                .find(|(id, ..)| id == route)
                .map(|(_, s, _)| *s)
        }

        fn lane(&self, route: &DirectRouteId) -> Option<Arc<dyn RouteLane>> {
            let (_, status, major) = self.routes.iter().find(|(id, ..)| id == route)?;
            // A disconnected route holds no handle to its Core.
            if *status == DirectRouteStatus::Disconnected {
                return None;
            }
            Some(Arc::new(Lane {
                major: (*major)?,
                route: Some((*route, Arc::clone(&self.asked))),
            }))
        }

        fn kept(
            &self,
            route: &DirectRouteId,
            operation: &str,
        ) -> Option<Result<(), ActionFailure>> {
            self.kept
                .iter()
                .find(|(id, kept, _)| id == route && *kept == operation)
                .map(|(.., outcome)| *outcome)
        }

        fn retry_now(&self, route: &DirectRouteId) {
            self.retried.lock().unwrap().push(*route);
        }

        fn connect(&self, route: &DirectRouteId) {
            self.connected.lock().unwrap().push(*route);
        }
    }

    fn paired(routes: Vec<(DirectRouteId, DirectRouteStatus, Option<u16>)>) -> PairedMachine {
        paired_with(Arc::new(FakeRoutes {
            routes,
            ..FakeRoutes::default()
        }))
    }

    fn paired_with(routes: Arc<FakeRoutes>) -> PairedMachine {
        PairedMachine {
            ids: routes.routes.iter().map(|(id, ..)| *id).collect(),
            routes,
        }
    }

    /// Retrying a paired Machine retries every one of its Saved Connections now.
    #[test]
    fn retrying_a_paired_machine_retries_each_of_its_routes() {
        let routes = Arc::new(FakeRoutes {
            routes: vec![
                ([1; 32], DirectRouteStatus::Reconnecting, Some(1)),
                ([2; 32], DirectRouteStatus::Disconnected, Some(1)),
            ],
            ..FakeRoutes::default()
        });
        let machine = paired_with(Arc::clone(&routes));
        machine.retry();
        assert_eq!(*routes.retried.lock().unwrap(), [[1; 32], [2; 32]]);
    }

    /// Connect and Check connects each route the Machine card would offer Connect or Resume
    /// on, including one the person disconnected. It leaves a connected or connecting route,
    /// retries a reconnecting one, and connects no route its Core revoked or refused as
    /// incompatible.
    #[test]
    fn connecting_a_paired_machine_connects_only_routes_the_person_could_connect() {
        let routes = Arc::new(FakeRoutes {
            routes: vec![
                ([1; 32], DirectRouteStatus::Disconnected, Some(1)),
                ([2; 32], DirectRouteStatus::Connected, Some(1)),
                ([3; 32], DirectRouteStatus::Connecting, Some(1)),
                ([4; 32], DirectRouteStatus::Reconnecting, Some(1)),
                (
                    [5; 32],
                    DirectRouteStatus::Refused(RefusalReason::Revoked),
                    Some(1),
                ),
                ([6; 32], INCOMPATIBLE, Some(1)),
                ([7; 32], DirectRouteStatus::NeedsInteraction, Some(1)),
            ],
            ..FakeRoutes::default()
        });
        let machine = paired_with(Arc::clone(&routes));
        machine.connect();
        assert_eq!(*routes.connected.lock().unwrap(), [[1; 32], [7; 32]]);
        assert_eq!(*routes.retried.lock().unwrap(), [[4; 32]]);
        assert!(machine.connecting());
        assert!(!paired(vec![([1; 32], DirectRouteStatus::Disconnected, Some(1))]).connecting());
    }

    /// Route A admitted a Restart whose outcome nothing confirmed, and Settings, checking through
    /// A, kept its receipt before the Core forgot it. A then disconnects while route B to the same
    /// Core still answers. Check Status reads the outcome A's own Client Identity kept, without
    /// asking B's Core, which knows only B's Client Identity.
    #[test]
    fn check_status_after_failover_reads_the_admitting_routes_kept_outcome() {
        let (a, b) = ([1; 32], [2; 32]);
        let routes = Arc::new(FakeRoutes {
            routes: vec![
                (a, DirectRouteStatus::Disconnected, Some(1)),
                (b, DirectRouteStatus::Connected, Some(1)),
            ],
            kept: vec![(a, "restart-a", Err(ActionFailure::Failed))],
            ..FakeRoutes::default()
        });
        let machine = paired_with(Arc::clone(&routes));
        assert!(
            matches!(machine.reach(), Reach::Lane { lane, .. } if lane.route() == Some(b)),
            "B reaches the Core now"
        );
        assert_eq!(
            machine.resolve(&ServiceOperation::admitted("restart-a", Some(a))),
            Err(ActionFailure::Failed),
            "A's kept outcome"
        );
        // An operation A admitted that A kept nothing for stays unconfirmed while A is down,
        // and nothing B's Core says answers for it.
        assert_eq!(
            machine.resolve(&ServiceOperation::admitted("restart-other", Some(a))),
            Err(ActionFailure::Unconfirmed)
        );
        // An operation of no known route of this Machine is nobody's to answer.
        assert_eq!(
            machine.resolve(&ServiceOperation::admitted("restart-a", Some([9; 32]))),
            Err(ActionFailure::Unconfirmed)
        );
        assert_eq!(
            machine.resolve(&ServiceOperation::new("restart-a")),
            Err(ActionFailure::Unconfirmed)
        );
        assert!(
            routes.asked.lock().unwrap().is_empty(),
            "B's Core was never asked"
        );
    }

    /// Once the admitting route connects again, Check Status asks the Core over that route
    /// alone, even while another route to the same Core is connected too.
    #[test]
    fn check_status_asks_the_core_only_over_the_admitting_route() {
        let (a, b) = ([1; 32], [2; 32]);
        let routes = Arc::new(FakeRoutes {
            routes: vec![
                (b, DirectRouteStatus::Connected, Some(1)),
                (a, DirectRouteStatus::Connected, Some(1)),
            ],
            ..FakeRoutes::default()
        });
        let machine = paired_with(Arc::clone(&routes));
        assert_eq!(
            machine.resolve(&ServiceOperation::admitted("restart-a", Some(a))),
            Ok(())
        );
        assert_eq!(*routes.asked.lock().unwrap(), [a]);
    }

    const INCOMPATIBLE: DirectRouteStatus = DirectRouteStatus::Refused(RefusalReason::Incompatible);

    /// A Core that refuses this desktop's work protocol is still reached over its service lane,
    /// and the work major its Offer names says which side is too old.
    #[test]
    fn an_incompatible_core_is_reached_over_its_service_lane_with_the_offered_direction() {
        let older = paired(vec![(
            [1; 32],
            INCOMPATIBLE,
            Some(protocol::WORK.major - 1),
        )]);
        assert!(matches!(
            older.reach(),
            Reach::Lane {
                work: Err(Incompatible::ListenerTooOld),
                ..
            }
        ));
        let newer = paired(vec![(
            [1; 32],
            INCOMPATIBLE,
            Some(protocol::WORK.major + 1),
        )]);
        assert!(matches!(
            newer.reach(),
            Reach::Lane {
                work: Err(Incompatible::CallerTooOld),
                ..
            }
        ));
        let unreachable = paired(vec![([1; 32], INCOMPATIBLE, None)]);
        assert!(matches!(unreachable.reach(), Reach::Offline));
    }

    /// A refused route whose Core was updated to a compatible work major reads compatible and
    /// still refused, so the follower knows to check the route again.
    #[test]
    fn an_updated_core_behind_a_refused_route_reads_compatible_and_refused() {
        let updated = paired(vec![([1; 32], INCOMPATIBLE, Some(protocol::WORK.major))]);
        assert!(matches!(
            updated.reach(),
            Reach::Lane {
                work: Ok(()),
                refused: true,
                ..
            }
        ));
    }

    /// Of a Machine's Saved Connections, a connected one is used before one that is
    /// disconnected or refuses the work protocol.
    #[test]
    fn a_machine_is_reached_through_whichever_route_answers() {
        let machine = paired(vec![
            ([1; 32], DirectRouteStatus::Disconnected, Some(1)),
            ([2; 32], INCOMPATIBLE, Some(protocol::WORK.major + 1)),
            ([3; 32], DirectRouteStatus::Connected, Some(1)),
        ]);
        assert!(matches!(
            machine.reach(),
            Reach::Lane {
                work: Ok(()),
                refused: false,
                ..
            }
        ));
        let none = paired(vec![([1; 32], DirectRouteStatus::Disconnected, Some(1))]);
        assert!(matches!(none.reach(), Reach::Offline));
    }

    /// Two Saved Connections to one Machine list it once, under the first route's name.
    #[test]
    fn saved_connections_to_one_machine_list_it_once() {
        let (direct, _) = crate::direct_connections::tests::offline("studio");
        let known = paired_machines(
            &direct,
            vec![
                ([7; 32], "penguin".into(), [1; 32]),
                ([8; 32], "build-box".into(), [2; 32]),
                ([7; 32], "penguin (LAN)".into(), [3; 32]),
            ],
        );
        let listed: Vec<(MachineId, String)> = known
            .iter()
            .map(|known| (known.id, known.name.to_string()))
            .collect();
        assert_eq!(
            listed,
            [
                ([7; 32], "penguin".to_owned()),
                ([8; 32], "build-box".to_owned())
            ]
        );
    }
}
