//! Server Workspaces inside the main Workspace Window.
//!
//! A SpaceTerm Server owns these Workspaces, their Tabs, their Panes, and the Terminal Sessions
//! the Panes present. Normal launch presents the account server's Workspaces this client has
//! attached beside any Remote Workspaces the window owns. Another client's Workspace joins as
//! membership and never changes the Active Workspace.
//!
//! Every shared change goes to the server as one [`Mutation`]. Connected interactions project
//! their presentation immediately over authoritative membership. Provisional identities open no
//! Terminal Session and grant no input authority. A refusal recomputes the affected presentation
//! without replacing later intent. A Core restart retains bounded intent until reconnecting;
//! an ordinary offline client queues no new shared work.
//!
//! Closing a Pane or Tab, and Kill Workspace, end Terminal Sessions for every client. Each
//! one asks the server to end exactly the Panes and Sessions a person reviewed, so a confirmation
//! that another client's change made stale ends nothing.
//!
//! The server reads Repository Status and Worktree inventory for every directory its Workspaces
//! show, so inactive Workspaces stay current too. This client adds its own Git Settings and Pull
//! Requests from its own GitHub CLI, and never reads git for a Workspace itself.
//!
pub(crate) use core_workspaces::ArrangementUnavailable;
pub(crate) use core_workspaces::{CloseConsent, CloseKeyboard};
pub(crate) use core_workspaces::{
    DirectMachine, DrawnAnswer, EditReservation, OutcomeNotice, OutcomeOwner, OutcomeTicket,
    ReservationInterrupted, WorkspaceAcceptance, WorkspaceAttachmentFailure,
    WorkspaceCloseApproval, WorkspaceCloseIntent, WorkspaceCloseReview, WorkspaceCloseState,
    WorkspaceCloseUnavailable, WorkspaceConflict, WorkspaceEditNotifications, WorkspaceEditSource,
    WorkspaceEditability, WorkspaceEdits, WorkspaceFacts, WorkspaceHost, WorkspacePaneOpener,
    WorkspacePaneSessions, WorkspacePaneSubscription, WorkspacePanes, WorkspacePlan,
    WorkspaceRefusal, WorkspaceRefusalReason, WorkspaceRemoval, WorkspaceRowStatus,
    WorkspaceSubmission, WorkspaceTabs, Workspaces, close_changed_title, presenting_window,
};
#[cfg(test)]
pub(crate) use core_workspaces::{WorkspaceOwner, testing};

#[path = "workspaces/repositories.rs"]
mod repositories;
pub(crate) use repositories::{
    CoreRepositories, LocalPresentation, pane_directory, workspace_directory,
};

#[cfg(test)]
#[path = "workspaces/tests.rs"]
pub(crate) mod tests;

#[path = "workspaces/pending.rs"]
mod pending;

#[path = "workspaces/direct_route.rs"]
mod direct_route;
pub(crate) use direct_route::{
    DirectRoutePanes, PresentationRecord, PresentationRetries, UnavailableEdits,
};

mod core_workspaces {
    use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
    use std::path::{Path, PathBuf};
    use std::rc::Rc;
    use std::sync::Arc;

    use gpui::{App, SharedString};
    use spaceterm_core::hierarchy::{
        Axis, CloseConfirmation as CoreCloseConfirmation, CloseTarget as MachineCloseTarget,
        ConfirmedControl, Id, Inventory, Mutation, Outcome, RetainedOutcome,
        Workspace as CoreWorkspace,
    };

    use spaceterm_core::client_view::RetainedInventory;
    use spaceterm_core::workspace_order::OwnerId;

    use crate::close_confirmation::CloseTarget;
    use crate::domain::{PaneId, TabId, WorkspaceId};
    use crate::machine_connection::MachineConnection;
    use crate::terminal::WorkspaceTerminalSessionFactory;
    use crate::terminal::core_session::restart::{CoreRestart, RECONNECT_LIMIT};
    use crate::terminal::core_session::{CoreSessionFactory, PaneControls};
    use crate::terminal::workspace_client::{WorkspaceClient, WorkspaceSnapshot};
    use crate::ui::core_pane::{CorePaneView, MachinePaneConnection};
    use crate::ui::pane_lifecycle::PaneConstruction;

    /// The one Workspace Window presenting this device's Workspaces.
    ///
    /// One device holds one durable edit journal and one claim on each Pane, so a second window
    /// cannot present the same server: it would stay offline behind the journal lock and fence
    /// every Pane the first window holds. Another window activates this one instead.
    pub(crate) struct WorkspaceHost(pub(crate) gpui::WindowHandle<crate::ui::WorkspaceManager>);

    impl gpui::Global for WorkspaceHost {}

    /// The live window presenting Workspaces. Membership decides this, not a view read:
    /// the root view is leased while an action dispatches inside the window.
    fn host(cx: &App) -> Option<gpui::WindowHandle<crate::ui::WorkspaceManager>> {
        let handle = cx.try_global::<WorkspaceHost>()?.0;
        cx.windows()
            .iter()
            .any(|window| window.window_id() == handle.window_id())
            .then_some(handle)
    }

    /// The other live Workspace Window already presenting this device's Workspaces.
    pub(crate) fn presenting_window(
        cx: &App,
    ) -> Option<gpui::WindowHandle<crate::ui::WorkspaceManager>> {
        host(cx)
    }

    /// The server-side edits one desktop client submits, and the last answer it received.
    ///
    /// The implementation owns durable operation identity, reconciliation after a lost reply, and
    /// bounded acknowledgement. This transport accepts one operation at a time; WorkspaceEditSource
    /// orders the bounded connected interactions waiting for it.
    pub(crate) trait WorkspaceEdits {
        fn snapshot(&self) -> WorkspaceSnapshot;

        /// Stops an unclaimed submission and reports the outgoing transport's last disposition.
        fn snapshot_for_replacement(&self) -> WorkspaceSnapshot {
            self.snapshot()
        }

        /// Whether this client is connected, and whether an edit already waits for an answer.
        /// Rendering reads this for every control, so it copies no hierarchy.
        fn availability(&self) -> (bool, bool);

        fn shared_tab_order(&self) -> bool {
            self.snapshot().shared_tab_order
        }

        /// Dispatches one Original Operation, or refuses while offline or resolving another one.
        /// WorkspaceEditSource owns the connected interactions waiting to dispatch.
        fn submit(&self, mutation: Mutation) -> bool;

        /// A data-free hint now and after each change the snapshot publishes. The snapshot
        /// stays the authority.
        fn subscribe(&self) -> async_channel::Receiver<()>;

        /// Reconnects now, rather than after the reconnect delay, while the connection is down.
        fn retry(&self) {}

        /// Records that a surface presented the outcome of `sequence`. The snapshot no longer
        /// lists it as unseen, in this process or a later one.
        fn presented(&self, _sequence: u64) {}

        /// Records that a surface said the first `total` forgotten outcomes went unseen.
        fn forgotten_presented(&self, _total: u64) {}
    }

    impl WorkspaceEdits for WorkspaceClient {
        fn snapshot(&self) -> WorkspaceSnapshot {
            Self::snapshot(self)
        }

        fn snapshot_for_replacement(&self) -> WorkspaceSnapshot {
            Self::snapshot_for_replacement(self)
        }

        fn availability(&self) -> (bool, bool) {
            Self::availability(self)
        }

        fn shared_tab_order(&self) -> bool {
            Self::shared_tab_order(self)
        }

        fn submit(&self, mutation: Mutation) -> bool {
            Self::submit(self, mutation)
        }

        fn subscribe(&self) -> async_channel::Receiver<()> {
            Self::subscribe(self)
        }

        fn retry(&self) {
            Self::retry(self);
        }

        fn presented(&self, sequence: u64) {
            Self::presented(self, sequence);
        }

        fn forgotten_presented(&self, total: u64) {
            Self::forgotten_presented(self, total);
        }
    }

    /// Stands for the notice that the bound forgot some unseen outcomes, where a held or handed
    /// sequence is expected. The server never assigns this sequence.
    const FORGOTTEN: u64 = u64::MAX;

