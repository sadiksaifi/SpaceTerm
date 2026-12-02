//! One authenticated inventory subscription and durable edit journal per desktop client.
//!
//! The server pushes each Workspace Inventory revision on the shared link. An edit's reply
//! carries the validated outcome after the revision that holds it. On reconnect an outcome
//! query makes sure the shared link has caught up before its next sequence can be used.
use crate::machine_connection::{CoreError, MachineConnection};
use crate::terminal::core_session::PaneControls;
use spaceterm_client::workspace::{
    EditError, EditJournal, EditProgress, acknowledge_prior_outcome, dispatch_original,
};
use spaceterm_core::{
    attachments::Attachments,
    connection::link::{CoreLink, Health, LinkEvent, LinkSink, RequestError},
    hierarchy::{ClientJournal, Inventory, Mutation, RetainedOutcome},
    protocol::{InventoryRevision, Operation, Refusal, ReplyBody},
};
use std::sync::{
    Arc, Mutex, Weak,
    atomic::{AtomicBool, Ordering},
    mpsc,
};
use std::time::Duration;

/// How long the client waits before connecting again after the link ended.
const RECONNECT_DELAY: Duration = Duration::from_secs(1);

/// What the edit loop needs from the owning server. Production reaches it through
/// [`MachineConnection`].
trait EditCore: Send + 'static {
    type Journal: PresentationJournal;
    /// The shared link. Paired followers read only their owner's admitted connection;
    /// account-local followers may connect. `cancelled` ends a server-operation wait early.
    fn link(&self, cancelled: &dyn Fn() -> bool) -> Result<CoreLink, CoreError>;
    fn attachments(&self) -> Result<Attachments, CoreError>;
    /// This client's durable journal of Original Operations.
    fn journal(&self) -> Result<Self::Journal, CoreError>;
    /// Delivers the shared link's pushed inventory and health to `sink`, across reconnects.
    fn subscribe(&self, sink: Weak<dyn LinkSink>);
}

/// This client's durable record of the Original Operation in flight, the last one retired, and
/// the retired outcomes it has not presented yet.
trait PresentationJournal: EditJournal {
    fn last(&self) -> Option<&RetainedOutcome>;
    fn unseen(&self) -> &[RetainedOutcome];
    /// How many unseen outcomes the bound forgot in total, and how many of those the client has
    /// said went unseen.
    fn forgotten(&self) -> (u64, u64);
    fn presented(&mut self, sequence: u64) -> Result<(), CoreError>;
    fn forgotten_presented(&mut self, total: u64) -> Result<(), CoreError>;
}

impl EditCore for MachineConnection {
    type Journal = ClientJournal;
    fn link(&self, cancelled: &dyn Fn() -> bool) -> Result<CoreLink, CoreError> {
        if self.is_account_local() {
            MachineConnection::link_cancellable(self, cancelled)
        } else if cancelled() {
            Err(CoreError::ServiceBusy)
        } else {
            self.live_link().ok_or(CoreError::Direct(
                spaceterm_core::direct::DirectError::Transport,
            ))
        }
    }
    fn attachments(&self) -> Result<Attachments, CoreError> {
        MachineConnection::attachments(self)
    }
    fn journal(&self) -> Result<ClientJournal, CoreError> {
        self.operation_journal()
    }
    fn subscribe(&self, sink: Weak<dyn LinkSink>) {
        MachineConnection::subscribe(self, sink);
    }
}

impl PresentationJournal for ClientJournal {
    fn last(&self) -> Option<&RetainedOutcome> {
        ClientJournal::last(self)
    }
    fn unseen(&self) -> &[RetainedOutcome] {
        ClientJournal::unseen(self)
    }
    fn forgotten(&self) -> (u64, u64) {
        ClientJournal::forgotten(self)
    }
    fn presented(&mut self, sequence: u64) -> Result<(), CoreError> {
        ClientJournal::presented(self, sequence)
    }
    fn forgotten_presented(&mut self, total: u64) -> Result<(), CoreError> {
        ClientJournal::forgotten_presented(self, total)
    }
}

/// What wakes the edit loop.
enum Event {
    /// The shared snapshot has an edit ready for the worker to claim.
    Edit,
    /// The shared link received an inventory revision or ended.
    Link,
    /// A detached Workspace left a release to send.
    Released,
    /// The person asked to reconnect now instead of after the reconnect delay.
    Retry,
    /// A surface presented the outcome of this operation.
    Presented(u64),
    /// A surface said that the first this many forgotten outcomes went unseen.
    ForgottenPresented(u64),
    /// The client is gone.
    Stop,
}

/// Turns the shared link's events and detaches into one wake of the edit loop. Revisions
/// coalesce: the loop reads the newest from the link.
struct Wakes {
    events: Mutex<mpsc::Sender<Event>>,
    link: AtomicBool,
}
impl Wakes {
    fn send(&self, event: Event) {
        let _ = self
            .events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .send(event);
    }
}
impl LinkSink for Wakes {
    fn deliver(&self, _event: LinkEvent) {
        if !self.link.swap(true, Ordering::AcqRel) {
            self.send(Event::Link);
        }
    }
}

