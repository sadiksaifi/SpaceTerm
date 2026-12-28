//! Updates SpaceTerm and every connected Machine together to one breaking release, one whose
//! protocol majors neither side of today's connections works with.
//!
//! The person confirms once ([`BreakingUpdate::offer`], [`BreakingUpdate::start`]). Every
//! SpaceTerm Core then downloads the release through its own update engine. Once This Mac's Core
//! has it, SpaceTerm downloads and verifies its own. Only then does anything restart: each
//! Machine that is ready, then This Mac's Core, and SpaceTerm relaunches last, once This Mac's
//! Core runs the release. A Machine that needs longer restarts when it is ready, while SpaceTerm
//! still runs, and SpaceTerm never waits for it.
//!
//! Anything that stops This Mac's half before its Core moved ends the whole update: SpaceTerm
//! gives up its download and starts no further restart. A Machine that fails is named, and the
//! others go on. Programs that start after a confirmation that named none end only after a new
//! one ([`AskAgain`]).
//!
//! [`super::ApplicationUpdates`] never takes a breaking release by itself, so without the
//! person's confirmation nothing here or there moves.

use std::collections::BTreeMap;
use std::time::Duration;

use gpui::{App, AppContext, Context, Entity, EventEmitter, Global, SharedString, Subscription};
use spaceterm_core::protocol::version::Incompatible;
use spaceterm_core::update::facts::{FailureKind, Version};
use spaceterm_core::update::ordering::Floor;

use super::machines::store::{
    MachineUpdates, MachineUpdatesNotice, RESTART_DEADLINE, SETTLE_WAIT, Surface,
};
use super::machines::{ActionFailure, MachineAction, MachineId, MachineLink, MachineUpdate};
use super::{ApplicationUpdates, CoreVersion, UpdateService};

/// How long a Core that was busy, or whose facts changed, waits for another try.
const RETRY_WAIT: Duration = Duration::from_secs(5);
const MAX_TRIES: u8 = 3;

/// What the confirmation names, and exactly what approving it updates.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Offer {
    pub(crate) version: Version,
    /// The Update Floor of the release's Core, below which a Core takes a Stepping Stone.
    floor: Option<Floor>,
    /// This Mac first, then store order.
    machines: Vec<MachineId>,
    pub(crate) names: Vec<SharedString>,
    /// Machines this desktop can't reach, which stay on their version.
    pub(crate) offline: Vec<SharedString>,
    /// Whether any Terminal Session ends, or a Machine doesn't say.
    pub(crate) ends_sessions: bool,
}

/// Why a breaking release can't be offered now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NoOffer {
    /// None waits, or its update already runs.
    Nothing,
    /// This Mac's SpaceTerm Core doesn't answer, and SpaceTerm never moves without it.
    CoreUnreachable,
}

/// What trying a Machine's failed part again came to.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Retried {
    Resumed,
    /// Programs run there that no confirmation named, so the person confirms this first.
    Asks(Offer),
    /// The update ended, so a new one needs its own confirmation.
    Ended,
}

/// How one Machine's part of the update stands.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Phase {
    /// Its facts say what comes next.
    Open,
    /// It is out of reach, and its routes are asked to connect.
    Reaching,
    /// Its Core is asked to download the release.
    Fetching,
    /// The download answered, and the facts that show it may still be on their way.
    Fetched,
    /// The facts since the download are final.
    Settled,
    /// It restarts into `to`. `failure` is the failure its facts carried before.
    Restarting {
        to: Version,
        failure: Option<u64>,
    },
    Done,
    Failed,
}

/// What a Machine needs next, from its facts.
#[derive(Debug, PartialEq, Eq)]
enum Next {
    Wait,
    Fetch,
    /// It holds this version, ready to restart into: the release, or a Stepping Stone toward it.
    Restart(Version),
    Done,
    Fail,
}

struct Member {
    machine: MachineId,
    local: bool,
    /// A confirmation said that its programs stop.
    warned: bool,
    phase: Phase,
    tries: u8,
    /// Names this phase to the timer that ends it.
    serial: u64,
}

struct Run {
    version: Version,
    floor: Option<Floor>,
    /// This Mac first.
    members: Vec<Member>,
    /// SpaceTerm's own download began, which waits for This Mac's Core to have the release.
    downloading: bool,
    /// SpaceTerm and This Mac's Core both hold the release, so restarts may begin.
    open: bool,
    /// This Mac's Core runs the release, and SpaceTerm was told to follow.
    moved: bool,
}