    /// An alert's lifecycle observer. When the person answers the alert, with any of its actions
    /// or Escape, `answered` runs. When it closes any other way, as with its window, `unanswered`
    /// runs instead. When the alert reports neither, both drop.
    fn when_answered(
        answered: impl FnOnce() + 'static,
        unanswered: impl FnOnce() + 'static,
    ) -> impl Fn(&spaceterm_ui::ModalLifecycleEvent, &mut App) + 'static {
        type Outcomes = Option<(Box<dyn FnOnce()>, Box<dyn FnOnce()>)>;
        let pending: Rc<std::cell::RefCell<Outcomes>> = Rc::new(std::cell::RefCell::new(Some((
            Box::new(answered),
            Box::new(unanswered),
        ))));
        move |event, _| {
            let spaceterm_ui::ModalLifecycleEvent::Closed(_, reason) = event else {
                return;
            };
            let taken = pending.borrow_mut().take();
            if let Some((answered, unanswered)) = taken {
                match reason {
                    spaceterm_ui::ModalCloseReason::Action
                    | spaceterm_ui::ModalCloseReason::Cancelled => answered(),
                    _ => unanswered(),
                }
            }
        }
    }

    /// Connected interaction intent is bounded and ordered here. The transport journals only
    /// the operation currently dispatched. A Core restart retains undispatched work until its
    /// reconnect deadline; other disconnections reject it.
    ///
    /// A paired route's transport changes as its connections come and go. Every clone follows
    /// the replacement, and the interactions already queued keep their order.
    #[derive(Clone)]
    pub(crate) struct WorkspaceEditSource {
        edits: Rc<std::cell::RefCell<Rc<dyn WorkspaceEdits>>>,
        machine: Rc<std::cell::RefCell<Option<MachineConnection>>>,
        restart_since: Rc<std::cell::Cell<Option<std::time::Instant>>>,
        /// The deadline of the last restart wait that wakes subscribers when it passes.
        restart_wake: Rc<std::cell::Cell<Option<std::time::Instant>>>,
        /// Counts transport replacements, so a subscription knows to follow the new one.
        generation: Rc<std::cell::Cell<u64>>,
        /// The inventory a paired route last confirmed, presented while its transport has none.
        stand_in: Rc<std::cell::RefCell<Option<Inventory>>>,
        /// Whether the last reading presented the stand-in. Shared edits wait for the server's
        /// own inventory, even on a connected transport.
        standing_in: Rc<std::cell::Cell<bool>>,
        pending: Rc<std::cell::RefCell<super::pending::PendingEdits>>,
        /// Whether an [`EditReservation`] holds this source for one Workspace Group edit, so no
        /// other edit goes to the server until it ends.
        reserved: Rc<std::cell::Cell<bool>>,
        subscribers: Rc<std::cell::RefCell<Vec<async_channel::Sender<()>>>>,
        /// Unseen outcomes a surface holds to present, so no other surface presents them too.
        held: Rc<std::cell::RefCell<BTreeSet<u64>>>,
        /// The latest presented outcomes, newest last, and the forgotten total a surface said
        /// went unseen. A replacement transport records them too.
        acknowledged: Rc<std::cell::RefCell<VecDeque<u64>>>,
        forgotten_acknowledged: Rc<std::cell::Cell<u64>>,
    }

    /// Holds one server's edits for a Workspace Group edit that changes several servers or
    /// several Workspaces. It is taken only while the connection is live, no restart is
    /// announced and no edit waits or runs, and while it lives no other edit is admitted, so
    /// each of the Group edit's own edits finds the server free. Dropping it frees the server.
    pub(crate) struct EditReservation {
        source: WorkspaceEditSource,
    }

    /// Why a held server stopped before the next edit of a Workspace Group edit could go.
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub(crate) enum ReservationInterrupted {
        Disconnected,
        Restarting,
    }

    impl EditReservation {
        /// Waits until the held server has finished the last edit sent under this reservation,
        /// so the next one finds it free. The transport publishes an answer before it clears
        /// the edit it answers, so the answer alone does not free the server. Stops when the
        /// connection drops or a restart begins first.
        pub(crate) async fn idle(&self) -> Result<(), ReservationInterrupted> {
            let source = &self.source;
            let updates = source.notifications();
            loop {
                let snapshot = source.snapshot();
                if source.restart_progress().is_some() {
                    return Err(ReservationInterrupted::Restarting);
                }
                if !snapshot.connected || source.standing_in.get() || source.restart_expired() {
                    return Err(ReservationInterrupted::Disconnected);
                }
                if !snapshot.pending && !source.has_pending() {
                    return Ok(());
                }
                if updates.recv().await.is_err() {
                    return Err(ReservationInterrupted::Disconnected);
                }
            }
        }
    }

    impl Drop for EditReservation {
        fn drop(&mut self) {
            self.source.reserved.set(false);
            self.source.hint();
        }
    }

    /// A surface that presents the answer to its own edit, as the New Worktree form presents
    /// its Create's. Until it presents that answer or drops this, no other surface presents it;
    /// dropping it unpresented leaves the answer to the Workspace Window.
    pub(crate) struct OutcomeOwner {
        source: WorkspaceEditSource,
        answer: Rc<std::cell::Cell<Option<u64>>>,
    }

    /// Where [`WorkspaceEditSource::submit_owned`] tells an [`OutcomeOwner`] its answer.
    pub(crate) struct OutcomeTicket(std::rc::Weak<std::cell::Cell<Option<u64>>>);

    impl OutcomeOwner {
        pub(crate) fn ticket(&self) -> OutcomeTicket {
            OutcomeTicket(Rc::downgrade(&self.answer))
        }

        /// The sequence of the owned answer, once it has arrived.
        pub(crate) fn sequence(&self) -> Option<u64> {
            self.answer.get()
        }

        /// Records that the person answered the surface showing the answer, so nothing presents
        /// it again.
        pub(crate) fn presented(&self) {
            if let Some(sequence) = self.answer.take() {
                self.source.presented(sequence);
            }
        }

        /// The observer of the owner's own alert, which records the answer once the person
        /// answers the alert. An alert closed any other way, or never admitted, leaves the
        /// answer to the Workspace Window.
        pub(crate) fn lifecycle(
            self,
        ) -> impl Fn(&spaceterm_ui::ModalLifecycleEvent, &mut App) + 'static + use<> {
            when_answered(move || self.presented(), || {})
        }
    }

    /// Whether the person's response answers what a surface shows. It does only once a render
    /// drew that very answer, which [`Self::drawn`] records by the answer's key.
    #[derive(Default)]
    pub(crate) struct DrawnAnswer(Option<u64>);

    impl DrawnAnswer {
        /// A render drew the answer `key` names.
        pub(crate) fn drawn(&mut self, key: Option<u64>) {
            self.0 = key;
        }

        /// The person responded while the surface held the answer `key` names. Returns whether
        /// a render had drawn that answer, so the response answers it.
        pub(crate) fn answers(&mut self, key: Option<u64>) -> bool {
            let drawn = self.0.take();
            key.is_some() && key == drawn
        }

        /// The surface gave its answer up, or holds a new one no render has drawn yet.
        pub(crate) fn forget(&mut self) {
            self.0 = None;
        }
    }

    impl Drop for OutcomeOwner {
        fn drop(&mut self) {
            if let Some(sequence) = self.answer.take() {
                self.source.release(sequence);
            }
        }
    }

    /// The unseen outcomes one alert presents. The person's answer to the alert records them as
    /// seen; an alert closed any other way leaves them for the next presentation.
    #[derive(Clone)]
    pub(crate) struct OutcomeNotice {
        source: WorkspaceEditSource,
        sequences: Rc<[u64]>,
        /// The forgotten total, for the notice that says how many outcomes went unseen.
        forgotten: Option<u64>,
        /// The reading's outcomes handed to alerts the person has not answered yet.
        handed: Rc<std::cell::RefCell<BTreeSet<u64>>>,
        /// Set once another alert presents these outcomes in this one's place, so this alert's
        /// close no longer records or releases them.
        handed_over: Rc<std::cell::Cell<bool>>,
    }

    impl OutcomeNotice {
        /// The alert's lifecycle observer.
        pub(crate) fn lifecycle(
            &self,
        ) -> impl Fn(&spaceterm_ui::ModalLifecycleEvent, &mut App) + 'static + use<> {
            let answered = self.clone();
            let unanswered = self.clone();
            when_answered(
                move || {
                    if !answered.handed_over.get() {
                        answered.acknowledge();
                    }
                },
                move || {
                    if !unanswered.handed_over.get() {
                        unanswered.release();
                    }
                },
            )
        }

        /// The same outcomes for the alert that replaces this one's. The person's answer to that
        /// alert records them as seen, and this alert's close, however it closes, does nothing.
        /// Call it before this alert closes.
        pub(crate) fn hand_over(&self) -> Self {
            self.handed_over.set(true);
            Self {
                handed_over: Rc::default(),
                ..self.clone()
            }
        }

        /// Records the outcomes as seen. Call it only for the person's answer.
        pub(crate) fn acknowledge(&self) {
            for sequence in self.sequences.iter() {
                self.handed.borrow_mut().remove(sequence);
                self.source.presented(*sequence);
            }
            if let Some(total) = self.forgotten {
                self.handed.borrow_mut().remove(&FORGOTTEN);
                self.source.forgotten_presented(total);
            }
        }

        /// Leaves the outcomes unseen for the next reading.
        pub(crate) fn release(&self) {
            let forgotten = self.forgotten.map(|_| FORGOTTEN);
            for sequence in self.sequences.iter().copied().chain(forgotten) {
                if self.handed.borrow_mut().remove(&sequence) {
                    self.source.release(sequence);
                }
            }
        }
    }

    pub(crate) struct WorkspaceEditNotifications {
        source: WorkspaceEditSource,
        local: async_channel::Receiver<()>,
        remote: std::cell::RefCell<(u64, async_channel::Receiver<()>)>,
    }

    impl WorkspaceEditNotifications {
        pub(crate) async fn recv(&self) -> Result<(), async_channel::RecvError> {
            loop {
                let (generation, remote) = {
                    let mut remote = self.remote.borrow_mut();
                    let current = self.source.generation.get();
                    if remote.0 != current {
                        *remote = (current, self.source.transport().subscribe());
                    }
                    (remote.0, remote.1.clone())
                };
                match futures_lite::future::race(self.local.recv(), remote.recv()).await {
                    // A replaced transport's hints end; the replacement's follow.
                    Err(_) if self.source.generation.get() != generation => {}
                    result => return result,
                }
            }
        }
    }

    impl WorkspaceEditSource {
        pub(crate) fn new(edits: Rc<dyn WorkspaceEdits>) -> Self {
            Self {
                edits: Rc::new(std::cell::RefCell::new(edits)),
                machine: Rc::default(),
                restart_since: Rc::default(),
                restart_wake: Rc::default(),
                generation: Rc::default(),
                stand_in: Rc::default(),
                standing_in: Rc::default(),
                pending: Rc::new(std::cell::RefCell::new(
                    super::pending::PendingEdits::default(),
                )),
                reserved: Rc::default(),
                subscribers: Rc::default(),
                held: Rc::default(),
                acknowledged: Rc::default(),
                forgotten_acknowledged: Rc::default(),
            }
        }

        /// Holds an unseen outcome for one surface to present. Returns false when another
        /// surface holds it already or presented it.
        fn hold(&self, sequence: u64) -> bool {
            (sequence == FORGOTTEN || !self.acknowledged.borrow().contains(&sequence))
                && self.held.borrow_mut().insert(sequence)
        }

        /// Records that a surface said the first `total` forgotten outcomes went unseen.
        fn forgotten_presented(&self, total: u64) {
            self.held.borrow_mut().remove(&FORGOTTEN);
            self.forgotten_acknowledged
                .set(self.forgotten_acknowledged.get().max(total));
            self.transport().forgotten_presented(total);
        }

        /// Gives up a held outcome unpresented, so a reader presents it.
        pub(crate) fn release(&self, sequence: u64) {
            if self.held.borrow_mut().remove(&sequence) {
                self.hint();
            }
        }

        /// Records that a surface presented the outcome of `sequence`.
        pub(crate) fn presented(&self, sequence: u64) {
            self.held.borrow_mut().remove(&sequence);
            {
                let mut acknowledged = self.acknowledged.borrow_mut();
                if !acknowledged.contains(&sequence) {
                    if acknowledged.len() >= spaceterm_core::hierarchy::UNSEEN_OUTCOMES {
                        acknowledged.pop_front();
                    }
                    acknowledged.push_back(sequence);
                }
            }
            self.transport().presented(sequence);
        }

        /// An owner for the answer to one edit, which [`Self::submit_owned`] asks for.
        pub(crate) fn owner(&self) -> OutcomeOwner {
            OutcomeOwner {
                source: self.clone(),
                answer: Rc::default(),
            }
        }

        /// Wakes now, after each change the transport publishes, and after each edit this source
        /// queues.
        pub(crate) fn notifications(&self) -> WorkspaceEditNotifications {
            let (sender, local) = async_channel::bounded(1);
            self.subscribers.borrow_mut().push(sender);
            WorkspaceEditNotifications {
                source: self.clone(),
                local,
                remote: std::cell::RefCell::new((
                    self.generation.get(),
                    self.transport().subscribe(),
                )),
            }
        }

        /// Asks the transport to reconnect now.
        pub(crate) fn retry(&self) {
            self.transport().retry();
        }

        /// The transport this source submits to now.
        pub(crate) fn transport(&self) -> Rc<dyn WorkspaceEdits> {
            Rc::clone(&self.edits.borrow())
        }

        /// Submits through `edits` from now on, as when a paired route connects or disconnects.
        /// An operation already dispatched resolves through the journal the new transport
        /// reads, and every follower hears of the change.
        pub(crate) fn replace_transport(&self, edits: Rc<dyn WorkspaceEdits>) {
            if self.has_pending() {
                let previous = self.transport();
                if !Rc::ptr_eq(&previous, &edits) {
                    self.follow_restart();
                    self.observe(&WorkspaceSnapshot {
                        connected: false,
                        ..previous.snapshot_for_replacement()
                    });
                }
            }
            self.generation.set(self.generation.get().wrapping_add(1));
            for sequence in self.acknowledged.borrow().iter() {
                edits.presented(*sequence);
            }
            if self.forgotten_acknowledged.get() != 0 {
                edits.forgotten_presented(self.forgotten_acknowledged.get());
            }
            *self.edits.borrow_mut() = edits;
            self.snapshot();
            self.hint();
        }

        /// Presents `inventory` whenever the transport has published none, as for a paired
        /// route that has not connected since launch or that the person disconnected.
        pub(crate) fn stand_in(&self, inventory: Option<Inventory>) {
            *self.stand_in.borrow_mut() = inventory;
            self.hint();
        }

        fn hint(&self) {
            self.subscribers.borrow_mut().retain(|sender| {
                !matches!(
                    sender.try_send(()),
                    Err(async_channel::TrySendError::Closed(()))
                )
            });
        }

        fn restart_progress(&self) -> Option<CoreRestart> {
            let progress = self
                .machine
                .borrow()
                .as_ref()
                .and_then(|core| core.update_facts())
                .and_then(|facts| CoreRestart::of(&facts));
            if progress.is_some() {
                let since = self
                    .restart_since
                    .get()
                    .unwrap_or_else(std::time::Instant::now);
                self.restart_since.set(Some(since));
                progress.filter(|_| since.elapsed() < RECONNECT_LIMIT)
            } else {
                self.restart_since.set(None);
                None
            }
        }

        /// Follows the Core restart for the intents waiting on it. A wait that begins wakes every
        /// subscriber at its deadline, so it expires without another publication.
        fn follow_restart(&self) -> Option<CoreRestart> {
            let restart = self.restart_progress();
            let deadline = self
                .pending
                .borrow_mut()
                .follow_restart(restart.is_some(), std::time::Instant::now());
            if let Some(deadline) = deadline
                && self.restart_wake.replace(Some(deadline)) != Some(deadline)
            {
                let subscribers = self.subscribers.borrow().clone();
                // Without the thread, the wait still expires at the next reading.
                let _ = std::thread::Builder::new()
                    .name("spaceterm-restart-wait".into())
                    .spawn(move || {
                        std::thread::sleep(
                            deadline.saturating_duration_since(std::time::Instant::now()),
                        );
                        for subscriber in subscribers {
                            let _ = subscriber.try_send(());
                        }
                    });
            }
            restart
        }

        fn restart_expired(&self) -> bool {
            self.restart_since
                .get()
                .is_some_and(|since| since.elapsed() >= RECONNECT_LIMIT)
        }

        fn editability(&self) -> WorkspaceEditability {
            self.editability_holding(false)
        }

        /// Whether an edit can be asked for now, for an asker that holds the source's
        /// [`EditReservation`] when `holding`. Every other asker waits while one is held.
        fn editability_holding(&self, holding: bool) -> WorkspaceEditability {
            let restart = self.restart_progress();
            if (!self.transport().availability().0
                || self.standing_in.get()
                || self.restart_expired())
                && restart.is_none()
            {
                WorkspaceEditability::Offline
            } else if self.pending.borrow().full() || (self.reserved.get() && !holding) {
                WorkspaceEditability::Pending
            } else {
                WorkspaceEditability::Available
            }
        }

        /// Why an edit that may not wait out a SpaceTerm Core restart can't go to the server
        /// now. Unlike [`Self::editability`], an announced restart blocks it, so it is sent over
        /// a live connection or not at all.
        fn live_blocker(&self) -> Option<&'static str> {
            self.live_blocker_holding(false)
        }

        fn live_blocker_holding(&self, holding: bool) -> Option<&'static str> {
            if self.restart_progress().is_some() {
                Some(RESTARTING_EXPLANATION)
            } else if !self.transport().availability().0
                || self.standing_in.get()
                || self.restart_expired()
            {
                Some(WorkspaceEditability::Offline.explanation())
            } else {
                let editability = self.editability_holding(holding);
                (!editability.available()).then(|| editability.explanation())
            }
        }

        /// Holds this source for one Workspace Group edit, or says why it can't be held now:
        /// the connection isn't live, a restart is announced, another reservation holds it, or
        /// an edit waits or runs.
        pub(crate) fn reserve(&self) -> Result<EditReservation, &'static str> {
            self.snapshot();
            if let Some(reason) = self.live_blocker() {
                return Err(reason);
            }
            if self.transport().availability().1 || self.has_pending() {
                return Err(WorkspaceEditability::Pending.explanation());
            }
            self.reserved.set(true);
            self.hint();
            Ok(EditReservation {
                source: self.clone(),
            })
        }

        /// Like [`Self::submit_owned`], for an edit that may not wait for its turn: it goes to
        /// the server now or is refused. It is refused unless `reservation` holds this source,
        /// the connection is live, no restart is announced, and no other edit waits or runs
        /// ahead of it. If its connection
        /// is lost before the server admits it, it is refused rather than kept for the reconnect,
        /// while one the server may have admitted still recovers under its original identity.
        fn submit_live(
            &self,
            mutation: Mutation,
            owner: OutcomeTicket,
            reservation: &EditReservation,
        ) -> Result<
            async_channel::Receiver<Result<RetainedOutcome, WorkspaceRefusalReason>>,
            &'static str,
        > {
            let busy = WorkspaceEditability::Pending.explanation();
            if !Rc::ptr_eq(&reservation.source.reserved, &self.reserved) {
                return Err(busy);
            }
            self.snapshot();
            if let Some(reason) = self.live_blocker_holding(true) {
                return Err(reason);
            }
            if !mutation.is_bounded() {
                return Err(WorkspaceRefusalReason::Value.explanation());
            }
            if self.transport().availability().1 {
                return Err(busy);
            }
            let (reply, receiver) = async_channel::bounded(1);
            self.pending
                .borrow_mut()
                .push_live(mutation, reply, owner.0)
                .map_err(|_| busy)?;
            self.dispatch();
            if self.pending.borrow_mut().withdraw_live() {
                return Err(busy);
            }
            self.subscribers.borrow_mut().retain(|sender| {
                !matches!(
                    sender.try_send(()),
                    Err(async_channel::TrySendError::Closed(()))
                )
            });
            Ok(receiver)
        }

        pub(crate) fn submit(&self, mutation: Mutation) -> WorkspaceSubmission {
            match self.enqueue(mutation, None, None, None) {
                Ok(()) => WorkspaceSubmission::Submitted,
                Err(reason) => WorkspaceSubmission::Refused(reason),
            }
        }

        fn enqueue(
            &self,
            mutation: Mutation,
            reply: Option<async_channel::Sender<Result<RetainedOutcome, WorkspaceRefusalReason>>>,
            owner: Option<std::rc::Weak<std::cell::Cell<Option<u64>>>>,
            close: Option<SubmittedClose>,
        ) -> Result<(), WorkspaceRefusalReason> {
            self.snapshot();
            let editability = self.editability();
            if !editability.available() {
                return Err(editability.into());
            }
            if !mutation.is_bounded() {
                return Err(WorkspaceRefusalReason::Value);
            }
            self.pending
                .borrow_mut()
                .push(mutation, reply, owner, close)?;
            self.dispatch();
            self.subscribers.borrow_mut().retain(|sender| {
                !matches!(
                    sender.try_send(()),
                    Err(async_channel::TrySendError::Closed(()))
                )
            });
            Ok(())
        }

        /// Each receiver belongs to one queue entry, including identical consecutive mutations.
        pub(crate) fn submit_waiting(
            &self,
            mutation: Mutation,
        ) -> Result<
            async_channel::Receiver<Result<RetainedOutcome, WorkspaceRefusalReason>>,
            WorkspaceRefusalReason,
        > {
            let (reply, receiver) = async_channel::bounded(1);
            self.enqueue(mutation, Some(reply), None, None)?;
            Ok(receiver)
        }

        /// Like [`Self::submit_waiting`], for a surface that presents the answer itself while
        /// `owner` lives.
        pub(crate) fn submit_owned(
            &self,
            mutation: Mutation,
            owner: OutcomeTicket,
        ) -> Result<
            async_channel::Receiver<Result<RetainedOutcome, WorkspaceRefusalReason>>,
            WorkspaceRefusalReason,
        > {
            let (reply, receiver) = async_channel::bounded(1);
            self.enqueue(mutation, Some(reply), Some(owner.0), None)?;
            Ok(receiver)
        }

        fn dispatch(&self) {
            let edits = self.transport();
            let (connected, busy) = edits.availability();
            if connected && !busy && self.restart_progress().is_none() && !self.restart_expired() {
                let mut pending = self.pending.borrow_mut();
                if let Some(mutation) = pending.next_dispatch() {
                    if edits.submit(mutation.clone()) {
                        pending.dispatched(mutation);
                    } else if !edits.availability().0 {
                        pending.disconnect();
                    }
                }
            }
        }

        pub(crate) fn snapshot(&self) -> WorkspaceSnapshot {
            self.read().0
        }

        /// The transport's snapshot, and whether its inventory is the stand-in because the
        /// transport has published none.
        fn read(&self) -> (WorkspaceSnapshot, bool) {
            let mut snapshot = self.transport().snapshot();
            let standing_in = snapshot.inventory.is_none() && self.stand_in.borrow().is_some();
            if standing_in {
                snapshot.inventory.clone_from(&self.stand_in.borrow());
            }
            self.standing_in.set(standing_in);
            self.follow_restart();
            if self.restart_expired() {
                self.pending.borrow_mut().disconnect();
            }
            self.observe(&snapshot);
            self.dispatch();
            (snapshot, standing_in)
        }

        fn observe(&self, snapshot: &WorkspaceSnapshot) {
            let owned = self.pending.borrow_mut().observe(snapshot);
            for sequence in owned {
                self.hold(sequence);
            }
        }

        pub(crate) fn presentation_inventory(&self) -> Option<Inventory> {
            let snapshot = self.snapshot();
            snapshot
                .inventory
                .map(|inventory| self.pending.borrow_mut().project(inventory))
        }

        pub(crate) fn canonical(&self, id: Id) -> Id {
            self.pending.borrow().canonical(id)
        }
        pub(crate) fn provisional(&self, id: Id) -> bool {
            self.pending.borrow().provisional(id)
        }
        pub(crate) fn retire_alias(&self, id: Id) {
            self.pending.borrow_mut().forget_alias(id);
        }
        /// Retires a Pane alias once every Tab has translated its identities, at the next
        /// [`Self::retire_deferred_aliases`].
        pub(crate) fn defer_alias_retirement(&self, id: Id) {
            self.pending.borrow_mut().defer_alias_retirement(id);
        }
        pub(crate) fn retire_deferred_aliases(&self) {
            self.pending.borrow_mut().retire_deferred_aliases();
        }

        pub(crate) fn has_pending(&self) -> bool {
            self.pending.borrow().has_pending()
        }

        /// A final authoritative close dismisses its window before acknowledgement finishes.
        /// Keep the original transport alive independently until its durable operation retires.
        pub(crate) fn retain_until_settled(&self, cx: &mut App) {
            let source = self.clone();
            let changes = self.transport().subscribe();
            // Each answer the server publishes hints here, and reading the snapshot dispatches
            // the next queued edit.
            cx.spawn(async move |_| {
                while changes.recv().await.is_ok() {
                    let snapshot = source.snapshot();
                    if !snapshot.pending && !source.has_pending() {
                        break;
                    }
                }
            })
            .detach();
        }
        pub(crate) fn closing(&self, pane: Id) -> bool {
            self.pending.borrow().closing(pane)
        }
        pub(crate) fn moving(&self, tab: Id, pane: Id) -> bool {
            self.pending.borrow().moving(tab, pane)
        }
        pub(crate) fn merging(&self, tab: Id) -> bool {
            self.pending.borrow().merging(tab)
        }
        pub(crate) fn take_presentation(&self) -> Option<WorkspaceAcceptance> {
            self.pending.borrow_mut().take_presentation()
        }
    }

    /// What an edit that may not wait out a SpaceTerm Core restart says while one runs.
    const RESTARTING_EXPLANATION: &str =
        "Wait for SpaceTerm Core to finish restarting, then try again.";

    /// Whether a shared edit can be asked for now.
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub(crate) enum WorkspaceEditability {
        Available,
        /// The client has no connection to the server, so shared edits are unavailable rather
        /// than queued.
        Offline,
        /// The bounded connected interaction queue is full.
        Pending,
    }

    impl WorkspaceEditability {
        pub(crate) const fn available(self) -> bool {
            matches!(self, Self::Available)
        }

        /// What a disabled shared action says about itself.
        pub(crate) const fn explanation(self) -> &'static str {
            match self {
                Self::Available => "",
                Self::Offline => "Reconnect to make changes to this Workspace.",
                Self::Pending => "Wait for the current changes to finish, then try again.",
            }
        }
    }

    /// What one Workspace's sidebar row says in place of its directory.
    #[derive(Clone, Debug, Eq, PartialEq)]
    pub(crate) struct WorkspaceRowStatus {
        pub(crate) text: &'static str,
        /// Whether the status reports a problem, rather than work in progress.
        pub(crate) warning: bool,
    }

    impl WorkspaceRowStatus {
        pub(crate) fn label(&self) -> SharedString {
            self.text.into()
        }
        const fn progress(text: &'static str) -> Self {
            Self {
                text,
                warning: false,
            }
        }
    }

    /// What asking for a shared edit did. A refusal submitted nothing and retains nothing.
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub(crate) enum WorkspaceSubmission {
        Submitted,
        Refused(WorkspaceRefusalReason),
    }

    /// Why this client submitted nothing.
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub(crate) enum WorkspaceRefusalReason {
        Offline,
        Pending,
        /// The value itself is outside what the SpaceTerm Protocol carries, such as a name or a
        /// directory longer than the server accepts.
        Value,
    }

    impl WorkspaceRefusalReason {
        pub(crate) const fn explanation(self) -> &'static str {
            match self {
                Self::Offline => WorkspaceEditability::Offline.explanation(),
                Self::Pending => WorkspaceEditability::Pending.explanation(),
                Self::Value => "Enter a shorter name or directory.",
            }
        }
    }

    impl From<WorkspaceEditability> for WorkspaceRefusalReason {
        fn from(editability: WorkspaceEditability) -> Self {
            match editability {
                // A submission refused while every control reads available names the value.
                WorkspaceEditability::Available => Self::Value,
                WorkspaceEditability::Offline => Self::Offline,
                WorkspaceEditability::Pending => Self::Pending,
            }
        }
    }

    /// A same-field edit the server refused because another client changed the field first. The
    /// rejected draft stays here, so a person reads it beside the server's value and decides
    /// whether to ask again. Nothing retries on its own.
    #[derive(Clone, Debug, Eq, PartialEq)]
    pub(crate) struct WorkspaceConflict {
        pub(crate) workspace: WorkspaceId,
        pub(crate) field: WorkspaceField,
        reviewed_version: u64,
        /// The exact value this client asked for, kept so asking again sends the same draft.
        pub(crate) draft: WorkspaceDraft,
        /// The value the server holds now, which another client's accepted edit wrote.
        pub(crate) authoritative: SharedString,
    }

    /// A rejected shared edit's own value, kept exactly as a person supplied it.
    #[derive(Clone, Debug, Eq, PartialEq)]
    pub(crate) enum WorkspaceDraft {
        Name(String),
        Pin(Option<PathBuf>),
    }

    impl WorkspaceDraft {
        /// The draft as a person reads it.
        pub(crate) fn display(&self) -> SharedString {
            match self {
                Self::Name(name) => SharedString::from(name.clone()),
                Self::Pin(directory) => display_pin(directory.as_deref()),
            }
        }
    }

    fn display_pin(directory: Option<&Path>) -> SharedString {
        match directory {
            Some(directory) => SharedString::from(directory.display().to_string()),
            None => SharedString::new_static("No pinned directory"),
        }
    }

    /// Which Workspace field a shared edit changed.
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub(crate) enum WorkspaceField {
        Name,
        PinnedDirectory,
    }

    impl WorkspaceField {
        pub(crate) const fn title(self) -> &'static str {
            match self {
                Self::Name => "Workspace Renamed Elsewhere",
                Self::PinnedDirectory => "Pinned Directory Changed Elsewhere",
            }
        }

        pub(crate) const fn retry_label(self) -> &'static str {
            match self {
                Self::Name => "Use My Name",
                Self::PinnedDirectory => "Use My Directory",
            }
        }

        pub(crate) const fn label(self) -> &'static str {
            match self {
                Self::Name => "name",
                Self::PinnedDirectory => "pinned directory",
            }
        }
    }

    /// A shared edit the server refused for a reason no retry repairs.
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub(crate) enum WorkspaceRefusal {
        /// The target no longer exists on the server.
        Missing,
        /// The server rejected the value.
        Invalid,
        /// The server is at its limit for Workspaces, Tabs, or Panes.
        Limit,
        Disconnected,
    }

    impl WorkspaceRefusal {
        pub(crate) const fn title(self) -> &'static str {
            match self {
                Self::Missing => "Item Already Removed",
                Self::Invalid => "Change Not Accepted",
                Self::Limit => "Machine Limit Reached",
                Self::Disconnected => "Changes Not Sent",
            }
        }

        pub(crate) const fn detail(self) -> &'static str {
            match self {
                Self::Missing => "Another client removed the item you were changing.",
                Self::Invalid => "Check the value and try again.",
                Self::Disconnected => {
                    "The connection ended before these changes were sent. Reconnect, then try them again."
                }
                Self::Limit => "Close unused Workspaces, Tabs, or Panes before creating more.",
            }
        }
    }

    /// Why this client cannot read or keep its own arrangement of Workspaces: their Tab
    /// display order and Pane Layouts. A failed read leaves the saved arrangement in place. A
    /// failed save may already have replaced it, so no case claims which arrangement is saved.
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub(crate) enum ArrangementUnavailable {
        /// The saved arrangement could not be read, so Workspaces stay closed rather than
        /// opening in a default arrangement that a later save would write over it.
        Read,
        /// The saved arrangement or its storage could not be validated, so Workspaces stay
        /// closed and the saved data is kept.
        UnsafeStorage,
        /// SpaceTerm cannot confirm which arrangement was saved. The window keeps working, and
        /// SpaceTerm makes no more saves until it quits and reopens.
        Write,
    }

    impl ArrangementUnavailable {
        /// Why reading the saved arrangement failed, from the server's bounded classification.
        pub(crate) const fn reading(error: spaceterm_core::CoreError) -> Self {
            match error {
                spaceterm_core::CoreError::UnsafeStorage => Self::UnsafeStorage,
                _ => Self::Read,
            }
        }

        pub(crate) const fn title(self) -> &'static str {
            match self {
                Self::Read | Self::UnsafeStorage => "Couldn\u{2019}t Restore Workspaces",
                Self::Write => "Couldn\u{2019}t Confirm Saved Changes",
            }
        }

        const fn accessibility_label(self) -> &'static str {
            match self {
                Self::Read | Self::UnsafeStorage => "Workspaces unavailable",
                Self::Write => "Changes could not be saved",
            }
        }

        pub(crate) const fn detail(self) -> &'static str {
            match self {
                Self::Read => {
                    "SpaceTerm couldn\u{2019}t read your saved Workspace arrangement. Quit and reopen SpaceTerm to try again."
                }
                Self::UnsafeStorage => {
                    "SpaceTerm couldn\u{2019}t open your saved Workspace arrangement safely. Your saved arrangement is unchanged."
                }
                Self::Write => {
                    "Quit and reopen SpaceTerm before you rearrange Workspaces again. Your Workspaces keep running."
                }
            }
        }

        /// Presents the notice as a warning with one OK. The caller presents each failure once.
        pub(crate) fn present<T: 'static>(self, window: &gpui::Window, cx: &mut gpui::Context<T>) {
            let (id, ok) = match self {
                Self::Read | Self::UnsafeStorage => (
                    "workspace-arrangement-unavailable",
                    "workspace-arrangement-unavailable-ok",
                ),
                Self::Write => (
                    "workspace-arrangement-not-saved",
                    "workspace-arrangement-not-saved-ok",
                ),
            };
            let _ = spaceterm_ui::Alert::new(
                spaceterm_ui::ModalId::new(id),
                self.accessibility_label(),
                self.title(),
                self.detail().to_owned(),
                vec![spaceterm_ui::ModalAction::new(
                    (),
                    "OK",
                    spaceterm_ui::ModalActionRole::Cancel,
                    ok,
                )],
            )
            .intent(spaceterm_ui::AlertIntent::Warning)
            .present(window, cx, |_, _| {});
        }
    }

    /// One Workspace's presented server metadata and its local creation binding.
    /// Directory values grant no local filesystem authority.
    #[derive(Clone, Debug, Eq, PartialEq)]
    pub(crate) struct WorkspaceFacts {
        pub(crate) core: Id,
        /// The server has published this identity. A refused provisional creation removes its
        /// row without dismissing the empty window that must explain the refusal.
        pub(crate) confirmed: bool,
        pub(crate) name: String,
        pub(crate) name_version: u64,
        pub(crate) pin_version: u64,
        pub(crate) pinned_directory: Option<PathBuf>,
        /// The directory the server reports for the Workspace's Root Pane.
        pub(crate) directory: PathBuf,
    }

    impl WorkspaceFacts {
        pub(crate) fn from_core(workspace: &CoreWorkspace) -> Self {
            let directory = workspace
                .tabs
                .iter()
                .find(|tab| tab.id == workspace.root_tab)
                .and_then(|tab| tab.panes.iter().find(|pane| pane.id == tab.root_pane))
                .map_or_else(PathBuf::new, |pane| pane.presented_directory().to_owned());
            Self {
                core: workspace.id,
                confirmed: true,
                name: workspace.name.clone(),
                name_version: workspace.name_version,
                pin_version: workspace.pin_version,
                pinned_directory: workspace.pinned_directory.clone(),
                directory,
            }
        }

        /// The directory line the sidebar shows: the Pinned Directory when the Workspace has one,
        /// and the Root Pane's directory otherwise.
        pub(crate) fn displayed_directory(&self) -> &Path {
            self.pinned_directory.as_deref().unwrap_or(&self.directory)
        }

        pub(crate) fn pinned(&self) -> bool {
            self.pinned_directory.is_some()
        }
    }

    /// One Pane's passive subscription to the server: how it presents the Pane and the connection
    /// whose status the Pane reads.
    pub(crate) type WorkspacePaneSubscription = (
        WorkspaceTerminalSessionFactory,
        Arc<dyn MachinePaneConnection>,
    );

    /// Subscribes one Pane to the Terminal Session a SpaceTerm Server owns.
    ///
    /// Opening a subscription presents a Pane; it starts no shell and acquires no unclaimed grant,
    /// because only an explicit selection of that Pane asks the server for one.
    pub(crate) trait WorkspacePaneOpener {
        fn open(&self, pane: Id) -> Option<WorkspacePaneSubscription>;
        fn connection(&self) -> Option<MachineConnection> {
            None
        }
        fn placeholder(&self) -> WorkspaceTerminalSessionFactory;

        /// Only an account-local route can interpret server directory text on this client.
        fn local_filesystem(
            &self,
        ) -> Option<&crate::platform::local_filesystem::LocalFilesystemAuthority> {
            None
        }

        /// The name another computer's server displays by, or `None` for this computer's.
        fn remote_display(&self) -> Option<String> {
            self.direct_route().map(|direct| direct.display())
        }

        /// The paired route reaching another computer's server, if that is how this client
        /// reaches it.
        fn direct_route(&self) -> Option<&DirectMachine> {
            None
        }

        /// Changes whenever what [`Self::open`] returns for a Pane changes, as when a paired
        /// route connects or disconnects. Each Pane opened earlier opens again.
        fn generation(&self) -> u64 {
            0
        }
    }

    /// Another computer's server as a direct network route reaches it.
    #[derive(Clone, Debug, Eq, PartialEq)]
    pub(crate) struct DirectMachine {
        pub(crate) route: crate::direct_connections::DirectRouteId,
        /// The server's name, which labels it and grants nothing.
        pub(crate) name: SharedString,
    }

    impl DirectMachine {
        /// The label the Panes' terminal metadata displays for this machine. It grants nothing,
        /// and a name that leaves nothing to show reads as a generic machine.
        fn display(&self) -> String {
            let name = self.name.trim();
            if name.is_empty() {
                "Machine".to_owned()
            } else {
                name.to_owned()
            }
        }
    }

    /// The local server's own Panes.
    struct LocalCorePanes {
        core: MachineConnection,
        controls: Arc<PaneControls>,
        local_files: crate::platform::local_filesystem::LocalFilesystemAuthority,
        counters: Arc<spaceterm_core::diagnostics::TerminalCounters>,
    }

    impl WorkspacePaneOpener for LocalCorePanes {
        fn connection(&self) -> Option<MachineConnection> {
            Some(self.core.clone())
        }
        fn placeholder(&self) -> WorkspaceTerminalSessionFactory {
            WorkspaceTerminalSessionFactory::pending()
        }

        fn local_filesystem(
            &self,
        ) -> Option<&crate::platform::local_filesystem::LocalFilesystemAuthority> {
            Some(&self.local_files)
        }

        fn open(&self, pane: Id) -> Option<WorkspacePaneSubscription> {
            let (factory, state) = CoreSessionFactory::for_pane(
                self.core.clone(),
                &self.controls,
                self.local_files.clone(),
                pane,
                Arc::clone(&self.counters),
            );
            let permit = self.core.attachments().ok()?.permit(pane)?;
            let session_factory =
                WorkspaceTerminalSessionFactory::new_core(Rc::new(factory.with_attachment(permit)));
            Some((session_factory, state))
        }
    }

    /// Another computer's server Panes, reached over a paired route. Nothing here grants local
    /// file authority: the server's paths and links name files on that computer.
    struct RemoteMachinePanes {
        core: MachineConnection,
        controls: Arc<PaneControls>,
        direct: DirectMachine,
        counters: Arc<spaceterm_core::diagnostics::TerminalCounters>,
    }

    impl WorkspacePaneOpener for RemoteMachinePanes {
        fn connection(&self) -> Option<MachineConnection> {
            Some(self.core.clone())
        }
        fn placeholder(&self) -> WorkspaceTerminalSessionFactory {
            WorkspaceTerminalSessionFactory::pending()
        }

        fn direct_route(&self) -> Option<&DirectMachine> {
            Some(&self.direct)
        }

        fn open(&self, pane: Id) -> Option<WorkspacePaneSubscription> {
            let (factory, state) = CoreSessionFactory::for_remote_pane(
                self.core.clone(),
                &self.controls,
                self.direct.display(),
                pane,
                Arc::clone(&self.counters),
            );
            let permit = self.core.attachments().ok()?.permit(pane)?;
            let session_factory =
                WorkspaceTerminalSessionFactory::new_core(Rc::new(factory.with_attachment(permit)));
            Some((session_factory, state))
        }
    }

    /// Opens passive subscriptions to the server's Panes and supplies their Pane construction.
    ///
    /// Panes reuse native client effects and obtain accessible shell text from the server.
    /// Same-machine file authority applies only to Panes on this machine's server.
    #[derive(Clone)]
    pub(crate) struct WorkspacePaneSessions {
        opener: Rc<dyn WorkspacePaneOpener>,
        panes: PaneConstruction,
        edits: Option<WorkspaceEditSource>,
        restart_causes: crate::terminal::core_session::restart::PaneRestartCauses,
        /// This computer's name in the platform's wording, for a server with no remote name.
        this_computer: SharedString,
        /// Whether a Pane these sessions present was explicitly selected, by the person or by
        /// the landing of their own launch. Until then the window presents a view nobody chose.
        selected: Rc<std::cell::Cell<bool>>,
        /// The Machine's account as its Panes' Terminal Metadata last named it, for presenting
        /// a Pane that has published nothing itself. It grants no file authority.
        account: Rc<std::cell::RefCell<MachineAccount>>,
    }

    /// The account a Machine's Panes run under, as their Terminal Metadata names it. These are
    /// presentation strings and grant no authority.
    #[derive(Clone, Default)]
    pub(crate) struct MachineAccount {
        pub(crate) user: Option<Arc<str>>,
        pub(crate) host: Option<Arc<str>>,
        pub(crate) home: Option<Arc<str>>,
        /// The shell the Machine's Panes run, which a Pane it starts next most likely runs too.
        pub(crate) shell: Option<Arc<str>>,
        /// How many times any of these changed, for a view to know when to draw again.
        pub(crate) revision: u64,
    }

    impl WorkspacePaneSessions {
        /// Opens this computer's Panes. `this_computer` names this computer as its desktop
        /// does, such as "This Mac".
        pub(crate) fn new(
            core: MachineConnection,
            controls: Arc<PaneControls>,
            local_files: crate::platform::local_filesystem::LocalFilesystemAuthority,
            panes: &PaneConstruction,
            this_computer: &'static str,
        ) -> Self {
            let mut sessions = Self::with_opener(
                Rc::new(LocalCorePanes {
                    core,
                    controls,
                    local_files,
                    counters: Arc::clone(panes.counters()),
                }),
                panes,
            );
            sessions.this_computer = this_computer.into();
            sessions
        }

        /// Opens Panes of another computer's server through one connection of a paired route.
        /// They take no local file authority.
        pub(crate) fn remote_opener(
            core: MachineConnection,
            controls: Arc<PaneControls>,
            direct: DirectMachine,
            counters: Arc<spaceterm_core::diagnostics::TerminalCounters>,
        ) -> Rc<dyn WorkspacePaneOpener> {
            Rc::new(RemoteMachinePanes {
                core,
                controls,
                direct,
                counters,
            })
        }

        pub(crate) fn with_opener(
            opener: Rc<dyn WorkspacePaneOpener>,
            panes: &PaneConstruction,
        ) -> Self {
            Self {
                opener,
                panes: panes.clone(),
                edits: None,
                restart_causes: Arc::default(),
                this_computer: SharedString::default(),
                selected: Rc::default(),
                account: Rc::default(),
            }
        }

        /// The Machine's account, as far as any of its Panes published Terminal Metadata.
        pub(crate) fn account(&self) -> MachineAccount {
            self.account.borrow().clone()
        }

        /// Records the account a Pane of this Machine published.
        pub(crate) fn learn_account(&self, published: &spaceterm_core::pane::metadata::Snapshot) {
            let mut account = self.account.borrow_mut();
            let account = &mut *account;
            for (known, published) in [
                (&mut account.user, published.user.as_deref()),
                (&mut account.host, published.host.as_deref()),
                (&mut account.home, published.home.as_deref()),
                (&mut account.shell, Some(published.shell_name.as_str())),
            ] {
                if let Some(published) = published.filter(|value| !value.is_empty())
                    && known.as_deref() != Some(published)
                {
                    *known = Some(published.into());
                    account.revision += 1;
                }
            }
        }

        pub(crate) fn local_filesystem(
            &self,
        ) -> Option<&crate::platform::local_filesystem::LocalFilesystemAuthority> {
            self.opener.local_filesystem()
        }

        /// Changes whenever each Pane must open again, as when a paired route connects or
        /// disconnects.
        pub(crate) fn generation(&self) -> u64 {
            self.opener.generation()
        }

        /// The paired route reaching another computer's server, if any.
        pub(crate) fn direct_route(&self) -> Option<&DirectMachine> {
            self.opener.direct_route()
        }

        /// The name of another computer's server, or `None` for this computer's. Only this
        /// computer's server takes Start SpaceTerm Core from this client.
        pub(crate) fn remote_name(&self) -> Option<SharedString> {
            self.opener.remote_display().map(SharedString::from)
        }

        /// The server's Machine name: another computer's name, or this computer's.
        pub(crate) fn machine_name(&self) -> SharedString {
            self.remote_name()
                .unwrap_or_else(|| self.this_computer.clone())
        }

        pub(crate) const fn panes(&self) -> &PaneConstruction {
            &self.panes
        }

        /// Subscribes to one server Pane.
        pub(crate) fn open(&self, pane: Id) -> Option<WorkspacePaneSubscription> {
            if self
                .edits
                .as_ref()
                .is_some_and(|edits| edits.provisional(pane))
            {
                return Some((self.opener.placeholder(), Arc::new(PendingPane)));
            }
            self.opener.open(pane)
        }

        fn with_edits(mut self, edits: WorkspaceEditSource) -> Self {
            self.edits = Some(edits);
            self
        }

        /// Reads the Terminal Metadata the server published for one of its Panes with this
        /// route's locality, or `None` if the publication is malformed. Only this computer's
        /// server names local directories; another computer's server is named by its display
        /// label.
        pub(crate) fn metadata(
            &self,
            published: &spaceterm_core::pane::metadata::Snapshot,
        ) -> Option<Arc<crate::terminal::metadata::TerminalMetadataSnapshot>> {
            let remote = self.opener.remote_display().map(|display| {
                crate::terminal::metadata::RemoteTerminalMetadataContext::new(
                    display,
                    crate::domain::RemoteDirectory::home(),
                )
            });
            crate::terminal::core_metadata::decode(
                published.clone(),
                self.local_filesystem(),
                remote.as_ref(),
            )
            .ok()
        }
    }

    struct PendingPane;
    impl MachinePaneConnection for PendingPane {
        fn status(&self) -> crate::terminal::core_session::CorePaneStatus {
            crate::terminal::core_session::CorePaneStatus::Connecting
        }
        fn controller(&self) -> Option<spaceterm_core::pane::control::Controller> {
            None
        }
        fn connection_generation(&self) -> u64 {
            0
        }
        // A placeholder never changes; the published Pane replaces it.
        fn observe(&self, hint: async_channel::Sender<()>) {
            let _ = hint.try_send(());
        }
        fn select(&self) {}
        fn retry(&self) {}
        fn take_over(&self) {}
        fn start_restored(&self) {}
    }

    /// One Tab's Panes: their server identities, each one's view of its connection, and
    /// the focus the screen replacing a Pane rests on.
    pub(crate) struct WorkspacePanes {
        edits: WorkspaceEditSource,
        sessions: WorkspacePaneSessions,
        workspace: Id,
        tab: Id,
        panes: BTreeMap<PaneId, Id>,
        /// The server identity each Pane's subscription was opened for. A provisional Pane has
        /// none. A Pane binds until its subscription is for its server identity, however its
        /// recorded identity is translated meanwhile.
        bound: BTreeMap<PaneId, Id>,
        /// The opener generation each Pane's subscription came from, or `None` once another
        /// presentation of the same server Pane fenced it.
        opened: BTreeMap<PaneId, Option<u64>>,
        views: BTreeMap<PaneId, CorePaneView>,
        screen_focus: BTreeMap<PaneId, gpui::FocusHandle>,
        pending_starts: std::cell::RefCell<std::collections::BTreeSet<PaneId>>,
        /// The Panes this client created and asked to start a shell in, until the shell starts,
        /// fails or ends.
        shell_starts: std::cell::RefCell<std::collections::BTreeSet<PaneId>>,
        /// One hint for a change to any registered Pane's connection.
        changes: (async_channel::Sender<()>, async_channel::Receiver<()>),
    }

    impl Drop for WorkspacePanes {
        fn drop(&mut self) {
            for id in self.panes.values() {
                self.edits.defer_alias_retirement(*id);
            }
        }
    }

    impl WorkspacePanes {
        pub(crate) fn new(
            edits: WorkspaceEditSource,
            sessions: WorkspacePaneSessions,
            workspace: Id,
            tab: Id,
        ) -> Self {
            Self {
                sessions: sessions.with_edits(edits.clone()),
                edits,
                workspace,
                tab,
                panes: BTreeMap::new(),
                bound: BTreeMap::new(),
                opened: BTreeMap::new(),
                views: BTreeMap::new(),
                screen_focus: BTreeMap::new(),
                pending_starts: Default::default(),
                shell_starts: Default::default(),
                changes: async_channel::bounded(1),
            }
        }

        pub(crate) const fn sessions(&self) -> &WorkspacePaneSessions {
            &self.sessions
        }

        pub(crate) fn register(
            &mut self,
            pane_id: PaneId,
            core: Id,
            state: Arc<dyn MachinePaneConnection>,
            screen_focus: gpui::FocusHandle,
        ) {
            if let Some(previous) = self.panes.insert(pane_id, core)
                && previous != core
            {
                self.edits.defer_alias_retirement(previous);
            }
            if self.edits.provisional(core) {
                self.bound.remove(&pane_id);
                self.pending_starts.borrow_mut().insert(pane_id);
            } else {
                self.bound.insert(pane_id, core);
                if self.pending_starts.borrow_mut().remove(&pane_id) {
                    state.start_created();
                    self.shell_starts.borrow_mut().insert(pane_id);
                }
            }
            state.observe(self.changes.0.clone());
            self.opened
                .insert(pane_id, Some(self.sessions.generation()));
            let mut view = CorePaneView::new(state);
            view.observe_deadlines(self.changes.0.clone());
            view.set_machine_name(self.sessions.machine_name());
            self.views.insert(pane_id, view);
            self.screen_focus.insert(pane_id, screen_focus);
        }

        /// Whether this client created Pane `pane_id` and its shell is still starting or has just
        /// attached, so a Pane the server reports no Terminal Session for is about to have one.
        /// A shell that failed or ended, or whose Pane went offline or was taken over, is no
        /// longer starting.
        pub(crate) fn shell_starting(&self, pane_id: PaneId) -> bool {
            use crate::terminal::core_session::CorePaneStatus;
            let Some(connection) = self.views.get(&pane_id).map(CorePaneView::connection) else {
                self.shell_starts.borrow_mut().remove(&pane_id);
                return false;
            };
            let status = connection.status();
            // A background start this client asked for is starting too, until it is answered.
            if connection.preparing() {
                return true;
            }
            let starting = matches!(
                status,
                CorePaneStatus::Connecting | CorePaneStatus::Connected
            );
            let mut starts = self.shell_starts.borrow_mut();
            if !starting {
                starts.remove(&pane_id);
            }
            starting && starts.contains(&pane_id)
        }

        /// Whether Pane `pane_id`'s shell is starting: its creation is still provisional, its
        /// worker starts it, or this client created it and it has not attached yet.
        pub(crate) fn title_starting(&self, pane_id: PaneId) -> bool {
            use crate::terminal::core_session::CorePaneStatus;
            if self.pending_starts.borrow().contains(&pane_id) {
                return true;
            }
            let Some(connection) = self.views.get(&pane_id).map(CorePaneView::connection) else {
                return false;
            };
            connection.shell_starting()
                || (connection.status() == CorePaneStatus::Connecting
                    && self.shell_starts.borrow().contains(&pane_id))
        }

        /// Hints after any registered Pane's connection changes. Read every view after each.
        pub(crate) fn changes(&self) -> async_channel::Receiver<()> {
            self.changes.1.clone()
        }

        pub(crate) fn forget(&mut self, pane_id: PaneId) {
            if let Some(previous) = self.panes.remove(&pane_id) {
                self.edits.defer_alias_retirement(previous);
            }
            self.bound.remove(&pane_id);
            self.pending_starts.borrow_mut().remove(&pane_id);
            self.shell_starts.borrow_mut().remove(&pane_id);
            self.opened.remove(&pane_id);
            self.views.remove(&pane_id);
            self.screen_focus.remove(&pane_id);
        }

        /// A provisional creation already owns its startup intent. Only a confirmed Pane
        /// receives selection or control acquisition.
        pub(crate) fn select(&mut self, pane_id: PaneId) {
            if self
                .panes
                .get(&pane_id)
                .is_some_and(|id| self.edits.provisional(*id))
            {
                return;
            }
            if let Some(view) = self.views.get_mut(&pane_id) {
                view.select();
                self.sessions.selected.set(true);
            }
        }

        pub(crate) fn core_pane(&self, pane_id: PaneId) -> Option<Id> {
            self.panes.get(&pane_id).map(|id| self.edits.canonical(*id))
        }

        /// Leaves this client's view of every Pane for the next window that presents it.
        pub(crate) fn retain_views(&self) {
            for view in self.views.values() {
                view.retain_view();
            }
        }

        pub(crate) fn closing(&self, pane_id: PaneId) -> bool {
            self.core_pane(pane_id)
                .is_some_and(|id| self.edits.closing(id))
        }

        /// Whether this client's own pending move takes the Pane out of this Tab.
        pub(crate) fn moving(&self, pane_id: PaneId) -> bool {
            self.core_pane(pane_id)
                .is_some_and(|id| self.edits.moving(self.edits.canonical(self.tab), id))
        }

        /// Whether this client's own pending close or move takes the Pane out of this Tab, so the
        /// Tab holds the Pane aside until the edit settles.
        pub(crate) fn leaving(&self, pane_id: PaneId) -> bool {
            self.closing(pane_id) || self.moving(pane_id)
        }

        /// Records that another presentation of the Pane fenced its subscription, so the Pane
        /// opens again if it returns.
        pub(crate) fn supersede(&mut self, pane_id: PaneId) {
            if let Some(generation) = self.opened.get_mut(&pane_id) {
                *generation = None;
            }
        }

        /// Whether the Pane must open again because its route connected or disconnected since it
        /// opened, or another presentation fenced it.
        pub(crate) fn reopened(&self, pane_id: PaneId) -> bool {
            self.opened
                .get(&pane_id)
                .is_some_and(|generation| *generation != Some(self.sessions.generation()))
        }

        /// Whether the Pane must open again: no subscription was opened for its server identity
        /// yet, as for a provisional Pane the server confirmed, or its route connected or
        /// disconnected since it opened.
        pub(crate) fn needs_binding(&self, pane_id: PaneId, core: Id) -> bool {
            (self.panes.contains_key(&pane_id) && self.bound.get(&pane_id) != Some(&core))
                || self.reopened(pane_id)
        }

        pub(crate) fn edits(&self) -> WorkspaceEditSource {
            self.edits.clone()
        }

        pub(crate) fn canonicalize(&mut self) {
            self.workspace = self.edits.canonical(self.workspace);
            self.tab = self.edits.canonical(self.tab);
        }

        /// Translates the identity of every Pane this Tab holds, including those it holds aside,
        /// so their aliases can retire. Binding compares the identity a Pane opened with, so this
        /// runs only after every Tab has bound what the server confirmed.
        pub(crate) fn canonicalize_panes(&mut self) {
            for id in self.panes.values_mut() {
                *id = self.edits.canonical(*id);
            }
        }

        pub(crate) fn presentation_tab(&self) -> Option<spaceterm_core::hierarchy::Tab> {
            self.edits
                .presentation_inventory()?
                .workspaces
                .into_iter()
                .find(|w| w.id == self.edits.canonical(self.workspace))?
                .tabs
                .into_iter()
                .find(|t| t.id == self.edits.canonical(self.tab))
        }

        pub(crate) fn local_pane(&self, core: Id) -> Option<PaneId> {
            self.panes
                .iter()
                .find_map(|(&pane_id, &id)| (self.edits.canonical(id) == core).then_some(pane_id))
        }

        /// Where the keyboard rests while a screen replaces the Pane.
        pub(crate) fn screen_focus(&self, pane_id: PaneId) -> Option<&gpui::FocusHandle> {
            self.screen_focus.get(&pane_id)
        }

        pub(crate) fn holds(&self, core: Id) -> bool {
            self.panes
                .values()
                .any(|&pane| self.edits.canonical(pane) == core)
        }

        pub(crate) fn missing_worktree_for_directory(&self, directory: &Path) -> bool {
            let snapshot = self.edits.snapshot();
            let Some(inventory) = snapshot.inventory else {
                return false;
            };
            // A Worktree's Workspace is pinned in its Worktree, which its server's git names.
            let Some(workspace) = inventory
                .workspaces
                .iter()
                .find(|w| w.id == self.workspace)
                .filter(|w| {
                    w.pinned_directory
                        .as_ref()
                        .is_some_and(|pin| directory.starts_with(pin))
                })
            else {
                return false;
            };
            inventory.repositories.as_ref().is_some_and(|snapshot| {
                snapshot
                    .pinned_worktree(workspace)
                    .is_some_and(|pinned| pinned.worktree.missing)
                    || super::repositories::pin_missing(snapshot, workspace) == Some(true)
            })
        }

        pub(crate) fn view(&self, pane_id: PaneId) -> Option<&CorePaneView> {
            self.views.get(&pane_id)
        }

        pub(crate) fn view_mut(&mut self, pane_id: PaneId) -> Option<&mut CorePaneView> {
            self.views.get_mut(&pane_id)
        }

        /// Whether a protocol refusal blocks any registered Pane.
        pub(crate) fn any_pane_blocked(&self) -> bool {
            self.views.values().any(|view| view.blocked().is_some())
        }

        pub(crate) fn pane_ids(&self) -> Vec<PaneId> {
            self.panes.keys().copied().collect()
        }

        pub(crate) fn editability(&self) -> WorkspaceEditability {
            self.edits.editability()
        }

        /// Whether the server is reachable, which an explicit Pane selection needs: offline
        /// navigation must never ask the server to start a retained shell.
        pub(crate) fn reachable(&self) -> bool {
            self.edits.editability() != WorkspaceEditability::Offline
        }

        /// Requests a shared split. Its provisional Pane is presentation only until the server
        /// supplies its authoritative identity and membership.
        pub(crate) fn split(&self, source: PaneId, axis: Axis) -> WorkspaceSubmission {
            let Some(source) = self.core_pane(source) else {
                return WorkspaceSubmission::Refused(WorkspaceRefusalReason::Value);
            };
            let Some(inventory) = self.edits.presentation_inventory() else {
                return WorkspaceSubmission::Refused(WorkspaceRefusalReason::Value);
            };
            match spaceterm_core::organize::split(
                &inventory,
                self.edits.canonical(self.tab),
                Some(self.edits.canonical(source)),
                axis,
                spaceterm_core::hierarchy::CreateControl::Creator,
            ) {
                Ok(mutation) => self.edits.submit(mutation),
                Err(_) => WorkspaceSubmission::Refused(WorkspaceRefusalReason::Value),
            }
        }
    }

    /// One Workspace's Tabs and the identities its Panes split within.
    pub(crate) struct WorkspaceTabs {
        edits: WorkspaceEditSource,
        sessions: WorkspacePaneSessions,
        workspace: Id,
        tabs: BTreeMap<TabId, Id>,
    }

    impl WorkspaceTabs {
        pub(crate) fn new(
            edits: WorkspaceEditSource,
            sessions: WorkspacePaneSessions,
            workspace: Id,
        ) -> Self {
            Self {
                sessions: sessions.with_edits(edits.clone()),
                edits,
                workspace,
                tabs: BTreeMap::new(),
            }
        }

        pub(crate) fn workspace(&self) -> Id {
            self.edits.canonical(self.workspace)
        }
        /// Whether this client's own pending close or merge takes away every Pane of the Tab,
        /// so the strip holds the Tab aside until the edit settles.
        pub(crate) fn optimistically_removing(&self, tab: TabId) -> bool {
            let Some(core) = self.core_tab(tab) else {
                return false;
            };
            self.edits
                .transport()
                .snapshot()
                .inventory
                .as_ref()
                .and_then(|i| {
                    i.workspaces
                        .iter()
                        .flat_map(|w| &w.tabs)
                        .find(|t| t.id == core)
                })
                .is_some_and(|t| {
                    t.panes
                        .iter()
                        .all(|p| self.edits.closing(p.id) || self.edits.moving(core, p.id))
                })
        }

        /// Whether this client's own pending merge moves the Tab's Panes into another Tab.
        pub(crate) fn merging(&self, tab: TabId) -> bool {
            self.core_tab(tab)
                .is_some_and(|core| self.edits.merging(core))
        }

        pub(crate) fn presentation_workspace(&self) -> Option<CoreWorkspace> {
            self.edits
                .presentation_inventory()?
                .workspaces
                .into_iter()
                .find(|w| w.id == self.workspace())
        }
        pub(crate) fn aliases_to_apply(&self) -> Vec<Id> {
            std::iter::once(self.workspace)
                .chain(self.tabs.values().copied())
                .filter(|id| self.edits.canonical(*id) != *id)
                .collect()
        }

        pub(crate) fn canonicalize(&mut self) {
            self.workspace = self.edits.canonical(self.workspace);
            for id in self.tabs.values_mut() {
                *id = self.edits.canonical(*id);
            }
        }

        pub(crate) const fn sessions(&self) -> &WorkspacePaneSessions {
            &self.sessions
        }

        pub(crate) fn edits(&self) -> WorkspaceEditSource {
            self.edits.clone()
        }

        pub(crate) fn register(&mut self, tab_id: TabId, core: Id) {
            self.tabs.insert(tab_id, core);
        }

        pub(crate) fn forget(&mut self, tab_id: TabId) {
            self.tabs.remove(&tab_id);
        }

        pub(crate) fn core_tab(&self, tab_id: TabId) -> Option<Id> {
            self.tabs.get(&tab_id).map(|id| self.edits.canonical(*id))
        }

        pub(crate) fn local_tab(&self, core: Id) -> Option<TabId> {
            self.tabs
                .iter()
                .find_map(|(&tab_id, &id)| (self.edits.canonical(id) == core).then_some(tab_id))
        }

        pub(crate) fn editability(&self) -> WorkspaceEditability {
            self.edits.editability()
        }

        pub(crate) fn shared_order(&self) -> bool {
            self.edits.transport().shared_tab_order()
        }

        pub(crate) fn reorder_tab(
            &self,
            tab: Id,
            position: spaceterm_core::hierarchy::TabPosition,
        ) -> WorkspaceSubmission {
            self.edits.submit(Mutation::ReorderTab {
                workspace: self.workspace(),
                tab,
                position,
            })
        }

        /// Asks the server to move one of the server Tab `tab`'s Panes to `destination`.
        pub(crate) fn move_pane(
            &self,
            tab: Id,
            pane: Id,
            destination: spaceterm_core::hierarchy::PaneDestination,
        ) -> WorkspaceSubmission {
            use spaceterm_core::hierarchy::PaneDestination;
            let destination = match destination {
                PaneDestination::NewTab => PaneDestination::NewTab,
                PaneDestination::NewTabBefore(tab) => {
                    PaneDestination::NewTabBefore(self.edits.canonical(tab))
                }
                PaneDestination::Beside { tab, pane, side } => PaneDestination::Beside {
                    tab: self.edits.canonical(tab),
                    pane: self.edits.canonical(pane),
                    side,
                },
            };
            self.edits.submit(Mutation::MovePane {
                workspace: self.workspace(),
                tab: self.edits.canonical(tab),
                pane: self.edits.canonical(pane),
                destination,
            })
        }

        /// Asks the server to merge the server Tab `tab` into Tab `into`, on `side` of Pane
        /// `beside`.
        pub(crate) fn merge_tab(
            &self,
            tab: Id,
            into: Id,
            beside: Id,
            side: spaceterm_core::hierarchy::Side,
        ) -> WorkspaceSubmission {
            self.edits.submit(Mutation::MergeTab {
                workspace: self.workspace(),
                tab: self.edits.canonical(tab),
                into: self.edits.canonical(into),
                beside: self.edits.canonical(beside),
                side,
            })
        }

        /// Asks the server for another Tab in this Workspace at `position`, or after its last
        /// Tab. A position beside a Tab the presentation no longer has, such as a provisional
        /// Tab whose creation was just refused, falls back to after the last Tab.
        pub(crate) fn create_tab(
            &self,
            source: Id,
            position: Option<spaceterm_core::hierarchy::TabPosition>,
        ) -> WorkspaceSubmission {
            use spaceterm_core::hierarchy::TabPosition;

            let Some(inventory) = self.edits.presentation_inventory() else {
                return WorkspaceSubmission::Refused(WorkspaceRefusalReason::Value);
            };
            let position = position
                .map(|position| match position {
                    TabPosition::Before(tab) => TabPosition::Before(self.edits.canonical(tab)),
                    TabPosition::After(tab) => TabPosition::After(self.edits.canonical(tab)),
                    TabPosition::Index(_) => position,
                })
                .filter(|position| {
                    inventory
                        .workspaces
                        .iter()
                        .find(|w| w.id == self.workspace())
                        .is_some_and(|w| w.insertion_index(Some(*position)).is_ok())
                });
            match spaceterm_core::organize::new_tab(
                &inventory,
                self.workspace(),
                Some(self.edits.canonical(source)),
                position,
                spaceterm_core::hierarchy::CreateControl::Creator,
            ) {
                Ok(mutation) => self.edits.submit(mutation),
                Err(_) => WorkspaceSubmission::Refused(WorkspaceRefusalReason::Value),
            }
        }
    }

    /// One available server Workspace and its optional presentation in this client.
    #[derive(Clone, Debug)]
    pub(crate) struct AvailableWorkspace {
        pub(crate) core: Id,
        pub(crate) name: String,
        /// Whether the Workspace has a Pinned Directory.
        pub(crate) pinned: bool,
        pub(crate) local: Option<WorkspaceId>,
    }
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub(crate) enum WorkspaceAttachmentFailure {
        Unchanged,
        Uncertain,
    }

    /// Names the authenticated client presentation one binding is, once its connection has been
    /// admitted. Two saved routes to one server are two owners.
    pub(crate) trait WorkspaceOwner {
        fn owner(&self) -> Option<OwnerId>;
    }

    impl WorkspaceOwner for MachineConnection {
        fn owner(&self) -> Option<OwnerId> {
            self.workspace_owner().ok()
        }
    }

    /// The Workspace Window's authoritative inventory, attachments and pending presentation.
    pub(crate) struct Workspaces {
        edits: WorkspaceEditSource,
        /// The presentation this binding is, which names its Workspaces in this client's order.
        owner: Option<Rc<dyn WorkspaceOwner>>,
        sessions: WorkspacePaneSessions,
        /// Each server Workspace and the local Workspace presenting it.
        workspaces: BTreeMap<WorkspaceId, WorkspaceFacts>,
        /// The inventory revision and Tab-order contract this client has applied.
        revision: Option<(u64, bool)>,
        presentation: Option<Inventory>,
        connected: bool,
        connection_error: Option<spaceterm_core::CoreError>,
        failed_attempts: u64,
        pending: bool,
        pending_operation: Option<Mutation>,
        /// Unread refused edits, each retaining its own draft and authoritative snapshot.
        conflicts: VecDeque<PendingConflict>,
        /// Refusals still to present, each with the unseen outcomes it stands for. Outcomes
        /// refused for the same reason share one notice.
        refusals: VecDeque<(WorkspaceRefusal, Vec<u64>)>,
        /// The forgotten total the notice that some outcomes went unseen would record.
        forgotten: Option<u64>,
        /// Failed Worktree operations no surface has presented yet.
        worktree_failures: VecDeque<WorktreeFailure>,
        /// Outcomes this reading handed to alerts the person has not answered yet.
        handed: Rc<std::cell::RefCell<BTreeSet<u64>>>,
        /// The inventory the server published last, including the live Session facts a close
        /// confirmation reads. Those facts can change without a new membership revision.
        latest: Option<Inventory>,
        /// The Git facts the server read with its latest inventory.
        repositories: super::CoreRepositories,
        /// The close confirmation a person is reviewing now.
        review: Option<WorkspaceCloseReview>,
        stale_closes: VecDeque<StaleClose>,
        attachments: spaceterm_core::attachments::Attachments,
        /// The reading of git and the other Machines' presentation the attachments last
        /// reconciled with.
        attachment_facts: Option<(
            Option<(Id, u64)>,
            spaceterm_core::attachments::OtherMachines,
        )>,
        retained_views: Option<crate::ui::client_view_state::RetainedClientViews>,
        /// This client's saved arrangement as it stands now: as read or last saved, with each
        /// Tab view moved to the Workspace the live inventory holds its Tab in.
        saved_views: Option<spaceterm_core::client_view::ClientView>,
        /// The arrangement this process last wrote, exactly as written. A save writes only what
        /// differs from it, so a Tab view a live inventory moved is written even when nothing
        /// else changed.
        last_saved_view: Option<spaceterm_core::client_view::ClientView>,
        /// What storage holds from this process's writes, as a test reads it back.
        #[cfg(test)]
        written_view: Option<spaceterm_core::client_view::ClientView>,
        /// The Workspace, Tab and Focused Pane this client last presented from this Machine, as
        /// read with the saved arrangement. Only the person's launch of SpaceTerm opens it.
        saved_selection: Option<spaceterm_core::client_view::Selection>,
        view_error_reported: bool,
        attachment_error: Option<spaceterm_core::CoreError>,
        /// Whether this binding keeps a copy of the inventory it presents, for a paired route.
        retains_copies: bool,
        /// The Workspaces and Tabs the server last confirmed to this client.
        confirmed: Option<RetainedInventory>,
        /// The copy last written to this client's storage.
        saved: Option<RetainedInventory>,
        /// Whether the presented inventory is the retained copy rather than the server's.
        standing_in: bool,
    }

    /// A refused same-field edit whose draft is kept until this client can name the Workspace it
    /// belongs to. An answer recovered after a relaunch arrives before any local Workspace exists,
    /// so the draft waits for the projection rather than being dropped.
    struct PendingConflict {
        /// The sequence of the refusal, which draft review presents.
        sequence: u64,
        workspace: Id,
        field: WorkspaceField,
        reviewed_version: u64,
        draft: WorkspaceDraft,
        /// Captured from the snapshot that carried the refusal, so it never names a value a later
        /// accepted edit replaced.
        authoritative: SharedString,
    }

    /// A failed Worktree operation the Workspace Window presents, unless the surface that asked
    /// for it does.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(crate) struct WorktreeFailure {
        pub(crate) sequence: u64,
        pub(crate) operation: spaceterm_core::worktree::Operation,
        pub(crate) error: spaceterm_core::worktree::Error,
    }

    impl Drop for Workspaces {
        fn drop(&mut self) {
            self.edits
                .pending
                .borrow_mut()
                .release_conflicts(self.conflicts.len());
            // What this window never presented stays unseen for the next window.
            let sequences: Vec<u64> = self
                .conflicts
                .iter()
                .map(|conflict| conflict.sequence)
                .chain(
                    self.refusals
                        .iter()
                        .flat_map(|(_, refused)| refused.iter().copied()),
                )
                .chain(self.forgotten.map(|_| FORGOTTEN))
                .chain(self.stale_closes.iter().map(|close| close.sequence))
                .chain(
                    self.worktree_failures
                        .iter()
                        .map(|failure| failure.sequence),
                )
                .chain(std::mem::take(&mut *self.handed.borrow_mut()))
                .collect();
            for sequence in sequences {
                self.edits.release(sequence);
            }
        }
    }

    impl Workspaces {
        pub(crate) fn new(edits: WorkspaceEditSource, sessions: WorkspacePaneSessions) -> Self {
            *edits.machine.borrow_mut() = sessions.opener.connection();
            Self {
                sessions: sessions.with_edits(edits.clone()),
                edits,
                owner: None,
                workspaces: BTreeMap::new(),
                revision: None,
                presentation: None,
                connected: false,
                connection_error: None,
                failed_attempts: 0,
                pending: false,
                pending_operation: None,
                conflicts: VecDeque::new(),
                refusals: VecDeque::new(),
                forgotten: None,
                worktree_failures: VecDeque::new(),
                handed: Rc::default(),
                latest: None,
                repositories: super::CoreRepositories::default(),
                review: None,
                stale_closes: VecDeque::new(),
                attachments: spaceterm_core::attachments::Attachments::memory(),
                attachment_facts: None,
                retained_views: None,
                saved_views: None,
                last_saved_view: None,
                #[cfg(test)]
                written_view: None,
                saved_selection: None,
                view_error_reported: false,
                attachment_error: None,
                retains_copies: false,
                confirmed: None,
                saved: None,
                standing_in: false,
            }
        }

        /// Keeps a copy of each inventory the server confirms, so this client can present its
        /// Workspaces and Tabs while the paired route is not connected.
        pub(crate) fn retain_inventory_copies(&mut self) {
            self.retains_copies = true;
        }

        /// The Workspaces and Tabs the server last confirmed, as this client retains them.
        pub(crate) fn retained_copy(&self) -> Option<RetainedInventory> {
            self.confirmed.clone().or_else(|| {
                self.retained_views
                    .as_ref()?
                    .retained_inventory()
                    .filter(|_| self.retains_copies)
            })
        }

        /// Presents the retained copy until the server publishes an inventory. Call once the
        /// client views are read.
        pub(crate) fn present_retained_copy(&mut self) {
            if self.saved.is_none() {
                self.saved = self.retained_copy();
            }
            if self.confirmed.is_none() {
                self.confirmed.clone_from(&self.saved);
            }
            self.edits
                .stand_in(self.confirmed.as_ref().map(RetainedInventory::inventory));
        }

        /// Follows a paired route's new transport. The presented Workspaces, Tabs and this
        /// client's views of them stay; the next inventory reconciles them, and until the
        /// transport publishes one the retained copy stands in.
        pub(crate) fn replace_transport(&mut self, edits: Rc<dyn WorkspaceEdits>) {
            self.edits
                .stand_in(self.confirmed.as_ref().map(RetainedInventory::inventory));
            // The next inventory is read afresh: it initializes attachments and rebinds Panes.
            self.revision = None;
            self.presentation = None;
            self.edits.replace_transport(edits);
        }

        /// The title each Pane presents while its route has no connection: the title a program
        /// set, while this process still holds the server's inventory, and otherwise the shell
        /// name this client retained. Program-set titles are never written to storage.
        pub(crate) fn unavailable_titles(&self) -> BTreeMap<Id, String> {
            use spaceterm_core::pane::metadata::{MAX_TITLE_CHARS, TitleProvenance};
            let mut titles: BTreeMap<Id, String> = self
                .confirmed
                .iter()
                .flat_map(|copy| &copy.workspaces)
                .flat_map(|workspace| &workspace.tabs)
                .flat_map(|tab| &tab.panes)
                .filter_map(|pane| Some((pane.id, pane.shell.clone()?)))
                .collect();
            let published = self.latest.iter().filter(|_| !self.standing_in);
            for pane in published
                .flat_map(|inventory| &inventory.workspaces)
                .flat_map(|workspace| &workspace.tabs)
                .flat_map(|tab| &tab.panes)
            {
                let Some(presentation) = pane.presentation.as_deref() else {
                    continue;
                };
                let title = match presentation.title_provenance {
                    TitleProvenance::TerminalControl => &presentation.title,
                    TitleProvenance::Fallback | TitleProvenance::WorkingDirectory => {
                        &presentation.shell_name
                    }
                };
                let title: String = title
                    .chars()
                    .filter(|c| !c.is_control())
                    .take(MAX_TITLE_CHARS)
                    .collect();
                if !title.trim().is_empty() {
                    titles.insert(pane.id, title.trim().to_owned());
                }
            }
            titles
        }

        /// Removes the retained copy for good, as when the person removes the paired route.
        pub(crate) fn discard_retained_copy(&mut self) {
            self.retains_copies = false;
            self.confirmed = None;
            self.saved = None;
            self.edits.stand_in(None);
            if let Some(views) = &self.retained_views {
                views.discard_inventory();
            }
        }

        /// Retains `copy` and attaches its Workspaces, as a relaunched client reads them from
        /// its storage.
        #[cfg(test)]
        pub(crate) fn retain_copy_for_test(&mut self, copy: RetainedInventory) {
            let attached: Vec<_> = copy
                .workspaces
                .iter()
                .map(|workspace| workspace.id)
                .collect();
            if let Ok(attachments) = spaceterm_core::attachments::Attachments::relaunched(&attached)
            {
                self.attachments = attachments;
            }
            self.retains_copies = true;
            self.saved = Some(copy.clone());
            self.confirmed = Some(copy);
        }

        /// Attaches `attached`, as a window reads this client's attachments from its server.
        #[cfg(test)]
        pub(crate) fn attach_for_test(&mut self, attached: &[Id]) {
            if let Ok(attachments) = spaceterm_core::attachments::Attachments::relaunched(attached)
            {
                self.attachments = attachments;
            }
        }

        /// The copy last written to this client's storage.
        #[cfg(test)]
        pub(crate) const fn saved_copy(&self) -> Option<&RetainedInventory> {
            self.saved.as_ref()
        }

        /// Whether this client's attachments let it open the server Pane `pane`.
        #[cfg(test)]
        pub(crate) fn permits(&self, pane: Id) -> bool {
            self.attachments.permit(pane).is_some()
        }

        /// Whether this binding presents the retained copy rather than the server's inventory.
        pub(crate) const fn presents_retained_copy(&self) -> bool {
            self.standing_in
        }

        pub(crate) fn available_workspaces(&self) -> Vec<AvailableWorkspace> {
            self.latest
                .iter()
                .flat_map(|inventory| &inventory.workspaces)
                .filter_map(|workspace| {
                    let local = self.local(workspace.id);
                    (self.connected || local.is_some()).then(|| AvailableWorkspace {
                        core: workspace.id,
                        name: workspace.name.clone(),
                        pinned: workspace.pinned_directory.is_some(),
                        local,
                    })
                })
                .collect()
        }
        /// This client's exact approved close still owns an unresolved Original Operation.
        /// Published deletion can retire the view; the edit owner outlives its window.
        pub(crate) fn optimistically_closing(&self, local: WorkspaceId) -> bool {
            let Some(facts) = self.facts(local) else {
                return false;
            };
            let core = self.edits.canonical(facts.core);
            if self
                .edits
                .pending
                .borrow()
                .closing_workspace(core, self.latest.as_ref())
            {
                return true;
            }
            // A validated committed close can precede acknowledgement. Its transport stays
            // owned even when published deletion has retired the view or the route disconnects.
            let transport = self.edits.transport().snapshot();
            transport.pending
                && transport
                    .pending_operation
                    .as_ref()
                    .is_some_and(|mutation| super::pending::closes_workspace(mutation, core))
        }

        pub(crate) fn latest_inventory(&self) -> Option<&Inventory> {
            self.latest.as_ref()
        }

        /// Names the presentation this binding is.
        pub(crate) fn identify(&mut self, owner: Rc<dyn WorkspaceOwner>) {
            self.owner = Some(owner);
        }

        /// The presentation this binding is, once its connection names it.
        pub(crate) fn owner(&self) -> Option<OwnerId> {
            self.owner.as_ref()?.owner()
        }

        /// Whether `workspace` presents a creation the server hasn't confirmed yet.
        pub(crate) fn is_provisional(&self, workspace: WorkspaceId) -> bool {
            self.facts(workspace)
                .is_some_and(|facts| self.edits.provisional(facts.core))
        }

        /// Names `workspace` in this client's Workspace order, once the server has published it.
        /// A provisional Workspace has no reference yet.
        pub(crate) fn workspace_reference(
            &self,
            workspace: WorkspaceId,
        ) -> Option<spaceterm_core::workspace_order::WorkspaceReference> {
            let owner = self.owner()?;
            let id = self.edits.canonical(self.facts(workspace)?.core);
            self.latest
                .as_ref()?
                .workspaces
                .iter()
                .any(|published| published.id == id)
                .then_some(spaceterm_core::workspace_order::WorkspaceReference {
                    owner,
                    workspace: id,
                })
        }

        /// The Git facts the server read for the directories its Workspaces show.
        pub(crate) const fn repositories(&self) -> &super::CoreRepositories {
            &self.repositories
        }

        /// Whether this client is connected to the server now.
        pub(crate) const fn connected(&self) -> bool {
            self.connected
        }

        /// The server Workspace one local Workspace presents, as the server published it last.
        /// Live facts such as a Pane's confirmed directory can change without a membership
        /// revision, so this reads the latest inventory rather than the applied one.
        pub(crate) fn core_workspace(&self, local: WorkspaceId) -> Option<&CoreWorkspace> {
            let core = self.facts(local)?.core;
            self.latest
                .as_ref()?
                .workspaces
                .iter()
                .find(|workspace| workspace.id == core)
        }
        pub(crate) fn attachments_changeable(&self) -> bool {
            self.attachments.changeable()
                && (self.retained_views.is_none() || self.saved_views.is_some())
        }
        pub(crate) fn attach(&mut self, core: Id) -> Result<(), WorkspaceAttachmentFailure> {
            if !self.connected || !self.attachments_changeable() {
                return Err(WorkspaceAttachmentFailure::Unchanged);
            }
            match self.attachments.attach(core) {
                Ok(true) => Ok(()),
                Ok(false) => Err(WorkspaceAttachmentFailure::Unchanged),
                Err(_) => Err(if self.attachments.changeable() {
                    WorkspaceAttachmentFailure::Unchanged
                } else {
                    WorkspaceAttachmentFailure::Uncertain
                }),
            }
        }
        pub(crate) fn detach(
            &mut self,
            local: WorkspaceId,
        ) -> Result<(), WorkspaceAttachmentFailure> {
            if !self.attachments_changeable() {
                return Err(WorkspaceAttachmentFailure::Unchanged);
            }
            let core = self
                .facts(local)
                .ok_or(WorkspaceAttachmentFailure::Unchanged)?
                .core;
            self.attachments.detach(core).map_err(|_| {
                if self.attachments.changeable() {
                    WorkspaceAttachmentFailure::Unchanged
                } else {
                    WorkspaceAttachmentFailure::Uncertain
                }
            })
        }

        pub(crate) fn retain_client_views(&mut self, core: MachineConnection) {
            self.retained_views =
                Some(crate::ui::client_view_state::RetainedClientViews::new(core));
        }

        /// Completes once the saved arrangement the first inventory waits for has been read,
        /// or at once when this client retains none.
        pub(crate) fn client_views_read(&self) -> impl std::future::Future<Output = ()> + 'static {
            let read = self
                .retained_views
                .as_ref()
                .map(crate::ui::client_view_state::RetainedClientViews::read);
            async move {
                if let Some(read) = read {
                    read.await;
                }
            }
        }

        /// Wait for the saved arrangement before applying the first inventory.
        pub(crate) fn prepare_client_views(
            &mut self,
        ) -> Result<bool, crate::machine_connection::CoreError> {
            if self.saved_views.is_some() || self.retained_views.is_none() {
                return Ok(true);
            }
            match self
                .retained_views
                .as_ref()
                .and_then(|views| views.loaded())
            {
                Some(Ok(saved)) => {
                    if let Some(attachments) = self
                        .retained_views
                        .as_ref()
                        .and_then(|views| views.attachments())
                    {
                        self.attachments = attachments?;
                    } else {
                        return Ok(false);
                    }
                    if let Some(restarts) = self
                        .retained_views
                        .as_ref()
                        .and_then(|views| views.pane_restarts())
                    {
                        *self
                            .sessions
                            .restart_causes
                            .lock()
                            .unwrap_or_else(|e| e.into_inner()) = restarts;
                    }
                    self.saved_selection = self
                        .retained_views
                        .as_ref()
                        .and_then(|views| views.selection());
                    self.saved_views = Some(saved);
                    self.redistribute_saved_views();
                    Ok(true)
                }
                Some(Err(error)) => Err(error),
                None => Ok(false),
            }
        }

        /// This client's saved arrangement of `workspace`: its saved Tab order and Pane Layouts.
        pub(crate) fn saved_arrangement(
            &self,
            workspace: &spaceterm_core::hierarchy::Workspace,
        ) -> Option<spaceterm_core::client_view::WorkspaceView> {
            self.saved_views
                .as_ref()?
                .workspaces
                .iter()
                .find(|view| view.workspace == workspace.id)
                .cloned()
        }

        /// Moves each saved Tab view to the Workspace that holds its Tab in the server's live
        /// inventory. A Tab keeps its identity when it moves, as when the upgrade to Workspace
        /// Groups split a Workspace by Worktree, so its Layout and ratios follow it to its new
        /// Workspace, detached or not, before saving its old Workspace's arrangement drops it.
        fn redistribute_saved_views(&mut self) {
            if self.standing_in {
                return;
            }
            let Some(inventory) = self.latest.as_ref() else {
                return;
            };
            if let Some(view) = self.saved_views.as_mut() {
                redistribute_tab_views(view, inventory);
            }
        }

        pub(crate) fn save_arrangements(
            &mut self,
            mut view: spaceterm_core::client_view::ClientView,
        ) {
            // Presentation identities and optimistic removals are never retained as membership.
            if self.edits.has_pending() {
                return;
            }
            // Detached Workspaces keep their arrangement until explicitly reattached.
            if let Some(previous) = self.saved_views.as_ref() {
                for saved in &previous.workspaces {
                    if !view
                        .workspaces
                        .iter()
                        .any(|v| v.workspace == saved.workspace)
                        && self
                            .latest
                            .as_ref()
                            .is_some_and(|i| i.workspaces.iter().any(|w| w.id == saved.workspace))
                    {
                        view.workspaces.push(saved.clone());
                    }
                }
            }
            if self.revision.is_none()
                || (self.saved_views.is_none() && self.retained_views.is_some())
                || self.last_saved_view.as_ref() == Some(&view)
            {
                return;
            }
            if let Some(retained) = &self.retained_views {
                retained.save(view.clone());
            }
            #[cfg(test)]
            {
                self.written_view = Some(view.clone());
            }
            self.saved_views = Some(view.clone());
            self.last_saved_view = Some(view);
        }

        /// Whether a Pane of this Machine was explicitly selected in this window. Only such a
        /// selection is the person's, so only it replaces the one a previous launch left.
        pub(crate) fn selected_explicitly(&self) -> bool {
            self.sessions.selected.get()
        }

        /// The Workspace, Tab and Focused Pane this client last presented from this Machine.
        pub(crate) const fn saved_selection(
            &self,
        ) -> Option<spaceterm_core::client_view::Selection> {
            self.saved_selection
        }

        /// Retains `selection` as what this client presents from this Machine now. A provisional
        /// Workspace, Tab or Pane has no server identity yet, so nothing is retained for it, and
        /// nothing is retained before the saved selection is read, which it would replace.
        pub(crate) fn save_selection(&mut self, selection: spaceterm_core::client_view::Selection) {
            if self.edits.has_pending()
                || (self.saved_views.is_none() && self.retained_views.is_some())
            {
                return;
            }
            if let Some(retained) = &self.retained_views {
                retained.save_selection(selection);
            }
            self.saved_selection = Some(selection);
        }

        /// The arrangement this process last wrote to this client's storage.
        #[cfg(test)]
        pub(crate) const fn written_view(
            &self,
        ) -> Option<&spaceterm_core::client_view::ClientView> {
            self.written_view.as_ref()
        }

        /// Reads `view` as the arrangement this client's storage holds, as a relaunched client
        /// reads it before its first inventory.
        #[cfg(test)]
        pub(crate) fn read_saved_view_for_test(
            &mut self,
            view: spaceterm_core::client_view::ClientView,
        ) {
            self.saved_views = Some(view);
            self.redistribute_saved_views();
        }

        #[cfg(test)]
        pub(crate) fn retain_selection_for_test(
            &mut self,
            selection: spaceterm_core::client_view::Selection,
        ) {
            self.saved_selection = Some(selection);
        }

        pub(crate) fn take_view_error(&mut self) -> Option<ArrangementUnavailable> {
            if self.view_error_reported {
                return None;
            }
            let retained = self.retained_views.as_ref()?;
            let notice = if !self.attachments.changeable() {
                ArrangementUnavailable::Write
            } else if let Some(error) = self.attachment_error {
                ArrangementUnavailable::reading(error)
            } else if let Some(error) = retained.attachments().and_then(Result::err) {
                ArrangementUnavailable::reading(error)
            } else if let Some(error) = retained.read_error() {
                ArrangementUnavailable::reading(error)
            } else if retained.error().is_some() {
                ArrangementUnavailable::Write
            } else {
                return None;
            };
            self.view_error_reported = true;
            Some(notice)
        }

        pub(crate) fn flush_client_views(&mut self) {
            self.retained_views.take();
        }

        pub(crate) fn worktree_status(
            &self,
            workspace: Id,
            repository: Option<&Path>,
        ) -> Option<&'static str> {
            if !self.pending || !self.connected {
                return None;
            }
            match self.pending_operation.as_ref() {
                Some(Mutation::Worktree(spaceterm_core::worktree::Operation::Create {
                    workspace: target,
                    ..
                })) if *target == workspace => Some("Creating Worktree…"),
                Some(Mutation::Worktree(spaceterm_core::worktree::Operation::Remove {
                    root,
                    ..
                })) if repository == Some(root.as_path()) => Some("Removing Worktree…"),
                _ => None,
            }
        }
        /// What `workspace`'s sidebar row says in place of its directory, if anything.
        ///
        /// Ordinary name and pin edits project their values immediately. Worktree operations
        /// retain their progress, "Stopped" follows the person's Stop, and "Not connected" waits
        /// for an established connection loss. An announced SpaceTerm Core restart shows
        /// nothing, because the title bar owns update progress.
        pub(crate) fn row_status(
            &self,
            workspace: Id,
            repository: Option<&Path>,
        ) -> Option<WorkspaceRowStatus> {
            if let Some(text) = self.worktree_status(workspace, repository) {
                return Some(WorkspaceRowStatus::progress(text));
            }
            match self.edits.editability() {
                // The person stopped the server, so its rows say so quietly: nothing failed.
                WorkspaceEditability::Offline
                    if self.connection_error == Some(spaceterm_core::CoreError::Stopped) =>
                {
                    Some(WorkspaceRowStatus::progress("Stopped"))
                }
                WorkspaceEditability::Offline
                    if self.connection_error.is_some() || self.standing_in =>
                {
                    Some(WorkspaceRowStatus {
                        text: "Not connected",
                        warning: true,
                    })
                }
                _ => None,
            }
        }
        pub(crate) const fn sessions(&self) -> &WorkspacePaneSessions {
            &self.sessions
        }

        pub(crate) fn edits(&self) -> WorkspaceEditSource {
            self.edits.clone()
        }

        pub(crate) fn editability(&self) -> WorkspaceEditability {
            self.edits.editability()
        }

        pub(crate) fn batch_kill_blocker(&self, facts: &WorkspaceFacts) -> Option<&'static str> {
            let editability = self.editability();
            if !self.edits.transport().availability().0 {
                Some(WorkspaceEditability::Offline.explanation())
            } else if !editability.available() {
                Some(editability.explanation())
            } else if !facts.confirmed
                || self
                    .latest
                    .as_ref()
                    .is_none_or(|inventory| inventory.close.is_none())
            {
                Some("Wait for SpaceTerm to check its Terminal Sessions, then try again.")
            } else {
                None
            }
        }

        /// Whether a new edit can go to the server now: its connection is up, its first
        /// inventory is read and reconciled, and this client's retained views are applied, so an
        /// accepted creation is attached to a view that a later reading won't replace.
        pub(crate) fn accepts_edits(&self) -> bool {
            self.editability().available()
                && self.latest.is_some()
                && (self.saved_views.is_some() || self.retained_views.is_none())
        }

        /// Waits for a reconnect or exact creation identities before capturing destructive approval.
        pub(crate) fn defer_close(
            &self,
            intent: WorkspaceCloseIntent,
        ) -> Result<bool, WorkspaceRefusalReason> {
            let restarting = self.edits.follow_restart().is_some();
            if (!self.edits.transport().availability().0 || self.edits.restart_expired())
                && !restarting
            {
                return Err(WorkspaceRefusalReason::Offline);
            }
            self.edits.pending.borrow_mut().defer_close(intent)
        }

        pub(crate) fn take_close_intent(&self) -> Option<WorkspaceCloseIntent> {
            if self.edits.follow_restart().is_some() || !self.edits.transport().availability().0 {
                return None;
            }
            self.edits.pending.borrow_mut().take_close_intent()
        }

        pub(crate) fn repeat_close(
            &self,
            target: MachineCloseTarget,
        ) -> Result<bool, WorkspaceRefusalReason> {
            self.edits.pending.borrow_mut().repeat_close(target)
        }

        /// Takes the queued close of exactly `core` and `local` once it may resume, as
        /// [`Self::take_close_intent`] would hand it over, so a repeat request resumes it.
        pub(crate) fn take_close_intent_for(
            &self,
            core: MachineCloseTarget,
            local: CloseTarget,
        ) -> Option<WorkspaceCloseIntent> {
            if self.edits.follow_restart().is_some() || !self.edits.transport().availability().0 {
                return None;
            }
            self.edits
                .pending
                .borrow_mut()
                .take_close_intent_for(core, local)
        }

        /// Captures what closing `target` ends, as the server reported it last. The capture is
        /// what a person reviews and what a confirmed close submits; nothing rebuilds it later.
        pub(crate) fn close_approval(
            &self,
            target: MachineCloseTarget,
        ) -> Result<WorkspaceCloseApproval, WorkspaceCloseUnavailable> {
            let editability = self.editability();
            if !editability.available() {
                return Err(WorkspaceCloseUnavailable::Edits(editability.into()));
            }
            let inventory = self
                .latest
                .as_ref()
                .ok_or(WorkspaceCloseUnavailable::Unreported)?;
            let workspace = target_workspace(inventory, target)
                .filter(|_| target_exists(inventory, target))
                .ok_or(WorkspaceCloseUnavailable::Missing)?;
            // Membership exists, so a missing confirmation means the server has not reported the
            // live Sessions a person would be approving.
            let confirmation = inventory
                .close_confirmation(target)
                .ok_or(WorkspaceCloseUnavailable::Unreported)?;
            let scope = match target {
                _ if confirmation.removes_workspace => WorkspaceCloseScope::Workspace,
                MachineCloseTarget::Pane { .. } => WorkspaceCloseScope::Pane,
                MachineCloseTarget::Tab { .. } => WorkspaceCloseScope::Tab,
                MachineCloseTarget::KillWorkspace { .. } => WorkspaceCloseScope::Workspace,
            };
            Ok(WorkspaceCloseApproval {
                target,
                scope,
                running_work: inventory.close_would_end_work(target) == Some(true),
                workspace: workspace.name.clone(),
                tabs: workspace
                    .tabs
                    .iter()
                    .filter(|tab| {
                        tab.panes.iter().any(|pane| {
                            confirmation
                                .panes
                                .iter()
                                .any(|confirmed| confirmed.id == pane.id)
                        })
                    })
                    .count(),
                confirmation,
                controls: inventory.close.as_ref().map(|live| live.controls.clone()),
            })
        }

        /// Whether what an approval would end and remove is still exactly what the server
        /// reports now.
        pub(crate) fn close_state(&self, approval: &WorkspaceCloseApproval) -> WorkspaceCloseState {
            approval.state_in(self.latest.as_ref())
        }

        /// The title of the notice that replaces a confirmation of `approval` because what it
        /// ends changed. A Terminal Session that ended in a Pane it names, as a shell's own exit
        /// ends one, is no other client's change, so that notice names no other client. Any other
        /// change, such as a Pane that joined or a new Terminal Session, keeps the title that
        /// names another client.
        pub(crate) fn changed_close_title(
            &self,
            approval: &WorkspaceCloseApproval,
        ) -> &'static str {
            let approved = &approval.confirmation;
            let ended_only = self
                .latest
                .as_ref()
                .and_then(|inventory| inventory.close_confirmation(approval.target))
                .is_some_and(|current| {
                    current.boot == approved.boot
                        && current.removes_tab == approved.removes_tab
                        && current.removes_workspace == approved.removes_workspace
                        && current.panes.len() == approved.panes.len()
                        && current.panes.iter().all(|now| {
                            approved.panes.iter().any(|then| {
                                now.id == then.id
                                    && (now.session.is_none() || now.session == then.session)
                            })
                        })
                });
            if ended_only {
                approval.scope_changed_title()
            } else {
                approval.changed_title()
            }
        }

        /// Asks the server to end exactly what a person approved. `local` is the target a fresh
        /// review reopens if the server finds the approval stale, and `consent` how the person
        /// approved it.
        pub(crate) fn close(
            &mut self,
            approval: WorkspaceCloseApproval,
            local: CloseTarget,
            consent: CloseConsent,
        ) -> WorkspaceSubmission {
            self.close_after_input(approval, local, consent, Vec::new())
        }

        pub(crate) fn close_after_input(
            &mut self,
            approval: WorkspaceCloseApproval,
            local: CloseTarget,
            consent: CloseConsent,
            submitting_lines: Vec<async_channel::Receiver<()>>,
        ) -> WorkspaceSubmission {
            let result = self.edits.enqueue(
                Mutation::Close {
                    target: approval.target,
                    confirmation: approval.confirmation,
                },
                None,
                None,
                Some(SubmittedClose {
                    local,
                    consent,
                    submitting_lines,
                    repeats: 0,
                }),
            );
            match result {
                Ok(()) => {
                    self.record_submission();
                    WorkspaceSubmission::Submitted
                }
                Err(reason) => WorkspaceSubmission::Refused(reason),
            }
        }

        /// Submits already reviewed targets through the same pending close pipeline. The batch
        /// owns the answer so a refusal can be presented alongside the other outcomes.
        pub(crate) fn close_for_batch(
            &mut self,
            approval: WorkspaceCloseApproval,
            owner: OutcomeTicket,
        ) -> Result<
            async_channel::Receiver<Result<RetainedOutcome, WorkspaceRefusalReason>>,
            WorkspaceRefusalReason,
        > {
            let completion = self.edits.submit_owned(
                Mutation::Close {
                    target: approval.target,
                    confirmation: approval.confirmation,
                },
                owner,
            )?;
            self.record_submission();
            Ok(completion)
        }

        /// Why a Workspace Group edit can't go to this Core now. Rename Group and Ungroup change
        /// every Core holding the Group or none, so a Group edit goes over a live connection
        /// only: during an announced restart it is refused rather than queued, so no Core
        /// applies it after another Core's copy already moved on.
        pub(crate) fn group_edit_blocker(&self) -> Option<&'static str> {
            self.edits.live_blocker()
        }

        /// Holds this Core's edits for one Workspace Group edit, or says why it can't now. A
        /// Group edit holds every Core it changes before it sends anything, so a Core that is
        /// busy finishing another edit holds the whole change rather than refusing its part.
        pub(crate) fn reserve_group_edits(&self) -> Result<EditReservation, &'static str> {
            self.edits.reserve()
        }

        /// Submits one Workspace Group edit whose answer `owner` presents beside the other edits
        /// it sent, as a batch Kill presents its closes. It goes to the Core now under
        /// `reservation`, or is refused for [`Self::group_edit_blocker`]'s reason: it never waits
        /// for a turn another holder's copy of the edit did not wait for.
        pub(crate) fn submit_group_edit(
            &mut self,
            mutation: Mutation,
            owner: OutcomeTicket,
            reservation: &EditReservation,
        ) -> Result<
            async_channel::Receiver<Result<RetainedOutcome, WorkspaceRefusalReason>>,
            &'static str,
        > {
            let completion = self.edits.submit_live(mutation, owner, reservation)?;
            self.record_submission();
            Ok(completion)
        }

        /// The oldest failed Worktree operation still to present, and its alert's presentation.
        /// It stays until [`Self::take_worktree_failure`].
        pub(crate) fn next_worktree_failure(&self) -> Option<(WorktreeFailure, OutcomeNotice)> {
            let failure = self.worktree_failures.front()?.clone();
            let notice = self.notice([failure.sequence]);
            Some((failure, notice))
        }
        pub(crate) fn take_worktree_failure(&mut self) -> Option<WorktreeFailure> {
            let failure = self.worktree_failures.pop_front()?;
            self.hand(failure.sequence);
            Some(failure)
        }

        /// Records that an admitted alert presents `sequence` until the person answers it.
        fn hand(&self, sequence: u64) {
            if sequence == FORGOTTEN || !self.edits.acknowledged.borrow().contains(&sequence) {
                self.handed.borrow_mut().insert(sequence);
            }
        }

        /// The alert presentation of these unseen outcomes.
        fn notice(&self, sequences: impl Into<Rc<[u64]>>) -> OutcomeNotice {
            OutcomeNotice {
                source: self.edits.clone(),
                sequences: sequences.into(),
                forgotten: None,
                handed: Rc::clone(&self.handed),
                handed_over: Rc::default(),
            }
        }

        /// The oldest close the server refused as stale, with the local target this process
        /// asked to close when it is the one that asked, and its alert's presentation. A
        /// recovered answer names no local target. It stays until [`Self::take_stale_close`].
        /// When running work in this client's own unchanged Panes refused it rather than another
        /// client's change, it also carries what the refusal proved the close would end.
        pub(crate) fn next_stale_close(
            &self,
        ) -> Option<(
            MachineCloseTarget,
            Option<CloseTarget>,
            OutcomeNotice,
            Option<spaceterm_core::hierarchy::CloseConfirmation>,
        )> {
            let close = self.stale_closes.front()?;
            Some((
                close.core,
                close.local,
                self.notice([close.sequence]),
                close.working.clone(),
            ))
        }
        pub(crate) fn take_stale_close(
            &mut self,
        ) -> Option<(MachineCloseTarget, Option<CloseTarget>)> {
            let close = self.stale_closes.pop_front()?;
            self.hand(close.sequence);
            Some((close.core, close.local))
        }

        pub(crate) const fn review(&self) -> Option<&WorkspaceCloseReview> {
            self.review.as_ref()
        }

        pub(crate) fn begin_review(&mut self, review: WorkspaceCloseReview) {
            self.review = Some(review);
        }

        /// Ends the review with `generation`, returning it once.
        pub(crate) fn end_review(&mut self, generation: u64) -> Option<WorkspaceCloseReview> {
            self.review
                .take_if(|review| review.generation == generation)
        }

        pub(crate) fn facts(&self, workspace: WorkspaceId) -> Option<&WorkspaceFacts> {
            self.workspaces.get(&workspace)
        }

        /// The Workspace Groups this client presents on this Machine: those of its attached
        /// Workspaces in the inventory the server published last. `None` until a live
        /// inventory has arrived, since a retained copy may be out of date.
        pub(crate) fn presented_groups(&self) -> Option<BTreeSet<Id>> {
            if !self.connected || self.standing_in {
                return None;
            }
            Some(
                self.latest
                    .as_ref()?
                    .workspaces
                    .iter()
                    .filter(|workspace| self.attachments.is_attached(workspace.id))
                    .filter_map(|workspace| workspace.group.as_ref().map(|group| group.id))
                    .collect(),
            )
        }

        pub(crate) fn contains_workspace(&self, workspace: WorkspaceId) -> bool {
            self.workspaces.contains_key(&workspace)
        }

        pub(crate) fn local(&self, core: Id) -> Option<WorkspaceId> {
            self.workspaces.iter().find_map(|(&workspace, facts)| {
                (self.edits.canonical(facts.core) == core).then_some(workspace)
            })
        }

        pub(crate) fn register(&mut self, workspace: WorkspaceId, facts: WorkspaceFacts) {
            self.workspaces.insert(workspace, facts);
        }

        pub(crate) fn forget(&mut self, workspace: WorkspaceId) {
            if let Some(facts) = self.workspaces.remove(&workspace) {
                self.edits.retire_alias(facts.core);
            }
        }

        /// The refused same-field edit to present, once this client can name the Workspace it
        /// belongs to. Until then the draft waits here; it is never dropped.
        fn presentable_conflict_index(&self) -> Option<usize> {
            self.conflicts
                .iter()
                .position(|pending| self.local(pending.workspace).is_some())
        }

        /// Leaves ownership and admission capacity here until the notice is admitted. Draft
        /// review's presentation records it.
        pub(crate) fn next_conflict(&self) -> Option<(WorkspaceConflict, OutcomeNotice)> {
            let pending = &self.conflicts[self.presentable_conflict_index()?];
            Some((
                WorkspaceConflict {
                    workspace: self.local(pending.workspace)?,
                    field: pending.field,
                    reviewed_version: pending.reviewed_version,
                    draft: pending.draft.clone(),
                    authoritative: pending.authoritative.clone(),
                },
                self.notice([pending.sequence]),
            ))
        }

        pub(crate) fn take_conflict(&mut self) -> Option<WorkspaceConflict> {
            let index = self.presentable_conflict_index()?;
            let pending = self.conflicts.remove(index)?;
            self.hand(pending.sequence);
            let workspace = self.local(pending.workspace)?;
            self.edits.pending.borrow_mut().release_conflicts(1);
            Some(WorkspaceConflict {
                workspace,
                field: pending.field,
                reviewed_version: pending.reviewed_version,
                draft: pending.draft,
                authoritative: pending.authoritative,
            })
        }

        /// The oldest refusal to present, and its alert's presentation of exactly the outcomes
        /// it stands for. It stays until [`Self::take_refusal`].
        pub(crate) fn next_refusal(&self) -> Option<(WorkspaceRefusal, OutcomeNotice)> {
            let (refusal, refused) = self.refusals.front()?;
            Some((*refusal, self.notice(refused.as_slice())))
        }
        pub(crate) fn take_refusal(&mut self) -> Option<WorkspaceRefusal> {
            let (refusal, refused) = self.refusals.pop_front()?;
            for sequence in refused {
                self.hand(sequence);
            }
            Some(refusal)
        }

        /// The notice that the bound forgot some outcomes nobody saw. It stays until
        /// [`Self::take_forgotten`].
        pub(crate) fn next_forgotten(&self) -> Option<OutcomeNotice> {
            Some(OutcomeNotice {
                forgotten: Some(self.forgotten?),
                ..self.notice([])
            })
        }
        pub(crate) fn take_forgotten(&mut self) -> Option<u64> {
            let total = self.forgotten.take()?;
            self.hand(FORGOTTEN);
            Some(total)
        }

        pub(crate) const fn connection_error(&self) -> Option<spaceterm_core::CoreError> {
            self.connection_error
        }

        /// How many connection attempts have failed, as the connection last published.
        pub(crate) const fn failed_attempts(&self) -> u64 {
            self.failed_attempts
        }

        /// Asks the server connection to reconnect now instead of after its delay.
        pub(crate) fn retry_connection(&self) {
            self.edits.retry();
        }

        /// Wakes now, after each change the server connection publishes, and after each edit
        /// this window queues.
        pub(crate) fn subscribe(&self) -> WorkspaceEditNotifications {
            self.edits.notifications()
        }

        /// Reads the server's answer and its inventory together, and reports both.
        ///
        /// Each unseen answer is taken by one surface and presented once, across windows and
        /// relaunches. An answer recovered after a relaunch still reports the draft
        /// it rejected, because that draft is a person's work; only an answer this process asked
        /// for reports an acceptance the window may act on, so a publication from another client
        /// never moves the Active Workspace, Tab, or Pane.
        #[cfg(test)]
        pub(crate) fn poll(&mut self) -> WorkspacePoll {
            self.poll_with(&spaceterm_core::attachments::OtherMachines::default())
        }

        /// [`Self::poll`], where `elsewhere` is what this client presents on its other Machines,
        /// so a Group that spans Machines shows a new member here too (ADR 0068).
        pub(crate) fn poll_with(
            &mut self,
            elsewhere: &spaceterm_core::attachments::OtherMachines,
        ) -> WorkspacePoll {
            if let Some(core) = self.sessions.opener.connection() {
                *self.edits.machine.borrow_mut() = Some(core);
            }
            let (snapshot, standing_in) = self.edits.read();
            // Every Pane the Machine lists names its account, whichever Workspaces this client
            // presents, so a Pane started next is named from it at once.
            for published in snapshot
                .inventory
                .iter()
                .flat_map(|inventory| &inventory.workspaces)
                .flat_map(|workspace| &workspace.tabs)
                .flat_map(|tab| &tab.panes)
                .filter_map(|pane| pane.presentation.as_deref())
            {
                self.sessions.learn_account(published);
            }
            if snapshot.connected
                && !standing_in
                && let Some(inventory) = &snapshot.inventory
                && let Some(facts) = self
                    .edits
                    .machine
                    .borrow()
                    .as_ref()
                    .and_then(|core| core.update_facts())
            {
                let mut causes = self
                    .sessions
                    .restart_causes
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                crate::terminal::core_session::restart::observe_panes(
                    &mut causes,
                    inventory,
                    &facts.running,
                );
                if let Some(retained) = &self.retained_views {
                    retained.save_pane_restarts(causes.clone());
                }
            }
            let mut poll = WorkspacePoll::default();
            if self.standing_in != standing_in {
                // The server's first inventory after the retained copy initializes attachments
                // and opens Panes even when its revision is the copy's.
                if !standing_in {
                    self.revision = None;
                }
                self.standing_in = standing_in;
                poll.changed = true;
            }
            let revision = |inventory: &Inventory| (inventory.revision, snapshot.shared_tab_order);
            if let Some(inventory) = snapshot
                .inventory
                .as_ref()
                .filter(|inventory| self.revision != Some(revision(inventory)))
                .filter(|_| standing_in)
            {
                // The retained copy names only what the server last confirmed, so it never
                // initializes or reconciles attachments.
                self.revision = Some(revision(inventory));
                poll.changed = true;
            } else if let Some(inventory) = snapshot
                .inventory
                .as_ref()
                .filter(|inventory| self.revision != Some(revision(inventory)))
            {
                // A new client's first view presents the server's first Workspace. Retained
                // choices, including a deliberately empty view, always win.
                let initial = inventory.workspaces.first().map(|workspace| workspace.id);
                match self
                    .attachments
                    .initialize_with(inventory, initial, elsewhere)
                {
                    Ok(true) => poll.initial = initial,
                    Ok(false) => {}
                    Err(error) => {
                        self.attachment_error = Some(error);
                        return poll;
                    }
                }
                self.revision = Some(revision(inventory));
                self.attachment_facts = Some((facts_revision(inventory), elsewhere.clone()));
                poll.changed = true;
            } else if let Some(inventory) = snapshot
                .inventory
                .as_ref()
                .filter(|inventory| {
                    self.attachment_facts != Some((facts_revision(inventory), elsewhere.clone()))
                })
                .filter(|_| !standing_in)
            {
                // Git facts, or another Machine's presentation, that arrive after a new
                // Workspace can still attach it.
                self.attachment_facts = Some((facts_revision(inventory), elsewhere.clone()));
                match self.attachments.reconcile_with(inventory, elsewhere) {
                    Ok(attached) => poll.changed |= attached,
                    Err(error) => {
                        self.attachment_error = Some(error);
                        return poll;
                    }
                }
            }
            let completed = self.edits.pending.borrow_mut().take_completions();
            for completion in completed {
                // An answer some surface already holds is presented there.
                if completion.outcome.outcome.needs_presentation()
                    && !self.edits.hold(completion.outcome.sequence)
                {
                    continue;
                }
                // Attachment authority records only server identities, never provisional ones.
                // New Worktree creates a Workspace too, which its creator presents.
                if let RetainedOutcome {
                    mutation:
                        Mutation::CreateWorkspace { .. }
                        | Mutation::Worktree(spaceterm_core::worktree::Operation::Create { .. }),
                    outcome: Outcome::Accepted { target },
                    ..
                } = &completion.outcome
                    && let Err(error) = self.attachments.attach(*target)
                {
                    self.attachment_error = Some(error);
                }
                self.settle(
                    &completion.outcome,
                    completion.inventory.as_ref(),
                    !completion.optimistic,
                    completion.close.as_ref(),
                    &mut poll,
                );
                poll.changed = true;
            }
            if std::mem::take(&mut self.edits.pending.borrow_mut().disconnected) {
                if !self
                    .refusals
                    .iter()
                    .any(|(refusal, _)| *refusal == WorkspaceRefusal::Disconnected)
                {
                    self.refusals
                        .push_back((WorkspaceRefusal::Disconnected, Vec::new()));
                }
                poll.changed = true;
            }
            self.pending_operation
                .clone_from(&snapshot.pending_operation);
            if self.connection_error != snapshot.error
                || self.failed_attempts != snapshot.failed_attempts
            {
                self.connection_error = snapshot.error;
                self.failed_attempts = snapshot.failed_attempts;
                poll.changed = true;
            }
            if self.connected != snapshot.connected || self.pending != snapshot.pending {
                self.connected = snapshot.connected;
                self.pending = snapshot.pending;
                poll.changed = true;
            }
            // Each unseen answer is presented once, from this run or an earlier one, by the
            // surface that holds it. The server's own inventory names what a draft review shows.
            if !standing_in && snapshot.inventory.is_some() {
                // The bound forgot some outcomes nobody saw. One notice says so.
                if self.forgotten.is_none()
                    && snapshot.forgotten
                        > snapshot
                            .forgotten_presented
                            .max(self.edits.forgotten_acknowledged.get())
                    && self.edits.hold(FORGOTTEN)
                {
                    self.forgotten = Some(snapshot.forgotten);
                    poll.changed = true;
                }
                for outcome in &snapshot.unseen {
                    if !self.edits.hold(outcome.sequence) {
                        continue;
                    }
                    // The answer and the authoritative values come from one snapshot, so a
                    // conflict never names a value an accepted edit has already replaced.
                    self.settle(outcome, snapshot.inventory.as_ref(), false, None, &mut poll);
                    poll.changed = true;
                }
            }
            // Live Session facts and Pane directories change without a membership revision, so
            // the latest reading is kept whether or not membership changed, and repaints the rows
            // that read it.
            if snapshot.inventory.is_some() && self.latest != snapshot.inventory {
                self.latest.clone_from(&snapshot.inventory);
                self.redistribute_saved_views();
                poll.changed = true;
            }
            if self.retains_copies
                && !standing_in
                && let Some(inventory) = &snapshot.inventory
            {
                let copy = RetainedInventory::retain(inventory);
                // Only a change of Workspaces, Tabs, Panes, Splits or names is written.
                if self
                    .saved
                    .as_ref()
                    .is_none_or(|saved| !saved.same_structure(&copy))
                {
                    if let Some(views) = &self.retained_views {
                        views.save_inventory(copy.clone());
                    }
                    self.saved = Some(copy.clone());
                }
                if self.confirmed.as_ref() != Some(&copy) {
                    self.confirmed = Some(copy);
                }
            }
            if let Some(inventory) = &snapshot.inventory {
                // A batch can contain an older conflict for a Workspace removed by its latest
                // publication. Keep every other draft and release only the missing targets.
                let mut removed = Vec::new();
                self.conflicts.retain(|pending| {
                    let kept = inventory
                        .workspaces
                        .iter()
                        .any(|w| w.id == pending.workspace);
                    if !kept {
                        removed.push(pending.sequence);
                    }
                    kept
                });
                if !removed.is_empty() {
                    self.edits
                        .pending
                        .borrow_mut()
                        .release_conflicts(removed.len());
                    // The Missing refusal presents what happened to each draft.
                    for sequence in removed {
                        self.refuse(WorkspaceRefusal::Missing, sequence);
                    }
                    poll.changed = true;
                }
            }
            // Git facts carry their own revision, so a new reading reaches every view even when
            // membership is unchanged. Facts kept from before a disconnection stay presented as
            // last known.
            if let Some(inventory) = &snapshot.inventory
                && self
                    .repositories
                    .accept(inventory.repositories.as_ref(), std::time::Instant::now())
            {
                poll.changed = true;
            }
            if let Some(inventory) = snapshot.inventory {
                let projected = self.edits.pending.borrow_mut().project(inventory);
                if self.presentation.as_ref() != Some(&projected) {
                    self.presentation = Some(projected.clone());
                    poll.inventory = Some(projected);
                    poll.changed = true;
                }
            }
            // Creation takes its place when requested. The eventual acknowledgement substitutes
            // server identities and cannot move a newer Workspace, Tab, sidebar, Find or chooser.
            if let Some(presentation) = self.edits.pending.borrow_mut().take_presentation() {
                poll.accepted = Some(presentation);
            }
            poll
        }

        /// Presents one answer the server gave, against the inventory of the same snapshot. An
        /// answer that needs presenting is held for this window; one with nothing to present is
        /// recorded as presented.
        fn settle(
            &mut self,
            outcome: &RetainedOutcome,
            inventory: Option<&Inventory>,
            own: bool,
            close: Option<&SubmittedClose>,
            poll: &mut WorkspacePoll,
        ) {
            let sequence = outcome.sequence;
            match outcome.outcome {
                Outcome::Pending => {}
                Outcome::WorktreeFailed(error) => match &outcome.mutation {
                    Mutation::Worktree(operation) => {
                        self.worktree_failures.push_back(WorktreeFailure {
                            sequence,
                            operation: operation.clone(),
                            error,
                        });
                    }
                    _ => self.edits.presented(sequence),
                },
                // An accepted change reaches every client through the inventory, which names the
                // server's own identities rather than a reply this client could have lost. The
                // client that asked for a creation also opens it, once.
                Outcome::Accepted { target } => {
                    if let Some(close) = close.filter(|close| close.repeats > 0) {
                        poll.close_repeats = Some((close.local, close.repeats));
                    }
                    if own {
                        poll.accepted = Some(WorkspaceAcceptance {
                            mutation: outcome.mutation.clone(),
                            target,
                        });
                    }
                }
                Outcome::Conflict => {
                    if let Some(conflict) = inventory.and_then(|inventory| {
                        Self::conflicted(&outcome.mutation, inventory, sequence)
                    }) {
                        // Moving a completion into review keeps its place in the shared bound.
                        self.edits.pending.borrow_mut().retain_conflict();
                        self.conflicts.push_back(conflict);
                    } else {
                        // Another client removed the Workspace before this client could name
                        // it, as a relaunch can find. The draft has nowhere to go.
                        self.refuse(WorkspaceRefusal::Missing, sequence);
                    }
                }
                Outcome::Missing => self.refuse(WorkspaceRefusal::Missing, sequence),
                Outcome::Invalid => self.refuse(WorkspaceRefusal::Invalid, sequence),
                Outcome::Limit => self.refuse(WorkspaceRefusal::Limit, sequence),
                // New Terminal Sessions always need a fresh review. A Core restart can leave
                // the same Panes with no live Terminal Session to end.
                Outcome::StaleConfirmation => match &outcome.mutation {
                    Mutation::Close {
                        target,
                        confirmation,
                    } => {
                        // A restart can fence the close before its announcement reaches us.
                        // Retry only after a new boot, with exactly the same Panes and no new
                        // Terminal Session. The normal close path captures fresh confirmation.
                        // The person's confirmation named Sessions of the old boot, so a close
                        // they confirmed asks them again; a direct close of idle own work stays
                        // direct while it still is.
                        let unchanged = inventory
                            .and_then(|inventory| inventory.close_confirmation(*target))
                            .is_some_and(|current| {
                                current.boot != confirmation.boot
                                    && current.panes.iter().all(|pane| pane.session.is_none())
                                    && current
                                        .panes
                                        .iter()
                                        .map(|pane| pane.id)
                                        .collect::<BTreeSet<_>>()
                                        == confirmation
                                            .panes
                                            .iter()
                                            .map(|pane| pane.id)
                                            .collect::<BTreeSet<_>>()
                            });
                        let queued = unchanged
                            && close.is_some_and(|submitted| {
                                self.edits
                                    .pending
                                    .borrow_mut()
                                    .queue_close(WorkspaceCloseIntent {
                                        core: *target,
                                        local: submitted.local,
                                        keyboard: CloseKeyboard::Unknown,
                                        review: submitted.consent == CloseConsent::Confirmed,
                                    })
                                    .is_ok()
                            });
                        // An own close the host refused while everything it named is
                        // unchanged found running work, such as a command its own input started.
                        let working = confirmation.own_controls.as_ref().and_then(|reviewed| {
                            let inventory = inventory?;
                            let current = inventory
                                .close_confirmation(*target)
                                .filter(|current| current.same_targets(confirmation))?;
                            inventory
                                .close
                                .as_ref()
                                .is_some_and(|live| {
                                    reviewed
                                        .iter()
                                        .all(|control| live.controls.contains(control))
                                })
                                .then_some(current)
                        });
                        if queued {
                            self.edits.presented(sequence);
                        } else {
                            self.stale_closes.push_back(StaleClose {
                                core: *target,
                                local: close.map(|submitted| submitted.local),
                                sequence,
                                working,
                            });
                        }
                    }
                    _ => self.edits.presented(sequence),
                },
            }
        }

        /// Queues `refusal` for `sequence`, beside earlier outcomes refused for the same reason.
        fn refuse(&mut self, refusal: WorkspaceRefusal, sequence: u64) {
            match self
                .refusals
                .iter_mut()
                .find(|(queued, _)| *queued == refusal)
            {
                Some((_, refused)) => refused.push(sequence),
                None => self.refusals.push_back((refusal, vec![sequence])),
            }
        }

        /// The draft one refused same-field edit kept, beside the value the server holds in the
        /// snapshot that carried the refusal.
        fn conflicted(
            mutation: &Mutation,
            inventory: &Inventory,
            sequence: u64,
        ) -> Option<PendingConflict> {
            let authority = |core: Id| {
                inventory
                    .workspaces
                    .iter()
                    .find(|workspace| workspace.id == core)
            };
            match mutation {
                Mutation::RenameWorkspace {
                    workspace, name, ..
                } => Some(PendingConflict {
                    sequence,
                    workspace: *workspace,
                    field: WorkspaceField::Name,
                    reviewed_version: authority(*workspace)?.name_version,
                    draft: WorkspaceDraft::Name(name.clone()),
                    authoritative: SharedString::from(authority(*workspace)?.name.clone()),
                }),
                Mutation::PinWorkspace {
                    workspace,
                    directory,
                    ..
                } => Some(PendingConflict {
                    sequence,
                    workspace: *workspace,
                    field: WorkspaceField::PinnedDirectory,
                    reviewed_version: authority(*workspace)?.pin_version,
                    draft: WorkspaceDraft::Pin(directory.clone()),
                    authoritative: display_pin(authority(*workspace)?.pinned_directory.as_deref()),
                }),
                // Independent creations never conflict with each other, so the server answers
                // them with their own identities instead.
                Mutation::CreateWorkspace { .. }
                | Mutation::CreateTab { .. }
                | Mutation::SplitPane { .. }
                | Mutation::MovePane { .. }
                | Mutation::MergeTab { .. }
                | Mutation::ReorderTab { .. } => None,
                // A stale close is answered with its own outcome rather than a field conflict.
                Mutation::Close { .. } | Mutation::Worktree(_) => None,
                // Ending Sessions edits no field, and its refusals reach Settings directly.
                Mutation::EndAllSessions { .. } => None,
                // A Group edit presents its own answer beside the others it sent.
                Mutation::SetWorkspaceGroup { .. }
                | Mutation::RenameGroup { .. }
                | Mutation::Ungroup { .. } => None,
            }
        }

        /// Applies one server inventory to this client's own map, reporting what changed. The
        /// caller owns the local collections, so it performs the creations this plan names.
        pub(crate) fn plan(&self, inventory: &Inventory) -> Vec<WorkspacePlan> {
            let mut plan = Vec::new();
            for workspace in &inventory.workspaces {
                if !self.attachments.is_attached(workspace.id)
                    && !self.edits.provisional(workspace.id)
                {
                    continue;
                }
                let mut facts = WorkspaceFacts::from_core(workspace);
                facts.confirmed = !self.edits.provisional(workspace.id);
                match self.local(workspace.id) {
                    Some(local) => plan.push(WorkspacePlan::Update { local, facts }),
                    None => plan.push(WorkspacePlan::Create { facts }),
                }
            }
            for (&local, facts) in &self.workspaces {
                if !inventory.workspaces.iter().any(|workspace| {
                    workspace.id == self.edits.canonical(facts.core)
                        && (self.attachments.is_attached(workspace.id)
                            || self.edits.provisional(workspace.id))
                }) {
                    plan.push(WorkspacePlan::Removed { local });
                }
            }
            plan
        }

        /// Asks the server for a Workspace, pinned at `directory` with its first Pane there, and
        /// in `group` from the start.
        pub(crate) fn create_workspace(
            &mut self,
            name: String,
            directory: Option<PathBuf>,
            group: Option<spaceterm_core::hierarchy::Group>,
        ) -> WorkspaceSubmission {
            self.ask(Mutation::CreateWorkspace {
                name,
                directory,
                group,
                control: spaceterm_core::hierarchy::CreateControl::Creator,
            })
        }

        /// Asks the server to rename a Workspace.
        ///
        /// `observed` is the name version the draft began at, which fences the edit to the value
        /// the person was editing: a publication that arrives while the editor is open then
        /// conflicts instead of being silently overwritten. `None` uses the version read now,
        /// which only a conflict a person reviewed asks for.
        pub(crate) fn rename(
            &mut self,
            workspace: WorkspaceId,
            name: String,
            observed: Option<u64>,
        ) -> WorkspaceSubmission {
            let Some(facts) = self.facts(workspace) else {
                return WorkspaceSubmission::Refused(WorkspaceRefusalReason::Value);
            };
            let version = observed.unwrap_or(facts.name_version);
            self.ask(Mutation::RenameWorkspace {
                workspace: facts.core,
                version,
                name,
            })
        }

        /// Asks the server to pin or unpin a Workspace's directory.
        ///
        /// `observed` is the pin version the chooser opened at, for the same reason a rename keeps
        /// the version its editor began with.
        pub(crate) fn pin(
            &mut self,
            workspace: WorkspaceId,
            directory: Option<PathBuf>,
            observed: Option<u64>,
        ) -> WorkspaceSubmission {
            let Some(facts) = self.facts(workspace) else {
                return WorkspaceSubmission::Refused(WorkspaceRefusalReason::Value);
            };
            let version = observed.unwrap_or(facts.pin_version);
            self.ask(Mutation::PinWorkspace {
                workspace: facts.core,
                version,
                directory,
            })
        }

        /// The pin version a Workspace shows now, which its chooser keeps while it is open.
        pub(crate) fn pin_version(&self, workspace: WorkspaceId) -> Option<u64> {
            Some(self.facts(workspace)?.pin_version)
        }

        /// Asks again with the preserved draft, fenced to the version the conflict displayed.
        /// Only a person's explicit request calls this.
        pub(crate) fn ask_again(&mut self, conflict: &WorkspaceConflict) -> WorkspaceSubmission {
            // The person read the server's value beside their draft, so asking again is fenced
            // to the version they reviewed rather than the one the draft began at.
            match conflict.draft.clone() {
                WorkspaceDraft::Name(name) => {
                    self.rename(conflict.workspace, name, Some(conflict.reviewed_version))
                }
                WorkspaceDraft::Pin(directory) => self.pin(
                    conflict.workspace,
                    directory,
                    Some(conflict.reviewed_version),
                ),
            }
        }

        fn ask(&mut self, mutation: Mutation) -> WorkspaceSubmission {
            let submission = self.edits.submit(mutation);
            if submission == WorkspaceSubmission::Submitted {
                self.record_submission();
            }
            submission
        }

        fn record_submission(&mut self) {
            self.pending = true;
            // A new answer replaces these notices; what they would present stays unseen.
            let sequences = self
                .refusals
                .drain(..)
                .flat_map(|(_, refused)| refused)
                .chain(self.stale_closes.drain(..).map(|close| close.sequence));
            for sequence in sequences {
                self.edits.release(sequence);
            }
        }
    }

    fn target_workspace(
        inventory: &Inventory,
        target: MachineCloseTarget,
    ) -> Option<&CoreWorkspace> {
        let workspace = match target {
            MachineCloseTarget::Pane { workspace, .. }
            | MachineCloseTarget::Tab { workspace, .. }
            | MachineCloseTarget::KillWorkspace { workspace } => workspace,
        };
        inventory
            .workspaces
            .iter()
            .find(|candidate| candidate.id == workspace)
    }

    /// Whether the server still has the Workspace, Tab, or Pane a close names.
    fn target_exists(inventory: &Inventory, target: MachineCloseTarget) -> bool {
        target_workspace(inventory, target).is_some_and(|workspace| {
            let tab = |id: Id| workspace.tabs.iter().find(|tab| tab.id == id);
            match target {
                MachineCloseTarget::KillWorkspace { .. } => true,
                MachineCloseTarget::Tab { tab: id, .. } => tab(id).is_some(),
                MachineCloseTarget::Pane { tab: id, pane, .. } => {
                    tab(id).is_some_and(|tab| tab.panes.iter().any(|p| p.id == pane))
                }
            }
        })
    }

    /// What closing one shared target ends and removes, captured from the server's report when
    /// the confirmation opened. The server ends these Panes and Sessions only if they and the
    /// Tab and Workspace the close removes are still exactly what it holds, whichever client
    /// controls them.
    #[derive(Clone, Debug, Eq, PartialEq)]
    pub(crate) struct WorkspaceCloseApproval {
        target: MachineCloseTarget,
        confirmation: CoreCloseConfirmation,
        controls: Option<Vec<ConfirmedControl>>,
        scope: WorkspaceCloseScope,
        running_work: bool,
        /// The Tabs that hold the reviewed Panes.
        tabs: usize,
        /// The Workspace's name as the server published it.
        workspace: String,
    }

    /// Which close a person asked for.
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub(crate) enum WorkspaceCloseScope {
        Pane,
        Tab,
        Workspace,
    }

    /// Moves each Tab view in `view` to the Workspace whose Tabs include it in `inventory`. A
    /// Tab no Workspace holds stays where it is.
    fn redistribute_tab_views(
        view: &mut spaceterm_core::client_view::ClientView,
        inventory: &Inventory,
    ) {
        let holders: HashMap<Id, Id> = inventory
            .workspaces
            .iter()
            .flat_map(|workspace| workspace.tabs.iter().map(|tab| (tab.id, workspace.id)))
            .collect();
        let mut moved = Vec::new();
        for saved in &mut view.workspaces {
            saved.tabs.retain(|tab| match holders.get(&tab.tab) {
                Some(&holder) if holder != saved.workspace => {
                    moved.push((holder, tab.clone()));
                    false
                }
                _ => true,
            });
        }
        for (holder, tab) in moved {
            match view
                .workspaces
                .iter_mut()
                .find(|saved| saved.workspace == holder)
            {
                Some(saved) if saved.tabs.iter().any(|kept| kept.tab == tab.tab) => {}
                Some(saved) => saved.tabs.push(tab),
                None => view
                    .workspaces
                    .push(spaceterm_core::client_view::WorkspaceView {
                        workspace: holder,
                        tabs: vec![tab],
                    }),
            }
        }
    }

    impl WorkspaceCloseApproval {
        pub(crate) fn state_in(&self, inventory: Option<&Inventory>) -> WorkspaceCloseState {
            let Some(inventory) = inventory else {
                return WorkspaceCloseState::Changed;
            };
            if !target_exists(inventory, self.target) {
                return WorkspaceCloseState::Missing;
            }
            match inventory.close_confirmation(self.target) {
                Some(current) if self.ends_exactly(&current) => WorkspaceCloseState::Current,
                _ => WorkspaceCloseState::Changed,
            }
        }

        /// Whether this approval ends exactly what `observed` names: the same boot, Panes and
        /// Terminal Sessions, and the same Tab and Workspace removals.
        pub(crate) fn ends_exactly(&self, observed: &CoreCloseConfirmation) -> bool {
            self.confirmation.same_targets(observed)
        }

        /// The reviewed Panes that run no Terminal Session the server has reported.
        pub(crate) fn panes_without_session(&self) -> impl Iterator<Item = Id> + '_ {
            self.confirmation
                .panes
                .iter()
                .filter(|pane| pane.session.is_none())
                .map(|pane| pane.id)
        }

        pub(crate) fn live_panes(&self) -> impl Iterator<Item = Id> + '_ {
            self.confirmation
                .panes
                .iter()
                .filter(|pane| pane.session.is_some())
                .map(|pane| pane.id)
        }

        /// A direct close binds every reviewed Pane to its exact control grant. A Pane without a
        /// reported grant requires explicit confirmation.
        pub(crate) fn direct_close(
            &self,
            directly_closable: impl Fn(Id, bool) -> bool,
        ) -> Option<Self> {
            if self.scope == WorkspaceCloseScope::Workspace || self.running_work {
                return None;
            }
            let controls = self.controls.as_ref()?;
            let own_controls = self
                .confirmation
                .panes
                .iter()
                .map(|pane| {
                    if !directly_closable(pane.id, pane.session.is_some()) {
                        return None;
                    }
                    controls
                        .iter()
                        .find(|control| control.pane == pane.id && control.session == pane.session)
                        .cloned()
                })
                .collect::<Option<Vec<_>>>()?;
            let mut approval = self.clone();
            approval.confirmation.own_controls = Some(own_controls);
            Some(approval)
        }

        /// The live Terminal Sessions the close ends. A retained Pane whose shell has not
        /// started yet has none.
        fn sessions(&self) -> usize {
            self.confirmation
                .panes
                .iter()
                .filter(|pane| pane.session.is_some())
                .count()
        }

        pub(crate) fn title(&self) -> String {
            match self.scope {
                WorkspaceCloseScope::Pane => "Close Pane?".to_owned(),
                WorkspaceCloseScope::Tab => "Close Tab?".to_owned(),
                WorkspaceCloseScope::Workspace => {
                    format!("Kill Workspace \u{201C}{}\u{201D}?", self.workspace)
                }
            }
        }

        pub(crate) const fn confirm_label(&self) -> &'static str {
            match self.scope {
                WorkspaceCloseScope::Pane => "Close Pane",
                WorkspaceCloseScope::Tab => "Close Tab",
                WorkspaceCloseScope::Workspace => "Kill Workspace",
            }
        }

        /// What closes, what ends, and for whom. Every client loses these Panes and Sessions,
        /// including a client that controls one of the Panes.
        pub(crate) fn message(&self) -> String {
            let sessions = self.sessions();
            let ends = match sessions {
                0 => None,
                1 => Some("1 Terminal Session".to_owned()),
                count => Some(format!("{count} Terminal Sessions")),
            };
            match self.target {
                MachineCloseTarget::KillWorkspace { .. } => {
                    let tabs = match self.tabs {
                        1 => "1 Tab".to_owned(),
                        count => format!("{count} Tabs"),
                    };
                    match ends {
                        Some(ends) => format!(
                            "Its {tabs} and {ends} end for every client. This can\u{2019}t be undone."
                        ),
                        None => format!(
                            "Its {tabs} close for every client. This can\u{2019}t be undone."
                        ),
                    }
                }
                MachineCloseTarget::Pane { .. } | MachineCloseTarget::Tab { .. }
                    if self.confirmation.removes_workspace =>
                {
                    let only = match self.target {
                        MachineCloseTarget::Pane { .. } => "This is the only Pane",
                        _ => "This is the only Tab",
                    };
                    let removal = format!(
                        "{only} in \u{201C}{}\u{201D}, so the Workspace is removed for every client.",
                        self.workspace
                    );
                    match ends {
                        Some(ends) => format!("{removal} This ends {ends}."),
                        None => removal,
                    }
                }
                MachineCloseTarget::Pane { .. } if self.confirmation.removes_tab => {
                    let removal =
                        "This is the only Pane in its Tab, so the Tab closes for every client.";
                    match ends {
                        Some(ends) => format!("{removal} This ends {ends}."),
                        None => format!("{removal} No Terminal Session is running in it."),
                    }
                }
                MachineCloseTarget::Pane { .. } => match ends {
                    Some(ends) => format!("This ends {ends} for every client."),
                    None => {
                        "The Pane closes for every client. No Terminal Session is running in it."
                            .to_owned()
                    }
                },
                MachineCloseTarget::Tab { .. } => {
                    let removal = match self.confirmation.panes.len() {
                        1 => "The Tab and its Pane close for every client.".to_owned(),
                        count => format!("The Tab and its {count} Panes close for every client."),
                    };
                    match ends {
                        Some(ends) => format!("{removal} This ends {ends}."),
                        None => format!("{removal} No Terminal Session is running in it."),
                    }
                }
            }
        }

        /// What the close keeps, and whether it can be undone.
        pub(crate) fn detail(&self) -> Option<&'static str> {
            match self.target {
                MachineCloseTarget::KillWorkspace { .. } => {
                    Some("Repository files and Worktrees stay on disk.")
                }
                _ if self.confirmation.removes_workspace => Some(
                    "Repository files and Worktrees stay on disk. This can\u{2019}t be undone.",
                ),
                _ => None,
            }
        }

        /// The title of the notice that replaces a confirmation another client made stale.
        pub(crate) const fn changed_title(&self) -> &'static str {
            close_changed_title(self.target)
        }

        /// The title of the notice that ends a refusal's review because what the close ends
        /// changed, by any client, after the refusal.
        pub(crate) const fn scope_changed_title(&self) -> &'static str {
            match self.target {
                MachineCloseTarget::Pane { .. } => "Pane Changed",
                MachineCloseTarget::Tab { .. } => "Tab Changed",
                MachineCloseTarget::KillWorkspace { .. } => "Workspace Changed",
            }
        }

        /// The title of the notice that replaces a confirmation whose target another client
        /// already removed.
        pub(crate) const fn missing_title(&self) -> &'static str {
            match self.scope {
                WorkspaceCloseScope::Pane => "Pane Already Closed",
                WorkspaceCloseScope::Tab => "Tab Already Closed",
                WorkspaceCloseScope::Workspace => "Workspace Already Removed",
            }
        }
    }

    /// The title of the notice that says a close ended nothing because what it would end changed
    /// after the confirmation opened.
    pub(crate) const fn close_changed_title(target: MachineCloseTarget) -> &'static str {
        match target {
            MachineCloseTarget::Pane { .. } => "Pane Changed on Another Client",
            MachineCloseTarget::Tab { .. } => "Tab Changed on Another Client",
            MachineCloseTarget::KillWorkspace { .. } => "Workspace Changed on Another Client",
        }
    }

    /// Why a shared close cannot be reviewed now. Nothing was sent.
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub(crate) enum WorkspaceCloseUnavailable {
        Edits(WorkspaceRefusalReason),
        /// The server no longer has the target.
        Missing,
        /// The server has not reported the live Sessions the close would end, so a person cannot
        /// see what they would approve.
        Unreported,
    }

    /// Whether an approval still names exactly what the server holds.
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub(crate) enum WorkspaceCloseState {
        Current,
        /// A Pane joined or left, or a Session started or ended, after the confirmation opened.
        Changed,
        /// Another client already removed the target.
        Missing,
    }

    /// How the person approved a close this client submitted.
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub(crate) enum CloseConsent {
        /// This client closed its own idle work without asking.
        Direct,
        /// The person confirmed exactly what the close ends.
        Confirmed,
    }

    /// A close this process submitted: the server's target, the local target a fresh review
    /// reopens, and how the person approved it.
    pub(super) struct SubmittedClose {
        local: CloseTarget,
        consent: CloseConsent,
        pub(super) submitting_lines: Vec<async_channel::Receiver<()>>,
        pub(super) repeats: usize,
    }

    struct StaleClose {
        core: MachineCloseTarget,
        local: Option<CloseTarget>,
        sequence: u64,
        /// The exact scope whose activity Core could not clear for a direct close.
        working: Option<CoreCloseConfirmation>,
    }

    /// An unapproved close waiting for the exact provisional creation it names.
    pub(crate) struct WorkspaceCloseIntent {
        pub(crate) core: MachineCloseTarget,
        pub(crate) local: CloseTarget,
        /// The initiating keyboard owner, before any confirmation or later navigation.
        pub(crate) keyboard: CloseKeyboard,
        /// Whether the close follows a Review, so it asks for confirmation when it resumes.
        pub(crate) review: bool,
    }

    /// What a deferred close knows about the keyboard when the person asked for it.
    #[derive(Clone, Debug, Default, PartialEq)]
    pub(crate) enum CloseKeyboard {
        /// Nothing recorded it, as for a close a Core restart fenced after this client already
        /// moved the keyboard to what remains. The close reads who holds the keyboard when it
        /// resumes.
        #[default]
        Unknown,
        /// The closing Workspace did not hold the keyboard.
        Elsewhere,
        /// This focus handle held the keyboard, inside the closing Workspace.
        Held(gpui::FocusHandle),
    }

    /// One shared close confirmation on screen: its Close Confirmation generation, the local
    /// target it closes, what it approves, and the presentation another client's change replaces.
    pub(crate) struct WorkspaceCloseReview {
        pub(crate) generation: u64,
        pub(crate) target: CloseTarget,
        pub(crate) approval: WorkspaceCloseApproval,
        pub(crate) presentation: Option<spaceterm_ui::ModalPresentationHandle>,
        /// The refused close's outcome this confirmation presents, which the person's answer
        /// records as seen.
        pub(crate) notice: Option<OutcomeNotice>,
    }

    /// Why this window removes what the server no longer has. Only this client's own accepted
    /// close moves the keyboard to what remains, as a local close does; another client's change
    /// never does.
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub(crate) enum WorkspaceRemoval<'a> {
        Published,
        OwnClose {
            target: MachineCloseTarget,
            confirmation: &'a CoreCloseConfirmation,
        },
    }

    impl WorkspaceRemoval<'_> {
        pub(crate) fn closes_workspace(self, workspace: Id) -> bool {
            let Self::OwnClose {
                target,
                confirmation,
            } = self
            else {
                return false;
            };
            let affected = match target {
                MachineCloseTarget::Pane { workspace, .. }
                | MachineCloseTarget::Tab { workspace, .. }
                | MachineCloseTarget::KillWorkspace { workspace } => workspace,
            };
            workspace == affected && confirmation.removes_workspace
        }
    }

    /// The reading of git an inventory carries, by its server boot and revision.
    fn facts_revision(inventory: &Inventory) -> Option<(Id, u64)> {
        inventory
            .repositories
            .as_ref()
            .map(|snapshot| (snapshot.boot, snapshot.revision))
    }

    /// What one authoritative reading and its pending presentation changed.
    #[derive(Default)]
    pub(crate) struct WorkspacePoll {
        /// The presentation changed, so the window repaints.
        pub(crate) changed: bool,
        /// The server published membership this client has not applied yet.
        pub(crate) inventory: Option<Inventory>,
        /// The initiating interaction presents a provisional creation, or a nonoptimistic edit
        /// completed. An older creation's acknowledgement never opens its target again.
        pub(crate) accepted: Option<WorkspaceAcceptance>,
        pub(crate) close_repeats: Option<(CloseTarget, usize)>,
        /// The Workspace this client chose as its first-ever view just now. Opening it is the
        /// person's first use, so the window opens its Active Tab for them.
        pub(crate) initial: Option<Id>,
    }

    /// An initiating presentation target or a completed edit this process submitted.
    pub(crate) struct WorkspaceAcceptance {
        pub(crate) mutation: Mutation,
        pub(crate) target: Id,
    }

    /// One step of applying a server inventory to this client's own Workspaces.
    pub(crate) enum WorkspacePlan {
        Create {
            facts: WorkspaceFacts,
        },
        Update {
            local: WorkspaceId,
            facts: WorkspaceFacts,
        },
        /// The server no longer has the Workspace, so this client stops presenting it.
        Removed {
            local: WorkspaceId,
        },
    }

    /// An edit source whose answers a test sets and whose submissions it reads.
    #[cfg(test)]
    pub(crate) mod testing {
        use std::sync::Mutex;

        /// A presentation whose owner the test names.
        pub(crate) struct FixedOwner(pub(crate) spaceterm_core::hierarchy::Id);

        impl super::WorkspaceOwner for FixedOwner {
            fn owner(&self) -> Option<spaceterm_core::workspace_order::OwnerId> {
                Some(spaceterm_core::workspace_order::OwnerId::from_bytes(self.0))
            }
        }

        use spaceterm_core::hierarchy::{Inventory, Mutation, Outcome, RetainedOutcome};

        use super::WorkspaceEdits;
        use crate::terminal::workspace_client::WorkspaceSnapshot;

        /// A scripted Pane whose status a test sets and whose explicit requests it counts.
        pub(crate) struct ScriptedPane {
            /// The worker starts this Pane's shell, which has not attached yet.
            shell_starting: std::sync::atomic::AtomicBool,
            /// The Core starts shells in the background, and this Pane waits for a turn.
            background: std::sync::atomic::AtomicBool,
            awaiting_turn: std::sync::atomic::AtomicBool,
            /// This Pane holds a turn or uses one.
            in_background: std::sync::atomic::AtomicBool,
            /// The worker stopped reconnecting, so it waits for no turn until it connects again.
            parked: std::sync::atomic::AtomicBool,
            /// How often the window's start queue asked the stopped worker to connect again.
            rearms: std::sync::atomic::AtomicUsize,
            status: Mutex<crate::terminal::core_session::CorePaneStatus>,
            startup_pending: std::sync::atomic::AtomicBool,
            controller: Mutex<Option<spaceterm_core::pane::control::Controller>>,
            session_end: Mutex<Option<spaceterm_core::pane::SessionEnd>>,
            generation: std::sync::atomic::AtomicU64,
            selections: std::sync::atomic::AtomicUsize,
            created_starts: std::sync::atomic::AtomicUsize,
            take_overs: std::sync::atomic::AtomicUsize,
            restored_starts: std::sync::atomic::AtomicUsize,
            retries: std::sync::atomic::AtomicUsize,
            /// Hints the Tab after each change, as a real connection does.
            changes: crate::terminal::changes::Changes,
            /// Whether the connection reaches its Terminal Session once its Pane observes it.
            connect_when_observed: std::sync::atomic::AtomicBool,
            /// Whether that connection attaches a shell this client started, quiet until its
            /// first prompt.
            quiet_when_observed: std::sync::atomic::AtomicBool,
            running_version: Mutex<Option<spaceterm_core::update::facts::Version>>,
            unsent: Mutex<Option<crate::terminal::core_session::unsent::UnsentInput>>,
            submitting_line: Mutex<Option<async_channel::Receiver<()>>>,
        }

        impl ScriptedPane {
            pub(crate) fn new() -> std::sync::Arc<Self> {
                std::sync::Arc::new(Self {
                    status: Mutex::new(crate::terminal::core_session::CorePaneStatus::Connecting),
                    startup_pending: std::sync::atomic::AtomicBool::new(true),
                    shell_starting: std::sync::atomic::AtomicBool::new(false),
                    background: std::sync::atomic::AtomicBool::new(false),
                    awaiting_turn: std::sync::atomic::AtomicBool::new(false),
                    in_background: std::sync::atomic::AtomicBool::new(false),
                    parked: std::sync::atomic::AtomicBool::new(false),
                    rearms: std::sync::atomic::AtomicUsize::new(0),
                    controller: Mutex::default(),
                    session_end: Mutex::default(),
                    generation: std::sync::atomic::AtomicU64::new(0),
                    selections: std::sync::atomic::AtomicUsize::new(0),
                    created_starts: std::sync::atomic::AtomicUsize::new(0),
                    take_overs: std::sync::atomic::AtomicUsize::new(0),
                    restored_starts: std::sync::atomic::AtomicUsize::new(0),
                    retries: std::sync::atomic::AtomicUsize::new(0),
                    changes: crate::terminal::changes::Changes::default(),
                    connect_when_observed: std::sync::atomic::AtomicBool::new(false),
                    quiet_when_observed: std::sync::atomic::AtomicBool::new(false),
                    running_version: Mutex::default(),
                    unsent: Mutex::default(),
                    submitting_line: Mutex::default(),
                })
            }

            pub(crate) fn hold_line_submission(&self) -> async_channel::Sender<()> {
                let (line, receiver) = async_channel::bounded(1);
                *self.submitting_line.lock().unwrap() = Some(receiver);
                line
            }

            /// The Core reports running `version`.
            pub(crate) fn set_running_version(&self, version: &str) {
                *self.running_version.lock().expect("version") =
                    Some(spaceterm_core::update::facts::Version::parse(version).unwrap());
                self.changes.publish();
            }

            /// The connection kept what the person typed and the Core refused or never confirmed.
            pub(crate) fn keep_unsent(
                &self,
                unsent: Option<crate::terminal::core_session::unsent::UnsentInput>,
            ) {
                *self.unsent.lock().expect("unsent") = unsent;
                self.changes.publish();
            }

            /// The restarted Core starts shells in the background, and this Pane's worker waits for
            /// its turn.
            pub(crate) fn await_turn(&self) {
                use std::sync::atomic::Ordering::SeqCst;
                self.background.store(true, SeqCst);
                self.awaiting_turn.store(true, SeqCst);
                self.changes.publish();
            }

            /// The restarted Core starts shells in the background, but this Pane's worker stopped
            /// reconnecting while the Core was replaced, so it waits for no turn.
            pub(crate) fn park(&self) {
                use std::sync::atomic::Ordering::SeqCst;
                self.background.store(true, SeqCst);
                self.parked.store(true, SeqCst);
                self.changes.publish();
            }

            /// How often the window's start queue asked this stopped worker to connect again.
            pub(crate) fn rearms(&self) -> usize {
                self.rearms.load(std::sync::atomic::Ordering::SeqCst)
            }

            /// Whether the window's start queue gave this Pane a turn it still uses.
            pub(crate) fn holds_turn(&self) -> bool {
                self.in_background.load(std::sync::atomic::Ordering::SeqCst)
            }

            /// The Core answered the background start this Pane's turn sent.
            pub(crate) fn finish_turn(&self) {
                self.in_background
                    .store(false, std::sync::atomic::Ordering::SeqCst);
                self.changes.publish();
            }

            /// The worker starts this Pane's shell now, as for its first use.
            pub(crate) fn start_shell(&self) {
                self.shell_starting
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                self.set(crate::terminal::core_session::CorePaneStatus::Connecting);
            }

            pub(crate) fn set(&self, status: crate::terminal::core_session::CorePaneStatus) {
                if status != crate::terminal::core_session::CorePaneStatus::Connecting {
                    self.shell_starting
                        .store(false, std::sync::atomic::Ordering::SeqCst);
                }
                self.startup_pending.store(
                    matches!(
                        status,
                        crate::terminal::core_session::CorePaneStatus::Connecting
                            | crate::terminal::core_session::CorePaneStatus::TakingOver
                            | crate::terminal::core_session::CorePaneStatus::Reconnecting
                    ),
                    std::sync::atomic::Ordering::SeqCst,
                );
                *self.status.lock().expect("status") = status;
                self.changes.publish();
            }

            /// An authenticated admission can precede every screen of a hidden Pane.
            pub(crate) fn admitted(&self) {
                self.startup_pending
                    .store(false, std::sync::atomic::Ordering::SeqCst);
                self.changes.publish();
            }

            /// The server offers Take Over and says who controls the Pane.
            pub(crate) fn offer_take_over(
                &self,
                controller: spaceterm_core::pane::control::Controller,
            ) {
                *self.controller.lock().expect("controller") = Some(controller);
                self.set(crate::terminal::core_session::CorePaneStatus::Takeover);
            }

            /// A new connection reaches the Terminal Session and supplies its screen.
            pub(crate) fn reconnect(&self) {
                self.generation
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                self.set(crate::terminal::core_session::CorePaneStatus::Connected);
            }

            /// The shell this client started attached in one reading the view never saw it
            /// connecting in, and stays quiet until its first prompt.
            pub(crate) fn attach_quietly(&self) {
                self.generation
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                self.set(crate::terminal::core_session::CorePaneStatus::Connected);
                self.shell_starting
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                self.changes.publish();
            }

            /// The quiet shell reached its first prompt.
            pub(crate) fn end_startup(&self) {
                self.shell_starting
                    .store(false, std::sync::atomic::Ordering::SeqCst);
                self.changes.publish();
            }

            /// The server says why the Pane's Session ended, if it did.
            pub(crate) fn set_session_end(&self, end: Option<spaceterm_core::pane::SessionEnd>) {
                *self.session_end.lock().expect("session end") = end;
                self.changes.publish();
            }

            /// A new connection reaches the server, which answers with `status`.
            pub(crate) fn reconnect_to(
                &self,
                status: crate::terminal::core_session::CorePaneStatus,
            ) {
                self.generation
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                self.set(status);
            }

            /// How many bound creations requested startup independently of selection.
            pub(crate) fn created_starts(&self) -> usize {
                self.created_starts
                    .load(std::sync::atomic::Ordering::SeqCst)
            }

            /// How many times a person's explicit action asked the server for this Pane.
            pub(crate) fn selections(&self) -> usize {
                self.selections.load(std::sync::atomic::Ordering::SeqCst)
            }

            pub(crate) fn take_overs(&self) -> usize {
                self.take_overs.load(std::sync::atomic::Ordering::SeqCst)
            }

            pub(crate) fn restored_starts(&self) -> usize {
                self.restored_starts
                    .load(std::sync::atomic::Ordering::SeqCst)
            }

            pub(crate) fn retries(&self) -> usize {
                self.retries.load(std::sync::atomic::Ordering::SeqCst)
            }
        }

        impl crate::ui::core_pane::MachinePaneConnection for ScriptedPane {
            fn submitting_line(&self) -> Option<async_channel::Receiver<()>> {
                self.submitting_line
                    .lock()
                    .unwrap()
                    .as_ref()
                    .filter(|line| !line.is_closed())
                    .cloned()
            }
            fn status(&self) -> crate::terminal::core_session::CorePaneStatus {
                *self.status.lock().expect("status")
            }

            fn shell_starting(&self) -> bool {
                self.shell_starting
                    .load(std::sync::atomic::Ordering::SeqCst)
            }

            fn background_starts(&self) -> bool {
                self.background.load(std::sync::atomic::Ordering::SeqCst)
            }

            fn awaiting_turn(&self) -> bool {
                self.awaiting_turn.load(std::sync::atomic::Ordering::SeqCst)
            }

            fn starting_in_background(&self) -> bool {
                self.in_background.load(std::sync::atomic::Ordering::SeqCst)
            }

            fn grant_turn(&self) {
                use std::sync::atomic::Ordering::SeqCst;
                if self.awaiting_turn.swap(false, SeqCst) {
                    self.in_background.store(true, SeqCst);
                }
            }

            /// The stopped worker connects again and waits for its turn.
            fn rearm_background(&self) -> bool {
                use std::sync::atomic::Ordering::SeqCst;
                if !self.parked.swap(false, SeqCst) {
                    return false;
                }
                self.rearms.fetch_add(1, SeqCst);
                self.awaiting_turn.store(true, SeqCst);
                self.changes.publish();
                true
            }

            fn running_version(&self) -> Option<spaceterm_core::update::facts::Version> {
                self.running_version.lock().expect("version").clone()
            }

            fn unsent_input(&self) -> Option<crate::terminal::core_session::unsent::UnsentInput> {
                self.unsent.lock().expect("unsent").clone()
            }

            fn startup_pending(&self) -> bool {
                self.startup_pending
                    .load(std::sync::atomic::Ordering::SeqCst)
            }

            fn controller(&self) -> Option<spaceterm_core::pane::control::Controller> {
                self.controller.lock().expect("controller").clone()
            }

            fn session_end(&self) -> Option<spaceterm_core::pane::SessionEnd> {
                *self.session_end.lock().expect("session end")
            }

            fn connection_generation(&self) -> u64 {
                self.generation.load(std::sync::atomic::Ordering::SeqCst)
            }

            fn observe(&self, hint: async_channel::Sender<()>) {
                self.changes.observe(hint);
                if self
                    .connect_when_observed
                    .swap(false, std::sync::atomic::Ordering::SeqCst)
                {
                    if self
                        .quiet_when_observed
                        .load(std::sync::atomic::Ordering::SeqCst)
                    {
                        self.attach_quietly();
                    } else {
                        self.reconnect();
                    }
                }
            }

            fn start_created(&self) {
                self.created_starts
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }

            fn select(&self) {
                self.selections
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }

            fn retry(&self) {
                self.retries
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }

            fn take_over(&self) {
                self.take_overs
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let mut status = self.status.lock().expect("status");
                if *status == crate::terminal::core_session::CorePaneStatus::Takeover {
                    *status = crate::terminal::core_session::CorePaneStatus::TakingOver;
                }
                drop(status);
                self.changes.publish();
            }

            fn start_restored(&self) {
                self.restored_starts
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
        }

        /// Scripted Pane subscriptions over one local Terminal Session factory, so a test drives
        /// the real binding and reconciliation without a server.
        pub(crate) struct ScriptedPanes {
            local_files: crate::platform::local_filesystem::LocalFilesystemAuthority,
            session_factory: crate::terminal::WorkspaceTerminalSessionFactory,
            panes: Mutex<std::collections::BTreeMap<super::Id, std::sync::Arc<ScriptedPane>>>,
            /// Whether each Pane's connection reaches its Terminal Session as it opens.
            connected: bool,
            /// Every server Pane opened so far, in the order it was opened.
            order: Mutex<Vec<super::Id>>,
            /// Panes no subscription opens for yet, as the account-local opener refuses a Pane
            /// its attachment catalog does not list yet.
            refused: Mutex<std::collections::BTreeSet<super::Id>>,
            /// Whether each Pane opened from now on starts a shell this client created, quiet
            /// until its first prompt, as a Pane a person just created does.
            quiet_starts: std::sync::atomic::AtomicBool,
        }

        impl ScriptedPanes {
            /// Opens no subscription for `pane` until [`Self::allow`].
            pub(crate) fn refuse(&self, pane: super::Id) {
                self.refused.lock().expect("refused").insert(pane);
            }

            /// Opens subscriptions for `pane` again.
            pub(crate) fn allow(&self, pane: super::Id) {
                self.refused.lock().expect("refused").remove(&pane);
            }

            /// Whether a subscription was ever opened for `pane`.
            pub(crate) fn was_opened(&self, pane: super::Id) -> bool {
                self.panes.lock().expect("panes").contains_key(&pane)
            }

            pub(crate) fn new(
                session_factory: crate::terminal::WorkspaceTerminalSessionFactory,
            ) -> std::rc::Rc<Self> {
                Self::with_local_files(session_factory, crate::runtime::local_filesystem())
            }

            /// Panes of the account-local route whose filesystem authority is `local_files`.
            pub(crate) fn with_local_files(
                session_factory: crate::terminal::WorkspaceTerminalSessionFactory,
                local_files: crate::platform::local_filesystem::LocalFilesystemAuthority,
            ) -> std::rc::Rc<Self> {
                std::rc::Rc::new(Self {
                    local_files,
                    session_factory,
                    panes: Mutex::new(std::collections::BTreeMap::new()),
                    refused: Mutex::default(),
                    connected: false,
                    order: Mutex::default(),
                    quiet_starts: Default::default(),
                })
            }

            /// Panes whose connection reaches its Terminal Session as each one opens, as a
            /// running account-local server's do.
            pub(crate) fn connected(
                session_factory: crate::terminal::WorkspaceTerminalSessionFactory,
            ) -> std::rc::Rc<Self> {
                std::rc::Rc::new(Self {
                    local_files: crate::runtime::local_filesystem(),
                    session_factory,
                    panes: Mutex::new(std::collections::BTreeMap::new()),
                    refused: Mutex::default(),
                    connected: true,
                    order: Mutex::default(),
                    quiet_starts: Default::default(),
                })
            }

            /// Every Pane opened from now on starts its shell quietly, until
            /// [`ScriptedPane::end_startup`].
            pub(crate) fn start_opened_panes_quietly(&self) {
                self.quiet_starts
                    .store(true, std::sync::atomic::Ordering::SeqCst);
            }

            /// The scripted connections behind every server Pane opened so far.
            pub(crate) fn opened(&self) -> Vec<std::sync::Arc<ScriptedPane>> {
                self.panes
                    .lock()
                    .expect("panes")
                    .values()
                    .cloned()
                    .collect()
            }

            /// How many times the server Pane `pane` has been opened.
            pub(crate) fn opens(&self, pane: super::Id) -> usize {
                self.order
                    .lock()
                    .expect("order")
                    .iter()
                    .filter(|opened| **opened == pane)
                    .count()
            }

            /// The server Pane opened `index`th, counting from 0.
            pub(crate) fn opened_at(&self, index: usize) -> super::Id {
                self.order.lock().expect("order")[index]
            }

            /// The scripted connection behind one server Pane, once it has been opened.
            pub(crate) fn pane(&self, pane: super::Id) -> std::sync::Arc<ScriptedPane> {
                std::sync::Arc::clone(
                    self.panes
                        .lock()
                        .expect("panes")
                        .get(&pane)
                        .expect("the Pane must have been opened"),
                )
            }
        }

        impl super::WorkspacePaneOpener for ScriptedPanes {
            fn placeholder(&self) -> super::WorkspaceTerminalSessionFactory {
                super::WorkspaceTerminalSessionFactory::pending()
            }

            fn local_filesystem(
                &self,
            ) -> Option<&crate::platform::local_filesystem::LocalFilesystemAuthority> {
                Some(&self.local_files)
            }

            fn open(&self, pane: super::Id) -> Option<super::WorkspacePaneSubscription> {
                if self.refused.lock().expect("refused").contains(&pane) {
                    return None;
                }
                let connection = ScriptedPane::new();
                connection
                    .connect_when_observed
                    .store(self.connected, std::sync::atomic::Ordering::SeqCst);
                connection.quiet_when_observed.store(
                    self.quiet_starts.load(std::sync::atomic::Ordering::SeqCst),
                    std::sync::atomic::Ordering::SeqCst,
                );
                self.order.lock().expect("order").push(pane);
                self.panes
                    .lock()
                    .expect("panes")
                    .insert(pane, std::sync::Arc::clone(&connection));
                Some((self.session_factory.clone(), connection))
            }
        }

        /// A scripted server whose inventory, connection, and answers the test sets.
        pub(crate) struct ScriptedEdits {
            snapshot: Mutex<WorkspaceSnapshot>,
            submitted: Mutex<Vec<Mutation>>,
            /// The next sequence a settled answer carries.
            sequence: Mutex<u64>,
            /// How many times a person asked to reconnect now.
            retries: std::sync::atomic::AtomicUsize,
            /// Hints readers after each change, as the real client does.
            changes: crate::terminal::changes::Changes,
            /// The server's own hierarchy, when this server applies each edit it receives.
            applying: Option<Mutex<AppliedHierarchy>>,
        }

        /// The device every edit an applying server receives comes from.
        const APPLYING_DEVICE: spaceterm_core::hierarchy::Id = [0xAD; 32];

        /// The server boot an applying server's Sessions belong to.
        const APPLYING_BOOT: spaceterm_core::hierarchy::Id = [0xB0; 32];

        /// The hierarchy an applying server keeps, and the directory its new Panes start in.
        struct AppliedHierarchy {
            state: spaceterm_core::hierarchy::State,
            directory: std::path::PathBuf,
            /// Whether a shell runs in every Pane.
            shells: bool,
        }

        impl AppliedHierarchy {
            /// Applies one edit as the server does. A refused edit is invalid.
            fn apply(&mut self, mutation: Mutation) -> Outcome {
                let sequence = self.state.next_sequence(APPLYING_DEVICE);
                let outcome = self
                    .state
                    .apply(APPLYING_DEVICE, sequence, mutation, &self.directory, |_| {
                        true
                    })
                    .unwrap_or(Outcome::Invalid);
                self.state
                    .acknowledge(APPLYING_DEVICE, sequence)
                    .expect("an applied edit is acknowledged");
                self.report_sessions();
                outcome
            }

            /// The inventory the server publishes.
            fn published(&self) -> Inventory {
                self.state.inventory.clone()
            }

            /// Records each Pane's Session and control, as the server reports them with its
            /// inventory and checks a close against them. This client controls every Pane, and
            /// each Pane's Session is named by the Pane's own identity.
            fn report_sessions(&mut self) {
                let inventory = &mut self.state.inventory;
                let panes: Vec<_> = inventory
                    .workspaces
                    .iter()
                    .flat_map(|workspace| &workspace.tabs)
                    .flat_map(|tab| &tab.panes)
                    .map(|pane| (pane.id, self.shells.then_some(pane.id)))
                    .collect();
                inventory.close = Some(spaceterm_core::hierarchy::CloseInventory {
                    boot: APPLYING_BOOT,
                    controls: panes
                        .iter()
                        .map(
                            |&(pane, session)| spaceterm_core::hierarchy::ConfirmedControl {
                                pane,
                                session,
                                owner: APPLYING_DEVICE,
                                epoch: 1,
                            },
                        )
                        .collect(),
                    sessions: panes
                        .iter()
                        .map(|&(id, session)| spaceterm_core::hierarchy::ConfirmedPane {
                            id,
                            session,
                        })
                        .collect(),
                });
            }
        }

        impl ScriptedEdits {
            /// A connected server that applies each edit it receives through the server's own
            /// hierarchy and publishes the result, as the account-local server does. It starts
            /// with one Workspace, and every new Pane starts in `directory`.
            pub(crate) fn applying(directory: std::path::PathBuf) -> Self {
                let mut hierarchy = AppliedHierarchy {
                    state: spaceterm_core::hierarchy::State::empty(),
                    directory,
                    shells: false,
                };
                let created = hierarchy.apply(Mutation::CreateWorkspace {
                    name: String::new(),
                    directory: None,
                    group: None,
                    control: spaceterm_core::hierarchy::CreateControl::Creator,
                });
                assert!(
                    matches!(created, Outcome::Accepted { .. }),
                    "the first Workspace is created"
                );
                Self {
                    applying: Some(Mutex::new(hierarchy)),
                    ..Self::new(None)
                }
                .with_published_hierarchy()
            }

            fn with_published_hierarchy(self) -> Self {
                if let Some(hierarchy) = &self.applying {
                    let inventory = hierarchy.lock().expect("hierarchy").published();
                    self.snapshot.lock().expect("snapshot").inventory = Some(inventory);
                }
                self
            }

            /// Applies and answers the edit waiting for an applying server, as the server answers
            /// it before this client reads again.
            fn settle(&self) {
                let Some(hierarchy) = &self.applying else {
                    return;
                };
                let pending = {
                    let snapshot = self.snapshot.lock().expect("snapshot");
                    snapshot
                        .pending
                        .then(|| snapshot.pending_operation.clone())
                        .flatten()
                };
                let Some(mutation) = pending else {
                    return;
                };
                let (outcome, inventory) = {
                    let mut hierarchy = hierarchy.lock().expect("hierarchy");
                    let outcome = hierarchy.apply(mutation);
                    (outcome, hierarchy.published())
                };
                self.answer_publishing(outcome, Some(inventory));
            }

            /// Another client's edit, which the applying server applies and publishes.
            pub(crate) fn apply_from_another_client(&self, mutation: Mutation) -> Outcome {
                let (outcome, inventory) = {
                    let mut hierarchy = self
                        .applying
                        .as_ref()
                        .expect("only an applying server applies edits")
                        .lock()
                        .expect("hierarchy");
                    let outcome = hierarchy.apply(mutation);
                    (outcome, hierarchy.published())
                };
                self.set_inventory(inventory);
                outcome
            }

            /// The applying server ends the Terminal Session of `pane`, whose shell exited, and
            /// removes the Pane as ordinary shell exit does.
            pub(crate) fn exit_pane(&self, pane: spaceterm_core::hierarchy::Id) {
                let inventory = {
                    let mut hierarchy = self
                        .applying
                        .as_ref()
                        .expect("only an applying server ends Panes")
                        .lock()
                        .expect("hierarchy");
                    hierarchy.state.remove_pane(pane);
                    hierarchy.report_sessions();
                    hierarchy.published()
                };
                self.set_inventory(inventory);
            }

            /// A shell starts in every Pane of the applying server, so closing one ends its Session.
            pub(crate) fn run_shells(&self) {
                let inventory = {
                    let mut hierarchy = self
                        .applying
                        .as_ref()
                        .expect("only an applying server runs shells")
                        .lock()
                        .expect("hierarchy");
                    hierarchy.shells = true;
                    hierarchy.report_sessions();
                    hierarchy.published()
                };
                self.set_inventory(inventory);
            }

            /// The applying server publishes `snapshot` as the Terminal Metadata of `pane`.
            pub(crate) fn present_metadata(
                &self,
                pane: spaceterm_core::hierarchy::Id,
                snapshot: spaceterm_core::pane::metadata::Snapshot,
            ) {
                let inventory = {
                    let mut hierarchy = self
                        .applying
                        .as_ref()
                        .expect("only an applying server publishes metadata")
                        .lock()
                        .expect("hierarchy");
                    hierarchy
                        .state
                        .present_presentation(pane, Some(Box::new(snapshot)));
                    hierarchy.state.inventory.revision += 1;
                    hierarchy.published()
                };
                self.set_inventory(inventory);
            }

            /// The applying server's current inventory.
            pub(crate) fn applied_inventory(&self) -> Inventory {
                self.applying
                    .as_ref()
                    .expect("only an applying server keeps a hierarchy")
                    .lock()
                    .expect("hierarchy")
                    .published()
            }

            pub(crate) fn new(inventory: Option<Inventory>) -> Self {
                Self {
                    snapshot: Mutex::new(WorkspaceSnapshot {
                        inventory,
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
                    }),
                    submitted: Mutex::new(Vec::new()),
                    sequence: Mutex::new(1),
                    retries: std::sync::atomic::AtomicUsize::new(0),
                    changes: crate::terminal::changes::Changes::default(),
                    applying: None,
                }
            }

            pub(crate) fn retries(&self) -> usize {
                self.retries.load(std::sync::atomic::Ordering::SeqCst)
            }

            /// One connection attempt failed with `error`, as the real client publishes it.
            pub(crate) fn fail_attempt(&self, error: spaceterm_core::CoreError) {
                self.publish(|snapshot| {
                    snapshot.connected = false;
                    snapshot.error = Some(error);
                    snapshot.failed_attempts += 1;
                });
            }

            /// Changes the snapshot, then hints its readers.
            fn publish(&self, update: impl FnOnce(&mut WorkspaceSnapshot)) {
                update(&mut self.snapshot.lock().expect("snapshot"));
                self.changes.publish();
            }

            pub(crate) fn set_inventory(&self, inventory: Inventory) {
                self.publish(|snapshot| snapshot.inventory = Some(inventory));
            }

            pub(crate) fn set_shared_tab_order(&self) {
                self.publish(|snapshot| snapshot.shared_tab_order = true);
            }

            pub(crate) fn set_connected(&self, connected: bool) {
                self.publish(|snapshot| snapshot.connected = connected);
            }

            pub(crate) fn set_error(&self, error: spaceterm_core::CoreError) {
                self.publish(|snapshot| snapshot.error = Some(error));
            }

            /// A connection attempt reached the server again.
            pub(crate) fn reconnect(&self) {
                self.publish(|snapshot| {
                    snapshot.connected = true;
                    snapshot.error = None;
                });
            }

            /// Answers the last submitted edit with `outcome`.
            pub(crate) fn answer(&self, outcome: Outcome) {
                self.answer_publishing(outcome, None);
            }

            /// Answers the last submitted edit with `outcome` while the edit still runs, as the
            /// real transport publishes an answer before it clears the edit it answers.
            /// [`Self::finish_edit`] clears it.
            pub(crate) fn answer_still_running(&self, outcome: Outcome) {
                self.answer_settling(outcome, None, false);
            }

            /// Clears the answered edit, so the server takes the next one.
            pub(crate) fn finish_edit(&self) {
                self.publish(|snapshot| {
                    snapshot.pending = false;
                    snapshot.pending_operation = None;
                });
            }

            /// Answers the last submitted edit with `outcome`, publishing `inventory` with it.
            fn answer_publishing(&self, outcome: Outcome, inventory: Option<Inventory>) {
                self.answer_settling(outcome, inventory, true);
            }

            fn answer_settling(
                &self,
                outcome: Outcome,
                inventory: Option<Inventory>,
                finished: bool,
            ) {
                let mutation = self
                    .submitted
                    .lock()
                    .expect("submitted")
                    .last()
                    .cloned()
                    .expect("an answered edit must have been submitted");
                let mut sequence = self.sequence.lock().expect("sequence");
                let answer = RetainedOutcome {
                    sequence: *sequence,
                    mutation,
                    outcome,
                };
                self.publish(|snapshot| {
                    if let Some(inventory) = inventory {
                        snapshot.inventory = Some(inventory);
                    }
                    if finished {
                        snapshot.pending = false;
                        snapshot.pending_operation = None;
                    }
                    if answer.outcome.needs_presentation() {
                        snapshot.unseen.push(answer.clone());
                    }
                    snapshot.outcome = Some(answer);
                });
                *sequence += 1;
            }

            /// The connection drops before the writer claimed the submitted edit, so it never
            /// reached the journal and the client publishes its refusal with the loss.
            pub(crate) fn lose_unclaimed(&self) {
                self.publish(|snapshot| {
                    snapshot.rejected = snapshot.pending_operation.take();
                    snapshot.pending = false;
                    snapshot.connected = false;
                });
            }

            /// The same server's writer in a relaunched process, which reads this one's journal:
            /// the last answer and every answer nobody presented.
            pub(crate) fn relaunched(&self) -> Self {
                let snapshot = self.snapshot.lock().expect("snapshot").clone();
                let relaunched = Self::new(snapshot.inventory.clone());
                relaunched.publish(|fresh| {
                    fresh.outcome = snapshot.outcome;
                    fresh.unseen = snapshot.unseen;
                    fresh.forgotten = snapshot.forgotten;
                    fresh.forgotten_presented = snapshot.forgotten_presented;
                });
                *relaunched.sequence.lock().expect("sequence") =
                    *self.sequence.lock().expect("sequence");
                relaunched
            }

            /// The answers no surface has presented yet.
            pub(crate) fn unseen(&self) -> Vec<RetainedOutcome> {
                self.snapshot.lock().expect("snapshot").unseen.clone()
            }

            /// The journal's bound forgets `count` more unseen answers.
            pub(crate) fn forget(&self, count: u64) {
                self.publish(|snapshot| snapshot.forgotten += count);
            }

            /// How many forgotten answers a surface has not said went unseen.
            pub(crate) fn forgotten_unsaid(&self) -> u64 {
                let snapshot = self.snapshot.lock().expect("snapshot");
                snapshot.forgotten - snapshot.forgotten_presented
            }

            pub(crate) fn submitted(&self) -> Vec<Mutation> {
                self.submitted.lock().expect("submitted").clone()
            }

            /// Records a durable operation an earlier run submitted, which recovery answers after
            /// a relaunch without this process ever asking for it.
            pub(crate) fn submit_for_recovery(&self, mutation: Mutation) {
                self.submitted
                    .lock()
                    .expect("submitted")
                    .push(mutation.clone());
                self.publish(|snapshot| {
                    snapshot.pending = true;
                    snapshot.pending_operation = Some(mutation);
                });
            }
        }

        impl WorkspaceEdits for ScriptedEdits {
            fn snapshot(&self) -> WorkspaceSnapshot {
                self.settle();
                self.snapshot.lock().expect("snapshot").clone()
            }

            fn shared_tab_order(&self) -> bool {
                self.snapshot.lock().expect("snapshot").shared_tab_order
            }

            fn availability(&self) -> (bool, bool) {
                self.settle();
                let snapshot = self.snapshot.lock().expect("snapshot");
                (snapshot.connected, snapshot.pending)
            }

            fn submit(&self, mutation: Mutation) -> bool {
                let mut snapshot = self.snapshot.lock().expect("snapshot");
                if !snapshot.connected || snapshot.pending {
                    return false;
                }
                snapshot.pending = true;
                snapshot.pending_operation = Some(mutation.clone());
                snapshot.outcome = None;
                drop(snapshot);
                self.submitted.lock().expect("submitted").push(mutation);
                self.changes.publish();
                true
            }

            fn subscribe(&self) -> async_channel::Receiver<()> {
                self.changes.subscribe()
            }

            fn retry(&self) {
                self.retries
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }

            fn presented(&self, sequence: u64) {
                self.publish(|snapshot| {
                    snapshot.unseen.retain(|unseen| unseen.sequence != sequence);
                });
            }

            fn forgotten_presented(&self, total: u64) {
                self.publish(|snapshot| {
                    snapshot.forgotten_presented = snapshot
                        .forgotten_presented
                        .max(total.min(snapshot.forgotten));
                });
            }
        }
    }
}

