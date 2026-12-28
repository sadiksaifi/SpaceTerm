//! The update of SpaceTerm and its Machines together, over scripted updaters and Cores.
use std::cell::Cell;
use std::rc::Rc;

use gpui::TestAppContext;
use spaceterm_core::protocol::capability::{Capabilities, Capability};
use spaceterm_core::update::facts::{
    PendingVersion, Platform, Protocols, StartFailure, UpdateCheck, UpdateFacts, UpdateFailure,
};

use super::*;
use crate::updates::machines::testing::ScriptedMachines;
use crate::updates::machines::{MachineUpdatesAdapter, MachineUpdatesEvent};
use crate::updates::state::{self, ActKind, AppStage, MachineStage, Step, Target};
use crate::updates::testing::RecordingAdapter;
use crate::updates::{UpdateError, UpdateEvent, UpdateState, prepare_before_quit};

const LOCAL: MachineId = [1; 32];
const PENGUIN: MachineId = [2; 32];
const STUDIO: MachineId = [3; 32];
/// The running release, the breaking one and an ordinary one between them.
const RUNNING: &str = "0.19.1";
const NEXT: &str = "9.0.0";

fn version(text: &str) -> Version {
    Version::parse(text).unwrap()
}

/// A connected Machine, with `pending` downloaded. Only [`NEXT`] is breaking.
fn machine(machine: MachineId, running: &str, pending: Option<&str>) -> MachineUpdate {
    let mut protocols = Protocols::CURRENT;
    MachineUpdate {
        machine,
        name: match machine {
            LOCAL => "This Mac",
            PENGUIN => "penguin",
            _ => "studio",
        }
        .into(),
        local: machine == LOCAL,
        link: MachineLink::Connected,
        facts: Some(UpdateFacts {
            revision: 1,
            platform: Platform::LinuxX86_64,
            running: version(running),
            pending: pending.map(|pending| PendingVersion {
                version: version(pending),
                protocols: {
                    if pending == NEXT {
                        protocols.work.major += 1;
                    }
                    protocols
                },
                breaking: pending == NEXT,
                installed_at: 1,
                overdue_since: None,
                stranded: Vec::new(),
            }),
            sessions: 0,
            operation: None,
            check: UpdateCheck::Never,
            skipped: None,
            last_failure: None,
        }),
        boot: None,
        detailed: None,
        capabilities: Capabilities::fake(&Capability::ALL),
        push: None,
        bundled: None,
        failed_push: None,
        asked: None,
    }
}

/// The Core refuses this SpaceTerm as too old, over both lanes.
fn moved(id: MachineId) -> MachineUpdate {
    let mut update = machine(id, RUNNING, None);
    update.link = MachineLink::Incompatible(Incompatible::CallerTooOld);
    update
}

/// The Core runs `running`, which this SpaceTerm is too old for, and still states its facts.
fn ahead(id: MachineId, running: &str, pending: Option<&str>) -> MachineUpdate {
    let mut update = machine(id, running, pending);
    update.link = MachineLink::Incompatible(Incompatible::CallerTooOld);
    update.boot = Some("boot".into());
    update
}

fn offline(id: MachineId) -> MachineUpdate {
    let mut update = machine(id, RUNNING, None);
    update.link = MachineLink::Offline { since: 0 };
    update
}

struct Desk<'a> {
    cx: &'a mut TestAppContext,
    updater: Rc<RecordingAdapter>,
    cores: Rc<ScriptedMachines>,
}

impl<'a> Desk<'a> {
    /// SpaceTerm with `machines`, whose check found the breaking release.
    fn new(cx: &'a mut TestAppContext, machines: Vec<MachineUpdate>) -> Self {
        let mut desk = Self::installed(cx, machines);
        desk.finds(NEXT, true);
        desk
    }

    fn installed(cx: &'a mut TestAppContext, machines: Vec<MachineUpdate>) -> Self {
        let updater = Rc::new(RecordingAdapter::available());
        let cores = Rc::new(ScriptedMachines::default());
        cx.update(|cx| {
            ApplicationUpdates::install(updater.clone(), cx);
            MachineUpdates::install(Rc::clone(&cores) as Rc<dyn MachineUpdatesAdapter>, cx);
            BreakingUpdate::install(cx);
        });
        let mut desk = Self { cx, updater, cores };
        desk.core(MachineUpdatesEvent::Machines(machines));
        desk
    }

    fn finds(&mut self, version: &str, breaking: bool) {
        self.app(UpdateEvent::ReleaseMetadata {
            published_at: 1,
            prepared: false,
            breaking: breaking.then(|| crate::updates::Breaking {
                core_floor: Some(Floor::parse(RUNNING).unwrap()),
            }),
        });
        self.app(UpdateEvent::Available(version.to_owned()));
    }

    fn app(&mut self, event: UpdateEvent) {
        self.updater.emit(event);
        self.cx.run_until_parked();
    }