#[derive(Default)]
pub(crate) struct BreakingUpdate {
    run: Option<Run>,
    /// Machines whose part failed, with the release, until they try again. The flag says the
    /// person dismissed the failure's title-bar step.
    failed: BTreeMap<MachineId, (Version, bool)>,
    /// The update ended because a program started, and the person is asked again once the
    /// updater gave up its download.
    asking: bool,
    /// Requests a Core has not answered, each with the serial of the part that sent it. No other
    /// goes to that Machine meanwhile, and an answer from an earlier update is not the new one's.
    sent: BTreeMap<MachineId, u64>,
    serial: u64,
    _subscriptions: Vec<Subscription>,
}

/// A program started after the person confirmed an update that ended none, so the update ended
/// before it reached that program and needs a new confirmation.
pub(crate) struct AskAgain;
impl EventEmitter<AskAgain> for BreakingUpdate {}

struct BreakingUpdateService(Entity<BreakingUpdate>);
impl Global for BreakingUpdateService {}

impl BreakingUpdate {
    /// Follows the update services, which must already be installed.
    pub(crate) fn install(cx: &mut App) {
        let (Some(updates), Some(store)) = (updates(cx), MachineUpdates::global(cx)) else {
            return;
        };
        let entity = cx.new(|cx: &mut Context<Self>| Self {
            _subscriptions: vec![
                cx.observe(&updates, |this, _, cx| this.advance(cx)),
                cx.observe(&store, |this, _, cx| this.advance(cx)),
                cx.subscribe(&store, |this, _, notice: &MachineUpdatesNotice, cx| {
                    if notice.surface == Surface::Together {
                        this.answered(notice, cx);
                    }
                }),
            ],
            ..Self::default()
        });
        // Every surface shows this update's part of the state and redraws with the Machines.
        cx.observe(&entity, move |_, cx| store.update(cx, |_, cx| cx.notify()))
            .detach();
        cx.set_global(BreakingUpdateService(entity));
    }

    pub(crate) fn global(cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<BreakingUpdateService>()
            .map(|service| service.0.clone())
    }

    /// Whether an approved update runs and SpaceTerm has not been told to relaunch.
    pub(crate) fn running(&self) -> bool {
        self.run.as_ref().is_some_and(|run| !run.moved)
    }

    /// The Machines whose part failed, with the release and whether the person dismissed it.
    pub(crate) fn failed(&self) -> &BTreeMap<MachineId, (Version, bool)> {
        &self.failed
    }

    /// What updating to the waiting breaking release would do now.
    pub(crate) fn offer(&self, cx: &App) -> Result<Offer, NoOffer> {
        let (version, floor) = updates(cx)
            .and_then(|updates| {
                let (version, breaking) = updates.read(cx).breaking_version()?;
                Some((Version::parse(version).ok()?, breaking.core_floor))
            })
            .filter(|_| !self.running())
            .ok_or(NoOffer::Nothing)?;
        let store = MachineUpdates::global(cx).ok_or(NoOffer::CoreUnreachable)?;
        let store = store.read(cx);
        let mut waiting: Vec<&MachineUpdate> = store
            .machines()
            .iter()
            .filter(|update| !runs(update, &version))
            .collect();
        waiting.sort_by_key(|update| !update.local);
        let (reached, offline): (Vec<_>, Vec<_>) = waiting
            .into_iter()
            .partition(|update| update.running().is_some());
        if !reached.first().is_some_and(|update| update.local) {
            return Err(NoOffer::CoreUnreachable);
        }
        Ok(Offer {
            version,
            floor,
            machines: reached.iter().map(|update| update.machine).collect(),
            names: reached.iter().map(|update| update.name.clone()).collect(),
            offline: offline.iter().map(|update| update.name.clone()).collect(),
            ends_sessions: reached.iter().any(|update| ends_programs(update)),
        })
    }

    /// Updates exactly what the person confirmed.
    pub(crate) fn start(&mut self, offer: Offer, cx: &mut Context<Self>) {
        // The confirmation may have stayed open while another window's was answered.
        if self.running() {
            return;
        }
        // What an earlier update still had to finish belongs to this one now.
        self.revoke(cx);
        self.failed.clear();
        self.asking = false;
        let serial = self.serial;
        self.serial += offer.machines.len() as u64;
        let members = offer
            .machines
            .into_iter()
            .zip(serial + 1..)
            .enumerate()
            .map(|(index, (machine, serial))| Member {
                machine,
                local: index == 0,
                warned: offer.ends_sessions,
                phase: Phase::Open,
                tries: 0,
                serial,
            })
            .collect();
        self.run = Some(Run {
            version: offer.version,
            floor: offer.floor,
            members,
            downloading: false,
            open: false,
            moved: false,
        });
        self.advance(cx);
        cx.notify();
    }