#[cfg(test)]
mod restart_tests {
    use super::*;
    use spaceterm_core::{
        MachineConnection,
        connection::link::CoreLink,
        hierarchy::{Axis, CloseTarget, Mutation},
        protocol::{self, CoreMessage, RawFrame},
        update::facts::{Operation, UpdateCheck, UpdateFacts, Version},
    };
    use std::{rc::Rc, sync::Arc, time::Instant};

    struct Panes(MachineConnection);
    impl WorkspacePaneOpener for Panes {
        fn open(&self, _: spaceterm_core::hierarchy::Id) -> Option<WorkspacePaneSubscription> {
            None
        }
        fn connection(&self) -> Option<MachineConnection> {
            Some(self.0.clone())
        }
        fn placeholder(&self) -> crate::terminal::WorkspaceTerminalSessionFactory {
            crate::terminal::WorkspaceTerminalSessionFactory::pending()
        }
    }

    fn publish(link: &CoreLink, operation: Option<Operation>) {
        let facts = UpdateFacts {
            revision: 1,
            platform: spaceterm_core::update::facts::HOST_PLATFORM,
            running: Version::parse("0.11.1").unwrap(),
            pending: None,
            sessions: 0,
            operation,
            check: UpdateCheck::Disabled,
            skipped: None,
            last_failure: None,
        };
        let detailed = spaceterm_core::update::facts::DetailedUpdateFacts {
            facts,
            continuation: None,
            working: 0,
            restart: None,
        };
        let wire =
            protocol::frame::encode_core(&CoreMessage::DetailedUpdateFacts(Box::new(detailed)))
                .unwrap();
        for frame in wire.frames {
            link.receive(RawFrame::parse(&frame).unwrap(), Instant::now())
                .unwrap();
        }
    }