    fn core(&mut self, event: MachineUpdatesEvent) {
        self.cores.emit(event);
        self.cx.run_until_parked();
    }

    fn reports(&mut self, update: MachineUpdate) {
        self.core(MachineUpdatesEvent::Changed(Box::new(update)));
    }

    /// `machine`'s download answers, and its facts show `pending`.
    fn downloads(&mut self, id: MachineId, pending: &str) {
        self.reports(machine(id, RUNNING, Some(pending)));
        self.answers(id, MachineAction::Fetch, Ok(()));
    }

    fn answers(
        &mut self,
        machine: MachineId,
        action: MachineAction,
        outcome: Result<(), ActionFailure>,
    ) {
        self.core(MachineUpdatesEvent::Finished {
            machine,
            action,
            outcome,
            operation: None,
            request: None,
        });
    }

    fn confirm(&mut self) {
        self.cx.update(|cx| {
            let breaking = BreakingUpdate::global(cx).unwrap();
            let offer = breaking.read(cx).offer(cx).unwrap();
            breaking.update(cx, |breaking, cx| breaking.start(offer, cx));
        });
        self.cx.run_until_parked();
    }

    fn retries(&mut self, machine: MachineId, confirmed: bool) -> Retried {
        let retried = self.cx.update(|cx| {
            BreakingUpdate::global(cx)
                .unwrap()
                .update(cx, |breaking, cx| breaking.retry(machine, confirmed, cx))
        });
        self.cx.run_until_parked();
        retried
    }

    fn passes(&mut self, wait: Duration) {
        self.cx.executor().advance_clock(wait);
        self.cx.run_until_parked();
    }

    fn view(&mut self) -> state::UpdateView {
        self.cx.update(|cx| state::current(cx))
    }

    fn state(&mut self) -> UpdateState {
        self.cx
            .update(|cx| updates(cx).unwrap().read(cx).state().clone())
    }

    /// Asks to quit. True when the quit waits; the cell counts how often it went on.
    fn quits(&mut self) -> (bool, Rc<Cell<usize>>) {
        let resumed = Rc::new(Cell::new(0));
        let count = resumed.clone();
        let waits = self
            .cx
            .update(|cx| prepare_before_quit(cx, Rc::new(move |_| count.set(count.get() + 1))));
        self.cx.run_until_parked();
        (waits, resumed)
    }

    fn installs(&self) -> Vec<MachineId> {
        self.cores
            .performed()
            .into_iter()
            .filter(|(_, action)| *action == MachineAction::Fetch)
            .map(|(machine, _)| machine)
            .collect()
    }

    fn restarts(&self) -> Vec<MachineId> {
        self.cores
            .executed_actions()
            .into_iter()
            .map(|(machine, action)| {
                assert_eq!(action, MachineAction::Restart);
                machine
            })
            .collect()
    }

    fn nothing_moved(&self) {
        assert!(self.restarts().is_empty(), "no Core restarted");
        assert_eq!(self.updater.installations.get(), 0, "no relaunch");
        assert_eq!(
            self.updater.deferred_installs.get(),
            0,
            "no install on quit"
        );
    }
}

fn fleet() -> Vec<MachineUpdate> {
    vec![
        machine(LOCAL, RUNNING, None),
        machine(PENGUIN, RUNNING, None),
    ]
}

/// Everything downloads first. Then each Machine restarts, This Mac's Core last, and SpaceTerm
/// relaunches only once that Core runs the release.
#[gpui::test]
fn one_confirmation_moves_every_core_and_spaceterm_last(cx: &mut TestAppContext) {
    let mut desk = Desk::new(cx, fleet());
    assert_eq!(desk.updater.downloads.get(), 0, "nothing downloads unasked");
    desk.confirm();
    assert_eq!(desk.installs(), [LOCAL, PENGUIN]);
    desk.downloads(PENGUIN, NEXT);
    assert_eq!(
        desk.updater.downloads.get(),
        0,
        "This Mac's Core downloads first"
    );
    desk.downloads(LOCAL, NEXT);
    assert_eq!(desk.updater.downloads.get(), 1);
    desk.app(UpdateEvent::Verifying);
    desk.nothing_moved();

    desk.app(UpdateEvent::Ready);
    assert_eq!(desk.restarts(), [PENGUIN, LOCAL]);
    assert_eq!(desk.updater.installations.get(), 0, "SpaceTerm is last");
    assert_eq!(desk.cores.executed()[1].target, Some(version(NEXT)));

    desk.reports(moved(LOCAL));
    assert_eq!(desk.updater.installations.get(), 1);
    assert!(matches!(desk.state(), UpdateState::Installing { .. }));
    assert_eq!(desk.restarts(), [PENGUIN, LOCAL], "nothing restarts twice");
}