    /// Tries `machine`'s failed part again while the update has it. `confirmed` says the person
    /// just confirmed that its programs stop.
    pub(crate) fn retry(
        &mut self,
        machine: MachineId,
        confirmed: bool,
        cx: &mut Context<Self>,
    ) -> Retried {
        let update = MachineUpdates::global(cx).and_then(|store| {
            let store = store.read(cx);
            store
                .machines()
                .iter()
                .find(|update| update.machine == machine)
                .cloned()
        });
        let (Some(update), Some(run)) = (update, &mut self.run) else {
            return Retried::Ended;
        };
        let Some(member) = run
            .members
            .iter_mut()
            .find(|member| member.machine == machine && member.phase == Phase::Failed)
        else {
            return Retried::Ended;
        };
        member.warned |= confirmed;
        let reached = update.running().is_some();
        if reached && !member.warned && ends_programs(&update) {
            return Retried::Asks(Offer {
                version: run.version.clone(),
                floor: run.floor,
                machines: vec![machine],
                names: vec![update.name],
                offline: Vec::new(),
                ends_sessions: true,
            });
        }
        member.tries = 0;
        self.failed.remove(&machine);
        if reached {
            self.enter(machine, Phase::Open);
        } else {
            self.enter(machine, Phase::Reaching);
            if !self.sent.contains_key(&machine) {
                self.sent.insert(machine, self.serial);
                if let Some(store) = MachineUpdates::global(cx) {
                    store.update(cx, |store, cx| {
                        let connect = MachineAction::ConnectAndCheck;
                        store.perform(machine, connect, Surface::Together, cx);
                    });
                }
            }
        }
        self.advance(cx);
        cx.notify();
        Retried::Resumed
    }

    /// Hides `machine`'s failure from the title bar. Its row keeps it.
    pub(crate) fn dismiss(&mut self, machine: MachineId, cx: &mut Context<Self>) {
        if let Some((_, dismissed)) = self.failed.get_mut(&machine) {
            *dismissed = true;
            cx.notify();
        }
    }