    #[test]
    fn pane_creation_and_close_wait_for_the_core_to_reconnect() {
        use super::tests::{inventory, pane, tab};
        for operation in [
            Operation::Restarting {
                to: Version::parse("0.11.2").unwrap(),
            },
            Operation::RestartingSameVersion,
        ] {
            let core = MachineConnection::for_identity("spaceterm-development").unwrap();
            let link = CoreLink::new(Arc::new(|_| {}), Arc::new(|| {}), Instant::now());
            core.adopt(link.clone());
            let sessions = WorkspacePaneSessions::with_opener(
                Rc::new(Panes(core)),
                &crate::ui::pane_lifecycle::PaneConstruction::testing(),
            );
            let edits = Rc::new(testing::ScriptedEdits::new(Some(inventory(
                1,
                vec![tab([2; 32], vec![pane([3; 32], None, Axis::Right)])],
            ))));
            let source = WorkspaceEditSource::new(edits.clone());
            let mut binding = Workspaces::new(source.clone(), sessions);
            binding.poll();
            publish(&link, Some(operation));
            edits.set_connected(false);
            binding.poll();
            let mutation = Mutation::CreateTab {
                workspace: [1; 32],
                source: Some([3; 32]),
                position: None,
                control: spaceterm_core::hierarchy::CreateControl::Creator,
            };
            assert!(binding.accepts_edits());
            assert_eq!(
                source.submit(mutation.clone()),
                WorkspaceSubmission::Submitted
            );
            let target = CloseTarget::Pane {
                workspace: [1; 32],
                tab: [2; 32],
                pane: [3; 32],
            };
            let intent = || WorkspaceCloseIntent {
                core: target,
                local: crate::close_confirmation::CloseTarget::Pane {
                    workspace_id: crate::domain::WorkspaceId::new(1),
                    tab_id: crate::domain::TabId::new(2),
                    pane_id: crate::domain::PaneId::new(3),
                },
                keyboard: CloseKeyboard::Unknown,
                review: false,
            };
            assert!(binding.defer_close(intent()).unwrap());
            binding.poll();
            assert!(
                edits.submitted().is_empty(),
                "no new operation crosses the restart fence"
            );
            assert!(binding.take_close_intent().is_none());
            assert_eq!(
                binding.row_status([1; 32], None),
                None,
                "the sidebar shows no update status while the Core restarts"
            );
            publish(&link, None);
            edits.reconnect();
            binding.poll();
            assert_eq!(edits.submitted(), vec![mutation]);
            assert_eq!(binding.take_close_intent().unwrap().core, target);
            assert!(binding.next_refusal().is_none());
            assert!(
                !binding.defer_close(intent()).unwrap(),
                "a close after the reconnect goes to confirmation instead of waiting"
            );
        }
    }
    #[test]
    fn group_edits_wait_for_no_core_restart() {
        use super::tests::{inventory, pane, tab};
        let core = MachineConnection::for_identity("spaceterm-development").unwrap();
        let link = CoreLink::new(Arc::new(|_| {}), Arc::new(|| {}), Instant::now());
        core.adopt(link.clone());
        let sessions = WorkspacePaneSessions::with_opener(
            Rc::new(Panes(core)),
            &crate::ui::pane_lifecycle::PaneConstruction::testing(),
        );
        let edits = Rc::new(testing::ScriptedEdits::new(Some(inventory(
            1,
            vec![tab([2; 32], vec![pane([3; 32], None, Axis::Right)])],
        ))));
        let source = WorkspaceEditSource::new(edits.clone());
        let mut binding = Workspaces::new(source.clone(), sessions);
        binding.poll();
        let rename = Mutation::RenameGroup {
            group: [9; 32],
            name: "Group".to_owned(),
            named_at: 1,
        };
        publish(
            &link,
            Some(Operation::Restarting {
                to: Version::parse("0.11.2").unwrap(),
            }),
        );
        for connected in [true, false] {
            edits.set_connected(connected);
            binding.poll();
            assert!(
                binding.group_edit_blocker().is_some(),
                "an announced restart blocks Group edits, connected or not"
            );
            assert!(binding.reserve_group_edits().is_err());
        }
        publish(&link, None);
        edits.reconnect();
        binding.poll();
        assert!(
            edits.submitted().is_empty(),
            "a refused Group edit never runs after the reconnect"
        );
        assert_eq!(binding.group_edit_blocker(), None);
        let owner = source.owner();
        let reservation = binding.reserve_group_edits().unwrap();
        assert!(
            binding
                .submit_group_edit(rename.clone(), owner.ticket(), &reservation)
                .is_ok()
        );
        assert_eq!(edits.submitted(), vec![rename]);
    }