/// SpaceTerm never waits for a slow Machine, which restarts whenever it is ready.
#[gpui::test]
fn a_slow_machine_holds_nobody(cx: &mut TestAppContext) {
    let mut desk = Desk::new(cx, fleet());
    desk.confirm();
    desk.downloads(LOCAL, NEXT);
    desk.app(UpdateEvent::Ready);
    assert_eq!(desk.restarts(), [LOCAL]);
    desk.reports(moved(LOCAL));
    assert_eq!(desk.updater.installations.get(), 1);
    desk.downloads(PENGUIN, NEXT);
    assert_eq!(desk.restarts(), [LOCAL, PENGUIN]);
}

/// Later, idle time, a due check and quitting leave both halves where they are.
#[gpui::test]
fn without_a_confirmation_a_breaking_release_moves_nothing(cx: &mut TestAppContext) {
    let mut desk = Desk::new(
        cx,
        vec![
            machine(LOCAL, RUNNING, Some(NEXT)),
            machine(PENGUIN, RUNNING, Some(NEXT)),
        ],
    );
    let view = desk.view();
    assert_eq!(
        view.app.stage,
        AppStage::Together {
            version: NEXT.into()
        }
    );
    assert!(matches!(
        view.step,
        Some(Step::Act {
            kind: ActKind::Together,
            ..
        })
    ));
    for row in &view.machines {
        assert!(matches!(row.stage, MachineStage::WaitingTogether { .. }));
    }
    assert!(view.machine_rows().iter().all(|row| row.action.is_none()));
    // Every ordinary path into the release, whoever asks.
    desk.cx.update(|cx| {
        updates(cx).unwrap().update(cx, |updates, cx| {
            updates.relaunch(cx);
            updates.download_now(cx);
            updates.download(cx);
            assert!(updates.begin_install_confirmation().is_none());
        });
    });
    desk.passes(Duration::from_secs(30 * 24 * 60 * 60));
    assert_eq!(desk.updater.downloads.get(), 0);
    let (waits, resumed) = desk.quits();
    assert!(waits, "the updater ends its cycle first");
    desk.app(UpdateEvent::Finished);
    assert_eq!(resumed.get(), 1);
    desk.nothing_moved();
}

/// A restart of a Core alone into the breaking release never runs from an ordinary surface.
#[gpui::test]
fn no_surface_restarts_one_core_into_a_breaking_release(cx: &mut TestAppContext) {
    use crate::updates::machines::store;
    let desk = Desk::new(cx, vec![machine(LOCAL, RUNNING, Some(NEXT))]);
    desk.cx.update(|cx| {
        store::request(
            vec![(LOCAL, MachineAction::Restart)],
            true,
            Surface::Window,
            Rc::new(|_, _, _| panic!("nothing asks")),
            cx,
        );
    });
    desk.cx.run_until_parked();
    desk.nothing_moved();
}

/// An installer kept from a run that ended early would install on any exit, so it goes.
#[gpui::test]
fn a_kept_installer_of_a_breaking_release_is_given_up(cx: &mut TestAppContext) {
    let mut desk = Desk::installed(cx, fleet());
    desk.app(UpdateEvent::ReleaseMetadata {
        published_at: 1,
        prepared: true,
        breaking: Some(crate::updates::Breaking { core_floor: None }),
    });
    desk.app(UpdateEvent::Available(NEXT.into()));
    desk.app(UpdateEvent::Ready);
    assert_eq!(desk.updater.cancellations.get(), 1);
    desk.app(UpdateEvent::Finished);
    assert!(!desk.quits().0);
    desk.nothing_moved();
}

/// SpaceTerm's own download fails: no Core restarts, and a new confirmation tries again.
#[gpui::test]
fn a_failed_spaceterm_download_restarts_nothing(cx: &mut TestAppContext) {
    let mut desk = Desk::new(cx, fleet());
    desk.confirm();
    desk.downloads(LOCAL, NEXT);
    desk.downloads(PENGUIN, NEXT);
    desk.app(UpdateEvent::Failed(UpdateError::Verification));
    desk.app(UpdateEvent::Finished);
    desk.nothing_moved();
    assert_eq!(desk.view().step, Some(Step::Failed(Target::App)));

    // The Cores already have the release, so SpaceTerm's own download begins at once.
    desk.confirm();
    desk.finds(NEXT, true);
    assert_eq!(desk.updater.downloads.get(), 2);
    desk.app(UpdateEvent::Ready);
    assert_eq!(desk.restarts(), [PENGUIN, LOCAL]);
}

/// SpaceTerm found another release than the one the person confirmed.
#[gpui::test]
fn another_release_needs_its_own_confirmation(cx: &mut TestAppContext) {
    let mut desk = Desk::new(cx, vec![machine(LOCAL, RUNNING, Some(NEXT))]);
    desk.app(UpdateEvent::Failed(UpdateError::Download));
    desk.app(UpdateEvent::Finished);
    desk.confirm();
    desk.finds("9.0.1", true);
    assert_eq!(desk.updater.downloads.get(), 0);
    assert_eq!(
        desk.view().app.stage,
        AppStage::Together {
            version: "9.0.1".into()
        }
    );
    desk.nothing_moved();
}