    /// Moves the update as far as the facts allow. Every change of either service, answer and
    /// timer comes here.
    fn advance(&mut self, cx: &mut Context<Self>) {
        let (Some(updates), Some(store)) = (updates(cx), MachineUpdates::global(cx)) else {
            return;
        };
        let machines: Vec<MachineUpdate> = store.read(cx).machines().to_vec();
        let found = |machine| machines.iter().find(move |known| known.machine == machine);
        follow_core_version(&updates, &machines, cx);
        self.sent.retain(|machine, _| found(*machine).is_some());
        self.failed.retain(|machine, (version, _)| {
            found(*machine).is_some_and(|update| !runs(update, version))
        });
        if self.asking && !updates.read(cx).is_cancelling() {
            self.asking = false;
            if self.offer(cx).is_ok() {
                cx.emit(AskAgain);
            }
        }
        let Some(run) = &mut self.run else { return };
        let (version, floor) = (run.version.clone(), run.floor);
        let mut ready = Vec::new();
        let mut fetch = Vec::new();
        for member in &mut run.members {
            let next = found(member.machine).map_or(Next::Fail, |update| {
                next(update, (&version, floor), &member.phase)
            });
            if matches!(next, Next::Fetch | Next::Restart(_))
                && self.sent.contains_key(&member.machine)
            {
                continue;
            }
            match next {
                Next::Wait => {}
                Next::Done => member.phase = Phase::Done,
                Next::Fail => {
                    if member.phase != Phase::Failed {
                        member.phase = Phase::Failed;
                        self.failed.insert(member.machine, (version.clone(), false));
                        cx.notify();
                    }
                }
                Next::Fetch => {
                    member.phase = Phase::Fetching;
                    self.serial += 1;
                    member.serial = self.serial;
                    self.sent.insert(member.machine, member.serial);
                    fetch.push(member.machine);
                }
                Next::Restart(to) => ready.push((member.machine, member.local, to)),
            }
        }
        for machine in fetch {
            store.update(cx, |store, cx| {
                store.perform(machine, MachineAction::Fetch, Surface::Together, cx);
            });
        }
        let Some(run) = &mut self.run else { return };
        // No Core leaves for the release before both halves of This Mac are there. A Stepping
        // Stone works with this SpaceTerm, so restarts into one wait only for SpaceTerm's half.
        let core_holds = ready.iter().any(|(_, local, to)| *local && *to == version)
            || run.members.iter().any(|member| {
                member.local
                    && match &member.phase {
                        Phase::Restarting { to, .. } => *to == version,
                        Phase::Done => true,
                        _ => false,
                    }
            });
        let core = run.members.iter().find(|member| member.local);
        let core_done = core.is_some_and(|member| member.phase == Phase::Done);
        let core_failed = core.is_none_or(|member| member.phase == Phase::Failed);
        if !run.moved {
            if core_failed {
                // This Mac's Core found a later release than SpaceTerm did. SpaceTerm checks
                // again, and its answer asks for that one.
                let local = core.map(|member| member.machine);
                let later = local.and_then(found).is_some_and(|update| {
                    holds_later(update, &version) && update.running().is_some()
                });
                self.stop(cx);
                if later {
                    self.failed.retain(|machine, _| Some(*machine) != local);
                    updates.update(cx, |updates, cx| updates.check(true, cx));
                }
                return;
            }
            if !run.downloading && ready.iter().any(|(_, local, _)| *local) {
                run.downloading = true;
                updates.update(cx, |updates, cx| {
                    updates.stage_together(&version.to_string(), cx)
                });
            }
            // SpaceTerm's own download failed, or found another release than the confirmed one.
            // Once This Mac's Core moved, SpaceTerm follows it whatever its download did.
            let staged = updates.read(cx).staged_together();
            if run.downloading && staged.is_none() && !core_done {
                self.stop(cx);
                return;
            }
            run.open |= staged == Some(true);
            if core_done {
                run.moved = true;
                run.open = true;
                updates.update(cx, ApplicationUpdates::follow_core);
                cx.notify();
            }
        }
        ready.retain(|(_, _, to)| core_holds || *to != version);
        if run.open {
            let ends = |machine| {
                found(machine).is_some_and(ends_programs)
                    && run
                        .members
                        .iter()
                        .any(|member| member.machine == machine && !member.warned)
            };
            let (ending, idle): (Vec<_>, Vec<_>) =
                ready.into_iter().partition(|(machine, ..)| ends(*machine));
            ready = idle;
            let core_waits = run.members.iter().any(|member| {
                member.local && !matches!(member.phase, Phase::Restarting { .. } | Phase::Done)
            });
            if core_waits && !ending.is_empty() {
                self.stop(cx);
                self.asking = true;
                return;
            }
            // This Mac already moves, so only this Machine needs the new confirmation.
            for (machine, ..) in ending {
                self.enter(machine, Phase::Failed);
                self.failed.insert(machine, (version.clone(), false));
                cx.notify();
            }
        }
        let Some(run) = &self.run else { return };
        if run.open {
            // This Mac's Core comes last: SpaceTerm relaunches as soon as it is back.
            ready.sort_by_key(|(_, local, _)| *local);
            for (machine, local, to) in ready {
                if local && to == version {
                    updates.update(cx, |updates, _| updates.core_moves());
                }
                self.restart(machine, to, found(machine), cx);
            }
        }
        let settled =
            |run: &Run| run.moved && run.members.iter().all(|member| member.phase == Phase::Done);
        if self.run.as_ref().is_some_and(settled) {
            self.run = None;
            cx.notify();
        }
    }

    fn restart(
        &mut self,
        machine: MachineId,
        to: Version,
        update: Option<&MachineUpdate>,
        cx: &mut Context<Self>,
    ) {
        let failure = update
            .and_then(MachineUpdate::latest)
            .and_then(|facts| facts.last_failure.as_ref())
            .map(|failure| failure.id);
        let target = to.clone();
        self.enter(machine, Phase::Restarting { to, failure });
        let Some(member) = self.member(machine) else {
            return;
        };
        let (warned, serial) = (member.warned, member.serial);
        self.sent.insert(machine, serial);
        if let Some(store) = MachineUpdates::global(cx) {
            store.update(cx, |store, cx| {
                store.restart_together(machine, target, warned, cx);
            });
        }
    }

    /// Ends the update before This Mac's Core moved. Nothing else restarts.
    fn stop(&mut self, cx: &mut Context<Self>) {
        self.run = None;
        self.revoke(cx);
        if let Some(updates) = updates(cx) {
            updates.update(cx, |updates, cx| {
                if updates.updates_together() {
                    updates.stop_together(cx);
                }
            });
        }
        cx.notify();
    }