#[derive(Clone)]
pub(crate) struct WorkspaceSnapshot {
    pub inventory: Option<Inventory>,
    pub connected: bool,
    /// Shared order applies after the first admission that supports it, including while offline.
    pub shared_tab_order: bool,
    pub pending: bool,
    pub pending_operation: Option<Mutation>,
    pub(crate) edit_queued: bool,
    pub rejected: Option<Mutation>,
    pub outcome: Option<RetainedOutcome>,
    /// Retired outcomes no surface has presented yet, oldest first, from this run or an earlier
    /// one. Readers present each once from here.
    pub unseen: Vec<RetainedOutcome>,
    /// Presented outcomes the journal has not recorded yet. They never return to `unseen`.
    pub presenting: Vec<u64>,
    /// How many unseen outcomes the journal's bound forgot in total, and how many of those a
    /// surface has said went unseen. A notice is due while the first exceeds the second.
    pub forgotten: u64,
    pub forgotten_presented: u64,
    pub error: Option<CoreError>,
    /// How many connection attempts have failed, so a reader can tell that an attempt it asked
    /// for has finished.
    pub failed_attempts: u64,
}
impl WorkspaceSnapshot {
    fn claim_queued_edit(&mut self) -> Option<Mutation> {
        if !std::mem::take(&mut self.edit_queued) {
            return None;
        }
        self.pending_operation.clone()
    }

    fn disconnect(&mut self, error: CoreError) {
        // Until the worker claims it, the edit has never entered the durable journal. Publish
        // its refusal with the connection loss so observers can distinguish it from a lost reply.
        self.reject_queued_edit();
        self.connected = false;
        self.error = Some(error);
        self.failed_attempts = self.failed_attempts.wrapping_add(1);
    }

    fn reject_queued_edit(&mut self) {
        if self.edit_queued {
            self.edit_queued = false;
            self.rejected = self.pending_operation.take();
            self.pending = false;
        }
    }

    /// Publishes the journal's unseen outcomes, except those already presented.
    fn unseen_from(&mut self, journal: &impl PresentationJournal) {
        self.unseen = journal
            .unseen()
            .iter()
            .filter(|unseen| !self.presenting.contains(&unseen.sequence))
            .cloned()
            .collect();
        let (forgotten, presented) = journal.forgotten();
        self.forgotten = forgotten;
        self.forgotten_presented = self.forgotten_presented.max(presented);
    }
}
pub(crate) struct WorkspaceClient {
    snapshot: Arc<PublishedSnapshot>,
    commands: mpsc::Sender<Event>,
    alive: Arc<AtomicBool>,
}