    /// A window bound to one Core, with the handle that announces its restarts.
    fn restartable() -> (
        CoreLink,
        Rc<testing::ScriptedEdits>,
        WorkspaceEditSource,
        Workspaces,
    ) {
        use super::tests::{inventory, pane, tab};
        let core = MachineConnection::for_identity("spaceterm-development").unwrap();
        let link = CoreLink::new(Arc::new(|_| {}), Arc::new(|| {}), Instant::now());
        core.adopt(link.clone());
        let sessions = WorkspacePaneSessions::with_opener(
            Rc::new(Panes(core)),
            &crate::ui::pane_lifecycle::PaneConstruction::testing(),
        );
        let edits = Rc::new(testing::ScriptedEdits::new(Some(inventory(
            1,
            vec![tab([2; 32], vec![pane([3; 32], None, Axis::Right)])],
        ))));
        let source = WorkspaceEditSource::new(edits.clone());
        let mut binding = Workspaces::new(source.clone(), sessions);
        binding.poll();
        (link, edits, source, binding)
    }

    fn restarting() -> Option<Operation> {
        Some(Operation::Restarting {
            to: Version::parse("0.11.2").unwrap(),
        })
    }

    /// A Group edit goes to its Core now or not at all, so it never waits behind another edit
    /// and runs after a restart another holder's copy of the edit did not wait for.
    #[test]
    fn a_group_edit_behind_a_busy_connection_is_refused_rather_than_queued() {
        let (link, edits, source, mut binding) = restartable();
        let create = Mutation::CreateTab {
            workspace: [1; 32],
            source: Some([3; 32]),
            position: None,
            control: spaceterm_core::hierarchy::CreateControl::Creator,
        };
        assert_eq!(
            source.submit(create.clone()),
            WorkspaceSubmission::Submitted
        );
        assert!(
            binding.reserve_group_edits().is_err(),
            "the connection is busy with the new Tab"
        );
        publish(&link, restarting());
        edits.set_connected(false);
        binding.poll();
        publish(&link, None);
        edits.reconnect();
        edits.answer(spaceterm_core::hierarchy::Outcome::Accepted { target: [7; 32] });
        binding.poll();
        assert_eq!(
            edits.submitted(),
            vec![create],
            "the refused Ungroup never runs after the reconnect"
        );
    }

