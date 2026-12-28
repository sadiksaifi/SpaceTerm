use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;

use spaceterm_core::service::lane::{LaneAction, LaneEffects};
use spaceterm_core::update::facts::{PendingVersion, Platform, Protocols, UpdateCheck};

use super::*;
use crate::updates::machines::Bundled;
use crate::updates::state::{Dismissed, MachineRow, MachineStage, Marks};

const LOCAL: MachineId = [1; 32];
const PENGUIN: MachineId = [2; 32];
/// Long enough for a follower thread to answer; a missing event fails within it.
const PROMPT: Duration = Duration::from_secs(5);
/// How long a test waits to show that something did not happen.
const QUIET: Duration = Duration::from_millis(300);

/// The update view's row for one Machine, with nothing dismissed or deferred on this desktop.
fn row(update: &MachineUpdate, now: u64) -> MachineRow {
    let dismissed = Dismissed::new();
    let deferred = HashMap::new();
    let checked = HashMap::new();
    let marks = Marks {
        dismissed: &dismissed,
        deferred: &deferred,
        pushes_held: false,
        checked: &checked,
        approved: &[],
        failed_together: &std::collections::BTreeMap::new(),
    };
    MachineRow::new(update, marks, now)
}

fn version(text: &str) -> Version {
    Version::parse(text).unwrap()
}

fn facts(revision: u64, sessions: u32, pending: Option<&str>) -> Observed {
    Observed {
        boot: "boot-1".into(),
        detailed: None,
        facts: UpdateFacts {
            revision,
            platform: Platform::LinuxX86_64,
            running: version("0.8.0"),
            pending: pending.map(|to| PendingVersion {
                version: version(to),
                protocols: Protocols::CURRENT,
                breaking: false,
                installed_at: 1,
                overdue_since: None,
                stranded: Vec::new(),
            }),
            sessions,
            operation: None,
            check: UpdateCheck::Never,
            skipped: None,
            last_failure: None,
        },
    }
}

/// A service lane the test scripts: `Facts` answers from a queue, `WaitFacts` blocks until the
/// test answers it or the follower abandons it, `Preview` ends `previewed` sessions, and every
/// request is recorded.
struct ScriptedLane {
    facts: Mutex<VecDeque<Result<Observed, ActionFailure>>>,
    waits: Mutex<mpsc::Receiver<Result<Observed, ActionFailure>>>,
    answer: Mutex<mpsc::Sender<Result<Observed, ActionFailure>>>,
    previewed: Mutex<u32>,
    /// The facts each Install answers with.
    install_result: Mutex<Result<UpdateFacts, ActionFailure>>,
    /// What each Execute answers.
    execute_result: Mutex<Result<(), ActionFailure>>,
    /// Each Execute first waits for another operation.
    execute_waits: Mutex<bool>,
    /// What each Resolve of an executed operation answers.
    resolve_result: Mutex<Result<(), ActionFailure>>,
    /// Earlier operations the next `Execute` acknowledges on its way, with their outcomes.
    execute_settles: Mutex<Vec<(String, Result<(), ActionFailure>)>>,
    requests: Mutex<Vec<String>>,
}

impl ScriptedLane {
    fn new(facts: impl IntoIterator<Item = Result<Observed, ActionFailure>>) -> Arc<Self> {
        let (answer, waits) = mpsc::channel();
        Arc::new(Self {
            facts: Mutex::new(facts.into_iter().collect()),
            waits: Mutex::new(waits),
            answer: Mutex::new(answer),
            previewed: Mutex::new(0),
            install_result: Mutex::new(Ok(self::facts(2, 0, Some("0.9.0")).facts)),
            execute_result: Mutex::new(Ok(())),
            execute_waits: Mutex::new(false),
            resolve_result: Mutex::new(Err(ActionFailure::Unconfirmed)),
            execute_settles: Mutex::new(Vec::new()),
            requests: Mutex::new(Vec::new()),
        })
    }

    /// Answers the pending `WaitFacts`.
    fn answer(&self, reply: Result<Observed, ActionFailure>) {
        self.answer.lock().unwrap().send(reply).unwrap();
    }

    fn preview_ends(&self, sessions: u32) {
        *self.previewed.lock().unwrap() = sessions;
    }

    fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }

    fn count(&self, prefix: &str) -> usize {
        self.requests()
            .iter()
            .filter(|request| request.starts_with(prefix))
            .count()
    }

    /// The requests other than reads.
    fn actions(&self) -> Vec<String> {
        self.requests()
            .into_iter()
            .filter(|request| request != "facts" && !request.starts_with("wait"))
            .collect()
    }

    fn record(&self, request: String) {
        self.requests.lock().unwrap().push(request);
    }
}

impl MachineLane for ScriptedLane {
    fn facts(&self) -> Result<Observed, ActionFailure> {
        self.record("facts".into());
        self.facts
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(Err(ActionFailure::Unreachable))
    }

    fn wait_facts(
        &self,
        boot: &str,
        revision: u64,
        stale: &dyn Fn() -> bool,
    ) -> Result<Observed, ActionFailure> {
        self.record(format!("wait {boot} {revision}"));
        let deadline = Instant::now() + PROMPT;
        let waits = self.waits.lock().unwrap();
        while Instant::now() < deadline && !stale() {
            if let Ok(reply) = waits.recv_timeout(Duration::from_millis(10)) {
                return reply;
            }
        }
        Err(ActionFailure::Unreachable)
    }

    fn check(&self) -> Result<(), ActionFailure> {
        self.record("check".into());
        Ok(())
    }

    fn install(&self, build: Option<&EmbeddedCore>) -> Result<UpdateFacts, ActionFailure> {
        self.record(build.map_or_else(
            || "install".into(),
            |build| format!("push {}", build.candidate.version()),
        ));
        self.install_result.lock().unwrap().clone()
    }

    fn preview(
        &self,
        change: LaneChange,
        _: &(dyn Fn(bool) + Sync),
    ) -> Result<admin::Preview, ActionFailure> {
        self.record(format!("preview {change:?}"));
        let ends = *self.previewed.lock().unwrap();
        Ok(admin::Preview {
            action: match change {
                LaneChange::Restart => LaneAction::Restart,
                LaneChange::Stop => LaneAction::Stop,
            },
            token: format!("token-{change:?}-{ends}"),
            expires_at: String::new(),
            effects: LaneEffects {
                ends_sessions: ends,
                sessions: Vec::new(),
                start_requires_machine: false,
                from: None,
                to: None,
                to_major: None,
            },
        })
    }

    fn execute(
        &self,
        preview: admin::Preview,
        report: &mut super::ExecuteReport,
        waiting: &(dyn Fn(bool) + Sync),
    ) -> Result<(), ActionFailure> {
        self.record(format!("execute {}", preview.token));
        if *self.execute_waits.lock().unwrap() {
            waiting(true);
        }
        report.operation = Some(format!("operation-{}", preview.token));
        report.settled = std::mem::take(&mut *self.execute_settles.lock().unwrap());
        *self.execute_result.lock().unwrap()
    }

    fn resolve(&self, operation: &str) -> Result<(), ActionFailure> {
        self.record(format!("resolve {operation}"));
        *self.resolve_result.lock().unwrap()
    }
}

#[derive(Clone, Copy)]
enum Script {
    Stopped,
    Offline,
    ServiceLaneRefused,
    /// Reached over the service lane of a route refused as incompatible, whose Core still
    /// refuses this desktop's work protocol.
    Incompatible,
    /// Reached over the service lane of a route refused as incompatible, whose Core now
    /// offers a compatible work protocol, as after an update.
    Readmitted,
    Lane,
}