/// A Machine that fails is named and can try again, and the others go on.
#[gpui::test]
fn a_failed_machine_is_named_and_the_others_go_on(cx: &mut TestAppContext) {
    let mut machines = fleet();
    machines.push(machine(STUDIO, RUNNING, None));
    let mut desk = Desk::new(cx, machines);
    desk.confirm();
    desk.answers(PENGUIN, MachineAction::Fetch, Err(ActionFailure::DiskFull));
    let view = desk.view();
    assert_eq!(view.step, Some(Step::Failed(Target::Machine(PENGUIN))));
    let row = view.machine_row(PENGUIN).unwrap();
    let retry = state::Command::Desktop(state::DesktopAction::RetryTogether(PENGUIN));
    assert_eq!(row.action.unwrap().command, retry);

    assert_eq!(desk.retries(PENGUIN, false), Retried::Resumed);
    assert_eq!(desk.installs(), [LOCAL, PENGUIN, STUDIO, PENGUIN]);
    desk.answers(
        PENGUIN,
        MachineAction::Fetch,
        Err(ActionFailure::Unreachable),
    );

    desk.downloads(LOCAL, NEXT);
    desk.downloads(STUDIO, NEXT);
    desk.app(UpdateEvent::Ready);
    assert_eq!(desk.restarts(), [STUDIO, LOCAL]);
    desk.reports(moved(LOCAL));
    assert_eq!(desk.updater.installations.get(), 1);
}

/// This Mac's Core returned to its version, so SpaceTerm keeps its own and gives up the
/// download.
#[gpui::test]
fn spaceterm_stays_when_this_macs_core_fails(cx: &mut TestAppContext) {
    let mut desk = Desk::new(cx, vec![machine(LOCAL, RUNNING, None)]);
    desk.confirm();
    desk.downloads(LOCAL, NEXT);
    desk.app(UpdateEvent::Ready);
    let mut returned = machine(LOCAL, RUNNING, Some(NEXT));
    returned.facts.as_mut().unwrap().last_failure = Some(UpdateFailure {
        id: 7,
        version: version(NEXT),
        kind: FailureKind::Start(StartFailure::PortInUse),
        at: 1,
    });
    desk.reports(returned);
    assert_eq!(desk.updater.cancellations.get(), 1);
    desk.app(UpdateEvent::Finished);
    assert_eq!(desk.updater.installations.get(), 0);
    assert!(!desk.quits().0);
    assert_eq!(desk.updater.deferred_installs.get(), 0);
    assert_eq!(desk.view().step, Some(Step::Failed(Target::Machine(LOCAL))));
}

/// This Mac's Core never answers within the restart's deadline.
#[gpui::test]
fn an_unconfirmed_restart_of_this_macs_core_moves_no_spaceterm(cx: &mut TestAppContext) {
    let mut desk = Desk::new(cx, vec![machine(LOCAL, RUNNING, Some(NEXT))]);
    desk.confirm();
    desk.app(UpdateEvent::Ready);
    assert_eq!(desk.restarts(), [LOCAL]);
    desk.answers(
        LOCAL,
        MachineAction::Restart,
        Err(ActionFailure::Unconfirmed),
    );
    assert_eq!(desk.updater.cancellations.get(), 0, "nothing is known yet");
    desk.passes(RESTART_DEADLINE + SETTLE_WAIT);
    assert_eq!(desk.updater.cancellations.get(), 1);
    assert_eq!(desk.updater.installations.get(), 0);
}

/// The restart may wait long for its Core to be free. Its deadline begins once it was sent.
#[gpui::test]
fn a_restart_that_waits_for_its_core_keeps_its_time(cx: &mut TestAppContext) {
    let mut desk = Desk::new(cx, vec![machine(LOCAL, RUNNING, Some(NEXT))]);
    desk.cores.hold_previews();
    desk.confirm();
    desk.app(UpdateEvent::Ready);
    desk.passes(2 * RESTART_DEADLINE);
    desk.cores
        .answer_preview(|id, action| Ok(restart_preview(id, action, 0)));
    desk.cx.run_until_parked();
    assert_eq!(desk.restarts(), [LOCAL]);
    desk.passes(2 * RESTART_DEADLINE);
    // The adapter's own deadline ran out while the Core was busy.
    let mut unconfirmed = machine(LOCAL, RUNNING, Some(NEXT));
    unconfirmed.link = MachineLink::Unconfirmed {
        expected: version(NEXT),
        since: 0,
        operation: None,
    };
    desk.reports(unconfirmed);
    assert_eq!(desk.updater.cancellations.get(), 0);
    desk.answers(LOCAL, MachineAction::Restart, Ok(()));
    desk.reports(ahead(LOCAL, NEXT, None));
    assert_eq!(desk.updater.installations.get(), 1);
}

