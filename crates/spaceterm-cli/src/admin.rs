//! The machine verbs: set up SpaceTerm Core on this machine, pair devices with it, and administer
//! it.
//!
//! `status`, `restart`, `update` and `network` reach a running SpaceTerm Core through its service
//! lane, locally over account IPC and on a paired machine over the paired connection, so they
//! work across protocol majors. `setup`, `start`, `stop`, `pair`, `unpair`, `end-all-sessions`,
//! `permissions`, `uninstall` and `reset` stay on this machine. While SpaceTerm Core is stopped, local
//! `status` and `update` read and change the service directly.
pub mod end_all_sessions;
pub mod lifecycle;
pub mod network;
pub mod offline_token;
pub mod pair;
pub mod permissions;
pub mod reset;
pub mod setup;
pub mod status;
pub mod uninstall;
pub mod unpair;
pub mod update;

#[cfg(test)]
mod golden_tests;
#[cfg(test)]
mod notice_tests;
#[cfg(test)]
mod update_copy_lint;

use crate::args::{CoreCommand, Global};
use crate::contract::{
    self, Code, Envelope, Failure, MachineRef, RecoveredIdentity, RecoveredKind,
    RecoveredOperation, RecoveredOutcome, RecoveredState, Warning, WarningCode, WarningDetails,
};
use crate::state::{CliState, RouteKey};
use serde::Serialize;
use spaceterm_core::service::lane::admin::{self, PendingOperations};
use spaceterm_core::service::lane::client::{Lane, LaneError, Session};
use spaceterm_core::service::lane::{LaneOperationState, LaneReceipt};
use spaceterm_core::{CliRoute, CoreError, MachineConnection};
use std::io::Write;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd};
use std::time::{Duration, Instant};

/// One finished machine verb: its envelope and its operational text.
pub struct Reply {
    envelope: Envelope<serde_json::Value>,
    /// Operational output for stdout in text mode. It may name machines, devices and paths.
    stdout: String,
    /// The `notice:` line about a version that waits for a restart, for stderr after the result.
    notice: Option<String>,
    broken_pipe: bool,
}

impl Reply {
    pub fn new<D: Serialize>(envelope: &Envelope<D>, stdout: String) -> Self {
        Self {
            envelope: envelope.erased(),
            stdout,
            notice: None,
            broken_pipe: false,
        }
    }

    /// A failure with no operational data.
    pub fn failure(command: &str, core: Option<MachineRef>, failure: Failure) -> Self {
        Self::new(
            &Envelope::error(command, core, failure, contract::Empty {}),
            String::new(),
        )
    }

    /// The failure of a lane connection that did not open, with the earlier operations it
    /// settled before failing.
    pub fn unopened(command: &str, core: Option<MachineRef>, unopened: Unopened) -> Self {
        Self::new(
            &with_recovered(
                Envelope::error(command, core, unopened.failure, contract::Empty {}),
                unopened.recovered,
            ),
            String::new(),
        )
    }

    pub fn routing_failure(
        command: &str,
        error: crate::connection::route::ResolutionError,
    ) -> Self {
        let data = error.operational_data();
        Self::new(
            &Envelope::error(
                command,
                error.machine.map(|machine| *machine),
                error.failure,
                data,
            ),
            String::new(),
        )
    }

    pub fn exit(&self) -> u8 {
        if self.broken_pipe {
            contract::EXIT_BROKEN_PIPE
        } else {
            self.envelope.exit()
        }
    }

    fn broken_pipe(command: &str, core: Option<MachineRef>) -> Self {
        let mut reply = Self::failure(command, core, Failure::new(Code::OutputFailed));
        reply.broken_pipe = true;
        reply
    }

    /// Writes the reply through [`contract::render`] and returns the exit status.
    pub fn write(
        &self,
        mode: contract::Mode,
        stdout: &mut dyn Write,
        stderr: &mut dyn Write,
    ) -> u8 {
        self.write_to(mode, terminal(libc::STDERR_FILENO), stdout, stderr)
    }

