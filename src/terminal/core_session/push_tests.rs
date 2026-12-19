//! The Pane worker against a real server over an in-process connection.
use super::*;
use crate::runtime::{HostCommands as _, Served};
use crate::terminal::geometry::{BackingScale, CellGridSize, LogicalCellSize, LogicalSize};
use spaceterm_core::connection::admitted::AdmittedConnection;
use spaceterm_core::connection::carrier::{
    Carrier, CarrierError, Flush, Offer, Priority, Readiness,
};
use spaceterm_core::connection::io;
use spaceterm_core::connection::link::LinkSink;
use spaceterm_core::connection::loopback::Loopback;
use spaceterm_core::connection::outbox::Outbox;
use spaceterm_core::connection::service::{Peer, SharedPaneService};
use spaceterm_core::connection::sync::SyncWorker;
use spaceterm_core::protocol::{self, RawFrame};
use std::sync::atomic::AtomicUsize;
use std::time::Instant;

#[derive(Default)]
struct StartReplyLoss {
    /// The server's end drops every Input message while set, so input stays unconfirmed.
    hold_input: AtomicBool,
    /// The channel and serial of each held Input message that carried a key.
    held_keys: Mutex<Vec<(protocol::Channel, u32)>>,
    armed: AtomicBool,
    starts: AtomicUsize,
    accepted: Mutex<Option<[u8; 32]>>,
    observed: Mutex<Vec<[u8; 32]>>,
    /// Loses the reply to the next background start once set, after the real host ran it.
    lose_prepare: AtomicBool,
    /// A background start's reply was lost.
    prepare_lost: AtomicBool,
}

/// Frames and bytes on one connection, in each direction.
#[derive(Default)]
struct Traffic {
    /// The client's requests, input, views, acknowledgements and pings.
    client_frames: AtomicUsize,
    client_bytes: AtomicUsize,
    /// The server's replies, frames, Pane events, inventory and pings.
    core_frames: AtomicUsize,
    core_bytes: AtomicUsize,
}

impl Traffic {
    /// Client frames, client bytes, server frames and server bytes so far.
    fn totals(&self) -> [usize; 4] {
        [
            &self.client_frames,
            &self.client_bytes,
            &self.core_frames,
            &self.core_bytes,
        ]
        .map(|count| count.load(Ordering::SeqCst))
    }
}

/// The server's end of the connection, counting everything that crosses it.
struct Counting {
    inner: Loopback,
    traffic: Arc<Traffic>,
    start_loss: Arc<StartReplyLoss>,
    requests: protocol::frame::Assembler,
    starting: Option<protocol::RequestId>,
    preparing: Option<protocol::RequestId>,
}

impl Carrier for Counting {
    fn offer(&mut self, frame: &[u8], priority: Priority) -> Result<Offer, CarrierError> {
        // Claim replies fit one frame. Lose the accepted start's reply at the carrier,
        // after the real host created its Session and before the worker can confirm it.
        let raw = RawFrame::parse(frame)?;
        let attached = if raw.kind == protocol::frame::Kind::Reply as u8 {
            match protocol::frame::Assembler::default().core(raw)? {
                Some(protocol::CoreMessage::Reply(reply))
                    if self.preparing == Some(reply.id)
                        && self.start_loss.lose_prepare.swap(false, Ordering::AcqRel) =>
                {
                    self.start_loss.prepare_lost.store(true, Ordering::Release);
                    self.inner.close();
                    return Err(CarrierError::Closed);
                }
                Some(protocol::CoreMessage::Reply(reply)) => match reply.result {
                    Ok(protocol::ReplyBody::Claim(protocol::ClaimReply::Attached { lease })) => {
                        if self.starting == Some(reply.id)
                            && self.start_loss.armed.swap(false, Ordering::AcqRel)
                        {
                            *self.start_loss.accepted.lock().unwrap() = Some(lease.session);
                            self.inner.close();
                            return Err(CarrierError::Closed);
                        }
                        Some(lease.session)
                    }
                    _ => None,
                },
                _ => None,
            }
        } else {
            None
        };
        let offer = self.inner.offer(frame, priority)?;
        if offer == Offer::Accepted
            && let Some(session) = attached
        {
            self.start_loss.observed.lock().unwrap().push(session);
        }
        if offer == Offer::Accepted {
            self.traffic.core_frames.fetch_add(1, Ordering::SeqCst);
            self.traffic
                .core_bytes
                .fetch_add(frame.len(), Ordering::SeqCst);
        }
        Ok(offer)
    }
    fn flush(&mut self) -> Result<Flush, CarrierError> {
        self.inner.flush()
    }
    fn receive(&mut self) -> Result<Option<RawFrame>, CarrierError> {
        let mut frame = self.inner.receive()?;
        while let Some(held) = &frame
            && self.start_loss.hold_input.load(Ordering::Acquire)
            && held.kind == protocol::frame::Kind::Input as u8
        {
            if let Some(protocol::ClientMessage::Input(input)) =
                self.requests.client(held.clone())?
                && input
                    .events
                    .iter()
                    .any(|event| matches!(event, protocol::InputEvent::Key(_)))
            {
                self.start_loss
                    .held_keys
                    .lock()
                    .unwrap()
                    .push((input.channel, input.serial));
            }
            self.traffic.client_frames.fetch_add(1, Ordering::SeqCst);
            frame = self.inner.receive()?;
        }
        if let Some(frame) = &frame {
            if let Some(protocol::ClientMessage::Request(request)) =
                self.requests.client(frame.clone())?
                && matches!(&request.operation, protocol::Operation::Claim(claim)
                    if matches!(claim.claim, pane::AttachmentClaim::Start { .. }
                        | pane::AttachmentClaim::Select { explicit: true }))
            {
                self.start_loss.starts.fetch_add(1, Ordering::SeqCst);
                self.starting = Some(request.id);
            }
            if let Some(protocol::ClientMessage::Request(request)) =
                self.requests.client(frame.clone())?
                && matches!(&request.operation, protocol::Operation::Claim(claim)
                    if matches!(claim.claim, pane::AttachmentClaim::Prepare { .. }))
            {
                self.preparing = Some(request.id);
            }
            self.traffic.client_frames.fetch_add(1, Ordering::SeqCst);
            // The length prefix and the kind byte, then the body.
            self.traffic
                .client_bytes
                .fetch_add(5 + frame.body.len(), Ordering::SeqCst);
        }
        Ok(frame)
    }
    fn readiness(&self) -> Readiness {
        self.inner.readiness()
    }
    fn close(&mut self) {
        self.inner.close();
    }
}