    /// A Group edit holds its Core from before its first edit until its last answer, so no
    /// other edit takes the Core between them. Dropping the hold frees the Core.
    #[test]
    fn a_held_core_admits_only_the_group_edit_that_holds_it() {
        let (_link, edits, source, mut binding) = restartable();
        let reservation = binding.reserve_group_edits().unwrap();
        assert!(
            binding.reserve_group_edits().is_err(),
            "one Group edit holds the Core at a time"
        );
        let create = Mutation::CreateTab {
            workspace: [1; 32],
            source: Some([3; 32]),
            position: None,
            control: spaceterm_core::hierarchy::CreateControl::Creator,
        };
        assert_eq!(
            source.submit(create.clone()),
            WorkspaceSubmission::Refused(WorkspaceRefusalReason::Pending),
            "another edit waits for the Group edit"
        );
        let ungroup = Mutation::Ungroup { group: [9; 32] };
        let owner = source.owner();
        assert!(
            binding
                .submit_group_edit(ungroup.clone(), owner.ticket(), &reservation)
                .is_ok()
        );
        edits.answer(spaceterm_core::hierarchy::Outcome::Accepted { target: [9; 32] });
        binding.poll();
        drop(reservation);
        assert_eq!(
            source.submit(create.clone()),
            WorkspaceSubmission::Submitted
        );
        assert_eq!(edits.submitted(), vec![ungroup, create]);
    }

