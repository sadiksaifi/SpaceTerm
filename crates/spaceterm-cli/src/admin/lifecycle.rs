//! `start`, `stop` and `restart`.
//!
//! Start and Stop run only on this machine; Restart also reaches a paired machine. Start calls
//! the service directly. Stop and Restart preview their effects, take a confirmation, then run
//! through the service lane's operation flow, which survives SpaceTerm Core's own stop.
use super::{Context, Opened, Pending, Reply, Routed, Unopened};
use crate::contract::{
    self, Code, Confirmation, ConfirmationData, CoreStart, Details, Envelope, Failure, MachineRef,
    Observed, Receipt, ReceiptState, RecoveredOperation, RestartTarget, ServiceAction,
    ServiceEffects, ServiceOperation, UpdateFailedDetails, UpdateFailureReason, Warning,
    WarningCode, WarningDetails,
};
use spaceterm_core::service::Service;
use spaceterm_core::service::control::Controller;
use spaceterm_core::service::lane::admin::{self, Verdict};
use spaceterm_core::service::lane::client::Outcome;
use spaceterm_core::service::lane::{LaneAction, LaneEffects, LaneOperationState, LaneReceipt};
use spaceterm_core::update::facts::{FailureKind, UpdateFacts};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Stop,
    Restart,
}

impl Kind {
    fn command(self) -> &'static str {
        match self {
            Self::Stop => "stop",
            Self::Restart => "restart",
        }
    }
    fn action(self) -> LaneAction {
        match self {
            Self::Stop => LaneAction::Stop,
            Self::Restart => LaneAction::Restart,
        }
    }
    /// The confirmation question's label, the destructive button of a restart confirmation.
    /// A restart into the Pending Version and a same-version restart share it (ADR 0034).
    pub(crate) fn confirm_label(self) -> &'static str {
        match self {
            Self::Stop => "Stop SpaceTerm Core",
            Self::Restart => "Restart Core",
        }
    }
    /// Stop waits for SpaceTerm Core to close the lane. Restart waits for it to return.
    fn wait(self) -> Duration {
        admin::wait(&self.action())
    }
}

pub fn start(context: &Context<'_>) -> Reply {
    const COMMAND: &str = "start";
    if let Err(failure) = context.require_local() {
        return Reply::failure(COMMAND, None, failure);
    }
    let core = super::local_ref(context.identity).ok();
    if let Err(failure) = crate::interrupt::dispatch() {
        return Reply::failure(COMMAND, core, failure);
    }
    // Start may wait for an activation to return to the previous Core, which restores the CLI
    // state its candidate migrated.
    let started = context
        .unshared(|| {
            Service::for_identity(context.identity)
                .and_then(|service| Controller::new(service).start())
        })
        .map_err(contract::from_core_error);
    match started {
        Ok(status) => Reply::new(
            &Envelope::ok(
                COMMAND,
                core,
                CoreStart {
                    running: status.running,
                },
            ),
            "SpaceTerm Core started.\n".to_owned(),
        ),
        Err(failure) => Reply::failure(COMMAND, core, failure),
    }
}

pub fn stop_or_restart(context: &Context<'_>, kind: Kind, token: Option<&str>) -> Reply {
    // A confirmed command's `--timeout` covers everything it does from here.
    let started = Instant::now();
    let command = kind.command();
    // A stopped SpaceTerm Core can't be started from a paired machine, so Stop runs only here.
    if kind == Kind::Stop
        && let Err(failure) = context.require_local()
    {
        return Reply::failure(command, None, failure);
    }
    let routed = match context.routed() {
        Ok(routed) => routed,
        Err(error) => return Reply::routing_failure(command, error),
    };
    let pending = match Pending::open(context, &routed.route) {
        Ok(pending) => pending,
        Err(failure) => return Reply::failure(command, Some(routed.machine), failure),
    };
    // A confirmed command's one absolute deadline also bounds opening the lane and settling
    // earlier operations, so none of that can carry its `Execute` past `--timeout`. A preview
    // waits its own budget once the lane is open.
    let deadline = match token {
        Some(_) => started + context.timeout(admin::BUSY_WAIT + kind.wait()),
        None => Instant::now() + admin::REQUEST_LIMIT,
    };
    let opened = match super::open_lane(
        context,
        &routed.connection,
        &routed.route,
        &pending,
        deadline,
    ) {
        Ok(opened) => opened,
        Err(unopened) => return not_running(context, &routed, command, unopened, deadline),
    };
    match token {
        Some(token) => execute(
            context,
            kind,
            routed,
            opened,
            &pending,
            token.to_owned(),
            deadline,
        ),
        None => preview(context, kind, routed, opened, &pending),
    }
}