type Bell = Arc<(Mutex<bool>, std::sync::Condvar)>;
type Stops = Arc<Mutex<Vec<Box<dyn FnOnce() + Send>>>>;

fn ring(bell: &Bell) {
    *bell.0.lock().unwrap() = true;
    bell.1.notify_all();
}

/// Runs the service's ticks when its wake rings or its deadline passes, as the host's accept
/// loop does. It waits without a deadline when the service has no timed work.
fn ticking(
    service: SharedPaneService,
    running: Arc<AtomicBool>,
    bell: Bell,
) -> std::thread::JoinHandle<()> {
    service.lock().unwrap().ticker(Arc::new({
        let bell = Arc::clone(&bell);
        move || ring(&bell)
    }));
    std::thread::spawn(move || {
        while running.load(Ordering::Acquire) {
            let deadline = service.lock().unwrap().tick(Instant::now());
            let mut rung = bell.0.lock().unwrap();
            while !*rung && running.load(Ordering::Acquire) {
                rung = match deadline {
                    None => bell.1.wait(rung).unwrap(),
                    Some(deadline) => {
                        let wait = deadline.saturating_duration_since(Instant::now());
                        if wait.is_zero() {
                            break;
                        }
                        bell.1.wait_timeout(rung, wait).unwrap().0
                    }
                };
            }
            *rung = false;
        }
    })
}

/// A real server and loopback connection shared by Pane presentation tests.
pub(crate) struct ConnectedPane {
    pub(crate) factory: CoreSessionFactory,
    /// The state of the first Pane, which `factory` starts.
    pub(crate) state: Arc<CorePaneState>,
    traffic: Arc<Traffic>,
    start_loss: Arc<StartReplyLoss>,
    stop: Option<Box<dyn FnOnce()>>,
    pub(crate) reconnect: Box<dyn Fn() -> spaceterm_core::connection::link::CoreLink>,
    service: SharedPaneService,
    watches: Arc<Mutex<Vec<Arc<claim::ControlWatch>>>>,
    controls: PaneControls,
    attachments: spaceterm_core::attachments::Attachments,
    stops: Stops,
    bell: Bell,
}

impl ConnectedPane {
    pub(crate) fn new() -> Self {
        Self::with_connection(MachineConnection::for_identity("spaceterm-development").unwrap())
    }

    fn with_connection(connection: MachineConnection) -> Self {
        let mut host = crate::runtime::directory_testing::terminal_host();
        host.prepare_initial_organization().unwrap();
        Self::with_host(connection, host)
    }