    /// [`Self::write`], with whether stderr is a terminal given.
    fn write_to(
        &self,
        mode: contract::Mode,
        stderr_terminal: bool,
        stdout: &mut dyn Write,
        stderr: &mut dyn Write,
    ) -> u8 {
        if self.broken_pipe {
            return contract::EXIT_BROKEN_PIPE;
        }
        let exit = contract::render(
            &self.envelope,
            &self.stdout,
            "",
            mode,
            crate::interrupt::finish(self.envelope.exit()),
            stdout,
            stderr,
        );
        crate::notice::print(self.notice.as_deref(), exit, mode, stderr_terminal, stderr);
        exit
    }
}

/// Runs one machine verb for SpaceTerm Core of `identity`, the identity this executable was
/// built as.
pub fn run(
    identity: &str,
    global: &Global,
    command: &CoreCommand,
    state: crate::state::StateShare,
) -> Reply {
    let context = Context {
        identity,
        global,
        credentials: crate::connection::CliCredentials::new(identity),
        facts: std::cell::RefCell::new(None),
        state: std::cell::RefCell::new(state),
    };
    let mut reply = match command {
        CoreCommand::Setup {
            network,
            automatic_start,
            update_proxy,
        } => setup::run(
            &context,
            network.as_ref(),
            *automatic_start,
            update_proxy.as_ref(),
        ),
        CoreCommand::Pair { address } => pair::run(&context, address.as_deref()),
        CoreCommand::Status => status::run(&context),
        CoreCommand::Start => lifecycle::start(&context),
        CoreCommand::Stop(confirm) => {
            lifecycle::stop_or_restart(&context, lifecycle::Kind::Stop, confirm.confirm.as_deref())
        }
        CoreCommand::Restart(confirm) => lifecycle::stop_or_restart(
            &context,
            lifecycle::Kind::Restart,
            confirm.confirm.as_deref(),
        ),
        CoreCommand::Update { archive, signature } => {
            update::run(&context, archive.as_deref().zip(signature.as_deref()))
        }
        CoreCommand::Network { access, confirm } => {
            network::run(&context, access.as_ref(), confirm.as_deref())
        }
        CoreCommand::Permissions { action } => permissions::run(&context, action.as_ref()),
        CoreCommand::EndAllSessions(confirm) => {
            end_all_sessions::run(&context, confirm.confirm.as_deref())
        }
        CoreCommand::Unpair { device, confirm } => {
            unpair::run(&context, device, confirm.as_deref())
        }
        CoreCommand::Uninstall {
            delete_data,
            confirm,
        } => uninstall::run(&context, *delete_data, confirm.as_deref()),
        CoreCommand::Reset(confirm) => reset::run(&context, confirm.confirm.as_deref()),
    };
    context.credentials.report(&mut reply.envelope);
    reply.notice = notice(&context, command, &reply);
    reply
}

/// The notice about a Pending Version of the Core this command reached.
/// `status`, `update` and `restart` already report it.
fn notice(context: &Context<'_>, command: &CoreCommand, reply: &Reply) -> Option<String> {
    if matches!(
        command,
        CoreCommand::Status | CoreCommand::Update { .. } | CoreCommand::Restart(_)
    ) {
        return None;
    }
    let reported = context.facts.borrow_mut().take()?;
    let machine = reply.envelope.machine.as_ref()?;
    crate::notice::line(
        &reported.facts,
        reported.continuation,
        display_name(machine),
        &context.command_line(machine, &["restart"]),
        crate::notice::now(),
    )
}

/// What every machine verb shares.
pub struct Context<'a> {
    pub identity: &'a str,
    pub global: &'a Global,
    pub credentials: crate::connection::CliCredentials<'a>,
    /// The update facts of the Core this command reached, for its notice.
    pub facts: std::cell::RefCell<Option<crate::notice::Reported>>,
    /// The command's share of its CLI state, which a Stop, Restart or network change lets go
    /// while it waits.
    pub state: std::cell::RefCell<crate::state::StateShare>,
}