/// This Mac's Core failed, so a Machine whose restart was not sent yet stays.
#[gpui::test]
fn a_stopped_update_sends_no_restart_it_had_prepared(cx: &mut TestAppContext) {
    let mut desk = Desk::new(
        cx,
        vec![
            machine(LOCAL, RUNNING, Some(NEXT)),
            machine(PENGUIN, RUNNING, Some(NEXT)),
        ],
    );
    desk.cores.hold_previews();
    desk.confirm();
    desk.app(UpdateEvent::Ready);
    desk.cores
        .answer_preview_of(LOCAL, |_| Err(ActionFailure::Failed));
    desk.cx.run_until_parked();
    assert_eq!(desk.updater.cancellations.get(), 1);
    // A new confirmation covers only the restarts it asks for itself.
    desk.app(UpdateEvent::Finished);
    desk.confirm();
    desk.cores
        .answer_preview_of(PENGUIN, |action| Ok(restart_preview(PENGUIN, action, 0)));
    desk.cx.run_until_parked();
    desk.nothing_moved();
}

fn restart_preview(
    id: MachineId,
    action: MachineAction,
    sessions: u32,
) -> crate::updates::machines::MachinePreview {
    crate::updates::machines::MachinePreview {
        target: Some(version(NEXT)),
        ..crate::updates::machines::testing::preview(id, action, sessions)
    }
}

/// A program that started after a confirmation that named none is not stopped by it.
#[gpui::test]
fn a_program_that_starts_meanwhile_asks_again(cx: &mut TestAppContext) {
    let mut desk = Desk::new(cx, fleet());
    let asked = Rc::new(Cell::new(0));
    let count = asked.clone();
    desk.cx.update(|cx| {
        let breaking = BreakingUpdate::global(cx).unwrap();
        cx.subscribe(&breaking, move |_, _: &AskAgain, _| {
            count.set(count.get() + 1);
        })
        .detach();
    });
    desk.confirm();
    desk.downloads(PENGUIN, NEXT);
    let mut busy = machine(LOCAL, RUNNING, Some(NEXT));
    busy.facts.as_mut().unwrap().sessions = 1;
    desk.reports(busy);
    desk.answers(LOCAL, MachineAction::Fetch, Ok(()));
    assert_eq!(desk.updater.downloads.get(), 1);
    desk.app(UpdateEvent::Ready);
    desk.nothing_moved();
    assert_eq!(desk.updater.cancellations.get(), 1);
    assert_eq!(asked.get(), 0, "the updater gives up its download first");
    desk.app(UpdateEvent::Finished);
    assert_eq!(asked.get(), 1);
    assert_ne!(desk.view().step, Some(Step::Updating));

    desk.confirm();
    desk.finds(NEXT, true);
    desk.app(UpdateEvent::Ready);
    assert_eq!(desk.restarts(), [PENGUIN, LOCAL], "now they said yes");
    assert_eq!(asked.get(), 1);
}

/// The program started after the facts and before the preview, or on a slow Machine while This
/// Mac already moves.
#[gpui::test]
fn no_restart_ends_a_program_the_confirmation_left_out(cx: &mut TestAppContext) {
    let mut desk = Desk::new(cx, fleet());
    desk.confirm();
    desk.downloads(LOCAL, NEXT);
    desk.cores.hold_previews();
    desk.app(UpdateEvent::Ready);
    desk.cores
        .answer_preview(|id, action| Ok(restart_preview(id, action, 1)));
    desk.cx.run_until_parked();
    desk.nothing_moved();
    desk.passes(RETRY_WAIT);
    desk.cores
        .answer_preview(|id, action| Ok(restart_preview(id, action, 0)));
    desk.cx.run_until_parked();
    assert_eq!(desk.restarts(), [LOCAL]);

    let mut busy = machine(PENGUIN, RUNNING, Some(NEXT));
    busy.facts.as_mut().unwrap().sessions = 1;
    desk.reports(busy);
    desk.answers(PENGUIN, MachineAction::Fetch, Ok(()));
    assert_eq!(desk.restarts(), [LOCAL]);
    assert!(desk.view().machines.iter().any(|row| {
        row.id == PENGUIN && matches!(row.stage, MachineStage::TogetherFailed { .. })
    }));
    // Trying again asks for exactly that Machine, also once This Mac moved.
    for moved in [false, true] {
        if moved {
            desk.answers(LOCAL, MachineAction::Restart, Ok(()));
            desk.reports(ahead(LOCAL, NEXT, None));
            assert_eq!(desk.updater.installations.get(), 1);
        }
        let Retried::Asks(offer) = desk.retries(PENGUIN, false) else {
            panic!("the program there needs a confirmation");
        };
        assert!(offer.ends_sessions);
        assert_eq!(offer.names, ["penguin"]);
        assert_eq!(desk.restarts(), [LOCAL]);
    }
    assert_eq!(desk.retries(PENGUIN, true), Retried::Resumed);
    desk.cores
        .answer_preview(|id, action| Ok(restart_preview(id, action, 1)));
    desk.cx.run_until_parked();
    assert_eq!(desk.restarts(), [LOCAL, PENGUIN]);
}