struct ScriptedMachine {
    script: Arc<Mutex<Script>>,
    lane: Arc<ScriptedLane>,
    starts: Mutex<u32>,
    retries: Mutex<u32>,
    /// How many times the person's Connect asked its routes to connect.
    connects: Mutex<u32>,
    /// What Connect leads to: the script a route reaches after this long, or None when no
    /// route connects.
    connects_to: Mutex<Option<(Script, Duration)>>,
    connecting: Arc<AtomicBool>,
}

impl ScriptedMachine {
    fn new(script: Script, lane: Arc<ScriptedLane>) -> Arc<Self> {
        Arc::new(Self {
            script: Arc::new(Mutex::new(script)),
            lane,
            starts: Mutex::new(0),
            retries: Mutex::new(0),
            connects: Mutex::new(0),
            connects_to: Mutex::new(None),
            connecting: Arc::new(AtomicBool::new(false)),
        })
    }

    /// Makes Connect reach `script` after `delay`, while the route reads as connecting.
    fn connects_to(&self, script: Script, delay: Duration) {
        *self.connects_to.lock().unwrap() = Some((script, delay));
    }

    fn set(&self, script: Script) {
        *self.script.lock().unwrap() = script;
    }
}

impl Machine for ScriptedMachine {
    fn reach(&self) -> Reach {
        match *self.script.lock().unwrap() {
            Script::Stopped => Reach::Stopped,
            Script::Offline => Reach::Offline,
            Script::ServiceLaneRefused => Reach::Incompatible(Incompatible::CallerTooOld),
            Script::Incompatible => Reach::Lane {
                lane: Arc::clone(&self.lane) as Arc<dyn MachineLane>,
                work: Err(Incompatible::ListenerTooOld),
                refused: true,
            },
            Script::Readmitted => Reach::Lane {
                lane: Arc::clone(&self.lane) as Arc<dyn MachineLane>,
                work: Ok(()),
                refused: true,
            },
            Script::Lane => Reach::Lane {
                lane: Arc::clone(&self.lane) as Arc<dyn MachineLane>,
                work: Ok(()),
                refused: false,
            },
        }
    }

    fn start(&self) -> Result<(), ActionFailure> {
        *self.starts.lock().unwrap() += 1;
        Ok(())
    }

    fn retry(&self) {
        *self.retries.lock().unwrap() += 1;
    }

    fn connect(&self) {
        *self.connects.lock().unwrap() += 1;
        let Some((script, delay)) = *self.connects_to.lock().unwrap() else {
            return;
        };
        self.connecting.store(true, Ordering::SeqCst);
        // The route connects on its own thread, as the route registry's worker does.
        let connecting = Arc::clone(&self.connecting);
        let slot = Arc::clone(&self.script);
        std::thread::spawn(move || {
            std::thread::sleep(delay);
            *slot.lock().unwrap() = script;
            connecting.store(false, Ordering::SeqCst);
        });
    }

    fn connecting(&self) -> bool {
        self.connecting.load(Ordering::SeqCst)
    }
}

#[derive(Default)]
struct ScriptedSources {
    known: Mutex<Vec<Known>>,
    changed: Mutex<Option<Changed>>,
    /// Set when the adapter drops its watch.
    unwatched: Arc<AtomicBool>,
}

impl ScriptedSources {
    fn with(known: Vec<Known>) -> Arc<Self> {
        Arc::new(Self {
            known: Mutex::new(known),
            ..Self::default()
        })
    }

    fn set(&self, known: Vec<Known>) {
        *self.known.lock().unwrap() = known;
        self.change();
    }

    /// Reports a change, as the service watch or the route registry does.
    fn change(&self) {
        let changed = self.changed.lock().unwrap().clone().expect("watching");
        changed();
    }
}

struct Unwatch(Arc<AtomicBool>);

impl Drop for Unwatch {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

impl Sources for ScriptedSources {
    fn known(&self) -> Vec<Known> {
        self.known.lock().unwrap().clone()
    }