impl Context<'_> {
    /// Runs a direct service call that may wait for a SpaceTerm Core to start, as an
    /// activation's return does, without the command's share of its CLI state. The Core that
    /// starts can then migrate or restore the state. Code that touches the state afterward,
    /// such as a CLI connection, calls [`Self::require_state`] first.
    pub fn unshared<T>(&self, call: impl FnOnce() -> T) -> T {
        self.unshared_until(None, call)
    }

    /// [`Self::unshared`] that waits no later than `deadline` to share the state again.
    pub fn unshared_by<T>(&self, deadline: Instant, call: impl FnOnce() -> T) -> T {
        self.unshared_until(Some(deadline), call)
    }

    fn unshared_until<T>(&self, deadline: Option<Instant>, call: impl FnOnce() -> T) -> T {
        use spaceterm_core::service::lane::admin::Share;
        self.state.borrow_mut().release();
        let result = call();
        self.state.borrow_mut().share_by(deadline);
        result
    }

    /// Takes the command's share of its CLI state again after [`Self::unshared`]. A state that
    /// left this build's generation meanwhile fails with `IncompatibleState`.
    pub fn require_state(&self) -> Result<(), Failure> {
        if self.state.borrow_mut().share_by(None) {
            Ok(())
        } else {
            Err(contract::from_core_error(CoreError::IncompatibleState))
        }
    }

    /// Runs `service`, direct service calls that touch no CLI state, through
    /// [`Self::unshared`], then `connected` only once [`Self::require_state`] holds.
    pub fn after_service<S, T>(
        &self,
        service: impl FnOnce() -> Result<S, Failure>,
        connected: impl FnOnce(S) -> Result<T, Failure>,
    ) -> Result<T, Failure> {
        let serviced = self.unshared(service)?;
        self.require_state()?;
        connected(serviced)
    }

    /// Whether the command acts on this machine: `--machine`, else `SPACETERM_MACHINE`, else
    /// `local`, with the same rule work commands use.
    pub fn is_local(&self) -> bool {
        crate::connection::route::selector(self.global).is_ok_and(|selected| selected == "local")
    }

    /// Whether the person can answer a prompt: a terminal on stdin and stderr, and neither
    /// `--json` nor `--no-input`.
    pub fn interactive(&self) -> bool {
        !self.global.json
            && !self.global.no_input
            && terminal(libc::STDIN_FILENO)
            && terminal(libc::STDERR_FILENO)
    }

    pub fn timeout(&self, default: Duration) -> Duration {
        self.global.timeout.unwrap_or(default)
    }

    /// The CLI's connection to this account's own SpaceTerm Core, as the base identity or `--as`.
    pub fn local_connection(&self) -> Result<MachineConnection, Failure> {
        MachineConnection::for_cli(self.identity, CliRoute::Local, self.agent())
            .map_err(contract::from_core_error)
    }

    /// The machine this command acts on, with its route. A paired machine resolves through the
    /// CLI's Saved Connections.
    pub fn routed(&self) -> Result<Routed, crate::connection::route::ResolutionError> {
        let routed = crate::connection::route::connect(
            self.identity,
            self.global,
            &self.credentials,
            self.global
                .timeout
                .map(|timeout| std::time::Instant::now() + timeout),
        )?;
        let machine = match &routed.selected {
            crate::connection::route::Route::Local => local_ref(self.identity)?,
            crate::connection::route::Route::Paired(saved) => {
                routed.selected.reference(&saved.paired.pin.core)
            }
        };
        Ok(Routed {
            connection: Ok(routed.connection),
            machine,
            route: routed.selected.key(),
            local: routed.selected.is_local(),
        })
    }

    /// Fails at once, before any network traffic, when the target is not this machine.
    pub fn require_local(&self) -> Result<(), Failure> {
        if crate::connection::route::selector(self.global)? == "local" {
            Ok(())
        } else {
            Err(Failure::new(Code::LocalOnly))
        }
    }

    /// The command line a person copies to repeat a command against the same machine as the same
    /// actor: `spaceterm --machine ROUTE [--as AGENT] WORDS…`. `machine` is the resolved target,
    /// so the copy ignores a different `SPACETERM_MACHINE` or `SPACETERM_AS` in another shell.
    /// Every word is a [`crate::shell::word`], so the line pastes into any POSIX shell or Zsh.
    pub fn command_line(&self, machine: &MachineRef, words: &[&str]) -> String {
        command_line(&machine.route, self.agent().as_ref(), words)
    }

    pub fn agent(&self) -> Option<spaceterm_core::protocol::AgentName> {
        self.global.agent.clone().or_else(|| {
            std::env::var("SPACETERM_AS")
                .ok()
                .and_then(|name| name.parse().ok())
        })
    }

    pub fn identity_kind(&self) -> RecoveredIdentity {
        match self.agent() {
            Some(agent) => RecoveredIdentity::Agent(agent),
            None => RecoveredIdentity::Base,
        }
    }
}