    /// A Group edit whose connection drops before its Core admits it is refused, even while
    /// ordinary edits wait out an announced restart.
    #[test]
    fn a_group_edit_lost_before_its_core_admits_it_does_not_wait_for_the_restart() {
        let (link, edits, source, mut binding) = restartable();
        let rename = Mutation::RenameGroup {
            group: [9; 32],
            name: "Group".to_owned(),
            named_at: 1,
        };
        let owner = source.owner();
        let reservation = binding.reserve_group_edits().unwrap();
        let completion = binding
            .submit_group_edit(rename.clone(), owner.ticket(), &reservation)
            .unwrap();
        assert_eq!(edits.submitted(), vec![rename.clone()], "it went at once");
        publish(&link, restarting());
        edits.lose_unclaimed();
        binding.poll();
        assert_eq!(
            completion.try_recv().unwrap().unwrap_err(),
            WorkspaceRefusalReason::Offline
        );
        publish(&link, None);
        edits.reconnect();
        binding.poll();
        assert_eq!(edits.submitted(), vec![rename], "it is not sent again");
        assert!(
            binding.next_refusal().is_none(),
            "the Group edit's own surface presents its refusal"
        );
    }

    #[test]
    fn intents_waiting_for_a_restart_expire_at_their_own_deadline() {
        use crate::terminal::core_session::restart::RECONNECT_LIMIT;
        let began = Instant::now();
        for (reconnected, dispatches) in [
            (
                began + RECONNECT_LIMIT - std::time::Duration::from_secs(1),
                true,
            ),
            (began + RECONNECT_LIMIT, false),
        ] {
            let mut pending = super::pending::PendingEdits::default();
            assert_eq!(
                pending.follow_restart(true, began),
                Some(began + RECONNECT_LIMIT)
            );
            let (reply, answer) = async_channel::bounded(1);
            let mutation = Mutation::CreateTab {
                workspace: [1; 32],
                source: Some([3; 32]),
                position: None,
                control: spaceterm_core::hierarchy::CreateControl::Creator,
            };
            pending
                .push(mutation.clone(), Some(reply), None, None)
                .unwrap();
            // Fresh facts no longer report the restart once the Core reconnects.
            assert_eq!(pending.follow_restart(false, reconnected), None);
            if dispatches {
                assert_eq!(pending.next_dispatch(), Some(mutation.clone()));
                assert!(answer.try_recv().is_err());
                // After the reconnect, an ordinary disconnection refuses what waits again.
                let (reply, later) = async_channel::bounded(1);
                pending.push(mutation, Some(reply), None, None).unwrap();
                pending.disconnect();
                assert_eq!(
                    later.try_recv().unwrap().unwrap_err(),
                    WorkspaceRefusalReason::Offline
                );
            } else {
                assert_eq!(pending.next_dispatch(), None, "the wait ran out");
                assert_eq!(
                    answer.try_recv().unwrap().unwrap_err(),
                    WorkspaceRefusalReason::Offline
                );
            }
        }
    }

