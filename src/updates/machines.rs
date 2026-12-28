//! Machine updates: what the desktop knows about each Machine's SpaceTerm Core updates, and the
//! actions it takes on them. The desktop's own update stays on [`super::UpdateAdapter`].
//!
//! A restart runs on one Machine at a time, through its Core's own preview.
#![allow(
    dead_code,
    reason = "#799 composes the adapter and builds the UI that consumes it"
)]

pub(crate) mod live;
#[cfg(feature = "developer-tools")]
pub(crate) mod preview;
pub(crate) mod store;
#[cfg(test)]
pub(crate) mod testing;

use gpui::SharedString;
use spaceterm_core::protocol::capability::{Capabilities, Unavailable};
use spaceterm_core::protocol::version::Incompatible;
use spaceterm_core::update::facts::{PendingVersion, Protocols, UpdateFacts, Version};

/// The Core's server ID.
pub(crate) type MachineId = [u8; 32];

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MachineUpdate {
    pub(crate) machine: MachineId,
    /// "This Mac" or the paired name.
    pub(crate) name: SharedString,
    pub(crate) local: bool,
    pub(crate) link: MachineLink,
    /// The latest facts received in this run over either lane. None before the first.
    pub(crate) facts: Option<UpdateFacts>,
    /// The Core run that supplied `facts`, cleared when a newer answer cannot identify its run.
    pub(crate) boot: Option<std::sync::Arc<str>>,
    /// The latest detailed update facts, from a Core whose service lane offers them. They hold
    /// the same facts as `facts` and the engine's own continuation, which takes precedence over
    /// [`spaceterm_core::update::continuation`]. None from an older Core. Every writer that
    /// changes `facts` without a new detailed answer clears them, so the two copies never differ.
    pub(crate) detailed: Option<spaceterm_core::update::DetailedUpdateFacts>,
    pub(crate) capabilities: Capabilities,
    /// This desktop's embedded Core version for the Machine's platform, when it is newer than
    /// `facts.running` and not `facts.skipped`. The shared store pushes it.
    pub(crate) push: Option<Version>,
    /// This desktop's embedded Core build for the Machine's platform, when it is newer than
    /// every version the Core has and not `facts.skipped`, whether or not its Update Floor
    /// admits `facts.running`. It differs from `push` while the Core must first reach that floor
    /// from its own feed through a Stepping Stone.
    pub(crate) bundled: Option<Bundled>,
    /// The last push of `push` that failed. The shared store records it, because a push that
    /// breaks off or runs out of disk space records nothing in the Core's facts. Adapters leave
    /// it None.
    pub(crate) failed_push: Option<FailedPush>,
    /// A check, install or restart a person started on this desktop that the Core has not
    /// ended. The shared store records it, so the title bar shows that work and keeps quiet about
    /// the work a Core starts by itself. Adapters leave it None.
    pub(crate) asked: Option<Asked>,
}

impl MachineUpdate {
    /// The Core's latest facts: the detailed ones, which hold the same facts, when it offers them.
    pub(crate) fn latest(&self) -> Option<&UpdateFacts> {
        self.detailed
            .as_ref()
            .map(|detailed| &detailed.facts)
            .or(self.facts.as_ref())
    }

    /// The version the Core says it runs now. None while it doesn't answer, or refuses this
    /// desktop's service protocol too: the facts here are then from an earlier run.
    pub(crate) fn running(&self) -> Option<&Version> {
        let current = match self.link {
            MachineLink::Connected => true,
            MachineLink::Incompatible(_) => self.boot.is_some(),
            _ => false,
        };
        self.latest()
            .filter(|_| current)
            .map(|facts| &facts.running)
    }

    /// Whether the Core answers this desktop over either lane.
    pub(crate) fn reachable(&self) -> bool {
        matches!(
            self.link,
            MachineLink::Connected | MachineLink::Incompatible(_)
        )
    }

    /// The Pending Version whose restart would leave this SpaceTerm too old for the Core. Only
    /// the update of SpaceTerm and its Machines together restarts into it
    /// ([`crate::updates::breaking`]).
    pub(crate) fn outgrows(&self) -> Option<&PendingVersion> {
        self.latest()?
            .pending
            .as_ref()
            .filter(|pending| pending.protocols.too_new_for(&Protocols::CURRENT))
    }
}

/// This desktop's embedded Core build, as one Machine needs it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Bundled {
    pub(crate) version: Version,
    /// The build's Update Floor, when it does not admit `facts.running`. The Core fetches a
    /// Stepping Stone at that floor from its own feed before it can take `version`.
    pub(crate) floor: Option<spaceterm_core::update::ordering::Floor>,
}

/// The work on a Machine that a person started on this desktop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Asked {
    Check,
    Install,
    /// From the approval until the Core comes back, or while it does not answer past the restart
    /// deadline.
    Restart,
}