/// `spaceterm --machine ROUTE [--as AGENT] WORDS…`, each word a [`crate::shell::word`].
pub fn command_line(
    route: &str,
    agent: Option<&spaceterm_core::protocol::AgentName>,
    words: &[&str],
) -> String {
    let mut line = vec!["spaceterm", "--machine", route];
    if let Some(agent) = agent {
        line.extend(["--as", agent.as_str()]);
    }
    line.extend(words);
    line.iter()
        .map(|word| crate::shell::word(word))
        .collect::<Vec<_>>()
        .join(" ")
}

pub(crate) fn terminal(fd: libc::c_int) -> bool {
    // SAFETY: isatty only observes the descriptor.
    unsafe { libc::isatty(fd) == 1 }
}

/// A resolved machine and the route its CLI state lives under.
pub struct Routed {
    /// The route's connection. A local one may be unavailable while SpaceTerm Core is stopped.
    pub connection: Result<MachineConnection, Failure>,
    pub machine: MachineRef,
    pub route: RouteKey,
    pub local: bool,
}

/// This machine's reference for the envelope, once SpaceTerm Core has an identity.
pub fn local_ref(identity: &str) -> Result<MachineRef, Failure> {
    let service = spaceterm_core::service::Service::for_identity(identity)
        .map_err(contract::from_core_error)?;
    let core = service
        .passive_machine_id()
        .map_err(contract::from_core_error)?
        .ok_or(Failure::new(Code::NotSetUp))?;
    Ok(MachineRef {
        name: "local".to_owned(),
        route: "local".to_owned(),
        id: hex(&core),
    })
}

/// How text names a machine: "This Mac" or "This Computer" for `local`, otherwise its name.
pub fn display_name(machine: &MachineRef) -> &str {
    if machine.route == "local" {
        if cfg!(target_os = "macos") {
            "This Mac"
        } else {
            "This Computer"
        }
    } else {
        &machine.name
    }
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|v| format!("{v:02x}")).collect()
}

/// A direct-management failure on this machine. The account IPC fails to connect only when
/// SpaceTerm Core is not running.
pub fn local_direct(error: spaceterm_core::direct::DirectError) -> Failure {
    match error {
        spaceterm_core::direct::DirectError::Transport => Failure::new(Code::NotRunning),
        error => contract::from_direct_error(error),
    }
}

/// What a service lane answers about updates. [`Session`] is the real one; it asks a Core below
/// service 1.2 nothing for the detailed facts.
pub(crate) trait UpdateLane {
    /// The detailed update facts, or None from a Core below service 1.2.
    fn detailed_facts(
        &mut self,
    ) -> Result<Option<spaceterm_core::update::facts::DetailedUpdateFacts>, LaneError>;
    fn facts(&mut self) -> Result<spaceterm_core::update::facts::UpdateFacts, LaneError>;
}

impl UpdateLane for Session {
    fn detailed_facts(
        &mut self,
    ) -> Result<Option<spaceterm_core::update::facts::DetailedUpdateFacts>, LaneError> {
        admin::detailed_facts(self)
    }
    fn facts(&mut self) -> Result<spaceterm_core::update::facts::UpdateFacts, LaneError> {
        admin::facts(self).map(|(_, facts)| facts)
    }
}

/// A session whose update reads stop at a deadline.
struct By<'a>(&'a mut Session, Instant);

impl UpdateLane for By<'_> {
    fn detailed_facts(
        &mut self,
    ) -> Result<Option<spaceterm_core::update::facts::DetailedUpdateFacts>, LaneError> {
        admin::detailed_facts_by(self.0, self.1)
    }
    fn facts(&mut self) -> Result<spaceterm_core::update::facts::UpdateFacts, LaneError> {
        admin::facts_by(self.0, self.1).map(|(_, facts)| facts)
    }
}