/// A lane that does not answer by `deadline`: a stopped SpaceTerm Core says so, and Stop of a
/// stopped one changes nothing. A lane that settled earlier operations before it failed still
/// reports them.
fn not_running(
    context: &Context<'_>,
    routed: &Routed,
    command: &str,
    unopened: Unopened,
    deadline: Instant,
) -> Reply {
    let Unopened { failure, recovered } = unopened;
    let failure = if failure.code == Code::Timeout {
        failure
    } else if routed.local
        && let Ok(Some(_)) = context.unshared_by(deadline, || {
            Service::for_identity(context.identity)
                .and_then(|service| service.stop_if_stopped_by(deadline))
        })
    {
        Failure::new(Code::Stopped)
    } else if Instant::now() >= deadline {
        Failure::new(Code::Timeout)
    } else if failure.code == Code::Unreachable && routed.local {
        Failure::new(Code::NotRunning)
    } else {
        failure
    };
    Reply::unopened(
        command,
        Some(routed.machine.clone()),
        Unopened { failure, recovered },
    )
}

/// Says once, to a person at the terminal, that the command waits for another SpaceTerm Core
/// operation to finish before it goes on.
fn say_waiting(context: &Context<'_>) -> impl FnMut(bool) + use<> {
    let mut interactive = context.interactive();
    move |began| {
        if began && std::mem::take(&mut interactive) {
            eprintln!("Waiting for another SpaceTerm Core operation to finish\u{2026}");
        }
    }
}

fn preview(
    context: &Context<'_>,
    kind: Kind,
    routed: Routed,
    mut opened: Opened,
    pending: &Pending,
) -> Reply {
    let command = kind.command();
    // One deadline covers reading the facts and the preview with its wait for another
    // operation.
    let deadline = Instant::now() + context.timeout(admin::BUSY_WAIT);
    // A Core that reports no facts still previews; its restart then names no breaking change.
    let facts = match kind {
        Kind::Restart => admin::facts_by(&mut opened.session, crate::interrupt::limit(deadline))
            .ok()
            .map(|(_, facts)| facts),
        Kind::Stop => None,
    };
    // Another operation, such as an update check, may hold SpaceTerm Core for a while. The
    // preview waits for it rather than refusing at once.
    let previewed = admin::preview_when_ready(
        &opened.lane,
        opened.session,
        kind.action(),
        crate::interrupt::limit(deadline),
        &crate::interrupt::settle_by,
        &mut say_waiting(context),
    );
    let admin::Preview {
        token,
        expires_at,
        effects,
        ..
    } = match previewed {
        Ok((session, preview)) => {
            opened.session = session;
            preview
        }
        Err(error) => {
            if let Err(failure) = crate::interrupt::dispatch() {
                return Reply::failure(command, Some(routed.machine), failure);
            }
            return Reply::failure(command, Some(routed.machine), super::lane_failure(error));
        }
    };
    let previewed = service_effects(&effects, facts.as_ref());
    let summary = summary(kind, super::display_name(&routed.machine), &previewed);
    if context.interactive() {
        let warnings: Vec<_> = major_warning(previewed.to_major)
            .into_iter()
            .chain(super::recovered_warning(&opened.recovered))
            .collect();
        contract::write_warnings(&warnings, &mut std::io::stderr().lock());
        eprint!("{summary}");
        if super::confirm(kind.confirm_label()) {
            // The person's answer starts the confirmed action's own budget.
            let deadline = Instant::now() + context.timeout(admin::BUSY_WAIT + kind.wait());
            return execute(context, kind, routed, opened, pending, token, deadline);
        }
        return Reply::failure(
            command,
            Some(routed.machine),
            Failure::new(Code::ConfirmationRequired),
        );
    }
    let text = format!(
        "{summary}Confirm with: {}\n",
        context.command_line(
            &routed.machine,
            &[
                command.split('.').collect::<Vec<_>>(),
                vec!["--confirm", &token]
            ]
            .concat()
        )
    );
    Reply::new(
        &preview_envelope(
            command,
            routed.machine,
            token,
            expires_at,
            previewed,
            opened.recovered,
        ),
        text,
    )
}