    fn watch(&self, changed: Changed) -> Result<Watching, MachineUpdatesError> {
        *self.changed.lock().unwrap() = Some(changed);
        Ok(Box::new(Unwatch(Arc::clone(&self.unwatched))))
    }
}

fn known(id: MachineId, name: &str, local: bool, machine: &Arc<ScriptedMachine>) -> Known {
    Known {
        id,
        name: SharedString::from(name.to_owned()),
        local,
        machine: Arc::clone(machine) as Arc<dyn Machine>,
    }
}

type Events = async_channel::Receiver<MachineUpdatesEvent>;

fn started(sources: &Arc<ScriptedSources>, restart_limit: Duration) -> (LiveMachines, Events) {
    let adapter = LiveMachines::with_restart_limit(
        Arc::clone(sources) as Arc<dyn Sources>,
        Arc::new(EmbeddedCores::new(None, "spaceterm-development")),
        restart_limit,
    );
    let (events, received) = async_channel::unbounded();
    adapter.start(events).unwrap();
    (adapter, received)
}

/// Waits until `condition` holds.
fn eventually(what: &str, condition: impl Fn() -> bool) {
    let deadline = Instant::now() + PROMPT;
    while !condition() {
        assert!(Instant::now() < deadline, "{what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The first event `matches` accepts, skipping the others.
fn until<T>(
    events: &Events,
    what: &str,
    mut matches: impl FnMut(&MachineUpdatesEvent) -> Option<T>,
) -> T {
    let deadline = Instant::now() + PROMPT;
    loop {
        match events.try_recv() {
            Ok(event) => {
                if let Some(found) = matches(&event) {
                    return found;
                }
            }
            Err(_) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
            Err(_) => panic!("{what} is reported"),
        }
    }
}

fn changed(events: &Events, what: &str, accept: impl Fn(&MachineUpdate) -> bool) -> MachineUpdate {
    until(events, what, |event| match event {
        MachineUpdatesEvent::Changed(update) if accept(update) => Some((**update).clone()),
        _ => None,
    })
}

/// Waits until every Machine in `ids` reported facts, in whatever order they arrive.
fn all_reported(events: &Events, ids: &[MachineId]) {
    let mut waiting: Vec<MachineId> = ids.to_vec();
    until(events, "every Machine's facts", |event| {
        if let MachineUpdatesEvent::Changed(update) = event
            && update.facts.is_some()
        {
            waiting.retain(|id| *id != update.machine);
        }
        waiting.is_empty().then_some(())
    });
}

fn finished(events: &Events, expected: &MachineAction) -> Result<(), ActionFailure> {
    until(events, "the action finishing", |event| match event {
        MachineUpdatesEvent::Finished {
            action, outcome, ..
        } if action == expected => Some(*outcome),
        _ => None,
    })
}

/// The adapter's preview of `action` on `machine`.
fn previewed(
    adapter: &LiveMachines,
    machine: MachineId,
    action: MachineAction,
) -> Result<MachinePreview, ActionFailure> {
    adapter.preview(machine, action, 1).recv_blocking().unwrap()
}

fn listing(events: &Events) -> Vec<MachineId> {
    until(events, "the Machines", |event| match event {
        MachineUpdatesEvent::Machines(machines) => {
            Some(machines.iter().map(|m| m.machine).collect())
        }
        _ => None,
    })
}

/// The adapter lists This Mac first, reads its facts, then long-polls `WaitFacts` with the run
/// and revision it holds, and reports each answer.
#[test]
fn a_local_core_reports_its_facts_and_follows_each_change() {
    let lane = ScriptedLane::new([Ok(facts(1, 3, None))]);
    let machine = ScriptedMachine::new(Script::Lane, Arc::clone(&lane));
    let sources = ScriptedSources::with(vec![known(LOCAL, "This Mac", true, &machine)]);
    let (_adapter, events) = started(&sources, RESTART_LIMIT);

    assert_eq!(listing(&events), [LOCAL]);
    let first = changed(&events, "the first facts", |update| update.facts.is_some());
    assert_eq!(first.link, MachineLink::Connected);
    assert_eq!(first.facts.as_ref().unwrap().sessions, 3);

    eventually("the long poll", || lane.count("wait") == 1);
    lane.answer(Ok(facts(2, 3, Some("0.9.0"))));
    let next = changed(&events, "the changed facts", |update| {
        update
            .facts
            .as_ref()
            .is_some_and(|facts| facts.revision == 2)
    });
    assert_eq!(
        next.facts.unwrap().pending.unwrap().version,
        version("0.9.0")
    );
    assert_eq!(lane.requests()[..2], ["facts", "wait boot-1 1"]);
}

#[test]
fn a_service_lane_refusal_does_not_report_an_earlier_boot() {
    let lane = ScriptedLane::new([Ok(facts(1, 0, None))]);
    let machine = ScriptedMachine::new(Script::Lane, lane);
    let sources = ScriptedSources::with(vec![known(LOCAL, "This Mac", true, &machine)]);
    let (_adapter, events) = started(&sources, RESTART_LIMIT);

    let connected = changed(&events, "the first run", |update| update.boot.is_some());
    assert_eq!(connected.boot.as_deref(), Some("boot-1"));

    machine.set(Script::ServiceLaneRefused);
    sources.change();
    let incompatible = changed(&events, "the incompatible answer", |update| {
        matches!(update.link, MachineLink::Incompatible(_))
    });
    assert_eq!(incompatible.boot, None);
}

/// A Core that answers `Facts` with `unsupported` reads as "Can't check", not as a missing
/// Machine or one that stays connecting.
#[test]
fn a_core_that_predates_update_facts_reads_cant_check() {
    let lane = ScriptedLane::new([Err(ActionFailure::Unavailable(Unavailable::CoreTooOld))]);
    let machine = ScriptedMachine::new(Script::Lane, Arc::clone(&lane));
    let sources = ScriptedSources::with(vec![known(PENGUIN, "penguin", false, &machine)]);
    let (_adapter, events) = started(&sources, RESTART_LIMIT);

    let update = changed(&events, "the unreported Core", |update| {
        update.link == MachineLink::Unreported
    });
    assert_eq!(
        row(&update, crate::updates::now()).stage,
        MachineStage::CantCheck
    );
}

/// A Core that does not answer is read again only after a change its sources report, never in
/// a loop.
#[test]
fn an_unreachable_core_is_read_again_only_after_a_change() {
    let lane = ScriptedLane::new([]);
    let machine = ScriptedMachine::new(Script::Lane, Arc::clone(&lane));
    let sources = ScriptedSources::with(vec![known(PENGUIN, "penguin", false, &machine)]);
    let (_adapter, events) = started(&sources, RESTART_LIMIT);
    changed(&events, "the offline Machine", |update| {
        matches!(update.link, MachineLink::Offline { .. })
    });
    std::thread::sleep(QUIET);
    assert_eq!(lane.count("facts"), 1, "no retry without a change");

    sources.change();
    eventually("a read after the change", || lane.count("facts") == 2);
    std::thread::sleep(QUIET);
    assert_eq!(lane.count("facts"), 2);
    assert_eq!(
        *machine.retries.lock().unwrap(),
        0,
        "routes keep their backoff"
    );
}

/// A deliberately stopped local Core reads as Stopped from the service manager alone. Start
/// runs through the service manager, and the started Core's facts follow the next change.
#[test]
fn a_stopped_local_core_reads_stopped_and_starts_through_the_service_manager() {
    let lane = ScriptedLane::new([Ok(facts(1, 0, None))]);
    let machine = ScriptedMachine::new(Script::Stopped, Arc::clone(&lane));
    let sources = ScriptedSources::with(vec![known(LOCAL, "This Mac", true, &machine)]);
    let (adapter, events) = started(&sources, RESTART_LIMIT);

    changed(&events, "the stopped Core", |update| {
        update.link == MachineLink::Stopped
    });
    assert!(lane.requests().is_empty(), "a stopped Core is not dialed");

    adapter.perform(LOCAL, MachineAction::Start);
    assert_eq!(finished(&events, &MachineAction::Start), Ok(()));
    assert_eq!(*machine.starts.lock().unwrap(), 1);

    machine.set(Script::Lane);
    sources.change();
    let running = changed(&events, "the started Core", |update| {
        update.link == MachineLink::Connected && update.facts.is_some()
    });
    assert_eq!(running.facts.unwrap().sessions, 0);
}

/// A service 1.2 Core that is then deliberately stopped reads as stopped in every copy of its
/// facts: the update view counts no sessions and nothing running from its last detailed answer.
#[test]
fn a_stopped_service_1_2_core_keeps_no_sessions_from_its_detailed_facts() {
    let mut answered = facts(1, 2, Some("0.9.0"));
    answered.detailed = Some(spaceterm_core::update::DetailedUpdateFacts {
        facts: answered.facts.clone(),
        continuation: None,
        working: 2,
        restart: None,
    });
    let lane = ScriptedLane::new([Ok(answered)]);
    let machine = ScriptedMachine::new(Script::Lane, Arc::clone(&lane));
    let sources = ScriptedSources::with(vec![known(LOCAL, "This Mac", true, &machine)]);
    let (_adapter, events) = started(&sources, RESTART_LIMIT);
    let running = changed(&events, "the running Core", |update| {
        update.link == MachineLink::Connected && update.facts.is_some()
    });
    assert_eq!(row(&running, 1).sessions, 2);

    machine.set(Script::Stopped);
    sources.change();
    let stopped = changed(&events, "the stopped Core", |update| {
        update.link == MachineLink::Stopped
    });
    assert_eq!(stopped.facts.as_ref().map(|facts| facts.sessions), Some(0));
    assert_eq!(row(&stopped, 1).sessions, 0);
}

/// Install and Check Again become their lane requests. A Restart performed without a preview
/// executes only the Core's preview of the sessions the person saw. Stop is refused on a paired
/// Machine without dialing it.
#[test]
fn actions_become_lane_requests_and_stop_stays_local() {
    let remote_lane = ScriptedLane::new([Ok(facts(1, 3, Some("0.9.0")))]);
    remote_lane.preview_ends(3);
    let remote = ScriptedMachine::new(Script::Lane, Arc::clone(&remote_lane));
    let local_lane = ScriptedLane::new([Ok(facts(1, 2, None))]);
    local_lane.preview_ends(2);
    let local = ScriptedMachine::new(Script::Lane, Arc::clone(&local_lane));
    let sources = ScriptedSources::with(vec![
        known(LOCAL, "This Mac", true, &local),
        known(PENGUIN, "penguin", false, &remote),
    ]);
    let (adapter, events) = started(&sources, RESTART_LIMIT);
    all_reported(&events, &[LOCAL, PENGUIN]);

    for action in [MachineAction::Install, MachineAction::CheckAgain] {
        adapter.perform(PENGUIN, action.clone());
        assert_eq!(finished(&events, &action), Ok(()));
    }
    adapter.execute(
        previewed(&adapter, PENGUIN, MachineAction::Restart).unwrap(),
        1,
    );
    assert_eq!(finished(&events, &MachineAction::Restart), Ok(()));
    assert_eq!(
        previewed(&adapter, PENGUIN, MachineAction::Stop),
        Err(ActionFailure::Failed),
        "Stop is This Mac's alone"
    );
    adapter.execute(previewed(&adapter, LOCAL, MachineAction::Stop).unwrap(), 1);
    assert_eq!(finished(&events, &MachineAction::Stop), Ok(()));

    assert_eq!(
        remote_lane.actions(),
        [
            "install",
            "check",
            "preview Restart",
            "execute token-Restart-3"
        ]
    );
    assert_eq!(
        local_lane.actions(),
        ["preview Stop", "execute token-Stop-2"]
    );
}

/// Restart and Stop never run through `perform`, with facts known or not: only a preview the
/// person confirmed runs them, so nothing reaches the Core.
#[test]
fn perform_never_restarts_or_stops() {
    let lane = ScriptedLane::new([Ok(facts(1, 0, Some("0.9.0")))]);
    let machine = ScriptedMachine::new(Script::Lane, Arc::clone(&lane));
    let unreported_lane =
        ScriptedLane::new([Err(ActionFailure::Unavailable(Unavailable::CoreTooOld))]);
    let unreported = ScriptedMachine::new(Script::Lane, Arc::clone(&unreported_lane));
    let sources = ScriptedSources::with(vec![
        known(LOCAL, "This Mac", true, &unreported),
        known(PENGUIN, "penguin", false, &machine),
    ]);
    let (adapter, events) = started(&sources, RESTART_LIMIT);
    let (mut facts_seen, mut unreported_seen) = (false, false);
    until(&events, "both Machines", |event| {
        if let MachineUpdatesEvent::Changed(update) = event {
            facts_seen |= update.machine == PENGUIN && update.facts.is_some();
            unreported_seen |= update.machine == LOCAL && update.link == MachineLink::Unreported;
        }
        (facts_seen && unreported_seen).then_some(())
    });

    for (id, action) in [
        (PENGUIN, MachineAction::Restart),
        (LOCAL, MachineAction::Restart),
        (LOCAL, MachineAction::Stop),
    ] {
        adapter.perform(id, action.clone());
        assert_eq!(finished(&events, &action), Err(ActionFailure::Failed));
    }
    assert!(lane.actions().is_empty() && unreported_lane.actions().is_empty());
}

/// A preview reports what the Core itself will end, and executing it runs exactly that
/// preview's token. A preview the adapter did not issue, or one already executed, asks again.
#[test]
fn an_executed_preview_runs_the_cores_own_token() {
    let lane = ScriptedLane::new([Err(ActionFailure::Unavailable(Unavailable::CoreTooOld))]);
    lane.preview_ends(4);
    let machine = ScriptedMachine::new(Script::Lane, Arc::clone(&lane));
    let sources = ScriptedSources::with(vec![known(PENGUIN, "penguin", false, &machine)]);
    let (adapter, events) = started(&sources, RESTART_LIMIT);
    changed(&events, "the unreported Core", |update| {
        update.link == MachineLink::Unreported
    });

    let preview = adapter
        .preview(PENGUIN, MachineAction::Restart, 1)
        .recv_blocking()
        .unwrap()
        .unwrap();
    assert_eq!(preview.sessions, 4, "the Core's own count, with no facts");
    assert_eq!(preview.action, MachineAction::Restart);

    let forged = MachinePreview {
        id: preview.id + 1,
        ..preview.clone()
    };
    adapter.execute(forged, 1);
    assert_eq!(
        finished(&events, &MachineAction::Restart),
        Err(ActionFailure::Changed)
    );
    adapter.execute(preview.clone(), 1);
    assert_eq!(finished(&events, &MachineAction::Restart), Ok(()));
    adapter.execute(preview, 1);
    assert_eq!(
        finished(&events, &MachineAction::Restart),
        Err(ActionFailure::Changed)
    );
    assert_eq!(
        lane.actions(),
        ["preview Restart", "execute token-Restart-4"]
    );

    let refused = adapter
        .preview(PENGUIN, MachineAction::Stop, 1)
        .recv_blocking()
        .unwrap();
    assert_eq!(refused, Err(ActionFailure::Failed), "Stop stays local");
}

/// A restart whose Core does not answer again before the limit reads "Can't confirm" for the
/// Pending Version it restarted into, rather than Offline.
#[test]
fn a_restart_that_does_not_come_back_reads_cant_confirm() {
    let lane = ScriptedLane::new([Ok(facts(1, 0, Some("0.9.0")))]);
    let machine = ScriptedMachine::new(Script::Lane, Arc::clone(&lane));
    let sources = ScriptedSources::with(vec![known(PENGUIN, "penguin", false, &machine)]);
    let (adapter, events) = started(&sources, Duration::from_millis(300));
    changed(&events, "the facts", |update| update.facts.is_some());

    adapter.execute(
        previewed(&adapter, PENGUIN, MachineAction::Restart).unwrap(),
        1,
    );
    assert_eq!(finished(&events, &MachineAction::Restart), Ok(()));
    // The Core closes its lane to restart and does not come back.
    let unconfirmed = changed(&events, "the unconfirmed restart", |update| {
        matches!(update.link, MachineLink::Unconfirmed { .. })
    });
    assert!(matches!(
        unconfirmed.link,
        MachineLink::Unconfirmed { expected, .. } if expected == version("0.9.0")
    ));
}

/// While a restart this desktop asked for has not come back, the Machine's routes retry now, at
/// most every two seconds however often its sources change, and stop once the Core answers.
#[test]
fn an_expected_restart_retries_the_machines_routes_until_the_core_returns() {
    let lane = ScriptedLane::new([Ok(facts(1, 0, Some("0.9.0")))]);
    let machine = ScriptedMachine::new(Script::Lane, Arc::clone(&lane));
    let sources = ScriptedSources::with(vec![known(PENGUIN, "penguin", false, &machine)]);
    let (adapter, events) = started(&sources, RESTART_LIMIT);
    changed(&events, "the facts", |update| update.facts.is_some());

    adapter.execute(
        previewed(&adapter, PENGUIN, MachineAction::Restart).unwrap(),
        1,
    );
    assert_eq!(finished(&events, &MachineAction::Restart), Ok(()));
    // The Core closes its lane to restart, and its route drops.
    machine.set(Script::Offline);
    lane.answer(Err(ActionFailure::Unreachable));
    eventually("a retry of the routes", || {
        *machine.retries.lock().unwrap() == 1
    });
    for _ in 0..3 {
        sources.change();
    }
    std::thread::sleep(QUIET);
    assert_eq!(
        *machine.retries.lock().unwrap(),
        1,
        "at most every two seconds"
    );

    let mut returned = facts(1, 0, None);
    returned.boot = "boot-2".into();
    returned.facts.running = version("0.9.0");
    lane.facts.lock().unwrap().push_back(Ok(returned));
    machine.set(Script::Lane);
    sources.change();
    changed(&events, "the returned Core", |update| {
        update
            .facts
            .as_ref()
            .is_some_and(|facts| facts.running == version("0.9.0"))
    });
    machine.set(Script::Offline);
    lane.answer(Err(ActionFailure::Unreachable));
    changed(&events, "the offline Machine", |update| {
        matches!(update.link, MachineLink::Offline { .. })
    });
    std::thread::sleep(Duration::from_millis(2200));
    sources.change();
    std::thread::sleep(QUIET);
    assert_eq!(
        *machine.retries.lock().unwrap(),
        1,
        "no restart is expected now"
    );
}

/// A restart whose outcome nothing confirmed may still be running, so the Machine keeps
/// expecting it and says it can't confirm the restart once its wait ends, instead of offline.
#[test]
fn an_unconfirmed_restart_keeps_expecting_the_core_and_then_cannot_confirm_it() {
    let lane = ScriptedLane::new([Ok(facts(1, 0, Some("0.9.0")))]);
    *lane.execute_result.lock().unwrap() = Err(ActionFailure::Unconfirmed);
    let machine = ScriptedMachine::new(Script::Lane, Arc::clone(&lane));
    let sources = ScriptedSources::with(vec![known(PENGUIN, "penguin", false, &machine)]);
    let (adapter, events) = started(&sources, Duration::from_millis(300));
    changed(&events, "the facts", |update| update.facts.is_some());

    adapter.execute(
        previewed(&adapter, PENGUIN, MachineAction::Restart).unwrap(),
        1,
    );
    assert_eq!(
        finished(&events, &MachineAction::Restart),
        Err(ActionFailure::Unconfirmed)
    );
    machine.set(Script::Offline);
    lane.answer(Err(ActionFailure::Unreachable));
    changed(&events, "the unconfirmed restart", |update| {
        matches!(update.link, MachineLink::Unconfirmed { .. })
    });
}

/// The action that finished as `expected`, with its outcome and the operation Check Status reads.
fn finished_operation(
    events: &Events,
    expected: &MachineAction,
) -> (Result<(), ActionFailure>, Option<ServiceOperation>) {
    until(events, "the action finishing", |event| match event {
        MachineUpdatesEvent::Finished {
            action,
            outcome,
            operation,
            ..
        } if action == expected => Some((*outcome, operation.clone())),
        _ => None,
    })
}

/// Check Status after an unconfirmed restart reads that restart's own receipt, also after an
/// unrelated action on the same Machine, and restarts nothing again.
#[test]
fn check_status_reads_the_original_restarts_receipt() {
    use crate::updates::machines::Checked;
    let lane = ScriptedLane::new([Ok(facts(1, 0, None))]);
    *lane.execute_result.lock().unwrap() = Err(ActionFailure::Unconfirmed);
    let machine = ScriptedMachine::new(Script::Lane, Arc::clone(&lane));
    let sources = ScriptedSources::with(vec![known(PENGUIN, "penguin", false, &machine)]);
    let (adapter, events) = started(&sources, RESTART_LIMIT);
    changed(&events, "the facts", |update| update.facts.is_some());

    let preview = previewed(&adapter, PENGUIN, MachineAction::Restart).unwrap();
    adapter.execute(preview, 1);
    let (outcome, operation) = finished_operation(&events, &MachineAction::Restart);
    assert_eq!(outcome, Err(ActionFailure::Unconfirmed));
    let operation = operation.expect("the unconfirmed restart names its operation");
    let check = MachineAction::CheckStatus(Checked::Restart, operation.clone());

    // An unrelated check runs on the same Machine first.
    adapter.perform(PENGUIN, MachineAction::CheckAgain);
    let _ = finished(&events, &MachineAction::CheckAgain);
    // The receipt has not settled yet, so Check Status offers itself again for the same one.
    adapter.perform(PENGUIN, check.clone());
    assert_eq!(
        finished_operation(&events, &check),
        (Err(ActionFailure::Unconfirmed), Some(operation.clone()))
    );
    // Later it says the restart was done.
    *lane.resolve_result.lock().unwrap() = Ok(());
    adapter.perform(PENGUIN, check.clone());
    assert_eq!(finished(&events, &check), Ok(()));
    let resolved: Vec<_> = lane
        .requests()
        .into_iter()
        .filter(|request| request.starts_with("resolve "))
        .collect();
    assert_eq!(
        resolved,
        [
            format!("resolve {}", operation.id()),
            format!("resolve {}", operation.id())
        ]
    );
    assert_eq!(lane.count("execute"), 1, "Check Status restarts nothing");
}

/// A later Stop on the same Machine, which fails, never answers for an earlier unconfirmed
/// restart. When that Stop's `Execute` acknowledges the restart's receipt on its way, Check
/// Status for the restart still reads what that receipt said, once.
#[test]
fn check_status_keeps_its_own_operation_through_a_later_action() {
    use crate::updates::machines::Checked;
    let lane = ScriptedLane::new([Ok(facts(1, 0, None))]);
    *lane.execute_result.lock().unwrap() = Err(ActionFailure::Unconfirmed);
    let machine = ScriptedMachine::new(Script::Lane, Arc::clone(&lane));
    let sources = ScriptedSources::with(vec![known(LOCAL, "This Mac", true, &machine)]);
    let (adapter, events) = started(&sources, RESTART_LIMIT);
    changed(&events, "the facts", |update| update.facts.is_some());

    adapter.execute(
        previewed(&adapter, LOCAL, MachineAction::Restart).unwrap(),
        1,
    );
    let (_, restart) = finished_operation(&events, &MachineAction::Restart);
    let restart = restart.expect("the restart names its operation");

    // The later Stop acknowledges the restart's settled, failed receipt, then fails itself.
    *lane.execute_settles.lock().unwrap() =
        vec![(restart.id().to_owned(), Err(ActionFailure::DiskFull))];
    *lane.execute_result.lock().unwrap() = Err(ActionFailure::Failed);
    adapter.execute(previewed(&adapter, LOCAL, MachineAction::Stop).unwrap(), 1);
    assert_eq!(
        finished(&events, &MachineAction::Stop),
        Err(ActionFailure::Failed)
    );

    let check = MachineAction::CheckStatus(Checked::Restart, restart.clone());
    adapter.perform(LOCAL, check.clone());
    assert_eq!(
        finished(&events, &check),
        Err(ActionFailure::DiskFull),
        "the restart's own receipt answers, not the Stop"
    );
    // The acknowledged outcome is read once; afterwards the Core is asked again.
    adapter.perform(LOCAL, check.clone());
    assert_eq!(finished(&events, &check), Err(ActionFailure::Unconfirmed));
    assert_eq!(lane.count("resolve"), 1);
}

/// An incompatible Core that restarts into a compatible version and answers again before the
/// follower finds it unreachable still gets its refused work route checked once more, so the
/// work connection returns without Reconnect. Later changes check it no further.
#[test]
fn a_restart_out_of_incompatibility_that_returns_at_once_rechecks_the_work_route_once() {
    let lane = ScriptedLane::new([Ok(facts(1, 0, Some("0.9.0")))]);
    let machine = ScriptedMachine::new(Script::Incompatible, Arc::clone(&lane));
    let sources = ScriptedSources::with(vec![known(PENGUIN, "penguin", false, &machine)]);
    let (adapter, events) = started(&sources, RESTART_LIMIT);
    changed(&events, "the incompatible Core", |update| {
        matches!(update.link, MachineLink::Incompatible(_))
    });

    let preview = previewed(&adapter, PENGUIN, MachineAction::Restart).unwrap();
    // The Core restarts into a compatible version, and its service lane answers again before
    // the follower reads its reach, so the follower never finds it unreachable.
    let mut returned = facts(1, 0, None);
    returned.boot = "boot-2".into();
    returned.facts.running = version("0.9.0");
    lane.facts.lock().unwrap().push_back(Ok(returned));
    machine.set(Script::Readmitted);
    adapter.execute(preview, 1);
    assert_eq!(finished(&events, &MachineAction::Restart), Ok(()));
    changed(&events, "the compatible Core", |update| {
        update.link == MachineLink::Connected
    });
    eventually("a recheck of the refused work route", || {
        *machine.retries.lock().unwrap() == 1
    });

    for _ in 0..3 {
        sources.change();
    }
    std::thread::sleep(QUIET);
    assert_eq!(
        *machine.retries.lock().unwrap(),
        1,
        "one recheck per observed compatibility change"
    );
}

/// A route change while a long poll waits abandons it and reads the Machine's reach again,
/// so a disconnected Machine stops reading as connected.
#[test]
fn a_disconnect_abandons_the_long_poll_and_reads_the_reach_again() {
    let lane = ScriptedLane::new([Ok(facts(1, 0, None))]);
    let machine = ScriptedMachine::new(Script::Lane, Arc::clone(&lane));
    let sources = ScriptedSources::with(vec![known(PENGUIN, "penguin", false, &machine)]);
    let (_adapter, events) = started(&sources, RESTART_LIMIT);
    changed(&events, "the facts", |update| update.facts.is_some());
    eventually("the long poll", || lane.count("wait") == 1);

    machine.set(Script::Offline);
    sources.change();
    changed(&events, "the disconnected Machine", |update| {
        matches!(update.link, MachineLink::Offline { .. })
    });
    std::thread::sleep(QUIET);
    assert_eq!(lane.count("wait"), 1, "no further long poll");
}

/// One Machine is listed once however many sources name it, and a Machine whose source is
/// replaced, as when its only connected route changes, is followed through the new source.
#[test]
fn one_machine_id_is_one_row_followed_through_its_current_source() {
    let old_lane = ScriptedLane::new([]);
    let old = ScriptedMachine::new(Script::Offline, Arc::clone(&old_lane));
    let new_lane = ScriptedLane::new([Ok(facts(1, 1, None))]);
    let new = ScriptedMachine::new(Script::Lane, Arc::clone(&new_lane));
    let sources = ScriptedSources::with(vec![
        known(PENGUIN, "penguin", false, &old),
        known(PENGUIN, "penguin (LAN)", false, &new),
    ]);
    let (_adapter, events) = started(&sources, RESTART_LIMIT);
    assert_eq!(listing(&events), [PENGUIN]);
    changed(&events, "the offline Machine", |update| {
        matches!(update.link, MachineLink::Offline { .. })
    });
    assert_eq!(new_lane.count("facts"), 0);

    sources.set(vec![known(PENGUIN, "penguin", false, &new)]);
    let connected = changed(&events, "facts over the new route", |update| {
        update.facts.is_some()
    });
    assert_eq!(connected.machine, PENGUIN);
    assert_eq!(new_lane.count("facts"), 1);
}

/// A Machine paired while the adapter runs, or removed, lists every Machine again.
#[test]
fn added_and_removed_machines_are_listed_again() {
    let local = ScriptedMachine::new(Script::Offline, ScriptedLane::new([]));
    let remote = ScriptedMachine::new(Script::Offline, ScriptedLane::new([]));
    let sources = ScriptedSources::with(vec![known(LOCAL, "This Mac", true, &local)]);
    let (_adapter, events) = started(&sources, RESTART_LIMIT);
    assert_eq!(listing(&events), [LOCAL]);

    sources.set(vec![
        known(LOCAL, "This Mac", true, &local),
        known(PENGUIN, "penguin", false, &remote),
    ]);
    assert_eq!(listing(&events), [LOCAL, PENGUIN]);

    sources.set(vec![known(LOCAL, "This Mac", true, &local)]);
    assert_eq!(listing(&events), [LOCAL]);
}

/// Dropping the adapter while every Machine is idle ends its watch, its coordinator and its
/// followers, with no event or change to wake them.
#[test]
fn dropping_the_adapter_ends_every_thread_while_idle() {
    let lane = ScriptedLane::new([Ok(facts(1, 0, None))]);
    let polled = ScriptedMachine::new(Script::Lane, Arc::clone(&lane));
    let stopped = ScriptedMachine::new(Script::Stopped, ScriptedLane::new([]));
    let sources = ScriptedSources::with(vec![
        known(LOCAL, "This Mac", true, &stopped),
        known(PENGUIN, "penguin", false, &polled),
    ]);
    let (adapter, events) = started(&sources, RESTART_LIMIT);
    changed(&events, "the stopped Core", |update| {
        update.link == MachineLink::Stopped
    });
    eventually("the long poll", || lane.count("wait") == 1);

    drop(adapter);
    assert!(sources.unwatched.load(Ordering::SeqCst), "the watch ended");
    eventually("every thread let go of its Machine", || {
        Arc::strong_count(&stopped) == 2 && Arc::strong_count(&polled) == 2
    });
    eventually("the events channel closed", || events.is_closed());
}

#[test]
fn lane_codes_become_typed_failures() {
    assert_eq!(
        failure_of_code("unsupported"),
        ActionFailure::Unavailable(Unavailable::CoreTooOld)
    );
    assert_eq!(failure_of_code("service_busy"), ActionFailure::Busy);
    assert_eq!(failure_of_code("changed"), ActionFailure::Changed);
    assert_eq!(failure_of_code("not_running"), ActionFailure::Unreachable);
    assert_eq!(failure_of_code("local_only"), ActionFailure::Failed);
}

/// A catalog signed with the repository's public nonproduction seed. Candidate discovery uses
/// the production archive verifier, including its platform, identity and resource checks.
struct Catalog(std::path::PathBuf);

impl Catalog {
    fn new(identity: &str) -> Self {
        Self::floored(identity, "0.9.0", "0.0.0")
    }

    /// A catalog whose build is `version` with the Update Floor `floor`.
    fn floored(identity: &str, version: &str, floor: &str) -> Self {
        use ring::signature::Ed25519KeyPair;
        use sha2::{Digest, Sha256};
        use std::path::{Path, PathBuf};

        let mut random = [0; 8];
        getrandom::fill(&mut random).unwrap();
        let root = std::env::temp_dir().join(format!(
            "spaceterm-live-push-{:x}",
            u64::from_ne_bytes(random)
        ));
        let target = "x86_64-unknown-linux-gnu";
        let layout = spaceterm_core::service::Layout::for_target(target, identity).unwrap();
        let manifest = serde_json::json!({
            "schema": 1, "stapled": false, "source_sha256": null, "identity": identity, "target": target,
            "commit": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "version": version,
            "floor": floor, "protocols": Protocols::CURRENT,
        });
        let mut entries = vec![
            (
                PathBuf::from("build.json"),
                manifest.to_string().into_bytes(),
                0o644,
            ),
            (layout.executable(), b"embedded Core".to_vec(), 0o755),
            (
                layout.resources().join("terminfo/x/xterm-spaceterm"),
                b"terminfo".to_vec(),
                0o644,
            ),
        ];
        for resource in serde_json::from_str::<Vec<PathBuf>>(include_str!(
            "../../../../packaging/core-resources.json"
        ))
        .unwrap()
        {
            entries.push((
                layout.resource(&resource).unwrap(),
                b"resource".to_vec(),
                0o644,
            ));
        }
        let encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        let mut archive = tar::Builder::new(encoder);
        for (path, bytes, mode) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_size(bytes.len() as u64);
            header.set_mode(mode);
            header.set_cksum();
            archive
                .append_data(&mut header, Path::new("core").join(path), bytes.as_slice())
                .unwrap();
        }
        let bytes = archive.into_inner().unwrap().finish().unwrap();
        let entry = root.join(target);
        std::fs::create_dir_all(&entry).unwrap();
        std::fs::write(entry.join("artifact.tar.gz"), &bytes).unwrap();
        let key = Ed25519KeyPair::from_seed_unchecked(&[0x5a; 32]).unwrap();
        std::fs::write(entry.join("artifact.sig"), key.sign(&bytes).as_ref()).unwrap();
        std::fs::write(
            entry.join("artifact.sha256"),
            format!("{:x}", Sha256::digest(&bytes)),
        )
        .unwrap();
        Self(root)
    }

    fn embedded(&self, identity: &str) -> EmbeddedCores {
        EmbeddedCores::new(Some(self.0.clone()), identity)
    }
}

impl Drop for Catalog {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn a_core_without_feed_access_offers_the_verified_embedded_build() {
    use spaceterm_core::update::facts::CheckFailure;

    for identity in ["spaceterm-development", "spaceterm-preflight"] {
        let catalog = Catalog::new(identity);
        let mut observed = facts(1, 3, None);
        observed.facts.check = UpdateCheck::Disabled;
        let lane = ScriptedLane::new([Ok(observed)]);
        let script = if identity == "spaceterm-preflight" {
            Script::Incompatible
        } else {
            Script::Lane
        };
        let machine = ScriptedMachine::new(script, Arc::clone(&lane));
        let sources = ScriptedSources::with(vec![known(PENGUIN, "penguin", false, &machine)]);
        let adapter = LiveMachines::new(sources, catalog.embedded(identity));
        let (sent, events) = async_channel::unbounded();
        adapter.start(sent).unwrap();
        let update = changed(&events, "the Core with no feed", |update| {
            update.facts.is_some()
        });
        assert_eq!(update.push, Some(version("0.9.0")));

        let mut failing = facts(2, 3, None);
        failing.facts.check = UpdateCheck::Failing {
            since: 1,
            last_success: None,
            reason: CheckFailure::Network,
        };
        lane.answer(Ok(failing));
        let update = changed(&events, "the failed feed check", |update| {
            update
                .facts
                .as_ref()
                .is_some_and(|facts| facts.revision == 2)
        });
        assert_eq!(update.push, Some(version("0.9.0")));
    }
}

/// A Core below the embedded build's Update Floor gets no push across the floor. Install asks
/// the Core to update from its own feed, which reaches the floor through a Stepping Stone.
#[test]
fn a_core_below_the_embedded_floor_gets_no_push_and_installs_from_its_feed() {
    let catalog = Catalog::floored("spaceterm-development", "1.2.2", "1.1.0");
    let mut observed = facts(1, 2, None);
    observed.facts.running = version("1.0.0");
    let lane = ScriptedLane::new([Ok(observed.clone())]);
    let machine = ScriptedMachine::new(Script::Lane, Arc::clone(&lane));
    let sources = ScriptedSources::with(vec![known(PENGUIN, "penguin", false, &machine)]);
    let adapter = LiveMachines::new(sources, catalog.embedded("spaceterm-development"));
    let (sent, events) = async_channel::unbounded();
    adapter.start(sent).unwrap();
    let update = changed(&events, "the Core facts", |update| update.facts.is_some());
    assert_eq!(update.push, None, "no push crosses the floor");
    let floor = spaceterm_core::update::ordering::Floor::parse("1.1.0").unwrap();
    assert_eq!(
        update.bundled,
        Some(Bundled {
            version: version("1.2.2"),
            floor: Some(floor),
        }),
        "the Machine's row learns the floor it needs first"
    );

    // The fetch leaves the Stepping Stone downloaded, whether it fetched it now or the Core's
    // own check had already, before this desktop's facts showed it.
    let mut fetched = observed.facts.clone();
    fetched.pending = facts(2, 2, Some("1.1.0")).facts.pending;
    *lane.install_result.lock().unwrap() = Ok(fetched);
    adapter.perform(PENGUIN, MachineAction::Install);
    assert_eq!(finished(&events, &MachineAction::Install), Ok(()));
    assert!(
        lane.requests().contains(&"install".into()),
        "Install asks the Core to update from its own feed"
    );

    // The Core couldn't get the Stepping Stone: its feed failed, or named nothing newer.
    for result in [Err(ActionFailure::Unreachable), Ok(observed.facts.clone())] {
        *lane.install_result.lock().unwrap() = result.clone();
        adapter.perform(PENGUIN, MachineAction::Install);
        assert_eq!(
            finished(&events, &MachineAction::Install),
            Err(ActionFailure::NeedsFloor(floor)),
            "{result:?}"
        );
    }
}

#[test]
fn a_core_can_download_an_intermediate_stepping_stone_below_the_embedded_floor() {
    // ADR 0064's feed chain: 1.2.2 needs 1.2.0, which needs 1.1.0, which admits 1.0.0.
    let catalog = Catalog::floored("spaceterm-development", "1.2.2", "1.2.0");
    let mut observed = facts(1, 2, None);
    observed.facts.running = version("1.0.0");
    let lane = ScriptedLane::new([Ok(observed.clone())]);
    let machine = ScriptedMachine::new(Script::Lane, Arc::clone(&lane));
    let sources = ScriptedSources::with(vec![known(PENGUIN, "penguin", false, &machine)]);
    let adapter = LiveMachines::new(sources, catalog.embedded("spaceterm-development"));
    let (sent, events) = async_channel::unbounded();
    adapter.start(sent).unwrap();
    let update = changed(&events, "the Core facts", |update| update.facts.is_some());
    assert_eq!(update.push, None);

    let mut fetched = observed.facts;
    fetched.pending = facts(2, 2, Some("1.1.0")).facts.pending;
    *lane.install_result.lock().unwrap() = Ok(fetched);
    adapter.perform(PENGUIN, MachineAction::Install);
    assert_eq!(finished(&events, &MachineAction::Install), Ok(()));
    assert_eq!(lane.actions(), vec!["install"]);
}

#[test]
fn install_delivers_the_offered_build_to_local_and_paired_cores() {
    for (id, local) in [(LOCAL, true), (PENGUIN, false)] {
        let catalog = Catalog::new("spaceterm-development");
        let lane = ScriptedLane::new([Ok(facts(1, 3, None))]);
        let machine = ScriptedMachine::new(Script::Lane, Arc::clone(&lane));
        let sources = ScriptedSources::with(vec![known(id, "Machine", local, &machine)]);
        let adapter = LiveMachines::new(sources, catalog.embedded("spaceterm-development"));
        let (sent, events) = async_channel::unbounded();
        adapter.start(sent).unwrap();
        changed(&events, "the Core facts", |update| update.facts.is_some());
        adapter.perform(id, MachineAction::Install);
        assert_eq!(finished(&events, &MachineAction::Install), Ok(()));
        assert!(
            lane.requests().contains(&"push 0.9.0".into()),
            "Install sends the embedded build instead of fetching a feed"
        );
        adapter.perform(id, MachineAction::Fetch);
        assert_eq!(finished(&events, &MachineAction::Fetch), Ok(()));
        assert_eq!(
            lane.actions(),
            ["push 0.9.0", "install"],
            "Fetch leaves the embedded build out"
        );
    }
}

#[test]
fn offers_follow_pending_running_and_skipped_versions_and_survive_offline() {
    let catalog = Catalog::new("spaceterm-development");
    let lane = ScriptedLane::new([Ok(facts(1, 3, None))]);
    let machine = ScriptedMachine::new(Script::Lane, Arc::clone(&lane));
    let sources = ScriptedSources::with(vec![known(PENGUIN, "penguin", false, &machine)]);
    let adapter = LiveMachines::new(
        Arc::clone(&sources) as Arc<dyn Sources>,
        catalog.embedded("spaceterm-development"),
    );
    let (sent, events) = async_channel::unbounded();
    adapter.start(sent).unwrap();
    let update = changed(&events, "the Core facts", |update| update.facts.is_some());
    assert_eq!(update.push, Some(version("0.9.0")));

    for (index, (running, pending, skipped, platform, offer)) in [
        ("0.8.0", Some("0.8.1"), None, Platform::LinuxX86_64, true),
        ("0.8.0", Some("0.9.0"), None, Platform::LinuxX86_64, false),
        ("0.8.0", Some("1.0.0"), None, Platform::LinuxX86_64, false),
        ("0.8.0", None, Some("0.9.0"), Platform::LinuxX86_64, false),
        ("0.9.0", None, None, Platform::LinuxX86_64, false),
        ("1.0.0", None, None, Platform::LinuxX86_64, false),
        ("0.8.0", None, None, Platform::MacosArm64, false),
        ("0.8.0", None, None, Platform::LinuxX86_64, true),
    ]
    .into_iter()
    .enumerate()
    {
        let revision = index as u64 + 2;
        let mut observed = facts(revision, 3, pending);
        observed.facts.running = version(running);
        observed.facts.skipped = skipped.map(version);
        observed.facts.platform = platform;
        lane.answer(Ok(observed));
        let update = changed(&events, "the new Core facts", |update| {
            update
                .facts
                .as_ref()
                .is_some_and(|facts| facts.revision == revision)
        });
        assert_eq!(update.push, offer.then(|| version("0.9.0")));
    }
    machine.set(Script::Offline);
    lane.answer(Err(ActionFailure::Unreachable));
    let offline = changed(&events, "the offline Core", |update| {
        matches!(update.link, MachineLink::Offline { .. })
    });
    assert_eq!(offline.push, Some(version("0.9.0")));
    adapter.perform(PENGUIN, MachineAction::Install);
    assert_eq!(
        finished(&events, &MachineAction::Install),
        Err(ActionFailure::Unreachable)
    );
}

#[test]
fn a_restart_announced_by_another_desktop_retries_until_it_returns() {
    let mut announced = facts(1, 0, Some("0.9.0"));
    announced.facts.operation = Some(Operation::Restarting {
        to: version("0.9.0"),
    });
    let lane = ScriptedLane::new([Ok(announced)]);
    let machine = ScriptedMachine::new(Script::Lane, Arc::clone(&lane));
    let sources = ScriptedSources::with(vec![known(PENGUIN, "penguin", false, &machine)]);
    let (_adapter, events) = started(&sources, RESTART_LIMIT);
    changed(&events, "announced restart", |update| {
        update.facts.is_some()
    });
    machine.set(Script::Offline);
    lane.answer(Err(ActionFailure::Unreachable));
    eventually("retry of another desktop's restart", || {
        *machine.retries.lock().unwrap() > 0
    });
    let mut returned = facts(2, 0, None);
    returned.boot = "boot-2".into();
    returned.facts.running = version("0.9.0");
    lane.facts.lock().unwrap().push_back(Ok(returned));
    machine.set(Script::Lane);
    sources.change();
    changed(&events, "returned version", |update| {
        update
            .facts
            .as_ref()
            .is_some_and(|facts| facts.running == version("0.9.0"))
    });
}

#[test]
fn a_restart_that_settles_in_the_same_run_leaves_a_later_outage_offline() {
    let mut announced = facts(1, 0, Some("0.9.0"));
    announced.facts.operation = Some(Operation::Restarting {
        to: version("0.9.0"),
    });
    let lane = ScriptedLane::new([Ok(announced)]);
    let machine = ScriptedMachine::new(Script::Lane, Arc::clone(&lane));
    let sources = ScriptedSources::with(vec![known(PENGUIN, "penguin", false, &machine)]);
    let (_adapter, events) = started(&sources, Duration::from_millis(100));
    changed(&events, "announced restart", |update| {
        update.facts.is_some()
    });
    lane.answer(Ok(facts(2, 1, Some("0.9.0"))));
    changed(&events, "restart refused", |update| {
        update
            .facts
            .as_ref()
            .is_some_and(|facts| facts.revision == 2)
    });
    machine.set(Script::Offline);
    lane.answer(Err(ActionFailure::Unreachable));
    changed(&events, "ordinary outage", |update| {
        matches!(update.link, MachineLink::Offline { .. })
    });
    assert_eq!(*machine.retries.lock().unwrap(), 0);
}

#[test]
fn removing_a_machine_does_not_leave_a_restart_wait_on_other_desktops() {
    let mut removing = facts(1, 2, Some("0.9.0"));
    removing.facts.operation = Some(Operation::Uninstalling);
    let lane = ScriptedLane::new([Ok(removing)]);
    let machine = ScriptedMachine::new(Script::Lane, Arc::clone(&lane));
    let sources = ScriptedSources::with(vec![known(PENGUIN, "penguin", false, &machine)]);
    let (_adapter, events) = started(&sources, Duration::from_millis(100));
    changed(&events, "uninstall announced", |update| {
        update.facts.is_some()
    });
    machine.set(Script::Offline);
    lane.answer(Err(ActionFailure::Unreachable));
    let removed = changed(&events, "removed machine", |update| {
        matches!(update.link, MachineLink::Offline { .. })
    });
    let removed = row(&removed, 1);
    assert_eq!(removed.stage, MachineStage::Offline);
    assert_eq!(
        removed.step(),
        None,
        "a removed Machine asks for no restart"
    );
    assert_eq!(*machine.retries.lock().unwrap(), 0);
}

/// Connect and Check asks the Machine's routes to connect, waits while one connects, and
/// checks once the service lane answers, after `act` would already have returned.
#[test]
fn connect_and_check_checks_once_a_connecting_route_answers() {
    let lane = ScriptedLane::new([]);
    let machine = ScriptedMachine::new(Script::Offline, Arc::clone(&lane));
    machine.connects_to(Script::Lane, Duration::from_millis(400));
    let sources = ScriptedSources::with(vec![known(PENGUIN, "penguin", false, &machine)]);
    let (adapter, events) = started(&sources, RESTART_LIMIT);
    changed(&events, "offline machine", |update| {
        matches!(update.link, MachineLink::Offline { .. })
    });
    adapter.perform(PENGUIN, MachineAction::ConnectAndCheck);
    assert_eq!(finished(&events, &MachineAction::ConnectAndCheck), Ok(()));
    assert_eq!(*machine.connects.lock().unwrap(), 1, "it connects once");
    assert_eq!(
        lane.count("check"),
        1,
        "the check runs after the route connects"
    );
}

/// Connect and Check fails at once when no route connects, as after the person disconnects,
/// and asks no Core to check.
#[test]
fn connect_and_check_fails_when_no_route_connects() {
    let lane = ScriptedLane::new([]);
    let machine = ScriptedMachine::new(Script::Offline, Arc::clone(&lane));
    let sources = ScriptedSources::with(vec![known(PENGUIN, "penguin", false, &machine)]);
    let (adapter, events) = started(&sources, RESTART_LIMIT);
    changed(&events, "offline machine", |update| {
        matches!(update.link, MachineLink::Offline { .. })
    });
    adapter.perform(PENGUIN, MachineAction::ConnectAndCheck);
    assert_eq!(
        finished(&events, &MachineAction::ConnectAndCheck),
        Err(ActionFailure::Unreachable)
    );
    assert_eq!(lane.count("check"), 0);
}

/// A Machine removed while Connect and Check waits for it ends the wait without a check.
#[test]
fn connect_and_check_ends_when_its_machine_is_removed() {
    let lane = ScriptedLane::new([]);
    let machine = ScriptedMachine::new(Script::Offline, Arc::clone(&lane));
    machine.connects_to(Script::Lane, Duration::from_secs(60));
    let sources = ScriptedSources::with(vec![known(PENGUIN, "penguin", false, &machine)]);
    let (adapter, events) = started(&sources, RESTART_LIMIT);
    changed(&events, "offline machine", |update| {
        matches!(update.link, MachineLink::Offline { .. })
    });
    adapter.perform(PENGUIN, MachineAction::ConnectAndCheck);
    eventually("the routes are asked to connect", || {
        *machine.connects.lock().unwrap() == 1
    });
    sources.set(Vec::new());
    assert_eq!(
        finished(&events, &MachineAction::ConnectAndCheck),
        Err(ActionFailure::Unreachable)
    );
    assert_eq!(lane.count("check"), 0);
}

#[test]
fn check_again_retries_an_unreachable_machine_without_waiting_for_its_backoff() {
    let lane = ScriptedLane::new([]);
    let machine = ScriptedMachine::new(Script::Offline, lane);
    let sources = ScriptedSources::with(vec![known(PENGUIN, "penguin", false, &machine)]);
    let (adapter, events) = started(&sources, RESTART_LIMIT);
    changed(&events, "offline machine", |update| {
        matches!(update.link, MachineLink::Offline { .. })
    });
    adapter.perform(PENGUIN, MachineAction::CheckAgain);
    assert_eq!(finished(&events, &MachineAction::CheckAgain), Ok(()));
    assert_eq!(*machine.retries.lock().unwrap(), 1);
}