/// Surfaces follow the Machines, so they hear of a change only this update made.
#[gpui::test]
fn a_dismissed_failure_redraws_every_surface(cx: &mut TestAppContext) {
    let mut desk = Desk::new(cx, fleet());
    desk.confirm();
    desk.answers(PENGUIN, MachineAction::Fetch, Err(ActionFailure::DiskFull));
    let drawn = Rc::new(Cell::new(0));
    let count = drawn.clone();
    desk.cx.update(|cx| {
        let store = MachineUpdates::global(cx).unwrap();
        cx.observe(&store, move |_, _| count.set(count.get() + 1))
            .detach();
        BreakingUpdate::global(cx)
            .unwrap()
            .update(cx, |breaking, cx| breaking.dismiss(PENGUIN, cx));
    });
    desk.cx.run_until_parked();
    assert_eq!(drawn.get(), 1);
    assert_ne!(
        desk.view().step,
        Some(Step::Failed(Target::Machine(PENGUIN)))
    );
}

/// Offline Machines are named and skipped.
#[gpui::test]
fn an_offline_machine_is_skipped(cx: &mut TestAppContext) {
    let mut busy = machine(LOCAL, RUNNING, Some(NEXT));
    busy.facts.as_mut().unwrap().sessions = 2;
    let mut desk = Desk::new(cx, vec![offline(PENGUIN), busy]);
    let offer = desk
        .cx
        .update(|cx| BreakingUpdate::global(cx).unwrap().read(cx).offer(cx))
        .unwrap();
    let (title, message) = crate::updates::copy::dialogs::together(&offer);
    assert_eq!(title, "SpaceTerm 9.0.0 is ready");
    assert_eq!(
        message,
        "SpaceTerm will restart, and all your running programs will stop.\n\n\
         This Mac\npenguin (offline, skipped)"
    );
    desk.confirm();
    desk.app(UpdateEvent::Ready);
    assert!(desk.installs().is_empty());
    assert_eq!(desk.restarts(), [LOCAL]);
}

/// Without This Mac's Core, nothing can begin.
#[gpui::test]
fn a_stopped_core_on_this_mac_offers_no_update(cx: &mut TestAppContext) {
    let mut stopped = machine(LOCAL, RUNNING, None);
    stopped.link = MachineLink::Stopped;
    let desk = Desk::new(cx, vec![stopped, machine(PENGUIN, RUNNING, None)]);
    let offer = desk
        .cx
        .update(|cx| BreakingUpdate::global(cx).unwrap().read(cx).offer(cx));
    assert_eq!(offer, Err(NoOffer::CoreUnreachable));
}

/// A Core below the release's Update Floor restarts into its Stepping Stone first, only after
/// SpaceTerm holds the release, then downloads the release.
#[gpui::test]
fn a_core_below_the_floor_steps_through_its_stepping_stone(cx: &mut TestAppContext) {
    let mut desk = Desk::new(cx, vec![machine(LOCAL, "0.19.0", None)]);
    desk.confirm();
    desk.reports(machine(LOCAL, "0.19.0", Some(RUNNING)));
    desk.answers(LOCAL, MachineAction::Fetch, Ok(()));
    desk.passes(SETTLE_WAIT);
    desk.nothing_moved();
    desk.app(UpdateEvent::Ready);
    assert_eq!(desk.restarts(), [LOCAL]);

    desk.answers(LOCAL, MachineAction::Restart, Ok(()));
    desk.reports(machine(LOCAL, RUNNING, None));
    assert_eq!(desk.installs(), [LOCAL, LOCAL]);
    assert_eq!(desk.updater.installations.get(), 0);
    desk.downloads(LOCAL, NEXT);
    assert_eq!(desk.restarts(), [LOCAL, LOCAL]);
    desk.reports(moved(LOCAL));
    assert_eq!(desk.updater.installations.get(), 1);
}

/// While This Mac's Core steps through its Stepping Stone, no Machine leaves for the release.
#[gpui::test]
fn no_machine_leaves_before_this_macs_core_holds_the_release(cx: &mut TestAppContext) {
    let mut desk = Desk::new(
        cx,
        vec![
            machine(LOCAL, "0.19.0", Some(RUNNING)),
            machine(PENGUIN, RUNNING, Some(NEXT)),
        ],
    );
    desk.confirm();
    desk.answers(LOCAL, MachineAction::Fetch, Ok(()));
    desk.passes(SETTLE_WAIT);
    desk.app(UpdateEvent::Ready);
    assert_eq!(desk.restarts(), [LOCAL]);
    desk.answers(LOCAL, MachineAction::Restart, Ok(()));
    desk.reports(machine(LOCAL, RUNNING, None));
    assert_eq!(desk.restarts(), [LOCAL]);
    desk.downloads(LOCAL, NEXT);
    assert_eq!(desk.restarts(), [LOCAL, PENGUIN, LOCAL]);
}