/// A push of this desktop's embedded Core build that failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FailedPush {
    pub(crate) version: Version,
    pub(crate) failure: ActionFailure,
}

impl FailedPush {
    /// Whether `facts` settle this failure. A Stepping Stone the Core couldn't fetch is settled
    /// once the Core meets the floor or has downloaded a newer Stepping Stone toward it.
    pub(crate) fn settled_by(&self, facts: &UpdateFacts) -> bool {
        match self.failure {
            ActionFailure::NeedsFloor(floor) => has_floor_progress(floor, facts),
            _ => false,
        }
    }
}

/// Whether the Core meets `floor` or has a newer Pending Version to restart into on the way.
pub(crate) fn has_floor_progress(
    floor: spaceterm_core::update::ordering::Floor,
    facts: &UpdateFacts,
) -> bool {
    floor.admits(&facts.running)
        || facts.pending.as_ref().is_some_and(|pending| {
            floor.admits(&pending.version)
                || pending
                    .version
                    .release()
                    .zip(facts.running.release())
                    .is_some_and(|(pending, running)| pending > running)
        })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum MachineLink {
    /// A shared work major.
    Connected,
    /// No shared work major. Facts arrive over the service lane when it admits.
    Incompatible(Incompatible),
    /// This Mac's Core is deliberately stopped.
    Stopped,
    /// No route answers.
    Offline { since: u64 },
    /// A restart began, and the Core did not come back on `expected` before the deadline
    /// ("Can't confirm").
    Unconfirmed {
        expected: Version,
        since: u64,
        /// The restart's own operation, which Check Status reads, once it may have reached the
        /// Core.
        operation: Option<ServiceOperation>,
    },
    /// The Core's service lane admits this desktop but answers `Facts` with `unsupported`: it
    /// predates update facts, so SpaceTerm can't check its updates ("Can't check").
    Unreported,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum MachineAction {
    /// Pushes `push` when set, otherwise asks the Core to fetch from its feed.
    Install,
    /// Asks the Core to fetch from its feed, whatever this desktop could push.
    Fetch,
    Restart,
    CheckAgain,
    /// Connects a Machine no route reaches through its Saved Connections, as the Machine card's
    /// Connect does, then checks for an update once its service lane answers. Only a person's
    /// explicit choice performs it; listing and Check Now never connect.
    ConnectAndCheck,
    /// Retires `last_failure.id` on this desktop only.
    DismissFailure(u64),
    Start,
    Stop,
    /// Reads what became of the Stop or Restart this desktop sent whose outcome nothing
    /// confirmed, from that exact operation's own receipt. It never runs the action again.
    CheckStatus(Checked, ServiceOperation),
}

/// One Stop or Restart a Core may have admitted for this desktop, by its operation ID and the
/// route that admitted it. A paired route is its own Client Identity, so only that route's
/// record and that route's Core answer for the operation.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct ServiceOperation {
    id: std::sync::Arc<str>,
    route: Option<crate::direct_connections::DirectRouteId>,
}

impl ServiceOperation {
    /// An operation the account-local lane admitted.
    pub(crate) fn new(id: &str) -> Self {
        Self::admitted(id, None)
    }

    /// An operation `route` admitted, or the account-local lane when `route` is None.
    pub(crate) fn admitted(
        id: &str,
        route: Option<crate::direct_connections::DirectRouteId>,
    ) -> Self {
        Self {
            id: id.into(),
            route,
        }
    }

    /// The operation ID the Core's ledger names it by.
    pub(crate) fn id(&self) -> &str {
        &self.id
    }

    /// The paired route that admitted it. None for the account-local lane.
    pub(crate) const fn route(&self) -> Option<&crate::direct_connections::DirectRouteId> {
        self.route.as_ref()
    }
}

/// The action a [`MachineAction::CheckStatus`] reads the outcome of.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Checked {
    Stop,
    Restart,
}