    /// Withdraws every restart that was not sent to its Core yet.
    fn revoke(&self, cx: &mut Context<Self>) {
        if let Some(store) = MachineUpdates::global(cx) {
            store.update(cx, |store, _| store.revoke_together());
        }
    }

    /// A request this update sent to a Core answered.
    fn answered(&mut self, notice: &MachineUpdatesNotice, cx: &mut Context<Self>) {
        let machine = notice.machine;
        let sent = self.sent.remove(&machine);
        let Some(member) = self.member(machine) else {
            return;
        };
        if sent != Some(member.serial) {
            // An earlier update sent it. The Machine is free for this one now.
            if member.phase == Phase::Reaching {
                self.expire(machine, SETTLE_WAIT, cx);
            }
            self.advance(cx);
            return;
        }
        match (&member.phase, &notice.action, notice.outcome) {
            (Phase::Fetching, MachineAction::Fetch, Ok(())) => {
                self.enter(machine, Phase::Fetched);
                self.expire(machine, SETTLE_WAIT, cx);
                self.advance(cx);
            }
            // The Core that comes back shows in its facts, however long the restart waited to
            // begin.
            (Phase::Restarting { .. }, MachineAction::Restart, Ok(())) => {
                self.expire(machine, RESTART_DEADLINE + SETTLE_WAIT, cx);
                self.advance(cx);
            }
            (Phase::Reaching, _, Ok(())) => {
                self.expire(machine, SETTLE_WAIT, cx);
                self.advance(cx);
            }
            (Phase::Fetching, MachineAction::Fetch, Err(failure))
            | (Phase::Restarting { .. }, MachineAction::Restart, Err(failure)) => match failure {
                ActionFailure::Busy | ActionFailure::Changed if member.tries < MAX_TRIES => {
                    member.tries += 1;
                    let serial = member.serial;
                    self.after(RETRY_WAIT, cx, move |this, cx| {
                        if let Some(member) = this.member(machine)
                            && member.serial == serial
                        {
                            this.enter(machine, Phase::Open);
                            this.advance(cx);
                        }
                    });
                }
                // The restart may have reached the Core. Only its return, or the deadline,
                // tells.
                ActionFailure::Unconfirmed
                | ActionFailure::Unreachable
                | ActionFailure::Unavailable(_)
                    if notice.action == MachineAction::Restart =>
                {
                    self.expire(machine, RESTART_DEADLINE + SETTLE_WAIT, cx);
                    self.advance(cx);
                }
                _ => self.fail(machine, cx),
            },
            (Phase::Reaching, _, Err(_)) => self.fail(machine, cx),
            _ => {}
        }
    }

    fn fail(&mut self, machine: MachineId, cx: &mut Context<Self>) {
        let Some(version) = self.run.as_ref().map(|run| run.version.clone()) else {
            return;
        };
        self.enter(machine, Phase::Failed);
        self.failed.insert(machine, (version, false));
        self.advance(cx);
        cx.notify();
    }

    fn member(&mut self, machine: MachineId) -> Option<&mut Member> {
        self.run
            .as_mut()?
            .members
            .iter_mut()
            .find(|member| member.machine == machine)
    }

    /// Moves `machine` to `phase`, which outdates the timers of its earlier one.
    fn enter(&mut self, machine: MachineId, phase: Phase) {
        self.serial += 1;
        let serial = self.serial;
        if let Some(member) = self.member(machine) {
            member.phase = phase;
            member.serial = serial;
        }
    }

    /// Ends `machine`'s current phase after `limit`, unless it moved on.
    fn expire(&mut self, machine: MachineId, limit: Duration, cx: &mut Context<Self>) {
        let Some(serial) = self.member(machine).map(|member| member.serial) else {
            return;
        };
        self.after(limit, cx, move |this, cx| {
            let Some(member) = this
                .member(machine)
                .filter(|member| member.serial == serial)
            else {
                return;
            };
            match member.phase {
                Phase::Fetched => {
                    member.phase = Phase::Settled;
                    this.advance(cx);
                }
                Phase::Reaching => {
                    member.phase = Phase::Open;
                    this.advance(cx);
                }
                Phase::Restarting { .. } => this.fail(machine, cx),
                _ => {}
            }
        });
    }

    fn after(
        &self,
        wait: Duration,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, &mut Context<Self>) + 'static,
    ) {
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update(cx, then);
        })
        .detach();
    }
}