/// A Core at the release's Update Floor needs no step, so an older release its feed still names
/// restarts nothing.
#[gpui::test]
fn an_older_release_from_a_stale_feed_is_no_stepping_stone(cx: &mut TestAppContext) {
    let mut desk = Desk::new(cx, fleet());
    desk.confirm();
    desk.downloads(PENGUIN, "0.19.2");
    desk.passes(SETTLE_WAIT);
    desk.downloads(LOCAL, NEXT);
    desk.app(UpdateEvent::Ready);
    assert_eq!(desk.restarts(), [LOCAL]);
    assert_eq!(
        desk.view().step,
        Some(Step::Failed(Target::Machine(PENGUIN)))
    );
}

/// This Mac's Core found a later release than SpaceTerm did, so SpaceTerm looks again instead of
/// failing on the same pair each time.
#[gpui::test]
fn a_later_release_on_this_macs_core_makes_spaceterm_check_again(cx: &mut TestAppContext) {
    let mut desk = Desk::new(cx, vec![machine(LOCAL, RUNNING, None)]);
    desk.confirm();
    let mut later = machine(LOCAL, RUNNING, Some(NEXT));
    let pending = later.facts.as_mut().unwrap().pending.as_mut().unwrap();
    pending.version = version("9.0.1");
    desk.reports(later);
    let checks = desk.updater.checks.get();
    desk.answers(LOCAL, MachineAction::Fetch, Ok(()));
    desk.app(UpdateEvent::Finished);
    assert_eq!(desk.updater.checks.get(), checks + 1);
    desk.finds("9.0.1", true);
    desk.nothing_moved();
    assert_eq!(
        desk.view().app.stage,
        AppStage::Together {
            version: "9.0.1".into()
        }
    );
    desk.confirm();
    assert_eq!(desk.updater.downloads.get(), 1, "the Core already has it");
}

/// A Machine that an earlier breaking release put ahead still shows its failure and Try Again.
#[gpui::test]
fn a_failed_machine_ahead_of_spaceterm_can_be_tried_again(cx: &mut TestAppContext) {
    let mut desk = Desk::new(
        cx,
        vec![machine(LOCAL, RUNNING, None), ahead(PENGUIN, "8.0.0", None)],
    );
    desk.confirm();
    desk.answers(PENGUIN, MachineAction::Fetch, Err(ActionFailure::DiskFull));
    let view = desk.view();
    assert_eq!(view.step, Some(Step::Failed(Target::Machine(PENGUIN))));
    let retry = state::Command::Desktop(state::DesktopAction::RetryTogether(PENGUIN));
    let row = view.machine_row(PENGUIN).unwrap();
    assert_eq!(row.action.unwrap().command, retry);
}

/// A Machine that leaves while it downloads keeps its failure, and trying again connects first.
#[gpui::test]
fn a_machine_that_disconnects_can_be_tried_again(cx: &mut TestAppContext) {
    let mut desk = Desk::new(cx, fleet());
    desk.confirm();
    desk.reports(offline(PENGUIN));
    desk.answers(
        PENGUIN,
        MachineAction::Fetch,
        Err(ActionFailure::Unreachable),
    );
    let row = desk.view().machine_row(PENGUIN).unwrap();
    let retry = state::Command::Desktop(state::DesktopAction::RetryTogether(PENGUIN));
    assert_eq!(row.action.unwrap().command, retry);

    assert_eq!(desk.retries(PENGUIN, false), Retried::Resumed);
    let connect = MachineAction::ConnectAndCheck;
    assert_eq!(
        desk.cores.performed().last(),
        Some(&(PENGUIN, connect.clone()))
    );
    desk.answers(PENGUIN, connect.clone(), Err(ActionFailure::Unreachable));
    assert_eq!(
        desk.view().step,
        Some(Step::Failed(Target::Machine(PENGUIN)))
    );

    desk.retries(PENGUIN, false);
    desk.reports(machine(PENGUIN, RUNNING, None));
    assert_eq!(desk.installs(), [LOCAL, PENGUIN], "one request at a time");
    // The check that connecting ran may still be at work.
    let mut checking = machine(PENGUIN, RUNNING, None);
    checking.facts.as_mut().unwrap().operation =
        Some(spaceterm_core::update::facts::Operation::Checking);
    desk.reports(checking);
    desk.answers(PENGUIN, connect, Ok(()));
    desk.passes(SETTLE_WAIT);
    desk.reports(machine(PENGUIN, RUNNING, None));
    assert_eq!(desk.installs(), [LOCAL, PENGUIN, PENGUIN]);
}