/// The update facts of the Core on `lane` with the continuation its engine reports: the
/// detailed facts of a Core of service 1.2, otherwise its facts. None when it answers neither.
pub(crate) fn reported(lane: &mut dyn UpdateLane) -> Option<crate::notice::Reported> {
    let detailed = lane.detailed_facts().ok().flatten();
    let facts = match detailed {
        Some(_) => None,
        None => lane.facts().ok(),
    };
    crate::notice::Reported::of(detailed, facts)
}

pub fn lane_failure(error: LaneError) -> Failure {
    match error {
        LaneError::Code(code) => contract::from_lane_code(&code),
        LaneError::BelowFloor(floor) => contract::below_floor(floor),
        LaneError::Core(error) => contract::from_core_error(error),
        LaneError::Interrupted => Failure::new(Code::Interrupted),
        LaneError::Deadline => Failure::new(Code::Timeout),
    }
}

/// A service-lane connection [`open_lane`] did not open, and the earlier operations it settled
/// and acknowledged before it failed, whose outcomes the command still reports.
pub struct Unopened {
    pub failure: Failure,
    pub recovered: Vec<RecoveredOperation>,
}

impl From<Failure> for Unopened {
    fn from(failure: Failure) -> Self {
        Self {
            failure,
            recovered: Vec::new(),
        }
    }
}

/// An open service-lane session, after this identity's leftover operations were settled.
pub struct Opened {
    pub lane: Lane,
    pub session: Session,
    pub recovered: Vec<RecoveredOperation>,
}

/// The pending service operations of one route and identity.
pub struct Pending {
    operations: PendingOperations,
}

impl Pending {
    pub fn open(context: &Context<'_>, route: &RouteKey) -> Result<Self, Failure> {
        let state = CliState::open(context.identity).map_err(contract::from_core_error)?;
        let directory = state
            .identity_dir(route, context.agent().as_ref())
            .map_err(contract::from_core_error)?;
        Ok(Self {
            operations: admin::pending_operations(directory),
        })
    }

    pub fn list(&self) -> Result<Vec<String>, Failure> {
        self.operations.list().map_err(contract::from_core_error)
    }

    /// The shared record, which the lane flow writes right before each `Execute`.
    pub fn operations(&self) -> &PendingOperations {
        &self.operations
    }
}

/// Marks the command dispatched right before its `Execute` is sent. `SIGINT` from here on
/// resolves the operation instead of ending the command.
pub fn dispatch() -> Result<(), LaneError> {
    crate::interrupt::dispatch().map_err(|_| LaneError::Interrupted)
}

/// Opens the lane of `connection` by `deadline` and settles what earlier commands of this
/// identity left on it. A pending operation that has not settled stays recorded for a later
/// command. A connection that fails after settling some still reports their outcomes.
pub fn open_lane(
    context: &Context<'_>,
    connection: &Result<MachineConnection, Failure>,
    route: &RouteKey,
    pending: &Pending,
    deadline: Instant,
) -> Result<Opened, Unopened> {
    let identity = &context.identity_kind();
    let connection = connection.as_ref().map_err(Clone::clone)?;
    // Admitting the route waits for its client records no later than `deadline` either.
    let lane = connection.service_lane_by(deadline).map_err(lane_failure)?;
    let (mut session, settled) =
        admin::open(&lane, &pending.operations, deadline).map_err(|unopened| Unopened {
            failure: lane_failure(unopened.error),
            recovered: unopened
                .settled
                .iter()
                .map(|receipt| recovered_operation(receipt, identity))
                .collect(),
        })?;
    // Only a notice that can print costs the round trip.
    if crate::notice::shown(context.global.into(), terminal(libc::STDERR_FILENO)) {
        context
            .facts
            .replace(reported(&mut By(&mut session, deadline)));
    }
    let mut recovered: Vec<_> = settled
        .iter()
        .map(|receipt| recovered_operation(receipt, identity))
        .collect();
    recovered.extend(settle_journals(context, connection, route, deadline));
    remember_connected(context, route);
    Ok(Opened {
        lane,
        session,
        recovered,
    })
}