/// What a preview shows: the effects for the envelope, the protocol major the restart moves
/// to, for the warning, and the version SpaceTerm Core runs, when its facts named it.
pub(crate) struct Previewed {
    pub(crate) effects: ServiceEffects,
    pub(crate) to_major: Option<u16>,
    pub(crate) running: Option<String>,
}

/// "1 Terminal Session" or "3 Terminal Sessions".
pub(crate) fn terminal_sessions(n: u32) -> String {
    format!("{n} Terminal Session{}", if n == 1 { "" } else { "s" })
}

/// The preview text: the action, the machine it acts on, the versions a restart moves between
/// and the devices a breaking version strands, and what ends and what is kept. A restart says
/// it in the words of the desktop's restart confirmation (ADR 0065).
pub(crate) fn summary(kind: Kind, machine: &str, previewed: &Previewed) -> String {
    let sessions = previewed.effects.ends_sessions;
    match kind {
        Kind::Stop => format!(
            "Stop SpaceTerm Core on {machine}?\nThis ends {} on {machine}. Your Workspaces, Tabs and Panes stay, and SpaceTerm Core stays stopped until you start it again with: spaceterm start\n",
            terminal_sessions(sessions)
        ),
        Kind::Restart => {
            let ends = match sessions {
                0 => "No Terminal Session is open.".to_owned(),
                sessions => format!("This ends {}.", terminal_sessions(sessions)),
            };
            let Some(target) = &previewed.effects.pending else {
                let running = previewed
                    .running
                    .as_ref()
                    .map(|running| format!(" {running}"))
                    .unwrap_or_default();
                return format!(
                    "Restart SpaceTerm Core on {machine}?\nSpaceTerm Core{running} restarts without updating. {ends}\n"
                );
            };
            let mut text = format!(
                "Restart SpaceTerm Core on {machine}?\nSpaceTerm Core restarts from {} to {}. {ends} Workspaces, Tabs and Panes stay.",
                target.from, target.to
            );
            if target.breaking {
                text.push(' ');
                text.push_str(&super::status::stranded(&target.stranded, machine));
            }
            text.push('\n');
            text
        }
    }
}

/// After a restart into another work protocol major, work commands need a matching CLI.
pub(crate) fn major_warning(to_major: Option<u16>) -> Option<Warning> {
    let core_major = to_major?;
    let client_major = spaceterm_core::protocol::MAJOR;
    (core_major != client_major).then(|| {
        Warning::new(
            WarningCode::ClientMajorDiffers,
            WarningDetails::Major {
                client_major,
                core_major,
            },
        )
    })
}

/// The confirmation envelope of a Stop or Restart preview.
pub(crate) fn preview_envelope(
    command: &str,
    core: MachineRef,
    token: String,
    expires_at: String,
    previewed: Previewed,
    recovered: Vec<RecoveredOperation>,
) -> Envelope<ConfirmationData<ServiceEffects>> {
    let mut envelope = Envelope::confirmation(
        command,
        Some(core),
        Confirmation {
            token,
            expires_at,
            effects: previewed.effects,
        },
    );
    envelope.warnings.extend(major_warning(previewed.to_major));
    super::with_recovered(envelope, recovered)
}