    pub(crate) fn with_host(
        connection: MachineConnection,
        mut host: crate::runtime::WorkspaceHost,
    ) -> Self {
        let Reply::Inventory { inventory, .. } = host.request([1; 32], [1; 32], Request::Inventory)
        else {
            panic!("fixture inventory unavailable");
        };
        let workspace = inventory.workspaces[0].id;
        let pane_id = inventory.workspaces[0].tabs[0].root_pane;
        let attachments = spaceterm_core::attachments::Attachments::memory();
        attachments.initialize(&inventory, Some(workspace)).unwrap();
        let permit = attachments.permit(pane_id).unwrap();
        let controls = PaneControls::default();
        let (factory, state) = CoreSessionFactory::for_pane(
            connection.clone(),
            &controls,
            crate::platform::runtime_local_filesystem(),
            pane_id,
            Arc::default(),
        );
        state.start_created();
        let watches = Arc::new(Mutex::new(vec![claim::ControlWatch::new(
            Arc::clone(&state),
            pane_id,
        )]));
        let first = Arc::clone(&state);
        let factory = factory.with_attachment(permit);
        let traffic = Arc::new(Traffic::default());
        let start_loss = Arc::new(StartReplyLoss::default());
        let service: SharedPaneService = Arc::new(Mutex::new(Box::new(Served::new(host))));
        let running = Arc::new(AtomicBool::new(true));
        let bell = Bell::default();
        let ticks = ticking(
            Arc::clone(&service),
            Arc::clone(&running),
            Arc::clone(&bell),
        );
        let stops = Stops::default();
        let reconnect = Box::new({
            let (service, traffic, stops) = (
                Arc::clone(&service),
                Arc::clone(&traffic),
                Arc::clone(&stops),
            );
            let start_loss = Arc::clone(&start_loss);
            let watches = Arc::clone(&watches);
            let count = AtomicUsize::new(0);
            move || {
                let (client, core) = Loopback::pair(1 << 20).unwrap();
                let core = Counting {
                    inner: core,
                    traffic: Arc::clone(&traffic),
                    start_loss: Arc::clone(&start_loss),
                    requests: protocol::frame::Assembler::default(),
                    starting: None,
                    preparing: None,
                };
                let (waker, wake) = io::Waker::new().unwrap();
                let outbox =
                    Outbox::new(Arc::clone(&wake), spaceterm_core::protocol::version::WORK);
                let mut id = [1; 32];
                id[..8]
                    .copy_from_slice(&(count.fetch_add(1, Ordering::SeqCst) as u64).to_le_bytes());
                let peer = Peer {
                    client: [1; 32],
                    connection: id,
                    pairing: None,
                };
                service
                    .lock()
                    .unwrap()
                    .admitted(&peer, "Test".into(), outbox.clone());
                let (sync, _sync_thread) = SyncWorker::spawn().unwrap();
                let stopping = Arc::new(AtomicBool::new(false));
                // Adopt before serving, so an inventory wake can only find this admitted link.
                let events = Arc::clone(&watches);
                let link = io::spawn_link(
                    Box::new(client),
                    Arc::new(move |event| {
                        for watch in events.lock().unwrap().iter() {
                            watch.deliver(match &event {
                                spaceterm_core::connection::link::LinkEvent::Inventory(
                                    revision,
                                ) => spaceterm_core::connection::link::LinkEvent::Inventory(
                                    Arc::clone(revision),
                                ),
                                spaceterm_core::connection::link::LinkEvent::Health(health) => {
                                    spaceterm_core::connection::link::LinkEvent::Health(*health)
                                }
                                spaceterm_core::connection::link::LinkEvent::UpdateFacts(facts) => {
                                    spaceterm_core::connection::link::LinkEvent::UpdateFacts(
                                        Arc::clone(facts),
                                    )
                                }
                            });
                        }
                    }),
                )
                .unwrap();
                connection.adopt(link.clone());
                let serving = {
                    let (service, stopping) = (Arc::clone(&service), Arc::clone(&stopping));
                    std::thread::spawn(move || {
                        let admitted =
                            AdmittedConnection::new(peer, outbox, sync, None, Instant::now());
                        io::serve(Box::new(core), admitted, &waker, &service, &stopping);
                    })
                };
                let closed = link.clone();
                stops.lock().unwrap().push(Box::new(move || {
                    stopping.store(true, Ordering::Release);
                    wake.wake();
                    serving.join().unwrap();
                    closed.close();
                }));
                link
            }
        });
        reconnect();
        Self {
            factory,
            state: first,
            traffic,
            start_loss,
            reconnect,
            service: Arc::clone(&service),
            watches,
            controls,
            attachments,
            stops: Arc::clone(&stops),
            bell: Arc::clone(&bell),
            stop: Some(Box::new(move || {
                running.store(false, Ordering::Release);
                ring(&bell);
                for stop in std::mem::take(&mut *stops.lock().unwrap()) {
                    stop();
                }
                ticks.join().unwrap();
                service.lock().unwrap().shutdown().unwrap();
            })),
        }
    }

    pub(crate) fn connection(&self) -> MachineConnection {
        self.factory.core.clone()
    }

    pub(crate) fn pane(&self, pane: [u8; 32]) -> (CoreSessionFactory, Arc<CorePaneState>) {
        let (factory, state) = CoreSessionFactory::for_pane(
            self.connection(),
            &self.controls,
            crate::platform::runtime_local_filesystem(),
            pane,
            Arc::default(),
        );
        self.watches
            .lock()
            .unwrap()
            .push(claim::ControlWatch::new(Arc::clone(&state), pane));
        (
            factory.with_attachment(self.attachments.permit(pane).unwrap()),
            state,
        )
    }

    pub(crate) fn stop_core(&self) {
        for stop in std::mem::take(&mut *self.stops.lock().unwrap()) {
            stop();
        }
        self.service.lock().unwrap().shutdown().unwrap();
    }

    pub(crate) fn restore_core(&self, host: crate::runtime::WorkspaceHost) {
        let mut service = self.service.lock().unwrap();
        *service = Box::new(Served::new(host));
        let bell = Arc::clone(&self.bell);
        service.ticker(Arc::new(move || ring(&bell)));
        ring(&self.bell);
    }

    /// Loses the reply to the next background start, after the real host ran it.
    pub(crate) fn lose_next_prepare_reply(&self) {
        self.start_loss.lose_prepare.store(true, Ordering::Release);
    }

    /// Whether a background start's reply was lost.
    pub(crate) fn prepare_reply_lost(&self) -> bool {
        self.start_loss.prepare_lost.load(Ordering::Acquire)
    }

    pub(crate) fn starts(&self) -> usize {
        self.start_loss.starts.load(Ordering::SeqCst)
    }

    pub(crate) fn sessions(&self) -> Vec<[u8; 32]> {
        self.service.lock().unwrap().sessions()
    }
}

pub(crate) fn paired_connection(
    connector: Arc<dyn spaceterm_core::direct::DirectConnector>,
) -> MachineConnection {
    use spaceterm_core::direct::{MachinePin, PairedDevice};
    MachineConnection::direct(
        "spaceterm-development",
        [4; 32],
        PairedDevice {
            pin: MachinePin {
                build: "spaceterm-development".into(),
                core: [9; 32],
                public_key: [2; 32],
                certificate: [3; 32],
            },
            pairing: [5; 32],
            client: [1; 32],
        },
        connector,
    )
    .unwrap()
}