/// Where the route records when this CLI last reached its server's lane. Any identity of the
/// route counts, so the record lives with the base identity.
const LAST_CONNECTED: &str = "last-connected.json";
const LAST_CONNECTED_FILE: &std::ffi::CStr = c"last-connected.json";

/// Whether `value` is a `last-connected.json` this build reads.
pub(crate) fn readable_last_connected(value: &serde_json::Value) -> bool {
    spaceterm_core::migration::strict::<LastConnected>(value)
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct LastConnected {
    /// Seconds since the Unix epoch.
    at: u64,
}

fn remember_connected(context: &Context<'_>, route: &RouteKey) {
    let Ok(directory) =
        CliState::open(context.identity).and_then(|state| state.identity_dir(route, None))
    else {
        return;
    };
    let at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |v| v.as_secs());
    let _ = directory.write_json(LAST_CONNECTED_FILE, &LastConnected { at });
}

/// When this CLI last reached the route's lane, as RFC 3339, if it ever did.
pub fn last_connected(context: &Context<'_>, route: &RouteKey) -> Option<String> {
    let directory = CliState::open(context.identity)
        .and_then(|state| state.identity_dir(route, None))
        .ok()?;
    let record: LastConnected = directory.read_json(LAST_CONNECTED).ok()??;
    jiff::Timestamp::from_second(i64::try_from(record.at).ok()?)
        .ok()
        .map(|v| v.to_string())
}

/// Settles the Workspace edit journals and runs this CLI holds for the route. They need the
/// work lane, which a server of another protocol major refuses, so they then wait for a later
/// command.
fn settle_journals(
    context: &Context<'_>,
    connection: &MachineConnection,
    route: &RouteKey,
    deadline: Instant,
) -> Vec<RecoveredOperation> {
    let Ok(state) = CliState::open(context.identity) else {
        return Vec::new();
    };
    if state.held(route).map_or(true, |held| held.is_empty()) {
        return Vec::new();
    }
    // The work connection and every journal step end by the confirmed action's own deadline.
    let deadline = deadline.min(Instant::now() + Duration::from_secs(30));
    let Ok(link) = connection.link_by(deadline) else {
        return Vec::new();
    };
    let agent = context.agent();
    let identity = context.identity;
    let target = connection.clone();
    crate::journal::settle(
        &state,
        route,
        crate::journal::Current {
            agent: agent.as_ref(),
            connection: &target,
            link: &link,
            writer: None,
        },
        &mut |agent| match route {
            RouteKey::Local => {
                MachineConnection::for_cli(identity, CliRoute::Local, agent.cloned())
            }
            RouteKey::Paired(_) => Err(CoreError::Unsupported),
        },
        deadline,
    )
    .unwrap_or_default()
}

/// What this machine's own ledger records about the operations this identity admitted and has
/// not settled, read without SpaceTerm Core, as after a Stop. The records stay for the next lane
/// connection to acknowledge, because only SpaceTerm Core acknowledges ledger records. An
/// operation the ledger no longer holds, or cannot be read now, is left out.
pub fn offline_receipts(context: &Context<'_>) -> Vec<RecoveredOperation> {
    use spaceterm_core::service::operations::{Ledger, OperationId, State};
    let identity = context.identity_kind();
    let (Ok(pending), Ok(ledger)) = (
        Pending::open(context, &RouteKey::Local),
        Ledger::open(context.identity),
    ) else {
        return Vec::new();
    };
    pending
        .list()
        .unwrap_or_default()
        .iter()
        .filter_map(|operation| {
            let id = OperationId::parse(operation)?;
            let record = ledger.resolve_now(&id).ok()??;
            let (state, code) = match record.state {
                State::Done => (RecoveredState::Applied, None),
                State::Failed { code, detail } => (
                    RecoveredState::Refused,
                    Some(contract::from_lane_code(detail.as_deref().unwrap_or(&code)).code),
                ),
                State::NotPerformed(_) => (RecoveredState::Refused, Some(Code::OperationFailed)),
                _ => (RecoveredState::Unknown, None),
            };
            Some(RecoveredOperation {
                operation: operation.clone(),
                identity: identity.clone(),
                kind: RecoveredKind::Service,
                outcome: RecoveredOutcome {
                    state,
                    code,
                    target: None,
                },
            })
        })
        .collect()
}