impl Checked {
    /// The action whose outcome this reads.
    pub(crate) const fn action(self) -> MachineAction {
        match self {
            Self::Stop => MachineAction::Stop,
            Self::Restart => MachineAction::Restart,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ActionFailure {
    Unavailable(Unavailable),
    /// Another service operation runs.
    Busy,
    /// The sessions or the Pending Version changed since the confirmation. Ask again.
    Changed,
    Unreachable,
    /// The Machine ran out of disk space.
    DiskFull,
    /// Processes that left their Terminal Sessions would outlive a Stop and keep SpaceTerm Core
    /// from starting again, so nothing stopped. Only the person ends them.
    EscapedProcesses,
    /// This Mac's Core is off in Login Items, so it refused to start. Only the person turns it on,
    /// there, and the surface opens that list instead of explaining a failure.
    LoginItemOff,
    /// The running app's embedded Core was replaced on disk.
    RelaunchRequired,
    ClockBehind,
    SteppingStoneSkipped([u64; 3]),
    /// The Machine must fetch this release before it can accept the bundled Core.
    NeedsFloor(spaceterm_core::update::ordering::Floor),
    /// The action was admitted, and nothing proves whether it finished: its answer was lost, or
    /// SpaceTerm Core stopped before its native cleanup was confirmed. Checking again reads what
    /// happened. Trying again could repeat the action, so nothing offers that.
    Unconfirmed,
    Failed,
}

#[derive(Clone, Debug)]
pub(crate) enum MachineUpdatesEvent {
    /// Every known Machine. The first event, and again after a Machine is added or removed.
    Machines(Vec<MachineUpdate>),
    Changed(Box<MachineUpdate>),
    Finished {
        machine: MachineId,
        action: MachineAction,
        outcome: Result<(), ActionFailure>,
        /// The Stop or Restart whose outcome nothing confirmed yet, which Check Status reads.
        /// Set only with `Unconfirmed`, once the operation may have reached the Core.
        operation: Option<ServiceOperation>,
        /// The store's request that [`MachineUpdatesAdapter::execute`] ran, so its outcome
        /// reaches that request's surface alone. `None` for an action performed without a
        /// confirmation.
        request: Option<Request>,
    },
    /// `request`'s preview or approved `action` on `machine` began to wait for another
    /// SpaceTerm Core operation to settle, when `waiting`, or that wait ended: the Core
    /// answered the preview or admitted the action, or the request ended.
    Waiting {
        machine: MachineId,
        action: MachineAction,
        request: Request,
        waiting: bool,
    },
}

/// The adapter cannot report Machine updates in this build or session.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub(crate) enum MachineUpdatesError {
    #[error("Machine updates are unavailable.")]
    Unavailable,
}

/// The adapter the desktop composes: in a `developer-tools` build the preview
/// `SPACETERM_MACHINE_PREVIEW` names, otherwise This Mac and each paired
/// Machine over its SpaceTerm Core's service lane.
pub(crate) fn composed(
    identity: &str,
    direct: &crate::direct_connections::DirectConnections,
) -> std::rc::Rc<dyn MachineUpdatesAdapter> {
    #[cfg(feature = "developer-tools")]
    if let Some(preview) = preview::from_environment() {
        return std::rc::Rc::new(preview);
    }
    std::rc::Rc::new(live::LiveMachines::new(
        std::sync::Arc::new(live::desktop::DesktopSources::new(identity, direct.clone())),
        super::push::EmbeddedCores::new(
            crate::platform::launch_host::core_artifact_catalog(),
            identity,
        ),
    ))
}

/// A Restart or Stop the Machine's SpaceTerm Core previewed, which the person confirms before
/// [`MachineUpdatesAdapter::execute`] runs exactly it. The Core binds its preview to the
/// Terminal Sessions and Pending Version it observed and refuses a later change with
/// [`ActionFailure::Changed`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MachinePreview {
    pub(crate) machine: MachineId,
    pub(crate) action: MachineAction,
    /// The Terminal Sessions it ends.
    pub(crate) sessions: u32,
    /// The running version the Core's preview observed.
    pub(crate) running: Option<Version>,
    /// The version a Restart starts, when the Core names one.
    pub(crate) target: Option<Version>,
    /// The adapter's own name for the retained preview.
    pub(crate) id: u64,
}

/// The store's name for one preview or one execution of a Restart or Stop, unique in its run.
pub(crate) type Request = u64;

/// The answer to [`MachineUpdatesAdapter::preview`], sent once.
pub(crate) type PreviewAnswer = async_channel::Receiver<Result<MachinePreview, ActionFailure>>;

pub(crate) trait MachineUpdatesAdapter {
    fn start(
        &self,
        events: async_channel::Sender<MachineUpdatesEvent>,
    ) -> Result<(), MachineUpdatesError>;
    /// Performs an action that needs no confirmation: Install, Check Again, Dismiss Failure or
    /// Start. Restart and Stop run only through [`Self::preview`] and [`Self::execute`].
    fn perform(&self, machine: MachineId, action: MachineAction);
    /// Asks the Machine's Core to preview a Restart or Stop for the store's `request`, which
    /// names its [`MachineUpdatesEvent::Waiting`] events.
    fn preview(&self, machine: MachineId, action: MachineAction, request: Request)
    -> PreviewAnswer;
    /// Executes exactly `preview` for the store's `request`. It ends with one
    /// [`MachineUpdatesEvent::Finished`] for `preview.action` that names `request`.
    fn execute(&self, preview: MachinePreview, request: Request);
}