struct PublishedSnapshot {
    value: Mutex<WorkspaceSnapshot>,
    subscribers: Mutex<Vec<async_channel::Sender<()>>>,
}
impl PublishedSnapshot {
    fn new(value: WorkspaceSnapshot) -> Self {
        Self {
            value: Mutex::new(value),
            subscribers: Mutex::default(),
        }
    }
    fn subscribe(&self) -> async_channel::Receiver<()> {
        let (sender, receiver) = async_channel::bounded(1);
        let mut subscribers = self.subscribers.lock().unwrap_or_else(|e| e.into_inner());
        subscribers.retain(|sender| !sender.is_closed());
        let _ = sender.try_send(());
        subscribers.push(sender);
        receiver
    }
    fn publish<R>(&self, update: impl FnOnce(&mut WorkspaceSnapshot) -> R) -> R {
        let result = {
            let mut value = self.value.lock().unwrap_or_else(|e| e.into_inner());
            update(&mut value)
        };
        // The value is visible before the hint; consumers may immediately read it on another thread.
        self.subscribers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|sender| {
                !matches!(
                    sender.try_send(()),
                    Err(async_channel::TrySendError::Closed(()))
                )
            });
        result
    }
}
impl Drop for WorkspaceClient {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::Release);
        let _ = self.commands.send(Event::Stop);
    }
}
impl WorkspaceClient {
    /// Pane control records last only as long as the server lists their Panes.
    pub(crate) fn new(core: MachineConnection, controls: Arc<PaneControls>) -> Self {
        Self::start(core, controls)
    }
    fn start(core: impl EditCore, controls: Arc<PaneControls>) -> Self {
        let snapshot = Arc::new(PublishedSnapshot::new(WorkspaceSnapshot {
            inventory: None,
            connected: false,
            shared_tab_order: false,
            pending: false,
            pending_operation: None,
            edit_queued: false,
            rejected: None,
            outcome: None,
            unseen: Vec::new(),
            presenting: Vec::new(),
            forgotten: 0,
            forgotten_presented: 0,
            error: None,
            failed_attempts: 0,
        }));
        let alive = Arc::new(AtomicBool::new(true));
        let (commands, receiver) = mpsc::channel();
        let wakes = Arc::new(Wakes {
            events: Mutex::new(commands.clone()),
            link: AtomicBool::new(false),
        });
        let state = Arc::clone(&snapshot);
        let running = Arc::clone(&alive);
        if let Err(error) = controls.admission() {
            snapshot.publish(|snapshot| snapshot.error = Some(error));
            alive.store(false, Ordering::Release);
            return Self {
                snapshot,
                commands,
                alive,
            };
        }
        if std::thread::Builder::new()
            .name("spaceterm-workspaces".into())
            .spawn(move || run(core, controls, state, receiver, wakes, running))
            .is_err()
        {
            snapshot.publish(|snapshot| snapshot.error = Some(CoreError::StartupFailed));
        }
        Self {
            snapshot,
            commands,
            alive,
        }
    }
    pub(crate) fn snapshot(&self) -> WorkspaceSnapshot {
        self.snapshot
            .value
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Withdraws an edit the worker has yet to claim, returning its refusal together with the
    /// last observed outcome. The replacement transport reconciles any claimed Original Operation.
    pub(crate) fn snapshot_for_replacement(&self) -> WorkspaceSnapshot {
        self.snapshot.publish(|state| {
            state.reject_queued_edit();
            state.clone()
        })
    }
    /// Reconnects now when the connection is down. A connected client ignores it.
    pub(crate) fn retry(&self) {
        let _ = self.commands.send(Event::Retry);
    }
    /// Records that a surface presented the outcome of `sequence`, so no reader in this process
    /// or a later one presents it again.
    pub(crate) fn presented(&self, sequence: u64) {
        self.snapshot.publish(|state| {
            state.unseen.retain(|unseen| unseen.sequence != sequence);
            if !state.presenting.contains(&sequence) {
                state.presenting.push(sequence);
            }
        });
        let _ = self.commands.send(Event::Presented(sequence));
    }
    /// Records that a surface said the first `total` forgotten outcomes went unseen.
    pub(crate) fn forgotten_presented(&self, total: u64) {
        self.snapshot.publish(|state| {
            state.forgotten_presented = state.forgotten_presented.max(total);
        });
        let _ = self.commands.send(Event::ForgottenPresented(total));
    }
    /// Coalesced change hints, including an initial hint. Read `snapshot` after each wake.
    /// Dropping the receiver unsubscribes; closed senders are pruned on publication or subscription.
    pub(crate) fn subscribe(&self) -> async_channel::Receiver<()> {
        self.snapshot.subscribe()
    }
    /// Availability checks do not copy the hierarchy or terminal directory metadata.
    pub(crate) fn availability(&self) -> (bool, bool) {
        let state = self
            .snapshot
            .value
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        (state.connected, state.pending)
    }
    pub(crate) fn shared_tab_order(&self) -> bool {
        self.snapshot
            .value
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .shared_tab_order
    }
    /// Offline submissions are refused here even if an action's rendered enabled state is stale.
    pub(crate) fn submit(&self, mutation: Mutation) -> bool {
        self.snapshot.publish(|state| {
            if !state.connected || state.pending {
                return false;
            }
            if !mutation.is_bounded() {
                state.error = Some(CoreError::Unsupported);
                return false;
            }
            state.pending = true;
            state.outcome = None;
            state.rejected = None;
            state.pending_operation = Some(mutation);
            state.edit_queued = true;
            if self.commands.send(Event::Edit).is_err() {
                state.pending = false;
                state.pending_operation = None;
                state.edit_queued = false;
                return false;
            }
            true
        })
    }
}
/// The newest inventory revision on `link`, after the `seen`th, with its Pane control records
/// retained.
fn newer(
    link: &CoreLink,
    seen: u64,
    controls: &PaneControls,
) -> Option<(u64, Arc<InventoryRevision>)> {
    let (count, revision) = link.inventory().filter(|(count, _)| *count > seen)?;
    controls.retain(&revision.inventory);
    Some((count, revision))
}

/// Synchronizes the shared link's inventory before using its cached sequence. A Core that
/// refuses Workspace requests can still supply inventory for viewing.
fn reconcile_retired(link: &CoreLink, last: Option<&RetainedOutcome>) -> Result<bool, CoreError> {
    let Some(last) = last else {
        return Ok(true);
    };
    match link
        .request(Operation::Resolve {
            sequence: last.sequence,
        })?
        .wait()
    {
        Ok(ReplyBody::Outcome(_)) | Err(RequestError::Refused(Refusal::Missing)) => {
            let (_, inventory) = link.next_inventory(0)?;
            acknowledge_prior_outcome(link, Some(last), None, inventory.next_sequence)?;
            Ok(true)
        }
        Err(RequestError::Refused(_)) => Ok(false),
        Ok(_) => Err(CoreError::Protocol),
        Err(error) => Err(error.into()),
    }
}

struct FinishedOperation {
    outcome: Option<RetainedOutcome>,
    reconciled: Option<(u64, Arc<InventoryRevision>)>,
}

/// Dispatches the journal's Original Operation, or does so again with its original identity
/// after a lost reply. The server replays an outcome it already recorded, so a retry never
/// repeats the edit, and its reply waits for any Worktree write the outcome depends on.
fn finish(
    link: &CoreLink,
    journal: &mut impl PresentationJournal,
    controls: &PaneControls,
    state: &PublishedSnapshot,
    seen: u64,
) -> Result<FinishedOperation, CoreError> {
    if journal.pending().is_none() {
        return Ok(FinishedOperation {
            outcome: journal.last().cloned(),
            reconciled: None,
        });
    }
    let EditProgress::Outcome {
        outcome,
        reconciled: Some(reconciled),
    } = dispatch_original(
        journal,
        |operation| Ok(link.request(operation)?.wait()?),
        || newer(link, seen, controls),
        |journal, result, reconciled| {
            // Present committed membership before acknowledgement. This replaces provisional
            // presentation without displaying both identities or waiting through a reconnect.
            state.publish(|snapshot| {
                if let Some((_, revision)) = reconciled {
                    snapshot.inventory = Some(revision.inventory.clone());
                }
                snapshot.outcome = Some(result.clone());
                snapshot.unseen_from(journal);
            });
            link.acknowledge(result.sequence).map_err(EditError::from)
        },
    )?
    else {
        return Err(CoreError::Protocol);
    };
    Ok(FinishedOperation {
        outcome: Some(*outcome),
        reconciled,
    })
}

fn run(
    core: impl EditCore,
    controls: Arc<PaneControls>,
    state: Arc<PublishedSnapshot>,
    events: mpsc::Receiver<Event>,
    wakes: Arc<Wakes>,
    alive: Arc<AtomicBool>,
) {
    core.subscribe(Arc::downgrade(&wakes) as Weak<dyn LinkSink>);
    let released: Arc<dyn Fn() + Send + Sync> = Arc::new({
        let wakes = Arc::clone(&wakes);
        move || wakes.send(Event::Released)
    });
    let mut watched = false;
    let mut active: Option<(u64, Mutation)> = None;
    while alive.load(Ordering::Acquire) {
        let result = (|| {
            // Events before this attempt are stale; the link and its newest revision are read
            // below. Clearing the hint lets the next event wake the loop again.
            wakes.link.store(false, Ordering::Release);
            // Validate the transport before opening this client's retained writers.
            let link = core.link(&|| !alive.load(Ordering::Acquire))?;
            let shared_tab_order = link.work().is_some_and(|work| {
                work >= spaceterm_core::protocol::capability::Capability::ReorderTab
                    .since()
                    .1
            });
            let attachments = core.attachments()?;
            if !watched {
                attachments.watch(Arc::downgrade(&released));
                watched = true;
            }
            let mut journal = core.journal()?;
            // Authoritative reconciliation always precedes a retry of a previously submitted
            // edit. A shared link may have been admitted while the last edit was settling on
            // another connection. Core queues the inventory we need before it answers Resolve.
            // A pending original's mutation reply provides the same ordering on this link.
            let pending = journal.pending();
            let mut reconciled = pending.is_some() || reconcile_retired(&link, journal.last())?;
            let (mut seen, initial) = link.next_inventory(0)?;
            controls.retain(&initial.inventory);
            let mut sequence = initial.next_sequence;
            if pending.is_some() {
                acknowledge_prior_outcome(&link, journal.last(), pending, sequence)?;
            }
            // Presentations reported while no journal was open are recorded before readers see
            // the journal's unseen outcomes.
            let presenting = state
                .value
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .presenting
                .clone();
            for sequence in presenting {
                journal.presented(sequence)?;
                state.publish(|s| s.presenting.retain(|presenting| *presenting != sequence));
            }
            let forgotten_presented = state
                .value
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .forgotten_presented;
            journal.forgotten_presented(forgotten_presented)?;
            state.publish(|s| {
                s.inventory = Some(initial.inventory.clone());
                s.shared_tab_order = shared_tab_order;
                s.pending = journal.pending().is_some();
                s.pending_operation = journal.pending().map(|p| p.mutation.clone());
                if let Some((sequence, mutation)) = active.as_ref()
                    && !journal
                        .pending()
                        .is_some_and(|p| p.sequence == *sequence && p.mutation == *mutation)
                    && !journal
                        .last()
                        .is_some_and(|p| p.sequence == *sequence && p.mutation == *mutation)
                {
                    s.rejected = Some(mutation.clone());
                    active = None;
                }
            });
            let finished = finish(&link, &mut journal, &controls, &state, seen)?;
            attachments.release_pending(&link)?;
            state.publish(|s| {
                if let Some((count, revision)) = finished.reconciled {
                    s.inventory = Some(revision.inventory.clone());
                    sequence = revision.next_sequence;
                    seen = count;
                }
                s.connected = true;
                s.error = None;
                s.outcome = finished.outcome;
                s.unseen_from(&journal);
                s.pending = false;
                s.pending_operation = None;
                active = None;
            });
            loop {
                match events.recv() {
                    Ok(Event::Edit) => {
                        let Some(mutation) = state
                            .value
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .claim_queued_edit()
                        else {
                            continue;
                        };
                        if !shared_tab_order
                            && mutation.required_capability()
                                == Some(
                                    spaceterm_core::protocol::capability::Capability::ReorderTab,
                                )
                        {
                            reject(&state, mutation);
                            continue;
                        }
                        if !reconciled {
                            match reconcile_retired(&link, journal.last()) {
                                Ok(true) => {
                                    reconciled = true;
                                    if let Some((count, revision)) = newer(&link, seen, &controls) {
                                        seen = count;
                                        sequence = revision.next_sequence;
                                        state.publish(|s| {
                                            s.inventory = Some(revision.inventory.clone())
                                        });
                                    }
                                }
                                result => {
                                    // The original never reached the journal. Let the person
                                    // retry it while the shared link keeps showing Workspaces.
                                    reject(&state, mutation);
                                    result?;
                                    continue;
                                }
                            }
                        }
                        active = Some((sequence, mutation.clone()));
                        journal.submit(sequence, mutation)?;
                        let finished = finish(&link, &mut journal, &controls, &state, seen)?;
                        state.publish(|s| {
                            if let Some((count, revision)) = finished.reconciled {
                                s.inventory = Some(revision.inventory.clone());
                                sequence = revision.next_sequence;
                                seen = count;
                            }
                            s.outcome = finished.outcome;
                            s.pending = false;
                            s.pending_operation = None;
                            active = None;
                        });
                    }
                    Ok(Event::Link) => {
                        wakes.link.store(false, Ordering::Release);
                        if let Health::Closed(error) = link.health() {
                            return Err(error.into());
                        }
                        if let Some((count, revision)) = newer(&link, seen, &controls) {
                            seen = count;
                            sequence = revision.next_sequence;
                            state.publish(|s| s.inventory = Some(revision.inventory.clone()));
                        }
                    }
                    Ok(Event::Released) => attachments.release_pending(&link)?,
                    Ok(Event::Retry) => {}
                    Ok(Event::Presented(sequence)) => {
                        journal.presented(sequence)?;
                        state.publish(|s| {
                            s.presenting.retain(|presenting| *presenting != sequence);
                        });
                    }
                    Ok(Event::ForgottenPresented(total)) => journal.forgotten_presented(total)?,
                    Ok(Event::Stop) | Err(_) => return Ok(()),
                }
            }
        })();
        let Err(error) = result else {
            return;
        };
        state.publish(|s| s.disconnect(error));
        let deadline = std::time::Instant::now() + RECONNECT_DELAY;
        while let Some(wait) = deadline.checked_duration_since(std::time::Instant::now()) {
            match events.recv_timeout(wait) {
                Ok(Event::Edit | Event::Released) => {}
                Ok(Event::Link) => wakes.link.store(false, Ordering::Release),
                // The journal needs no connection. A presentation it cannot record yet is
                // recorded on the next connection.
                Ok(Event::Presented(sequence)) => {
                    if core
                        .journal()
                        .and_then(|mut journal| journal.presented(sequence))
                        .is_ok()
                    {
                        state.publish(|s| {
                            s.presenting.retain(|presenting| *presenting != sequence);
                        });
                    }
                }
                Ok(Event::ForgottenPresented(total)) => {
                    let _ = core
                        .journal()
                        .and_then(|mut journal| journal.forgotten_presented(total));
                }
                Ok(Event::Retry) => break,
                Ok(Event::Stop) | Err(mpsc::RecvTimeoutError::Disconnected) => return,
                Err(mpsc::RecvTimeoutError::Timeout) => break,
            }
        }
    }
}

fn reject(state: &PublishedSnapshot, mutation: Mutation) {
    state.publish(|snapshot| {
        snapshot.rejected = Some(mutation);
        snapshot.pending = false;
        snapshot.pending_operation = None;
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use spaceterm_client::workspace::ClientOperation;

    #[test]
    fn a_paired_inventory_follower_leaves_reachability_probes_to_its_route_owner() {
        use spaceterm_core::direct::{DirectConnection, DirectConnector, DirectError};
        use std::sync::atomic::AtomicUsize;
        struct Route(AtomicUsize);
        impl DirectConnector for Route {
            fn connect(&self) -> Result<DirectConnection, DirectError> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Err(DirectError::Transport)
            }
        }
        let route = Arc::new(Route(AtomicUsize::new(0)));
        let core = crate::terminal::core_session::push_tests::paired_connection(route.clone());
        assert_eq!(
            EditCore::link(&core, &|| false).err(),
            Some(CoreError::Direct(DirectError::Transport))
        );
        assert_eq!(
            route.0.load(Ordering::SeqCst),
            0,
            "an inventory follower dialed outside the owner's backoff"
        );
    }

    #[test]
    fn each_subscriber_wakes_after_a_coalesced_publication_without_holding_state() {
        let (commands, _receiver) = mpsc::channel();
        let state = Arc::new(PublishedSnapshot::new(WorkspaceSnapshot {
            inventory: None,
            connected: true,
            shared_tab_order: false,
            pending: false,
            pending_operation: None,
            edit_queued: false,
            rejected: None,
            outcome: None,
            unseen: Vec::new(),
            presenting: Vec::new(),
            forgotten: 0,
            forgotten_presented: 0,
            error: None,
            failed_attempts: 0,
        }));
        let client = WorkspaceClient {
            snapshot: Arc::clone(&state),
            commands,
            alive: Arc::new(AtomicBool::new(true)),
        };
        let first = client.subscribe();
        let second = client.subscribe();
        first.try_recv().unwrap();
        second.try_recv().unwrap();
        state.publish(|snapshot| snapshot.connected = false);
        state.publish(|snapshot| snapshot.error = Some(CoreError::NotRunning));
        for subscriber in [&first, &second] {
            subscriber
                .try_recv()
                .expect("a producer publication must wake every subscriber");
            assert!(subscriber.try_recv().is_err(), "pending hints coalesce");
            let snapshot = client.snapshot();
            assert!(!snapshot.connected);
            assert_eq!(snapshot.error, Some(CoreError::NotRunning));
        }
        drop(second);
        state.publish(|snapshot| snapshot.connected = true);
        first.try_recv().unwrap();
        assert_eq!(state.subscribers.lock().unwrap().len(), 1);
    }

    #[test]
    fn disconnect_and_replacement_refuse_an_unclaimed_edit() {
        for replacement in [false, true] {
            let (commands, receiver) = mpsc::channel();
            let state = Arc::new(PublishedSnapshot::new(WorkspaceSnapshot {
                inventory: None,
                connected: true,
                shared_tab_order: false,
                pending: false,
                pending_operation: None,
                edit_queued: false,
                rejected: None,
                outcome: None,
                unseen: Vec::new(),
                presenting: Vec::new(),
                forgotten: 0,
                forgotten_presented: 0,
                error: None,
                failed_attempts: 0,
            }));
            let client = WorkspaceClient {
                snapshot: state.clone(),
                commands,
                alive: Arc::new(AtomicBool::new(true)),
            };
            let operation = Mutation::Worktree(spaceterm_core::worktree::Operation::SetLocation {
                version: 0,
                template: "~/.worktrees/{repository}/{branch}".into(),
            });
            let changes = client.subscribe();
            changes.try_recv().unwrap();
            assert!(client.submit(operation.clone()));
            changes
                .try_recv()
                .expect("submission publishes its pending state");
            assert!(client.snapshot().pending);
            let retired = if replacement {
                client.snapshot_for_replacement()
            } else {
                state.publish(|snapshot| snapshot.disconnect(CoreError::NotRunning));
                client.snapshot()
            };
            changes
                .try_recv()
                .expect("withdrawing the edit publishes its rejection");
            assert_eq!(retired.connected, replacement);
            assert_eq!(retired.rejected, Some(operation));
            assert!(!retired.pending);
            assert!(retired.pending_operation.is_none());
            assert!(matches!(receiver.try_recv(), Ok(Event::Edit)));
            assert!(
                state
                    .publish(|snapshot| snapshot.claim_queued_edit())
                    .is_none()
            );
        }
    }

    /// An in-process server: the real Workspace host behind real connections, over
    /// in-memory carriers instead of admitted sockets.
    mod served {
        use super::*;
        use spaceterm_core::connection::{
            Wake,
            admitted::AdmittedConnection,
            io::{Waker, serve, spawn_link},
            loopback::Loopback,
            outbox::Outbox,
            service::{Peer, SharedPaneService},
            sync::SyncWorker,
        };
        use std::time::Instant;

        #[derive(Default)]
        pub(super) struct Record {
            pub pending: Option<ClientOperation>,
            pub last: Option<RetainedOutcome>,
            pub unseen: Vec<RetainedOutcome>,
        }

        /// A journal that keeps its record in memory, shared with the test.
        pub(super) struct MemoryJournal {
            record: Record,
            binding: Arc<Mutex<Record>>,
        }

        impl PresentationJournal for MemoryJournal {
            fn last(&self) -> Option<&RetainedOutcome> {
                self.record.last.as_ref()
            }
            fn unseen(&self) -> &[RetainedOutcome] {
                &self.record.unseen
            }
            fn forgotten(&self) -> (u64, u64) {
                (0, 0)
            }
            fn forgotten_presented(&mut self, _: u64) -> Result<(), CoreError> {
                Ok(())
            }
            fn presented(&mut self, sequence: u64) -> Result<(), CoreError> {
                self.record
                    .unseen
                    .retain(|unseen| unseen.sequence != sequence);
                self.binding
                    .lock()
                    .unwrap()
                    .unseen
                    .retain(|unseen| unseen.sequence != sequence);
                Ok(())
            }
        }

        impl EditJournal for MemoryJournal {
            fn verify_storage(&self) -> Result<(), CoreError> {
                Ok(())
            }
            fn pending(&self) -> Option<&ClientOperation> {
                self.record.pending.as_ref()
            }
            fn settled(&mut self, sequence: u64) -> Result<(), CoreError> {
                if self
                    .record
                    .last
                    .as_ref()
                    .is_some_and(|last| last.sequence == sequence)
                {
                    self.record.last = None;
                    self.binding.lock().unwrap().last = None;
                }
                self.presented(sequence)
            }
            fn submit(&mut self, sequence: u64, mutation: Mutation) -> Result<(), CoreError> {
                let operation = ClientOperation { sequence, mutation };
                self.record.pending = Some(operation.clone());
                self.binding.lock().unwrap().pending = Some(operation);
                Ok(())
            }
            fn retire(&mut self, result: RetainedOutcome) -> Result<(), CoreError> {
                self.record.pending = None;
                self.record.last = Some(result.clone());
                if result.outcome.needs_presentation() {
                    self.record.unseen.push(result.clone());
                }
                let mut binding = self.binding.lock().unwrap();
                binding.pending = None;
                binding.unseen.clone_from(&self.record.unseen);
                binding.last = Some(result);
                Ok(())
            }
        }

        type Connection = (Arc<AtomicBool>, Arc<dyn Wake>);

        pub(super) struct Core {
            service: SharedPaneService,
            sync: SyncWorker,
            pub client: [u8; 32],
            binding: Arc<Mutex<Option<(CoreLink, Connection)>>>,
            subscribers: Arc<Mutex<Vec<Weak<dyn LinkSink>>>>,
            pub journal: Arc<Mutex<Record>>,
        }

        impl Core {
            pub fn new(client: [u8; 32]) -> Self {
                let (sync, _) = SyncWorker::spawn().unwrap();
                let host =
                    crate::runtime::WorkspaceHost::local(sync.clone(), Arc::default()).unwrap();
                Self {
                    service: Arc::new(Mutex::new(Box::new(crate::runtime::Served::new(host)))),
                    sync,
                    client,
                    binding: Arc::default(),
                    subscribers: Arc::default(),
                    journal: Arc::default(),
                }
            }

            pub fn handle(&self) -> Self {
                Self {
                    service: Arc::clone(&self.service),
                    sync: self.sync.clone(),
                    client: self.client,
                    binding: Arc::clone(&self.binding),
                    subscribers: Arc::clone(&self.subscribers),
                    journal: Arc::clone(&self.journal),
                }
            }

            pub fn adopt(&self, link: CoreLink) {
                *self.binding.lock().unwrap() = Some((link, (Arc::default(), Arc::new(|| {}))));
            }

            /// A new admitted connection for `client`.
            pub fn connect(
                &self,
                client: [u8; 32],
                events: Arc<dyn LinkSink>,
            ) -> (CoreLink, Connection) {
                let (near, far) = Loopback::pair(1 << 20).unwrap();
                let (waker, wake) = Waker::new().unwrap();
                let outbox =
                    Outbox::new(Arc::clone(&wake), spaceterm_core::protocol::version::WORK);
                let mut connection = [0; 32];
                getrandom::fill(&mut connection).unwrap();
                let peer = Peer {
                    client,
                    connection,
                    pairing: None,
                };
                self.service
                    .lock()
                    .unwrap()
                    .admitted(&peer, "Test".into(), outbox.clone());
                let connection =
                    AdmittedConnection::new(peer, outbox, self.sync.clone(), None, Instant::now());
                let stopping = Arc::new(AtomicBool::new(false));
                let service = Arc::clone(&self.service);
                let stop = Arc::clone(&stopping);
                std::thread::spawn(move || {
                    serve(Box::new(far), connection, &waker, &service, &stop);
                });
                (
                    spawn_link(Box::new(near), events).unwrap(),
                    (stopping, wake),
                )
            }

            /// Ends the shared link from the server's side.
            pub fn end(&self) {
                if let Some((_, (stopping, wake))) = self.binding.lock().unwrap().take() {
                    stopping.store(true, Ordering::Release);
                    wake.wake();
                }
            }
        }

        impl EditCore for Core {
            type Journal = MemoryJournal;
            fn link(&self, _: &dyn Fn() -> bool) -> Result<CoreLink, CoreError> {
                let mut binding = self.binding.lock().unwrap();
                if let Some((link, _)) = binding.as_ref()
                    && link.health() == Health::Live
                {
                    return Ok(link.clone());
                }
                let subscribers = Arc::clone(&self.subscribers);
                let fanout = Arc::new(move |event: LinkEvent| {
                    let sinks: Vec<_> = subscribers
                        .lock()
                        .unwrap()
                        .iter()
                        .filter_map(Weak::upgrade)
                        .collect();
                    for sink in sinks {
                        sink.deliver(match &event {
                            LinkEvent::Inventory(revision) => {
                                LinkEvent::Inventory(Arc::clone(revision))
                            }
                            LinkEvent::Health(health) => LinkEvent::Health(*health),
                            LinkEvent::UpdateFacts(facts) => {
                                LinkEvent::UpdateFacts(Arc::clone(facts))
                            }
                        });
                    }
                });
                let (link, connection) = self.connect(self.client, fanout);
                *binding = Some((link.clone(), connection));
                Ok(link)
            }
            fn attachments(&self) -> Result<Attachments, CoreError> {
                Ok(Attachments::memory())
            }
            fn journal(&self) -> Result<MemoryJournal, CoreError> {
                let binding = self.journal.lock().unwrap();
                Ok(MemoryJournal {
                    record: Record {
                        pending: binding.pending.clone(),
                        last: binding.last.clone(),
                        unseen: binding.unseen.clone(),
                    },
                    binding: Arc::clone(&self.journal),
                })
            }
            fn subscribe(&self, sink: Weak<dyn LinkSink>) {
                self.subscribers.lock().unwrap().push(sink);
            }
        }
    }

    fn eventually(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(std::time::Instant::now() < deadline, "{what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn create(link: &CoreLink, name: &str) -> RetainedOutcome {
        let (_, revision) = link.next_inventory(0).unwrap();
        match link
            .request(Operation::Mutate {
                sequence: revision.next_sequence,
                mutation: Mutation::CreateWorkspace {
                    name: name.into(),
                    directory: None,
                    control: spaceterm_core::hierarchy::CreateControl::Creator,
                },
            })
            .unwrap()
            .wait()
        {
            Ok(ReplyBody::Outcome(outcome)) => outcome,
            _ => panic!("creation unavailable"),
        }
    }

    /// Submits `mutation` through `edits` and waits for its answer.
    fn edit(edits: &WorkspaceClient, mutation: Mutation) -> RetainedOutcome {
        eventually("the client accepts the edit", || {
            edits.submit(mutation.clone())
        });
        let mut answer = None;
        eventually("the edit is answered", || {
            let snapshot = edits.snapshot();
            answer = snapshot
                .outcome
                .filter(|outcome| !snapshot.pending && outcome.mutation == mutation);
            answer.is_some()
        });
        answer.expect("answered")
    }

    /// A rename the server refused waits for draft review while later edits retire. The process
    /// ends before anything presents it, so the next one presents both refusals, and a
    /// presented one never returns.
    #[test]
    fn unseen_outcomes_should_survive_later_edits_and_a_relaunch_until_presented() {
        let client = [7; 32];
        let core = served::Core::new(client);
        let ignore: Arc<dyn LinkSink> = Arc::new(|_: LinkEvent| {});
        let edits = WorkspaceClient::start(core.handle(), Arc::default());
        eventually("the client connects", || edits.snapshot().connected);
        let created = edit(
            &edits,
            Mutation::CreateWorkspace {
                name: "Kept".into(),
                directory: None,
                control: spaceterm_core::hierarchy::CreateControl::Creator,
            },
        );
        let spaceterm_core::hierarchy::Outcome::Accepted { target } = created.outcome else {
            panic!("the Workspace is created");
        };
        let rename = |name: &str| Mutation::RenameWorkspace {
            workspace: target,
            version: 0,
            name: name.into(),
        };
        let (other, _) = core.connect([8; 32], Arc::clone(&ignore));
        let (_, revision) = other.next_inventory(0).unwrap();
        other
            .request(Operation::Mutate {
                sequence: revision.next_sequence,
                mutation: rename("Theirs"),
            })
            .unwrap()
            .wait()
            .unwrap();
        let conflict = edit(&edits, rename("Mine"));
        let missing = edit(
            &edits,
            Mutation::CreateTab {
                workspace: [9; 32],
                source: None,
                control: spaceterm_core::hierarchy::CreateControl::Creator,
            },
        );
        let published = edits.snapshot().unseen;
        drop(edits);

        let relaunched = WorkspaceClient::start(core.handle(), Arc::default());
        eventually("the relaunched client connects", || {
            relaunched.snapshot().connected
        });
        let recovered = relaunched.snapshot().unseen;
        relaunched.presented(conflict.sequence);
        eventually("the presentation is recorded", || {
            core.journal.lock().unwrap().unseen.len() == 1
        });
        drop(relaunched);
        let later = WorkspaceClient::start(core.handle(), Arc::default());
        eventually("the later client connects", || later.snapshot().connected);

        assert_eq!(
            conflict.outcome,
            spaceterm_core::hierarchy::Outcome::Conflict
        );
        assert_eq!(missing.outcome, spaceterm_core::hierarchy::Outcome::Missing);
        assert_eq!(published, vec![conflict.clone(), missing.clone()]);
        assert_eq!(recovered, vec![conflict, missing.clone()]);
        assert_eq!(later.snapshot().unseen, vec![missing]);
    }

    #[test]
    fn the_edit_loop_repeats_its_acknowledgement_and_keeps_receiving_inventory_after_reconnecting()
    {
        let client = [7; 32];
        let core = served::Core::new(client);
        let ignore: Arc<dyn LinkSink> = Arc::new(|_: LinkEvent| {});
        // An earlier run retired this outcome, but its acknowledgement never arrived.
        let (setup, _) = core.connect(client, Arc::clone(&ignore));
        let lost = create(&setup, "Kept");
        drop(setup);
        core.journal.lock().unwrap().last = Some(lost.clone());

        let edits = WorkspaceClient::start(core.handle(), Arc::default());
        let workspaces = |edits: &WorkspaceClient| {
            edits
                .snapshot()
                .inventory
                .map_or(0, |inventory| inventory.workspaces.len())
        };
        eventually("the client connects", || {
            edits.snapshot().connected && workspaces(&edits) == 1
        });
        let (probe, _) = core.connect(client, Arc::clone(&ignore));
        eventually("the repeated acknowledgement retires the outcome", || {
            matches!(
                probe
                    .request(Operation::Resolve {
                        sequence: lost.sequence
                    })
                    .unwrap()
                    .wait(),
                Err(spaceterm_core::connection::link::RequestError::Refused(
                    spaceterm_core::pane::Refusal::Missing
                ))
            )
        });

        core.end();
        eventually("the client sees the link end", || {
            !edits.snapshot().connected
        });
        // A Pane reconnects the shared link while the edit loop waits to reconnect, so its
        // admission revision arrives during that wait.
        core.link(&|| false).unwrap();
        eventually("the client reconnects", || edits.snapshot().connected);
        let (other, _) = core.connect([8; 32], Arc::clone(&ignore));
        create(&other, "Another client's");
        eventually(
            "another client's edit reaches the reconnected client",
            || workspaces(&edits) == 2,
        );
    }

    #[test]
    fn a_reconnected_desktop_shows_inventory_while_core_refuses_reconciliation() {
        use spaceterm_core::protocol::{ClientMessage, CoreMessage, RawFrame, Reply, frame};
        use std::time::Instant;

        let core = served::Core::new([7; 32]);
        let creation = |name: &str| Mutation::CreateWorkspace {
            name: name.into(),
            directory: None,
            control: spaceterm_core::hierarchy::CreateControl::Creator,
        };
        let retired = RetainedOutcome {
            sequence: 1,
            mutation: creation("Retired"),
            outcome: spaceterm_core::hierarchy::Outcome::Accepted { target: [7; 32] },
        };
        core.journal.lock().unwrap().last = Some(retired.clone());
        let link = CoreLink::new(Arc::new(|_| {}), Arc::new(|| {}), Instant::now());
        core.adopt(link.clone());
        let receive = |message| {
            for bytes in frame::encode_core(&message).unwrap().frames {
                link.receive(RawFrame::parse(&bytes).unwrap(), Instant::now())
                    .unwrap();
            }
        };
        let offer = |next_sequence| {
            receive(CoreMessage::Inventory(Box::new(InventoryRevision {
                inventory: spaceterm_core::hierarchy::State::empty().inventory,
                next_sequence,
            })))
        };
        let mut assembler = frame::Assembler::default();
        let mut next_request = || {
            let mut request = None;
            eventually("the desktop sends a request", || {
                while let Some((bytes, _)) = link.next_frame() {
                    if let Some(ClientMessage::Request(value)) =
                        assembler.client(RawFrame::parse(&bytes).unwrap()).unwrap()
                    {
                        request = Some(value);
                        return true;
                    }
                }
                false
            });
            request.unwrap()
        };

        offer(7);
        let edits = WorkspaceClient::start(core.handle(), Arc::default());
        let reconcile = next_request();
        assert!(matches!(
            reconcile.operation,
            Operation::Resolve { sequence: 1 }
        ));
        receive(CoreMessage::Reply(Box::new(Reply {
            id: reconcile.id,
            result: Err(Refusal::StorageUnavailable),
        })));
        eventually(
            "a Core refusal leaves the Workspace Inventory visible",
            || {
                let snapshot = edits.snapshot();
                snapshot.connected && snapshot.inventory.is_some()
            },
        );
        assert_eq!(edits.snapshot().failed_attempts, 0);
        assert!(link.next_frame().is_none());

        let blocked = creation("Blocked");
        assert!(edits.submit(blocked.clone()));
        let reconcile = next_request();
        assert!(matches!(
            reconcile.operation,
            Operation::Resolve { sequence: 1 }
        ));
        receive(CoreMessage::Reply(Box::new(Reply {
            id: reconcile.id,
            result: Err(Refusal::StorageUnavailable),
        })));
        eventually("the edit is refused without losing the connection", || {
            let snapshot = edits.snapshot();
            snapshot.connected && snapshot.rejected.as_ref() == Some(&blocked)
        });
        assert!(core.journal.lock().unwrap().pending.is_none());

        assert!(edits.submit(creation("Next")));
        let reconcile = next_request();
        assert!(matches!(
            reconcile.operation,
            Operation::Resolve { sequence: 1 }
        ));
        offer(2);
        receive(CoreMessage::Reply(Box::new(Reply {
            id: reconcile.id,
            result: Ok(ReplyBody::Outcome(retired)),
        })));
        let next = next_request();
        assert!(matches!(
            next.operation,
            Operation::Mutate { sequence: 2, .. }
        ));
        assert_eq!(
            core.journal
                .lock()
                .unwrap()
                .pending
                .as_ref()
                .unwrap()
                .sequence,
            2
        );
        link.close();
    }
}