fn recovered_operation(receipt: &LaneReceipt, identity: &RecoveredIdentity) -> RecoveredOperation {
    let (state, code) = match receipt.state {
        LaneOperationState::Done => (RecoveredState::Applied, None),
        LaneOperationState::Failed | LaneOperationState::NotPerformed => (
            RecoveredState::Refused,
            receipt
                .code
                .as_deref()
                .map(|code| contract::from_lane_code(code).code),
        ),
        _ => (RecoveredState::Unknown, None),
    };
    RecoveredOperation {
        operation: receipt.operation.clone(),
        identity: identity.clone(),
        kind: RecoveredKind::Service,
        outcome: RecoveredOutcome {
            state,
            code,
            target: None,
        },
    }
}

/// The warning that accompanies settled leftovers.
pub fn recovered_warning(recovered: &[RecoveredOperation]) -> Option<Warning> {
    (!recovered.is_empty()).then(|| {
        Warning::new(
            WarningCode::RecoveredOperation,
            WarningDetails::Recovered {
                count: u32::try_from(recovered.len()).unwrap_or(u32::MAX),
            },
        )
    })
}

/// Attaches settled leftovers to an envelope.
pub fn with_recovered<D: Serialize>(
    mut envelope: Envelope<D>,
    recovered: Vec<RecoveredOperation>,
) -> Envelope<D> {
    if let Some(warning) = recovered_warning(&recovered) {
        envelope.warnings.push(warning);
    }
    envelope.data.recovered_operations = recovered;
    envelope
}

/// Asks a yes-or-no question on stderr and reads one line from stdin. Anything but `y` or
/// `yes` is no.
pub fn confirm(question: &str) -> bool {
    let _ = write!(std::io::stderr().lock(), "{question} [y/N] ");
    let _ = std::io::stderr().flush();
    matches!(
        read_line(64).as_deref().map(str::trim),
        Some("y" | "Y" | "yes" | "Yes")
    )
}

/// One line from stdin, at most `limit` bytes. `None` on end of input, interrupt or overflow.
pub fn read_line(limit: usize) -> Option<String> {
    read_line_until(std::io::stdin().as_fd(), limit, None)
}

/// [`read_line`] that also gives up at `deadline`.
fn read_line_until(
    input: BorrowedFd<'_>,
    limit: usize,
    deadline: Option<Instant>,
) -> Option<String> {
    let mut line = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        if crate::interrupt::interrupted() {
            return None;
        }
        let mut wait = crate::interrupt::TICK;
        if let Some(deadline) = deadline {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return None;
            }
            wait = wait.min(left);
        }
        // SIGINT restarts a blocking read, so the read waits for input in short polls.
        let mut ready = [libc::pollfd {
            fd: input.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        }];
        // SAFETY: `ready` is a live, writable array of one `pollfd` for the whole call.
        if unsafe { libc::poll(ready.as_mut_ptr(), 1, wait.as_millis() as libc::c_int) } <= 0 {
            continue;
        }
        // SAFETY: reads at most one byte into a live buffer.
        let count = unsafe { libc::read(input.as_raw_fd(), byte.as_mut_ptr().cast(), 1) };
        match count {
            1 if byte[0] == b'\n' => break,
            1 => {
                line.push(byte[0]);
                if line.len() > limit {
                    return None;
                }
            }
            0 => return None,
            _ if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted => {}
            _ => return None,
        }
    }
    String::from_utf8(line).ok()
}

/// The text line for a receipt's state.
pub fn receipt_state(state: LaneOperationState) -> &'static str {
    match state {
        LaneOperationState::Admitted => "admitted",
        LaneOperationState::Launched => "launched",
        LaneOperationState::Running => "running",
        LaneOperationState::Done => "done",
        LaneOperationState::Failed => "failed",
        LaneOperationState::NotPerformed => "not performed",
        LaneOperationState::Unresolved => "unresolved",
    }
}