pub(crate) fn await_status(state: &CorePaneState, expected: CorePaneStatus) {
    let until = Instant::now() + Duration::from_secs(10);
    while state.status() != expected {
        assert!(
            Instant::now() < until,
            "expected {expected:?}, got {:?}",
            state.status()
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// A paired Pane, started, shown and admitting input, whose server end can hold input.
fn typing_pane() -> (ConnectedPane, crate::terminal::StartedTerminalSession) {
    use spaceterm_core::direct::{DirectConnection, DirectConnector, DirectError};
    struct Away;
    impl DirectConnector for Away {
        fn connect(&self) -> Result<DirectConnection, DirectError> {
            Err(DirectError::Transport)
        }
    }
    let core = ConnectedPane::with_connection(paired_connection(Arc::new(Away)));
    let started = core
        .factory
        .start(
            *super::tests::Adapter::new().handle.geometry.lock().unwrap(),
            TerminalAppearanceUpdate::builtin().unwrap(),
        )
        .unwrap();
    started.handle.set_presentable(true);
    started.handle.interactive_focus(true, true);
    admitted(&started);
    (core, started)
}

fn admitted(started: &crate::terminal::StartedTerminalSession) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while started.handle.interactive_input() != InteractiveInput::Accepted {
        assert!(Instant::now() < deadline, "the server never admitted input");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Types `text` while the server end holds input, and waits until it left this client.
fn type_unconfirmed(
    core: &ConnectedPane,
    started: &crate::terminal::StartedTerminalSession,
    text: &str,
) {
    core.start_loss.hold_input.store(true, Ordering::Release);
    let before = core.traffic.totals()[0];
    started.handle.key(KeyInput::text_input(text));
    let deadline = Instant::now() + Duration::from_secs(10);
    while core.traffic.totals()[0] == before {
        assert!(Instant::now() < deadline, "the input never left the client");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Loses the connection and reconnects the same Terminal Session.
fn lose_and_reconnect(core: &ConnectedPane, state: &CorePaneState) {
    use spaceterm_core::connection::link::LinkError;
    let generation = state.connection_generation();
    core.factory.core.link().unwrap().fail(LinkError::Closed);
    let until = Instant::now() + Duration::from_secs(8);
    while state.connection_generation() == generation
        && !matches!(state.status(), CorePaneStatus::Failed(_))
    {
        assert!(Instant::now() < until, "the loss was never noticed");
        std::thread::sleep(Duration::from_millis(5));
    }
    core.start_loss.hold_input.store(false, Ordering::Release);
    (core.reconnect)();
    await_status(state, CorePaneStatus::Connected);
}

/// What the Pane's status is told once the reattached Session admits input.
fn reattach_notice(
    started: &crate::terminal::StartedTerminalSession,
) -> Option<unsent::UnsentNotice> {
    admitted(started);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let change = started.handle.take_unsent_input();
        if change.notice.is_some() || Instant::now() >= deadline {
            return change.notice;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// #902: after a lost connection the same Terminal Session tells the person, once, that what
/// the Core never confirmed may not have been sent, and keeps it to copy. Nothing is resent.
#[test]
fn a_reattached_session_offers_what_a_lost_connection_left_unconfirmed() {
    let (core, started) = typing_pane();
    let state = Arc::clone(&core.factory.state);
    type_unconfirmed(&core, &started, "make install");
    lose_and_reconnect(&core, &state);
    assert_eq!(
        reattach_notice(&started),
        Some(unsent::UnsentNotice {
            interruption: unsent::Interruption::Connection,
            input: unsent::UnsentInput {
                delivery: unsent::Delivery::Unknown,
                text: "make install".into(),
            },
        })
    );
    assert_eq!(
        started.handle.take_unsent_input(),
        Default::default(),
        "it says so once"
    );
    drop(started);
}

/// Types `text` while the server end holds input, and waits until its key left this client.
fn type_held_key(
    core: &ConnectedPane,
    started: &crate::terminal::StartedTerminalSession,
    text: &str,
) -> (protocol::Channel, u32) {
    core.start_loss.hold_input.store(true, Ordering::Release);
    let before = core.start_loss.held_keys.lock().unwrap().len();
    started.handle.key(KeyInput::text_input(text));
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(held) = core.start_loss.held_keys.lock().unwrap().get(before) {
            return *held;
        }
        assert!(Instant::now() < deadline, "the key never left the client");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The Core refuses the first of two keys in flight for an idle restart grant, and the worker
/// sees the refusal while nothing else is queued. Both keys are kept, and the reattached
/// Session offers all of what was typed.
#[test]
fn a_refusal_seen_while_idle_keeps_every_key_in_flight() {
    use protocol::{CoreMessage, PaneMessage, frame::encode_core};
    let (core, started) = typing_pane();
    let state = Arc::clone(&core.factory.state);
    let (channel, refused) = type_held_key(&core, &started, "git ");
    type_held_key(&core, &started, "push");
    let wire = encode_core(&CoreMessage::Pane(PaneMessage {
        channel,
        event: protocol::PaneEvent::InputRestarting {
            channel,
            serial: refused,
        },
    }))
    .unwrap();
    let link = core.factory.core.link().unwrap();
    for bytes in &wire.frames {
        link.receive(RawFrame::parse(bytes).unwrap(), Instant::now())
            .unwrap();
    }
    core.start_loss.hold_input.store(false, Ordering::Release);
    let notice = reattach_notice(&started).expect("the reattached Session says what was kept");
    assert_eq!(notice.interruption, unsent::Interruption::Restart);
    assert_eq!(notice.input.text, "git push", "no key in flight is lost");
    drop(state);
    drop(started);
}

/// Text typed at a hidden prompt is never kept, even when the prompt ended before the
/// connection was lost. The loss is still reported.
#[test]
fn password_text_is_never_offered_after_a_lost_connection() {
    let (core, started) = typing_pane();
    let state = Arc::clone(&core.factory.state);
    // The program reads a password, as `sudo` does, while the person types it.
    state.hidden_input.store(true, Ordering::Release);
    type_unconfirmed(&core, &started, "hunter2");
    // The prompt ended before the connection was lost.
    state.hidden_input.store(false, Ordering::Release);
    lose_and_reconnect(&core, &state);
    let notice = reattach_notice(&started).expect("the loss is reported");
    assert_eq!(notice.input.text, "", "the password is never kept");
    assert_eq!(notice.input.delivery, unsent::Delivery::Unknown);
    drop(started);
}

/// Closing the window is no lost connection: the link carries the input ahead of the detach,
/// so nothing is kept to offer again.
#[test]
fn closing_the_window_keeps_nothing_to_offer() {
    let (core, started) = typing_pane();
    let state = Arc::clone(&core.factory.state);
    type_unconfirmed(&core, &started, "make install");
    drop(started);
    // The worker leaves when its presentation is dismissed.
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(state.unsent_input(), None);
    assert_eq!(state.take_unsent_notice().notice, None);
}

#[test]
fn a_live_paired_pane_recovers_after_transport_loss() {
    use spaceterm_core::connection::link::LinkError;
    use spaceterm_core::direct::{DirectConnection, DirectConnector, DirectError};
    struct Away;
    impl DirectConnector for Away {
        fn connect(&self) -> Result<DirectConnection, DirectError> {
            Err(DirectError::Transport)
        }
    }
    for lost in [
        LinkError::Closed,
        LinkError::Unresponsive,
        LinkError::Stalled,
    ] {
        let core = ConnectedPane::with_connection(paired_connection(Arc::new(Away)));
        let state = Arc::clone(&core.factory.state);
        let started = core
            .factory
            .start(
                *super::tests::Adapter::new().handle.geometry.lock().unwrap(),
                TerminalAppearanceUpdate::builtin().unwrap(),
            )
            .unwrap();
        await_status(&state, CorePaneStatus::Connected);
        let generation = state.connection_generation();
        let link = core.factory.core.link().unwrap();
        link.fail(lost);
        let expected = CorePaneStatus::Failed(CoreError::Direct(DirectError::Transport));
        let until = Instant::now() + Duration::from_secs(8);
        while !matches!(state.status(), CorePaneStatus::Failed(_)) {
            assert!(
                Instant::now() < until,
                "the outage never exhausted recovery"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(state.status(), expected, "live loss {lost:?}");
        (core.reconnect)();
        await_status(&state, CorePaneStatus::Connected);
        assert!(state.connection_generation() > generation);
        drop(started);
    }
}

/// Exercise classification before the worker records a submitted start's outcome. Losing the
/// real host's accepted reply must not become a protocol-recovery episode or a second start.
#[test]
fn a_paired_worker_recovers_the_original_session_after_losing_its_start_reply() {
    use spaceterm_core::direct::{DirectConnection, DirectConnector, DirectError};
    struct Away;
    impl DirectConnector for Away {
        fn connect(&self) -> Result<DirectConnection, DirectError> {
            Err(DirectError::Transport)
        }
    }
    let core = ConnectedPane::with_connection(paired_connection(Arc::new(Away)));
    core.start_loss.armed.store(true, Ordering::Release);
    let state = Arc::clone(&core.factory.state);
    let started = core
        .factory
        .start(
            *super::tests::Adapter::new().handle.geometry.lock().unwrap(),
            TerminalAppearanceUpdate::builtin().unwrap(),
        )
        .unwrap();
    let until = Instant::now() + Duration::from_secs(10);
    while !matches!(state.status(), CorePaneStatus::Failed(_)) {
        assert!(
            Instant::now() < until,
            "the lost start did not exhaust recovery"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    let original = core
        .start_loss
        .accepted
        .lock()
        .unwrap()
        .expect("the host accepted a start before its reply was lost");
    assert_eq!(core.start_loss.starts.load(Ordering::SeqCst), 1);
    assert!(
        state.start_unconfirmed(),
        "the lost reply must leave the original start unconfirmed"
    );
    assert_eq!(
        state.status(),
        CorePaneStatus::Failed(CoreError::Direct(DirectError::Transport)),
        "transport classification must happen before claim bookkeeping"
    );
    assert!(
        core.start_loss.observed.lock().unwrap().is_empty(),
        "no successful claim reply reached the old link"
    );

    (core.reconnect)();
    await_status(&state, CorePaneStatus::Connected);
    assert!(!state.start_unconfirmed());
    assert_eq!(
        core.start_loss.starts.load(Ordering::SeqCst),
        1,
        "recovery must not submit a second shell start"
    );
    let observed = core.start_loss.observed.lock().unwrap();
    assert!(
        !observed.is_empty(),
        "recovery must observe a running Session"
    );
    assert!(
        observed.iter().all(|session| *session == original),
        "recovery must find the original Session"
    );
    drop(started);
}

impl Drop for ConnectedPane {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            stop();
        }
    }
}

/// A visible idle Pane sends no periodic client requests after its shell appears.
#[test]
fn a_visible_idle_pane_sends_no_periodic_requests() {
    let core = ConnectedPane::new();
    let traffic = &core.traffic;
    let started = core
        .factory
        .start(
            TerminalGeometry::from_viewport(
                LogicalSize::new(640.0, 432.0),
                LogicalCellSize::new(8.0, 18.0),
                BackingScale::ONE,
                CellGridSize::new(2, 2),
            ),
            TerminalAppearanceUpdate::builtin().unwrap(),
        )
        .unwrap();
    started.handle.set_presentable(true);

    // The shell this client started marks no prompt and never names itself. Its output still
    // shows at once.
    let deadline = Instant::now() + Duration::from_secs(10);
    let shell_shown = || {
        while let Ok(event) = started.events.try_recv() {
            if let TerminalSessionEvent::Screen(screen) = event
                && screen
                    .rows
                    .iter()
                    .any(|row| row.iter().any(|cell| !cell.text.trim().is_empty()))
            {
                return true;
            }
        }
        false
    };
    while !shell_shown() {
        assert!(
            Instant::now() < deadline,
            "the shell's prompt never arrived"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    // The connection settles once it stays quiet both ways, so the claim's follow-up messages,
    // such as the view and focus, and any late prompt redraw are behind it.
    let settle_by = Instant::now() + Duration::from_secs(10);
    let mut last = traffic.totals();
    let mut quiet_since = Instant::now();
    while quiet_since.elapsed() < Duration::from_millis(300) {
        assert!(
            Instant::now() < settle_by,
            "the connection never went quiet"
        );
        std::thread::sleep(Duration::from_millis(10));
        let now = traffic.totals();
        if now != last {
            last = now;
            quiet_since = Instant::now();
        }
    }
    let settled = traffic.totals();
    // The polling worker sent about 66 requests in this time.
    std::thread::sleep(Duration::from_secs(1));
    let idle = traffic.totals();

    drop(started);
    let [frames, bytes, ..] = settled;
    assert!(frames > 0 && bytes > 0, "the claim itself is counted");
    assert_eq!(
        idle[..2],
        settled[..2],
        "a visible idle Pane sent frames or bytes"
    );
}

/// Waits for the worker to publish a model whose text holds `marker`, and returns it.
fn published_with(
    models: &async_channel::Receiver<
        Arc<crate::terminal::accessibility::TerminalAccessibilityModel>,
    >,
    marker: &str,
) -> Arc<crate::terminal::accessibility::TerminalAccessibilityModel> {
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut last = None;
    loop {
        while let Ok(model) = models.try_recv() {
            last = Some(model);
        }
        if let Some(model) = last.as_ref().filter(|model| model.text().contains(marker)) {
            return Arc::clone(model);
        }
        assert!(
            Instant::now() < deadline,
            "no published model holds {marker}: {:?}",
            last.map(|model| model.text().to_owned())
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The identity and revision of the output row that holds `marker`, not the command that
/// printed it.
fn row_of(
    model: &crate::terminal::accessibility::TerminalAccessibilityModel,
    marker: &str,
) -> (crate::terminal::accessibility::AccessibilityRowId, u64) {
    model
        .rows()
        .find(|row| row.text.contains(marker) && !row.text.contains("printf"))
        .map(|row| (row.id, row.revision))
        .unwrap_or_else(|| {
            panic!(
                "no output row holds {marker}: {:?}",
                model.rows().map(|row| row.text).collect::<Vec<_>>()
            )
        })
}

/// The Pane worker's own loop against a real server that pushes semantics. Demand delivers a
/// complete document, output arrives as revisions that keep unchanged rows' identities, a
/// hidden Pane keeps its demand and catches up when shown, and a new connection delivers the
/// document again.
#[test]
fn a_demanding_pane_worker_publishes_pushed_semantics_across_output_hide_and_reconnect() {
    use spaceterm_core::connection::link::LinkError;
    use spaceterm_core::direct::{DirectConnection, DirectConnector, DirectError};
    struct Away;
    impl DirectConnector for Away {
        fn connect(&self) -> Result<DirectConnection, DirectError> {
            Err(DirectError::Transport)
        }
    }
    let core = ConnectedPane::with_connection(paired_connection(Arc::new(Away)));
    let state = Arc::clone(&core.factory.state);
    let started = core
        .factory
        .start(
            TerminalGeometry::from_viewport(
                LogicalSize::new(640.0, 432.0),
                LogicalCellSize::new(8.0, 18.0),
                BackingScale::ONE,
                CellGridSize::new(80, 24),
            ),
            TerminalAppearanceUpdate::builtin().unwrap(),
        )
        .unwrap();
    let handle = &started.handle;
    handle.set_presentable(true);
    handle.interactive_focus(true, true);
    handle
        .accessibility_demand_sender()
        .expect("a server Pane accepts semantic demand")
        .request();
    let deadline = Instant::now() + Duration::from_secs(20);
    while handle.interactive_input() != InteractiveInput::Accepted {
        assert!(Instant::now() < deadline, "the server never admitted input");
        std::thread::sleep(Duration::from_millis(10));
    }
    let run = |command: &str| {
        handle.key(KeyInput::text_input(command));
        handle.key(KeyInput {
            physical_key: PhysicalKey::Enter,
            logical_key: "enter".into(),
            text: None,
            ..KeyInput::text_input("")
        });
    };

    run("printf 'SEMANTIC-%s\\n' one");
    let one = published_with(&started.accessibility, "SEMANTIC-one");
    let kept = row_of(&one, "SEMANTIC-one");

    run("printf 'SEMANTIC-%s\\n' two");
    let two = published_with(&started.accessibility, "SEMANTIC-two");
    assert_eq!(
        row_of(&two, "SEMANTIC-one"),
        kept,
        "a revision keeps an unchanged row's identity and revision"
    );

    // Output that lands while the Pane is hidden arrives once it is shown again.
    run("sleep 0.3; printf 'SEMANTIC-%s\\n' three");
    handle.set_presentable(false);
    std::thread::sleep(Duration::from_millis(600));
    assert!(state.accessibility_demand.load(Ordering::Acquire));
    handle.set_presentable(true);
    let three = published_with(&started.accessibility, "SEMANTIC-three");
    assert_eq!(row_of(&three, "SEMANTIC-one"), kept);

    // A new connection has no semantic store; the worker demands again after its claim.
    let generation = state.connection_generation();
    core.factory.core.link().unwrap().fail(LinkError::Closed);
    let until = Instant::now() + Duration::from_secs(8);
    while state.connection_generation() == generation
        && !matches!(state.status(), CorePaneStatus::Failed(_))
    {
        assert!(Instant::now() < until, "the loss was never noticed");
        std::thread::sleep(Duration::from_millis(5));
    }
    while started.accessibility.try_recv().is_ok() {}
    (core.reconnect)();
    await_status(&state, CorePaneStatus::Connected);
    assert!(state.connection_generation() > generation);
    let again = published_with(&started.accessibility, "SEMANTIC-three");
    assert!(
        !again.shares_document(&three),
        "the new connection's document is built from its own complete document"
    );
    // The server rebuilt its store for the new demand, so only row identity carries across.
    assert_eq!(row_of(&again, "SEMANTIC-one").0, kept.0);
    drop(started);
}

/// A shell that prints a banner from its startup files and then waits before it names itself
/// and prompts, as a slow rc file does. `wait` is in seconds.
pub(crate) fn slow_shell(wait: &str) -> (std::path::PathBuf, crate::runtime::WorkspaceHost) {
    use std::os::unix::fs::PermissionsExt;
    let directory = std::env::temp_dir().canonicalize().unwrap().join(format!(
        "spaceterm-slow-shell-{}-{}",
        std::process::id(),
        Instant::now().elapsed().as_nanos()
    ));
    std::fs::create_dir_all(&directory).unwrap();
    let shell = directory.join("shell");
    write_slow_shell(&shell, wait);
    std::fs::set_permissions(&shell, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut host = crate::runtime::directory_testing::terminal_host_with_shell(&shell);
    host.prepare_initial_organization().unwrap();
    (directory, host)
}

/// Writes the shell of [`slow_shell`] at `shell`, waiting `wait` seconds.
pub(crate) fn write_slow_shell(shell: &std::path::Path, wait: &str) {
    std::fs::write(
        shell,
        format!(
            "#!/bin/sh\nprintf 'R3 startup banner\\r\\n'\nsleep {wait}\nprintf '\\033]0;R3 Ready\\007$ '\nexec sleep 60\n"
        ),
    )
    .unwrap();
}

/// Whether any screen reached the view since the last call.
pub(crate) fn screened(started: &crate::terminal::StartedTerminalSession) -> bool {
    std::iter::from_fn(|| started.events.try_recv().ok())
        .filter(|event| matches!(event, TerminalSessionEvent::Screen(_)))
        .count()
        > 0
}

/// Whether a screen that reached the view since the last call shows `text` on one row.
pub(crate) fn screened_text(started: &crate::terminal::StartedTerminalSession, text: &str) -> bool {
    std::iter::from_fn(|| started.events.try_recv().ok()).any(|event| {
        matches!(event, TerminalSessionEvent::Screen(screen) if screen.rows.iter().any(|row| {
            row.iter().map(|cell| cell.text.as_str()).collect::<String>().contains(text)
        }))
    })
}

/// A shell this client starts streams its startup banner at once. The Pane worker's own first
/// focus report is not the person's input, so the shell's name waits through it, while the Core
/// publishes the provisional shell name, until the Session names itself.
#[test]
fn a_starting_shell_streams_its_banner_while_its_name_waits_through_its_own_focus_report() {
    let (directory, host) = slow_shell("2");
    let core = ConnectedPane::with_host(
        MachineConnection::for_identity("spaceterm-development").unwrap(),
        host,
    );
    let state = Arc::clone(&core.state);
    let started = core
        .factory
        .start(
            *super::tests::Adapter::new().handle.geometry.lock().unwrap(),
            TerminalAppearanceUpdate::builtin().unwrap(),
        )
        .unwrap();
    started.handle.set_presentable(true);
    started.handle.interactive_focus(true, true);
    let until = Instant::now() + Duration::from_secs(10);
    while !state.startup_quiet() {
        assert!(Instant::now() < until, "the Pane never attached");
        std::thread::sleep(Duration::from_millis(5));
    }
    let began = Instant::now();
    while !screened_text(&started, "R3 startup banner") {
        assert!(
            state.shell_starting(),
            "the startup banner streams before the shell names itself"
        );
        assert!(
            began.elapsed() < Duration::from_secs(10),
            "the startup banner never streamed"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    while began.elapsed() < Duration::from_millis(1200) {
        assert!(state.shell_starting(), "the name waits for the shell's own");
        std::thread::sleep(Duration::from_millis(25));
    }
    let until = Instant::now() + Duration::from_secs(10);
    while state.shell_starting() {
        assert!(
            Instant::now() < until,
            "the named shell never ended its quiet"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(
        began.elapsed() >= Duration::from_millis(1500),
        "only the Session's own name ended the quiet"
    );
    let until = Instant::now() + Duration::from_secs(5);
    while !screened(&started) {
        assert!(Instant::now() < until, "the named shell never showed");
        std::thread::sleep(Duration::from_millis(25));
    }
    drop(started);
    drop(core);
    let _ = std::fs::remove_dir_all(directory);
}

/// A shell whose startup files report its directory before its first prompt, as zsh's `chpwd`
/// does, stays unnamed: SpaceTerm Core's title derived from that directory is no name. Only the
/// Session's own terminal title and prompt end the quiet.
#[test]
fn a_directory_reported_during_startup_keeps_a_starting_shells_quiet() {
    use std::os::unix::fs::PermissionsExt;
    let directory = std::env::temp_dir().canonicalize().unwrap().join(format!(
        "spaceterm-chpwd-shell-{}-{}",
        std::process::id(),
        Instant::now().elapsed().as_nanos()
    ));
    std::fs::create_dir_all(&directory).unwrap();
    let shell = directory.join("shell");
    std::fs::write(
        &shell,
        "#!/bin/sh\nprintf '\\033]7;file://localhost/tmp\\007R3 startup banner\\r\\n'\nsleep 2\nprintf '\\033]0;R3 Ready\\007$ '\nexec sleep 60\n",
    )
    .unwrap();
    std::fs::set_permissions(&shell, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut host = crate::runtime::directory_testing::terminal_host_with_shell(&shell);
    host.prepare_initial_organization().unwrap();
    let core = ConnectedPane::with_host(
        MachineConnection::for_identity("spaceterm-development").unwrap(),
        host,
    );
    let state = Arc::clone(&core.state);
    let started = core
        .factory
        .start(
            *super::tests::Adapter::new().handle.geometry.lock().unwrap(),
            TerminalAppearanceUpdate::builtin().unwrap(),
        )
        .unwrap();
    started.handle.set_presentable(true);
    let until = Instant::now() + Duration::from_secs(10);
    while !state.startup_quiet() {
        assert!(Instant::now() < until, "the Pane never attached");
        std::thread::sleep(Duration::from_millis(5));
    }
    let began = Instant::now();
    while began.elapsed() < Duration::from_millis(1200) {
        assert!(
            state.shell_starting(),
            "a reported directory is not the shell's name"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    let until = Instant::now() + Duration::from_secs(10);
    while state.shell_starting() {
        assert!(
            Instant::now() < until,
            "the named shell never ended its quiet"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(
        began.elapsed() >= Duration::from_millis(1500),
        "only the Session's own title or prompt ended the quiet"
    );
    drop(started);
    drop(core);
    let _ = std::fs::remove_dir_all(directory);
}

/// The person's own typing during the quiet ends it at once, and what they typed reaches the
/// Session.
#[test]
fn the_persons_typing_ends_a_starting_shells_quiet() {
    let (directory, host) = slow_shell("5");
    let core = ConnectedPane::with_host(
        MachineConnection::for_identity("spaceterm-development").unwrap(),
        host,
    );
    let state = Arc::clone(&core.state);
    let started = core
        .factory
        .start(
            *super::tests::Adapter::new().handle.geometry.lock().unwrap(),
            TerminalAppearanceUpdate::builtin().unwrap(),
        )
        .unwrap();
    started.handle.set_presentable(true);
    started.handle.interactive_focus(true, true);
    let until = Instant::now() + Duration::from_secs(10);
    while !state.startup_quiet() {
        assert!(Instant::now() < until, "the Pane never attached");
        std::thread::sleep(Duration::from_millis(10));
    }
    admitted(&started);
    let began = Instant::now();
    started.handle.key(KeyInput::text_input("x"));
    while state.shell_starting() {
        assert!(
            began.elapsed() < Duration::from_secs(3),
            "typing never ended the quiet"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    drop(started);
    drop(core);
    let _ = std::fs::remove_dir_all(directory);
}

/// A shell killed in a Pane that stays shows Session Ended at once: the worker claims the Pane
/// again without its one-second retry backoff, and sends no blank screen ahead of Session Ended.
#[test]
fn a_killed_shell_shows_session_ended_at_once_without_a_blank_screen() {
    let core = ConnectedPane::new();
    let state = Arc::clone(&core.factory.state);
    let started = core
        .factory
        .start(
            TerminalGeometry::from_viewport(
                LogicalSize::new(640.0, 432.0),
                LogicalCellSize::new(8.0, 18.0),
                BackingScale::ONE,
                CellGridSize::new(80, 24),
            ),
            TerminalAppearanceUpdate::builtin().unwrap(),
        )
        .unwrap();
    let handle = &started.handle;
    handle.set_presentable(true);
    handle.interactive_focus(true, true);
    let deadline = Instant::now() + Duration::from_secs(20);
    while handle.interactive_input() != InteractiveInput::Accepted {
        assert!(Instant::now() < deadline, "the server never admitted input");
        std::thread::sleep(Duration::from_millis(10));
    }
    let shows = |screen: &ScreenSnapshot, text: &str| {
        screen.rows.iter().any(|row| {
            row.iter()
                .map(|cell| cell.text.as_str())
                .collect::<String>()
                .contains(text)
        })
    };
    let blank = |screen: &ScreenSnapshot| {
        screen
            .rows
            .iter()
            .all(|row| row.iter().all(|cell| cell.text.trim().is_empty()))
    };

    let run = |command: &str| {
        handle.key(KeyInput::text_input(command));
        handle.key(KeyInput {
            physical_key: PhysicalKey::Enter,
            logical_key: "enter".into(),
            text: None,
            ..KeyInput::text_input("")
        });
    };
    let cleared = std::cell::Cell::new(false);
    let printed = std::cell::Cell::new(false);
    let last = std::cell::Cell::new(None);
    let drain = || {
        while let Ok(event) = started.events.try_recv() {
            if let TerminalSessionEvent::Screen(screen) = event {
                if shows(&screen, "LAST-OUTPUT") {
                    printed.set(true);
                } else if printed.get() && blank(&screen) {
                    cleared.set(true);
                }
                last.set(Some(screen.generation));
            }
        }
    };

    run("printf 'LAST-%s\\n' OUTPUT");
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        drain();
        if printed.get() {
            break;
        }
        assert!(Instant::now() < until, "the shell's output never arrived");
        std::thread::sleep(Duration::from_millis(2));
    }
    // The output is on screen. Timing starts as the shell is told to die.
    let killed = Instant::now();
    run("kill -KILL $$");
    while !matches!(state.status(), CorePaneStatus::SessionEnded(_)) {
        assert!(Instant::now() < until, "got {:?}", state.status());
        drain();
        std::thread::sleep(Duration::from_millis(2));
    }
    let took = killed.elapsed();
    // Every screen sent before Session Ended is already queued.
    drain();
    assert!(
        took < Duration::from_millis(900),
        "Session Ended took {took:?} after the kill, past the retry backoff"
    );
    assert!(!cleared.get(), "a blank screen came ahead of Session Ended");
    let last = last.get();
    assert!(
        state.ended_screens() >= last,
        "the fence {:?} leaves the ended Session's screen {last:?} free to return",
        state.ended_screens()
    );
    drop(started);
}