fn updates(cx: &App) -> Option<Entity<ApplicationUpdates>> {
    cx.try_global::<UpdateService>()
        .map(|service| service.0.clone())
}

/// Whether `update`'s Core runs `version` or a later release. A Core that refuses this SpaceTerm
/// as too old without saying its version counts too, because nothing here can move it.
fn runs(update: &MachineUpdate, version: &Version) -> bool {
    match core_version(update) {
        Some(CoreVersion::Runs(running)) => running.reaches(version),
        Some(CoreVersion::Refuses) => true,
        _ => false,
    }
}

/// Whether `update`'s Core downloaded a later release than `version`.
fn holds_later(update: &MachineUpdate, version: &Version) -> bool {
    update
        .latest()
        .and_then(|facts| facts.pending.as_ref())
        .is_some_and(|pending| pending.version != *version && pending.version.reaches(version))
}

/// Whether restarting `update`'s Core ends a program.
fn ends_programs(update: &MachineUpdate) -> bool {
    update.latest().is_none_or(|facts| facts.sessions > 0)
}

/// What `update`'s Core says it runs. None while it doesn't answer.
fn core_version(update: &MachineUpdate) -> Option<CoreVersion> {
    match update.running() {
        Some(running) => Some(CoreVersion::Runs(running.clone())),
        None => (update.link == MachineLink::Incompatible(Incompatible::CallerTooOld))
            .then_some(CoreVersion::Refuses),
    }
}

/// SpaceTerm's own update waits for This Mac's Core only until that Core runs the release. A
/// Core that doesn't answer changes nothing.
fn follow_core_version(
    updates: &Entity<ApplicationUpdates>,
    machines: &[MachineUpdate],
    cx: &mut App,
) {
    let core = machines.iter().find(|update| update.local);
    if let Some(core) = core.and_then(core_version) {
        updates.update(cx, |updates, cx| updates.set_local_core(core, cx));
    }
}

/// What `update`'s Machine needs next to run `version`.
fn next(
    update: &MachineUpdate,
    (version, floor): (&Version, Option<Floor>),
    phase: &Phase,
) -> Next {
    if runs(update, version) {
        return Next::Done;
    }
    let facts = update.latest().filter(|_| update.running().is_some());
    match phase {
        Phase::Done => return Next::Done,
        Phase::Failed => return Next::Fail,
        Phase::Fetching => return Next::Wait,
        Phase::Restarting { to, failure } => {
            let Some(facts) = facts else {
                return Next::Wait;
            };
            if facts.running == *to {
                return Next::Fetch;
            }
            let returned = facts.operation.is_none()
                && facts.last_failure.as_ref().is_some_and(|last| {
                    Some(last.id) != *failure
                        && last.version == *to
                        && matches!(last.kind, FailureKind::Start(_))
                });
            return if returned { Next::Fail } else { Next::Wait };
        }
        Phase::Reaching if facts.is_none() => return Next::Wait,
        Phase::Open | Phase::Reaching | Phase::Fetched | Phase::Settled => {}
    }
    let Some(facts) = facts else {
        return Next::Fail;
    };
    if facts.operation.is_some() {
        return Next::Wait;
    }
    let pending = facts.pending.as_ref();
    if let Some(pending) = pending {
        if pending.version == *version {
            return Next::Restart(version.clone());
        }
        if holds_later(update, version) {
            return Next::Fail;
        }
    }
    match phase {
        Phase::Open | Phase::Reaching => Next::Fetch,
        Phase::Fetched => Next::Wait,
        // A Core below the release's Update Floor downloads a Stepping Stone first. Any other
        // Core that holds an older release read a feed that doesn't name this one yet.
        _ => match pending {
            Some(pending)
                if update.outgrows().is_none()
                    && floor.is_some_and(|floor| !floor.admits(&facts.running)) =>
            {
                Next::Restart(pending.version.clone())
            }
            _ => Next::Fail,
        },
    }
}

#[cfg(test)]
impl Offer {
    /// An offer for the copy deck, which names no Machine by ID.
    pub(crate) fn sample(
        version: Version,
        names: &[&str],
        offline: &[&str],
        ends_sessions: bool,
    ) -> Self {
        let shared = |names: &[&str]| {
            names
                .iter()
                .map(|name| SharedString::from((*name).to_owned()))
                .collect()
        };
        Self {
            version,
            floor: None,
            machines: Vec::new(),
            names: shared(names),
            offline: shared(offline),
            ends_sessions,
        }
    }
}

#[cfg(test)]
#[path = "breaking_tests.rs"]
mod tests;