    #[test]
    fn a_close_fenced_before_the_restart_announcement_waits_for_fresh_confirmation() {
        use super::tests::{inventory, pane, tab};
        for (new_session, consent) in [
            (false, CloseConsent::Direct),
            (false, CloseConsent::Confirmed),
            (true, CloseConsent::Direct),
            (true, CloseConsent::Confirmed),
        ] {
            let core = MachineConnection::for_identity("spaceterm-development").unwrap();
            let sessions = WorkspacePaneSessions::with_opener(
                Rc::new(Panes(core)),
                &crate::ui::pane_lifecycle::PaneConstruction::testing(),
            );
            let initial = inventory(
                1,
                vec![tab([2; 32], vec![pane([3; 32], None, Axis::Right)])],
            );
            let edits = Rc::new(testing::ScriptedEdits::new(Some(initial.clone())));
            let source = WorkspaceEditSource::new(edits.clone());
            let mut binding = Workspaces::new(source, sessions);
            binding.poll();
            let target = CloseTarget::Pane {
                workspace: [1; 32],
                tab: [2; 32],
                pane: [3; 32],
            };
            let local = crate::close_confirmation::CloseTarget::Pane {
                workspace_id: crate::domain::WorkspaceId::new(1),
                tab_id: crate::domain::TabId::new(2),
                pane_id: crate::domain::PaneId::new(3),
            };
            let approval = binding.close_approval(target).unwrap();
            assert_eq!(
                binding.close(approval, local, consent),
                WorkspaceSubmission::Submitted
            );
            let mut reconnected = initial;
            reconnected.close.as_mut().unwrap().boot = [10; 32];
            if new_session {
                reconnected.close.as_mut().unwrap().sessions[0].session = Some([4; 32]);
            }
            edits.set_inventory(reconnected);
            edits.answer(spaceterm_core::hierarchy::Outcome::StaleConfirmation);
            binding.poll();
            let retry = binding.take_close_intent();
            assert_eq!(retry.is_some(), !new_session);
            if let Some(retry) = retry {
                assert_eq!((retry.core, retry.local), (target, local));
                assert_eq!(
                    retry.review,
                    consent == CloseConsent::Confirmed,
                    "the new boot invalidates the person's confirmation, and only that"
                );
            }
            assert_eq!(
                binding.next_stale_close().is_some(),
                new_session,
                "a new Terminal Session always needs the person's fresh review"
            );
        }
    }
}