/// The effects of a lane preview. A restart into a Pending Version names both versions, and
/// `facts` says whether the Pending Version is breaking and which Paired Devices it strands.
pub(crate) fn service_effects(effects: &LaneEffects, facts: Option<&UpdateFacts>) -> Previewed {
    let pending = match (&effects.from, &effects.to) {
        (Some(from), Some(to)) => {
            let waiting = facts
                .and_then(|facts| facts.pending.as_ref())
                .filter(|pending| pending.version.as_str() == to.version);
            Some(RestartTarget {
                from: from.version.clone(),
                to: to.version.clone(),
                breaking: waiting.is_some_and(|pending| pending.breaking),
                stranded: waiting
                    .map(|pending| {
                        pending
                            .stranded
                            .iter()
                            .map(|device| crate::contract::DeviceRef {
                                id: super::hex(&device.pairing),
                                name: device.name.clone(),
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
            })
        }
        _ => None,
    };
    Previewed {
        effects: ServiceEffects {
            ends_sessions: effects.ends_sessions,
            sessions: effects.sessions.clone(),
            pending,
        },
        to_major: effects.to_major,
        running: facts.map(|facts| facts.running.to_string()),
    }
}

fn execute(
    context: &Context<'_>,
    kind: Kind,
    routed: Routed,
    opened: Opened,
    pending: &Pending,
    token: String,
    deadline: Instant,
) -> Reply {
    let command = kind.command();
    let Opened {
        lane,
        mut session,
        mut recovered,
    } = opened;
    // One absolute deadline, from when the command started or the person confirmed, covers
    // opening the lane, reading the facts, the wait for another operation, the action's
    // settlement and, for a local Stop, reading its outcome afterwards. `--timeout` sets the
    // whole of it.
    // A restart moves into the Pending Version when one waits, so its outcome names it.
    let before = match kind {
        Kind::Restart => admin::facts_by(&mut session, crate::interrupt::limit(deadline))
            .ok()
            .map(|(_, facts)| facts),
        Kind::Stop => None,
    };
    let target = before
        .as_ref()
        .and_then(|facts| facts.pending.as_ref())
        .map(|pending| pending.version.to_string());
    // An approved Stop or Restart waits for another operation that holds SpaceTerm Core, then
    // runs under the same approval. SpaceTerm Core refuses it as changed when what it affects
    // changed meanwhile.
    let outcome = admin::execute_approved(
        &lane,
        session,
        kind.action(),
        token,
        deadline,
        kind.wait(),
        pending.operations(),
        &mut *context.state.borrow_mut(),
        &mut super::dispatch,
        &crate::interrupt::settle_by,
        &mut say_waiting(context),
    );
    let outcome = match outcome {
        Ok(outcome) => outcome,
        Err(error) => {
            return Reply::new(
                &super::with_recovered(
                    Envelope::error(
                        command,
                        Some(routed.machine),
                        super::lane_failure(error),
                        contract::Empty {},
                    ),
                    recovered,
                ),
                String::new(),
            );
        }
    };
    let action = match kind {
        Kind::Stop => ServiceAction::Stop,
        Kind::Restart => ServiceAction::Restart,
    };
    let mut settled = settle(action, outcome);
    if routed.local && settled.observed == Some(Observed::Shutdown) {
        settled = confirm_local_stop(context, settled, deadline);
    }
    let machine = super::display_name(&routed.machine);
    if let Some(version) = &target
        && settled
            .failure
            .as_ref()
            .is_some_and(|failure| failure.code == Code::StartupFailed)
    {
        // SpaceTerm Core returned to the version it ran before. Its update facts say why, when
        // they arrive within the command's one deadline; this read starts no budget of its own.
        let deadline = crate::interrupt::limit(deadline);
        let after = match super::open_lane(
            context,
            &routed.connection,
            &routed.route,
            pending,
            deadline,
        ) {
            Ok(mut opened) => {
                recovered.append(&mut opened.recovered);
                admin::facts_by(&mut opened.session, deadline).ok()
            }
            Err(mut unopened) => {
                recovered.append(&mut unopened.recovered);
                None
            }
        }
        .map(|(_, facts)| facts);
        let failure = update_failure(version, before.as_ref(), after.as_ref());
        settled.receipt.code = Some(failure.code);
        settled.failure = Some(failure);
    }
    let text = match (&settled.observed, settled.failure.as_ref()) {
        (Some(Observed::Shutdown), None) => "SpaceTerm Core stopped.\n".to_owned(),
        (Some(Observed::Shutdown), _) => {
            "Stop is in progress. Check it with: spaceterm status\n".to_owned()
        }
        (_, None) if kind == Kind::Restart => match &target {
            Some(version) => format!("SpaceTerm Core on {machine} restarted into {version}.\n"),
            None => "SpaceTerm Core restarted.\n".to_owned(),
        },
        (_, None) => "SpaceTerm Core stopped.\n".to_owned(),
        (
            _,
            Some(Failure {
                details: Details::UpdateFailed(details),
                ..
            }),
        ) => update_failure_text(
            machine,
            details,
            &context.command_line(&routed.machine, &["restart"]),
        ),
        (_, Some(_)) => String::new(),
    };
    Reply::new(
        &operation_envelope(command, routed.machine, settled, recovered),
        text,
    )
}

/// `update_failed` for a restart into the Pending Version `version` that returned to the version
/// SpaceTerm Core ran before. `after` are the update facts read once it returned: the failure
/// they record since `before` says why.
pub(crate) fn update_failure(
    version: &str,
    before: Option<&UpdateFacts>,
    after: Option<&UpdateFacts>,
) -> Failure {
    let earlier = before
        .and_then(|facts| facts.last_failure.as_ref())
        .map(|failure| failure.id);
    let reason = after
        .and_then(|facts| facts.last_failure.as_ref())
        .filter(|failure| {
            earlier.is_none_or(|earlier| failure.id > earlier)
                && failure.version.as_str() == version
                && matches!(failure.kind, FailureKind::Start(_))
        })
        .map(|failure| super::status::failure_reason(failure.kind).1);
    Failure::with(
        Code::UpdateFailed,
        Details::UpdateFailed(UpdateFailedDetails {
            version: version.to_owned(),
            running: after.map(|facts| facts.running.to_string()),
            reason,
        }),
    )
}

/// The text of `update_failed`: why the Pending Version did not start, the version that runs,
/// and what happens to the Pending Version.
pub(crate) fn update_failure_text(
    machine: &str,
    details: &UpdateFailedDetails,
    restart: &str,
) -> String {
    let version = &details.version;
    let runs = match &details.running {
        Some(running) => format!("SpaceTerm Core on {machine} runs {running} again"),
        None => format!("SpaceTerm Core on {machine} returned to the version it ran before"),
    };
    match details.reason {
        Some(UpdateFailureReason::NotReady) => format!(
            "SpaceTerm Core {version} didn't start, so {runs}. It skips {version} until a newer version appears.\n"
        ),
        Some(UpdateFailureReason::PortInUse) => format!(
            "SpaceTerm Core {version} couldn't listen on the Network Access port because another program holds it, so {runs}. {version} stays downloaded. Free the port, then try again with: {restart}\n"
        ),
        Some(UpdateFailureReason::DiskFull) => format!(
            "SpaceTerm Core {version} couldn't start because the disk is full, so {runs}. {version} stays downloaded. Free some space, then try again with: {restart}\n"
        ),
        Some(UpdateFailureReason::Interrupted) => format!(
            "A reboot, logout or crash interrupted the restart into SpaceTerm Core {version}, so {runs}. {version} stays downloaded. Try again with: {restart}\n"
        ),
        _ => format!("SpaceTerm Core {version} didn't start, so {runs}.\n"),
    }
}

/// The envelope of a confirmed Stop or Restart, from its settled flow.
pub(crate) fn operation_envelope(
    command: &str,
    core: MachineRef,
    settled: Settled,
    recovered: Vec<RecoveredOperation>,
) -> Envelope<ServiceOperation> {
    let data = ServiceOperation {
        operation: settled.receipt.operation.clone(),
        receipt: settled.receipt,
        observed: settled.observed,
    };
    let envelope = match settled.failure {
        None => Envelope::ok(command, Some(core), data),
        Some(failure) => Envelope::error(command, Some(core), failure, data),
    };
    super::with_recovered(envelope, recovered)
}

/// On this machine a Stop's outcome is readable without the lane: the helper records it in the
/// ledger once SpaceTerm Core has exited. The record stays for the next lane connection to
/// acknowledge, because only SpaceTerm Core acknowledges ledger records.
///
/// It follows the operation's own `deadline`, and an interrupt moves that to the settlement
/// instant. A held ledger lock never blocks it: the read is tried again until then.
fn confirm_local_stop(context: &Context<'_>, settled: Settled, deadline: Instant) -> Settled {
    use spaceterm_core::service::operations::{Ledger, OperationId, State};
    let Some(id) = OperationId::parse(&settled.receipt.operation) else {
        return settled;
    };
    loop {
        let state = Ledger::open(context.identity)
            .and_then(|ledger| ledger.resolve_now(&id))
            .ok()
            .flatten()
            .map(|record| record.state);
        let (receipt_state, failure) = match state {
            Some(State::Done) => (ReceiptState::Done, None),
            Some(State::Failed { code, detail }) => (
                ReceiptState::Failed,
                Some(contract::from_lane_code(detail.as_deref().unwrap_or(&code))),
            ),
            Some(State::NotPerformed(_)) => (
                ReceiptState::NotPerformed,
                Some(Failure::new(Code::OperationFailed)),
            ),
            Some(State::Unresolved) => (
                ReceiptState::Unresolved,
                Some(Failure::new(Code::OutcomeUnconfirmed)),
            ),
            _ => match crate::interrupt::limit(deadline).checked_duration_since(Instant::now()) {
                Some(left) if !left.is_zero() => {
                    std::thread::sleep(left.min(Duration::from_millis(250)));
                    continue;
                }
                _ => return settled,
            },
        };
        let mut receipt = settled.receipt;
        receipt.code = failure.as_ref().map(|v| v.code);
        receipt.state = receipt_state;
        return Settled {
            receipt,
            observed: settled.observed,
            failure,
            acknowledged: false,
        };
    }
}

/// A finished operation flow, as the contract reports it.
pub struct Settled {
    pub receipt: Receipt,
    pub observed: Option<Observed>,
    pub failure: Option<Failure>,
    /// The flow acknowledged the receipt, so the operation is no longer pending.
    pub acknowledged: bool,
}

/// Maps the flow's outcome to a receipt and a failure.
pub fn settle(action: ServiceAction, outcome: Outcome) -> Settled {
    match outcome {
        Outcome::Shutdown { operation, boot } => Settled {
            receipt: Receipt {
                operation,
                action,
                state: ReceiptState::Launched,
                code: None,
                boot,
            },
            observed: Some(Observed::Shutdown),
            failure: Some(Failure::new(Code::OutcomeUnconfirmed)),
            acknowledged: false,
        },
        Outcome::Settled { receipt, boot } => {
            let observed = (receipt.boot != boot).then_some(Observed::Restarted);
            let failure = match admin::receipt_verdict(&receipt) {
                Verdict::Done => None,
                Verdict::Failed(code) => Some(
                    code.as_deref()
                        .map(contract::from_lane_code)
                        .unwrap_or(Failure::new(Code::OperationFailed)),
                ),
                Verdict::NotPerformed => Some(Failure::new(Code::OperationFailed)),
                // A settled receipt is never a shutdown, which only a lost lane reports.
                Verdict::Uncertain | Verdict::Shutdown => Some(unconfirmed(&receipt)),
            };
            Settled {
                receipt: receipt_of(&receipt),
                observed,
                failure,
                acknowledged: true,
            }
        }
        Outcome::Unconfirmed {
            operation,
            boot,
            last,
        } => Settled {
            receipt: last.as_ref().map(receipt_of).unwrap_or(Receipt {
                operation,
                action,
                state: ReceiptState::Launched,
                code: None,
                boot,
            }),
            observed: None,
            failure: Some(Failure::new(Code::OutcomeUnconfirmed)),
            acknowledged: false,
        },
    }
}

fn unconfirmed(receipt: &LaneReceipt) -> Failure {
    match receipt.action {
        LaneAction::Stop
        | LaneAction::Restart
        | LaneAction::Network { .. }
        | LaneAction::Uninstall => Failure::new(Code::OutcomeUnconfirmed),
    }
}

fn receipt_of(receipt: &LaneReceipt) -> Receipt {
    Receipt {
        operation: receipt.operation.clone(),
        action: match receipt.action {
            LaneAction::Stop => ServiceAction::Stop,
            LaneAction::Restart => ServiceAction::Restart,
            LaneAction::Network { .. } => ServiceAction::Network,
            LaneAction::Uninstall => ServiceAction::Uninstall,
        },
        state: match receipt.state {
            LaneOperationState::Admitted => ReceiptState::Admitted,
            LaneOperationState::Launched => ReceiptState::Launched,
            LaneOperationState::Running => ReceiptState::Running,
            LaneOperationState::Done => ReceiptState::Done,
            LaneOperationState::Failed => ReceiptState::Failed,
            LaneOperationState::NotPerformed => ReceiptState::NotPerformed,
            LaneOperationState::Unresolved => ReceiptState::Unresolved,
        },
        code: receipt
            .code
            .as_deref()
            .map(|code| contract::from_lane_code(code).code),
        boot: receipt.boot.clone(),
    }
}