/// A download an earlier update asked for answers during the next one.
#[gpui::test]
fn an_answer_to_an_earlier_update_settles_nothing_in_the_next(cx: &mut TestAppContext) {
    let mut desk = Desk::new(cx, fleet());
    desk.confirm();
    desk.answers(LOCAL, MachineAction::Fetch, Err(ActionFailure::DiskFull));
    desk.confirm();
    assert_eq!(desk.installs(), [LOCAL, PENGUIN, LOCAL]);
    desk.answers(PENGUIN, MachineAction::Fetch, Err(ActionFailure::Failed));
    assert_ne!(
        desk.view().step,
        Some(Step::Failed(Target::Machine(PENGUIN)))
    );
    assert_eq!(desk.installs(), [LOCAL, PENGUIN, LOCAL, PENGUIN]);
}

/// Quitting while everything downloads gives SpaceTerm's download up.
#[gpui::test]
fn a_quit_before_the_restarts_installs_nothing(cx: &mut TestAppContext) {
    let mut desk = Desk::new(cx, vec![machine(LOCAL, RUNNING, Some(NEXT))]);
    desk.confirm();
    let (waits, resumed) = desk.quits();
    assert!(waits);
    assert_eq!(desk.updater.cancellations.get(), 1);
    desk.app(UpdateEvent::Finished);
    assert_eq!(resumed.get(), 1);
    desk.nothing_moved();
}

/// A quit while This Mac's Core restarts waits, then installs SpaceTerm's half or none.
#[gpui::test]
fn a_quit_during_this_macs_restart_never_splits_the_halves(cx: &mut TestAppContext) {
    for succeeds in [true, false] {
        let mut app = cx.new_app();
        let mut desk = Desk::new(&mut app, vec![machine(LOCAL, RUNNING, Some(NEXT))]);
        desk.confirm();
        desk.app(UpdateEvent::Ready);
        let (waits, resumed) = desk.quits();
        assert!(waits);
        assert_eq!((resumed.get(), desk.updater.cancellations.get()), (0, 0));
        if succeeds {
            desk.reports(moved(LOCAL));
            assert_eq!(resumed.get(), 1);
            assert!(!desk.quits().0, "the resumed quit goes on");
            assert_eq!(desk.updater.deferred_installs.get(), 1);
        } else {
            desk.answers(LOCAL, MachineAction::Restart, Err(ActionFailure::Failed));
            desk.app(UpdateEvent::Finished);
            assert_eq!(resumed.get(), 1);
            assert_eq!(desk.updater.deferred_installs.get(), 0);
        }
        assert_eq!(
            desk.updater.installations.get(),
            0,
            "a quit never relaunches"
        );
    }
}

/// This Mac's Core moved without SpaceTerm, as `spaceterm update` or a crash leaves it, so
/// SpaceTerm follows by its ordinary update.
#[gpui::test]
fn spaceterm_follows_a_core_that_already_moved(cx: &mut TestAppContext) {
    let mut desk = Desk::installed(cx, vec![moved(LOCAL)]);
    desk.finds(NEXT, true);
    assert_eq!(desk.updater.downloads.get(), 1);
    desk.app(UpdateEvent::Ready);
    assert!(!desk.quits().0);
    assert_eq!(desk.updater.deferred_installs.get(), 1);
}

/// This Mac's Core is ahead of SpaceTerm, but not at the release that waits, which breaks the
/// protocol again. Both still move together.
#[gpui::test]
fn a_core_on_an_earlier_breaking_release_moves_with_spaceterm(cx: &mut TestAppContext) {
    let mut desk = Desk::installed(cx, vec![ahead(LOCAL, "8.0.0", None)]);
    desk.finds(NEXT, true);
    assert_eq!(desk.updater.downloads.get(), 0);
    desk.confirm();
    desk.reports(ahead(LOCAL, "8.0.0", Some(NEXT)));
    desk.answers(LOCAL, MachineAction::Fetch, Ok(()));
    desk.app(UpdateEvent::Ready);
    assert_eq!(desk.restarts(), [LOCAL]);
    assert_eq!(desk.updater.installations.get(), 0);
    desk.reports(ahead(LOCAL, NEXT, None));
    assert_eq!(desk.updater.installations.get(), 1);
}

/// Any other release keeps SpaceTerm's ordinary update, whatever the Machines hold.
#[gpui::test]
fn an_ordinary_release_updates_as_before(cx: &mut TestAppContext) {
    let mut desk = Desk::installed(cx, vec![machine(LOCAL, RUNNING, Some("0.19.2"))]);
    desk.finds("0.19.2", false);
    assert_eq!(desk.updater.downloads.get(), 1, "it downloads by itself");
    desk.app(UpdateEvent::Ready);
    assert!(matches!(desk.view().app.stage, AppStage::Downloaded { .. }));
    assert!(matches!(
        desk.view().machines[0].stage,
        MachineStage::Downloaded { .. }
    ));
    assert!(!desk.quits().0);
    assert_eq!(desk.updater.deferred_installs.get(), 1);
    assert!(desk.installs().is_empty());
}
