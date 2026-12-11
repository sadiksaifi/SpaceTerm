//! The connection contract end to end: a `CoreLink` and an `AdmittedConnection` over a loopback
//! carrier, pumped on one thread in place of the two I/O threads.
use super::admitted::AdmittedConnection;
use super::carrier::{Carrier, Offer};
use super::link::{ChannelEvent, CoreLink, Health, LinkError, LinkEvent, RequestError};
use super::loopback::Loopback;
use super::outbox::{FrameTicket, Outbox, Presentation, Presented};
use super::registry::{PairedConnections, Sever};
use super::service::{DirectManagement, Dispatch, Pairing, PaneService, Peer};
use super::sync::SyncWorker;
use crate::CoreError;
use crate::direct::{DirectError, Management, ManagementReply};
use crate::pane::control::ClientName;
use crate::pane::{AttachmentClaim, Lease, PaneSize};
use crate::protocol::{
    Channel, ClaimReply, EffectDone, Fatal, Input, InputEvent, InventoryRevision, Operation,
    PaneEvent, Refusal, ReplyBody, RequestId, ScreenUpdate, View,
};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Default)]
struct Recorded {
    outbox: Option<Outbox>,
    deferred: Vec<RequestId>,
    inputs: Vec<(u32, usize)>,
    views: Vec<View>,
    released: Vec<Channel>,
    sync_threads: Vec<std::thread::ThreadId>,
}

struct Toy(Arc<Mutex<Recorded>>);

struct Screen(u32);
impl Presentation for Screen {
    fn encode(self: Box<Self>, _ticket: FrameTicket) -> Option<Presented> {
        Some(Presented {
            input: self.0,
            update: ScreenUpdate::default(),
        })
    }
}

impl PaneService for Toy {
    fn admitted(&mut self, _peer: &Peer, _name: ClientName, outbox: Outbox) {
        self.0.lock().unwrap().outbox = Some(outbox);
    }
    fn request(&mut self, peer: &Peer, id: RequestId, operation: Operation) -> Dispatch {
        let mut recorded = self.0.lock().unwrap();
        let outbox = recorded.outbox.clone().unwrap();
        match operation {
            Operation::Claim(claim) => {
                outbox.open(claim.channel).unwrap();
                outbox.present(claim.channel, Box::new(Screen(0))).unwrap();
                Dispatch::reply(Ok(ReplyBody::Claim(ClaimReply::Attached {
                    lease: Lease {
                        core: [1; 32],
                        session: [2; 32],
                        control: [3; 32],
                        connection: peer.connection,
                    },
                })))
            }
            Operation::Release { channel } => {
                outbox.close(channel);
                recorded.released.push(channel);
                Dispatch::reply(Ok(ReplyBody::Done))
            }
            Operation::Mutate { .. } => {
                recorded.deferred.push(id);
                Dispatch::Deferred
            }
            Operation::WorktreeRead(_) => {
                let recorded = Arc::clone(&self.0);
                Dispatch::After(Box::new(move || {
                    let thread = std::thread::current().id();
                    recorded.lock().unwrap().sync_threads.push(thread);
                    Err(Refusal::StorageUnavailable)
                }))
            }
            Operation::Graphics { image, offset, .. } => {
                // Larger than one bulk frame, so the reply continues over several frames.
                let bytes = vec![b'a'; crate::protocol::limits::BULK_CHUNK_BYTES * 2 + 100];
                Dispatch::reply(Ok(ReplyBody::Graphics(Ok(crate::pane::graphics::Chunk {
                    image,
                    offset: offset as usize,
                    bytes,
                }))))
            }
            _ => Dispatch::reply(Ok(ReplyBody::Done)),
        }
    }
    fn input(&mut self, _peer: &Peer, input: Input) {
        let mut recorded = self.0.lock().unwrap();
        recorded.inputs.push((input.serial, input.events.len()));
        let outbox = recorded.outbox.clone().unwrap();
        outbox
            .present(input.channel, Box::new(Screen(input.serial)))
            .unwrap();
    }
    fn view(&mut self, _peer: &Peer, view: View) {
        self.0.lock().unwrap().views.push(view);
    }
    fn effect_done(&mut self, _peer: &Peer, _done: EffectDone) {}
    fn acknowledge(&mut self, _peer: &Peer, _sequence: u64) {}
    fn disconnected(&mut self, _peer: &Peer) {}
    fn shutdown(&mut self) -> Result<(), CoreError> {
        Ok(())
    }
}

struct Direct(Mutex<Vec<bool>>);
impl DirectManagement for Direct {
    fn manage(&self, peer: &Peer, _request: Management) -> Result<ManagementReply, DirectError> {
        self.0.lock().unwrap().push(peer.paired());
        Err(DirectError::Disabled)
    }
}

struct Harness {
    link: CoreLink,
    client: Loopback,
    core: Loopback,
    connection: AdmittedConnection,
    service: Mutex<Box<dyn PaneService>>,
    sync: SyncWorker,
    recorded: Arc<Mutex<Recorded>>,
    events: Arc<Mutex<Vec<LinkEvent>>>,
    direct: Arc<Direct>,
    /// Every byte the server end wrote, frame headers included.
    core_wrote: usize,
}

impl Harness {
    fn new(pairing: Option<Pairing>) -> Self {
        Self::selecting(pairing, crate::protocol::version::WORK)
    }

    /// A harness whose admission selected the work version `work`.
    fn selecting(
        pairing: Option<Pairing>,
        work: crate::protocol::version::ProtocolVersion,
    ) -> Self {
        let now = Instant::now();
        let (client, core) = Loopback::pair(4).unwrap();
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&events);
        let link = CoreLink::new(
            Arc::new(move |event| sink.lock().unwrap().push(event)),
            Arc::new(|| {}),
            now,
        );
        let peer = Peer {
            client: [9; 32],
            connection: [8; 32],
            pairing,
        };
        let outbox = Outbox::new(Arc::new(|| {}), work);
        let recorded = Arc::new(Mutex::new(Recorded::default()));
        let mut service: Box<dyn PaneService> = Box::new(Toy(Arc::clone(&recorded)));
        service.admitted(&peer, "Build Mac".into(), outbox.clone());
        let (sync, _) = SyncWorker::spawn().unwrap();
        let direct = Arc::new(Direct(Mutex::new(Vec::new())));
        let handler: Arc<dyn DirectManagement> = direct.clone();
        Self {
            link,
            client,
            core,
            connection: AdmittedConnection::new(peer, outbox, sync.clone(), Some(handler), now),
            service: Mutex::new(service),
            sync,
            recorded,
            events,
            direct,
            core_wrote: 0,
        }
    }

    /// Moves frames both ways until neither side makes progress and the sync worker is idle, as
    /// the two I/O threads would.
    fn pump(&mut self) -> Result<(), Fatal> {
        loop {
            self.pump_once()?;
            self.sync.flush().unwrap();
            if !self.pump_once()? {
                return Ok(());
            }
        }
    }

    fn pump_once(&mut self) -> Result<bool, Fatal> {
        let now = Instant::now();
        let mut any = false;
        loop {
            let mut progress = false;
            if let Some((frame, priority)) = self.link.next_frame() {
                assert_eq!(
                    self.client.offer(&frame, priority).unwrap(),
                    Offer::Accepted
                );
                progress = true;
            }
            while let Some(frame) = self.core.receive().unwrap() {
                progress = true;
                if let Some(inbound) = self.connection.receive(frame, now)? {
                    let mut service = self.service.lock().unwrap();
                    self.connection.dispatch(inbound, service.as_mut())?;
                }
            }
            if let Some((frame, priority)) = self.connection.outbox().next_frame() {
                self.core_wrote += frame.len();
                assert_eq!(self.core.offer(&frame, priority).unwrap(), Offer::Accepted);
                self.connection.wrote(now, true, false);
                progress = true;
            }
            while let Some(frame) = self.client.receive().unwrap() {
                progress = true;
                let _ = self.link.receive(frame, now);
            }
            if !progress {
                return Ok(any);
            }
            any = true;
        }
    }
}

fn size() -> PaneSize {
    PaneSize {
        columns: 80,
        rows: 24,
        cell_width: 8,
        cell_height: 16,
    }
}

fn attachment() -> crate::attachments::Attachment {
    crate::attachments::Attachment {
        workspace: [1; 32],
        generation: 1,
    }
}

type Events = Arc<Mutex<Vec<ChannelEvent>>>;

fn claimed(harness: &mut Harness) -> (super::link::ChannelHandle, Events) {
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&events);
    let channel = harness
        .link
        .open_channel(Arc::new(move |event| sink.lock().unwrap().push(event)))
        .unwrap();
    let claim = channel
        .claim(
            attachment(),
            [2; 32],
            AttachmentClaim::Select { explicit: true },
            size(),
            None,
        )
        .unwrap();
    harness.pump().unwrap();
    assert!(matches!(
        claim.wait(),
        Ok(ReplyBody::Claim(ClaimReply::Attached { .. }))
    ));
    (channel, events)
}

/// An edit the toy service defers.
fn edit() -> Operation {
    Operation::Mutate {
        sequence: 1,
        mutation: crate::hierarchy::Mutation::CreateTab {
            workspace: [1; 32],
            source: None,
            position: None,
            control: crate::hierarchy::CreateControl::Creator,
        },
    }
}

fn frames(events: &Events) -> Vec<(u64, Option<u64>, u32)> {
    std::mem::take(&mut *events.lock().unwrap())
        .into_iter()
        .map(|event| match event {
            ChannelEvent::Frame(frame) => (frame.frame, frame.base, frame.input),
            ChannelEvent::Pane(_) | ChannelEvent::Accessibility(_) | ChannelEvent::Closed(_) => {
                panic!("unexpected channel event")
            }
        })
        .collect()
}

#[test]
fn requests_are_concurrent_and_sync_work_runs_off_the_io_thread() {
    let mut harness = Harness::new(None);
    let mutate = harness.link.request(edit()).unwrap();
    let release = harness
        .link
        .request(Operation::ReleaseAttachment {
            attachment: attachment(),
        })
        .unwrap();
    let after = harness
        .link
        .request(Operation::WorktreeRead(crate::worktree::Read::Settings))
        .unwrap();
    let direct = harness
        .link
        .request(Operation::Direct(Management::Status))
        .unwrap();
    harness.pump().unwrap();
    assert!(
        mutate.try_take().is_none(),
        "the deferred reply is still owed"
    );
    assert!(matches!(release.wait(), Ok(ReplyBody::Done)));
    assert_eq!(
        after.wait().unwrap_err(),
        RequestError::Refused(Refusal::StorageUnavailable)
    );
    assert!(matches!(
        direct.wait(),
        Ok(ReplyBody::Direct(Err(DirectError::Disabled)))
    ));
    assert_eq!(*harness.direct.0.lock().unwrap(), [false]);
    let threads = harness.recorded.lock().unwrap().sync_threads.clone();
    assert_eq!(threads.len(), 1);
    assert_ne!(threads[0], std::thread::current().id());

    let id = harness.recorded.lock().unwrap().deferred[0];
    let outbox = harness.connection.outbox().clone();
    outbox
        .inventory(InventoryRevision {
            inventory: crate::hierarchy::State::empty().inventory,
            next_sequence: 2,
        })
        .unwrap();
    outbox.reply(id, Ok(ReplyBody::Done)).unwrap();
    harness.pump().unwrap();
    assert!(matches!(
        harness.events.lock().unwrap().as_slice(),
        [LinkEvent::Inventory(_)]
    ));
    assert!(matches!(mutate.wait(), Ok(ReplyBody::Done)));
}

#[test]
fn claimed_channels_receive_frames_under_one_frame_of_credit() {
    let mut harness = Harness::new(None);
    let (channel, events) = claimed(&mut harness);
    channel.view(true, 120).unwrap();
    harness.pump().unwrap();
    assert_eq!(harness.recorded.lock().unwrap().views.len(), 1);
    assert_eq!(frames(&events), [(1, None, 0)]);

    let key = |modifiers| vec![InputEvent::CopyOrForward { modifiers }];
    assert_eq!(channel.input(1, key(1)).unwrap(), 1);
    assert_eq!(channel.input(1, key(2)).unwrap(), 2);
    harness.pump().unwrap();
    assert_eq!(harness.recorded.lock().unwrap().inputs, [(1, 1), (2, 1)]);
    assert!(
        frames(&events).is_empty(),
        "no credit until frame 1 is acknowledged"
    );

    channel.acknowledge(1).unwrap();
    harness.pump().unwrap();
    assert_eq!(
        frames(&events),
        [(2, Some(1), 2)],
        "only the latest state is sent"
    );

    // The final state follows the acknowledgement, then the end event closes the channel.
    harness
        .connection
        .outbox()
        .present(channel.channel().unwrap(), Box::new(Screen(9)))
        .unwrap();
    harness
        .connection
        .outbox()
        .end(channel.channel().unwrap(), PaneEvent::Ended)
        .unwrap();
    harness.pump().unwrap();
    assert!(events.lock().unwrap().is_empty());
    channel.acknowledge(2).unwrap();
    harness.pump().unwrap();
    assert!(matches!(
        events.lock().unwrap().as_slice(),
        [ChannelEvent::Frame(last), ChannelEvent::Pane(PaneEvent::Ended)] if last.input == 9
    ));
    assert_eq!(channel.input(1, key(3)), Err(LinkError::Unclaimed));
    drop(channel);
    harness.pump().unwrap();
    assert!(
        harness.recorded.lock().unwrap().released.is_empty(),
        "an ended channel needs no release"
    );
}

#[test]
fn dropping_a_channel_releases_it_and_acknowledges_late_frames() {
    let mut harness = Harness::new(None);
    let (channel, _) = claimed(&mut harness);
    let id = channel.channel().unwrap();
    channel.acknowledge(1).unwrap();
    harness.pump().unwrap();
    let outbox = harness.connection.outbox().clone();
    outbox.present(id, Box::new(Screen(1))).unwrap();
    let (frame, priority) = outbox.next_frame().unwrap();
    harness.core.offer(&frame, priority).unwrap();
    drop(channel);
    let frame = harness.client.receive().unwrap().unwrap();
    harness.link.receive(frame, Instant::now()).unwrap();

    let mut assembler = crate::protocol::frame::Assembler::default();
    let mut sent = Vec::new();
    while let Some((frame, priority)) = harness.link.next_frame() {
        let raw = crate::protocol::RawFrame::parse(&frame).unwrap();
        sent.push(assembler.client(raw).unwrap().unwrap());
        harness.client.offer(&frame, priority).unwrap();
    }
    assert!(matches!(
        sent.as_slice(),
        [
            crate::protocol::ClientMessage::Request(release),
            crate::protocol::ClientMessage::FrameAck(ack),
        ] if matches!(release.operation, Operation::Release { channel } if channel == id)
            && ack.frame == 2
    ));
    harness.pump().unwrap();
    assert_eq!(harness.recorded.lock().unwrap().released, [id]);
    assert_eq!(outbox.unacknowledged_since(), None);

    let unclaimed = harness.link.open_channel(Arc::new(|_| {})).unwrap();
    assert_eq!(
        unclaimed.input(1, vec![InputEvent::Resize(size())]),
        Err(LinkError::Unclaimed)
    );
    assert_eq!(unclaimed.view(true, 60), Err(LinkError::Unclaimed));
}

#[test]
fn a_paste_is_sent_whole_in_bounded_messages() {
    let mut harness = Harness::new(None);
    let (channel, _) = claimed(&mut harness);
    let text = "界".repeat(crate::protocol::limits::MAX_PASTE_BYTES / 3);
    let last = channel.paste(1, &text).unwrap();
    harness.pump().unwrap();
    let inputs = harness.recorded.lock().unwrap().inputs.clone();
    assert_eq!(inputs.len(), last as usize);
    assert!(inputs.len() > 1);
    assert_eq!(
        channel.paste(1, &"x".repeat(crate::protocol::limits::MAX_PASTE_BYTES + 1)),
        Err(LinkError::OutOfBounds)
    );
    assert_eq!(
        channel.input(1, vec![]).unwrap_err(),
        LinkError::OutOfBounds
    );
    assert_eq!(
        channel.input(1, vec![InputEvent::Resize(size())]).unwrap(),
        last + 1,
        "refused messages consume no serial"
    );
}

#[test]
fn protocol_order_violations_end_the_connection() {
    let mut harness = Harness::new(None);
    let (channel, _) = claimed(&mut harness);
    drop(channel);
    // A misbehaving client: input on a channel number no claim introduced.
    harness
        .client
        .offer(
            &crate::protocol::frame::encode_client(&crate::protocol::ClientMessage::Input(Input {
                channel: Channel(7),
                serial: 1,
                generation: 1,
                events: vec![InputEvent::Resize(size())],
            }))
            .unwrap()
            .frames[0],
            super::carrier::Priority::L0,
        )
        .unwrap();
    let frame = harness.core.receive().unwrap().unwrap();
    assert_eq!(
        harness
            .connection
            .receive(frame, Instant::now())
            .unwrap_err(),
        Fatal::ProtocolViolation
    );
}

/// SpaceTerm Core ends a connection below work 3.3 that sends a preview window read, and any
/// connection that sends the retired preview variant.
#[test]
fn preview_windows_stay_off_a_connection_below_work_3_3() {
    use crate::protocol::frame::encode_client;
    use crate::protocol::preview::{Anchor, Target};
    let read = Operation::PanePreviewWindows(vec![Target {
        pane: [1; 32],
        anchor: Anchor::TopLeft,
        columns: 80,
        rows: 24,
        known: None,
    }]);
    let older = crate::protocol::version::ProtocolVersion { major: 3, minor: 2 };
    for (selected, operation) in [
        (older, read),
        (
            crate::protocol::version::WORK,
            Operation::RetiredPanePreviews,
        ),
    ] {
        let mut harness = Harness::selecting(None, selected);
        let request = crate::protocol::ClientMessage::Request(Box::new(crate::protocol::Request {
            id: RequestId(1),
            operation,
        }));
        harness
            .client
            .offer(
                &encode_client(&request).unwrap().frames[0],
                super::carrier::Priority::L0,
            )
            .unwrap();
        let frame = harness.core.receive().unwrap().unwrap();
        assert_eq!(
            harness
                .connection
                .receive(frame, Instant::now())
                .unwrap_err(),
            Fatal::ProtocolViolation
        );
    }
}

/// Below work 3.2 a client never sends a Transfer or an `Entries` read, SpaceTerm Core ends a
/// connection that does, and the client ends one whose Core pushes Transfer progress.
#[test]
fn transfers_stay_off_a_connection_below_work_3_2() {
    use crate::protocol::frame::{encode_client, encode_core};
    use spaceterm_client::transfer;
    let harness = Harness::new(None);
    harness
        .link
        .select_work(crate::protocol::version::ProtocolVersion { major: 3, minor: 1 });
    let operations = [
        Operation::Transfer(transfer::Request::Capabilities),
        Operation::DirectoryRead(crate::pane::directories::Operation::Entries {
            path: transfer::MachinePath(b"/".to_vec()),
        }),
    ];
    for operation in &operations {
        assert_eq!(
            harness.link.request(operation.clone()).err(),
            Some(LinkError::Unsupported)
        );
    }
    assert!(harness.link.next_frame().is_none(), "nothing was queued");
    // The link stays usable.
    harness
        .link
        .request(Operation::WorktreeRead(crate::worktree::Read::Settings))
        .unwrap();

    for operation in operations {
        let mut harness = Harness::selecting(
            None,
            crate::protocol::version::ProtocolVersion { major: 3, minor: 1 },
        );
        let request = crate::protocol::ClientMessage::Request(Box::new(crate::protocol::Request {
            id: RequestId(1),
            operation,
        }));
        harness
            .client
            .offer(
                &encode_client(&request).unwrap().frames[0],
                super::carrier::Priority::L0,
            )
            .unwrap();
        let frame = harness.core.receive().unwrap().unwrap();
        assert_eq!(
            harness
                .connection
                .receive(frame, Instant::now())
                .unwrap_err(),
            Fatal::ProtocolViolation
        );
    }

    let progress = crate::protocol::CoreMessage::TransferProgress(Box::new(transfer::Progress {
        transfer: transfer::TransferId([1; 16]),
        entries: Vec::new(),
    }));
    let frame =
        crate::protocol::RawFrame::parse(&encode_core(&progress).unwrap().frames[0]).unwrap();
    assert_eq!(
        harness.link.receive(frame, Instant::now()).err(),
        Some(LinkError::Violation)
    );
}

/// Progress is sent only on a connection whose work version carries Transfers, and it never
/// stalls one: with half of L1 taken it is dropped, since it only feeds a display.
#[test]
fn transfer_progress_reaches_only_a_work_3_2_connection_and_never_fills_its_queue() {
    use spaceterm_client::transfer;
    let progress = || transfer::Progress {
        transfer: transfer::TransferId([1; 16]),
        entries: vec![transfer::EntryProgress {
            entry: 0,
            confirmed: 5,
            phase: transfer::Phase::Receiving,
        }],
    };
    let at = |minor| Outbox::new(Arc::new(|| {}), ProtocolVersion { major: 3, minor });
    use crate::protocol::version::ProtocolVersion;

    let before = at(1);
    before.transfer_progress(progress()).unwrap();
    assert!(before.next_frame().is_none());

    let outbox = at(2);
    outbox.transfer_progress(progress()).unwrap();
    let (frame, priority) = outbox.next_frame().unwrap();
    assert_eq!(priority, super::carrier::Priority::L1);
    assert_eq!(frame[4], crate::protocol::Kind::TransferProgress as u8);

    // Far more progress than L1 holds leaves the connection open, and room for a reply.
    for _ in 0..10_000 {
        outbox.transfer_progress(progress()).unwrap();
    }
    assert!(!outbox.is_closing());
    let mut queued = 0;
    while outbox.next_frame().is_some() {
        queued += 1;
    }
    // L1 holds 4096 messages.
    assert_eq!(queued, 2048);
}

#[test]
fn revocation_ends_a_live_paired_connection() {
    struct Severed(Arc<Mutex<bool>>);
    impl Sever for Severed {
        fn sever(&self) {
            *self.0.lock().unwrap() = true;
        }
    }
    let pairing = Pairing {
        pairing: [4; 32],
        generation: [5; 32],
    };
    let mut harness = Harness::new(Some(pairing));
    let shutdown = harness.link.request(Operation::Shutdown).unwrap();
    harness.pump().unwrap();
    assert_eq!(
        shutdown.wait().unwrap_err(),
        RequestError::Refused(Refusal::Unsupported),
        "paired peers cannot administer the account"
    );

    let severed = Arc::new(Mutex::new(false));
    let mut registry = PairedConnections::default();
    registry
        .register(
            harness.connection.peer().connection,
            harness.connection.peer().client,
            pairing,
            None,
            Some(harness.connection.outbox().clone()),
            Box::new(Severed(Arc::clone(&severed))),
        )
        .unwrap();
    let pending = harness.link.request(edit());
    registry.revoke([4; 32]);
    harness.pump().unwrap();
    assert!(*severed.lock().unwrap());
    assert!(harness.recorded.lock().unwrap().deferred.is_empty());
    assert_eq!(
        harness.link.health(),
        Health::Closed(LinkError::Goodbye(Fatal::Revoked))
    );
    assert_eq!(
        pending.unwrap().wait().unwrap_err(),
        RequestError::Link(LinkError::Goodbye(Fatal::Revoked))
    );
}

#[test]
fn health_comes_from_traffic_and_failure_settles_every_pending_request() {
    let mut harness = Harness::new(None);
    let start = Instant::now();
    let next = harness.link.check(start + Duration::from_secs(5)).unwrap();
    assert!(next > start + Duration::from_secs(5));
    harness.pump().unwrap();
    assert_eq!(harness.link.health(), Health::Live);

    let pending = harness.link.request(edit()).unwrap();
    harness.pump().unwrap();
    harness
        .connection
        .outbox()
        .goodbye(Fatal::Stopping)
        .unwrap();
    harness.pump().unwrap();
    let closed = LinkError::Goodbye(Fatal::Stopping);
    assert_eq!(harness.link.health(), Health::Closed(closed));
    assert_eq!(pending.wait().unwrap_err(), RequestError::Link(closed));
    assert!(matches!(
        harness.events.lock().unwrap().as_slice(),
        [LinkEvent::Health(Health::Closed(_))]
    ));
    assert_eq!(
        harness.link.request(Operation::Shutdown).err(),
        Some(closed)
    );
    assert_eq!(harness.link.check(start + Duration::from_secs(60)), None);
}

#[test]
fn a_claim_past_the_channel_bound_is_refused_and_the_connection_continues() {
    use crate::protocol::frame::encode_client;
    use crate::protocol::{Claim, ClientMessage, Request};
    let mut harness = Harness::new(None);
    let mut channels = Vec::new();
    for _ in 0..crate::protocol::limits::MAX_CHANNELS {
        channels.push(claimed(&mut harness).0);
    }
    // The link never opens more channels, so a claim past the bound comes from another client.
    let message = ClientMessage::Request(Box::new(Request {
        id: RequestId(9999),
        operation: Operation::Claim(Claim {
            channel: Channel(10_000),
            attachment: attachment(),
            pane: [2; 32],
            claim: AttachmentClaim::Select { explicit: true },
            size: Some(size()),
            style: None,
        }),
    }));
    let frame = encode_client(&message).unwrap().frames.remove(0);
    let received = harness.connection.receive(
        crate::protocol::RawFrame::parse(&frame).unwrap(),
        Instant::now(),
    );
    assert!(
        matches!(received, Ok(None)),
        "the claim is refused, not fatal"
    );
    let outbox = harness.connection.outbox().clone();
    let mut assembler = crate::protocol::frame::Assembler::default();
    let mut refused = false;
    while let Some((frame, _)) = outbox.next_frame() {
        if let Some(crate::protocol::CoreMessage::Reply(reply)) = assembler
            .core(crate::protocol::RawFrame::parse(&frame).unwrap())
            .unwrap()
        {
            refused |=
                reply.id == RequestId(9999) && matches!(reply.result, Err(Refusal::Capacity));
        }
    }
    assert!(refused);
    assert!(!outbox.is_closing());
    drop(channels);
}

#[test]
fn an_idle_close_requires_its_own_request_with_the_idle_marker() {
    use crate::hierarchy::{CloseConfirmation, CloseTarget, ConfirmedPane, Mutation};
    use crate::protocol::frame::{Assembler, encode_client};
    use crate::protocol::{ClientMessage, CoreMessage, RawFrame, Request};

    let pane = [3; 32];
    let target = CloseTarget::Pane {
        workspace: [1; 32],
        tab: [2; 32],
        pane,
    };
    let explicit = CloseConfirmation {
        boot: [4; 32],
        panes: vec![ConfirmedPane {
            id: pane,
            session: Some([5; 32]),
        }],
        removes_tab: false,
        removes_workspace: false,
        own_controls: None,
    };
    let idle = CloseConfirmation {
        own_controls: Some(Vec::new()),
        ..explicit.clone()
    };
    let idle_close = Operation::CloseIfIdle {
        sequence: 1,
        target,
        confirmation: idle.clone(),
    };
    for (operation, admitted) in [
        (
            Operation::Mutate {
                sequence: 1,
                mutation: Mutation::Close {
                    target,
                    confirmation: idle,
                },
            },
            false,
        ),
        (
            Operation::CloseIfIdle {
                sequence: 1,
                target,
                confirmation: explicit,
            },
            false,
        ),
        (idle_close, true),
    ] {
        let mut harness = Harness::new(None);
        let id = RequestId(1);
        let message = ClientMessage::Request(Box::new(Request { id, operation }));
        let frame = encode_client(&message).unwrap().frames.remove(0);
        let inbound = harness
            .connection
            .receive(RawFrame::parse(&frame).unwrap(), Instant::now())
            .unwrap();
        if admitted {
            assert!(
                matches!(inbound, Some(super::admitted::Inbound::Request(request)) if request.id == id && matches!(request.operation, Operation::CloseIfIdle { .. }))
            );
        } else {
            assert!(inbound.is_none());
            let (frame, _) = harness.connection.outbox().next_frame().unwrap();
            let reply = Assembler::default()
                .core(RawFrame::parse(&frame).unwrap())
                .unwrap();
            assert!(
                matches!(reply, Some(CoreMessage::Reply(reply)) if reply.id == id && matches!(reply.result, Err(Refusal::Unsupported)))
            );
            assert!(!harness.connection.outbox().is_closing());
        }
    }
}

/// Pane workers can open handles in one order and reach claim submission in another.
#[test]
fn channels_can_be_claimed_in_a_different_order_than_their_handles_were_opened() {
    let mut harness = Harness::new(None);
    let first = harness.link.open_channel(Arc::new(|_| {})).unwrap();
    let second = harness.link.open_channel(Arc::new(|_| {})).unwrap();
    let claim = |channel: &super::link::ChannelHandle| {
        channel
            .claim(
                attachment(),
                [2; 32],
                AttachmentClaim::Select { explicit: false },
                size(),
                None,
            )
            .unwrap()
    };
    let second_reply = claim(&second);
    let first_reply = claim(&first);
    assert_eq!(
        harness.pump(),
        Ok(()),
        "concurrent Pane claims must preserve wire channel order"
    );
    for reply in [second_reply, first_reply] {
        assert!(matches!(
            reply.wait(),
            Ok(ReplyBody::Claim(ClaimReply::Attached { .. }))
        ));
    }
    assert_eq!(harness.link.health(), Health::Live);
}

#[test]
fn the_link_counts_every_byte_the_core_wrote() {
    let mut harness = Harness::new(None);
    let (channel, events) = claimed(&mut harness);
    channel.view(true, 120).unwrap();
    let outbox = harness.connection.outbox().clone();
    let id = channel.channel().unwrap();
    outbox
        .inventory(InventoryRevision {
            inventory: crate::hierarchy::State::empty().inventory,
            next_sequence: 2,
        })
        .unwrap();
    outbox.start_semantics(id, 1).unwrap();
    outbox.semantics(id, Arc::new(Semantic(1))).unwrap();
    let reply = channel
        .request(Operation::Graphics {
            channel: id,
            image: crate::pane::graphics::ImageKey {
                image_id: 1,
                generation: 1,
            },
            offset: 0,
        })
        .unwrap();
    harness.pump().unwrap();
    assert!(matches!(reply.wait(), Ok(ReplyBody::Graphics(Ok(_)))));
    assert!(matches!(
        events.lock().unwrap().as_slice(),
        [ChannelEvent::Frame(_), ChannelEvent::Accessibility(_)]
    ));
    assert!(matches!(
        harness.events.lock().unwrap().as_slice(),
        [LinkEvent::Inventory(_)]
    ));
    // The claim reply, frame, inventory, semantic revision and a bulk reply of three frames.
    assert!(harness.core_wrote > crate::protocol::limits::BULK_CHUNK_BYTES * 2);
    assert_eq!(harness.link.received_bytes(), harness.core_wrote as u64);
}

/// A one-message semantic revision.
struct Semantic(u64);
impl super::outbox::Semantics for Semantic {
    fn revision(&self) -> u64 {
        self.0
    }
    fn encode(
        self: Arc<Self>,
        ticket: super::outbox::SemanticTicket,
        _base: Option<Arc<dyn super::outbox::Semantics>>,
    ) -> Option<Box<dyn super::outbox::SemanticEncoding>> {
        struct Tail(Option<crate::pane::accessibility::Update>);
        impl super::outbox::SemanticEncoding for Tail {
            fn next(&mut self) -> crate::pane::accessibility::Update {
                self.0.take().expect("one message")
            }
        }
        Some(Box::new(Tail(Some(crate::pane::accessibility::Update {
            header: crate::pane::accessibility::Header {
                demand_generation: ticket.demand_generation,
                revision: ticket.revision,
                base: ticket.base,
                screen: crate::pane::accessibility::Screen::Primary,
                screen_generation: 0,
            },
            splices: Vec::new(),
            rows: Vec::new(),
            tail: Some(crate::pane::accessibility::Tail {
                visible_lines: 0..0,
                cursor: None,
                selection: None,
                origin: None,
            }),
        }))))
    }
}

/// Sends `message` from the client and applies it on the server.
fn from_client(
    harness: &mut Harness,
    message: crate::protocol::ClientMessage,
) -> Result<Option<super::admitted::Inbound>, Fatal> {
    let frames = crate::protocol::frame::encode_client(&message)
        .unwrap()
        .frames;
    harness
        .client
        .offer(&frames[0], super::carrier::Priority::L1)
        .unwrap();
    let frame = harness.core.receive().unwrap().unwrap();
    harness.connection.receive(frame, Instant::now())
}

fn ack(channel: Channel, demand_generation: u64, revision: u64) -> crate::protocol::ClientMessage {
    crate::protocol::ClientMessage::AccessibilityAck(crate::protocol::AccessibilityAck {
        channel,
        demand_generation,
        revision,
    })
}

/// A semantic acknowledgement returns its channel's credit on the I/O thread. One for a channel
/// the server forgot is ignored, so the connection's other Panes continue; one the rule refuses
/// ends the connection.
#[test]
fn semantic_acknowledgements_return_credit_and_a_closed_channel_ends_nothing() {
    let mut harness = Harness::new(None);
    let (released, _) = claimed(&mut harness);
    let gone = released.channel().unwrap();
    drop(released);
    harness.pump().unwrap();
    assert_eq!(harness.recorded.lock().unwrap().released, [gone]);
    let (channel, events) = claimed(&mut harness);
    let id = channel.channel().unwrap();
    channel.acknowledge(1).unwrap();
    harness.pump().unwrap();
    frames(&events);

    assert!(
        from_client(&mut harness, ack(gone, 1, 1))
            .unwrap()
            .is_none(),
        "a released channel's acknowledgement is ignored"
    );
    let outbox = harness.connection.outbox().clone();
    outbox.start_semantics(id, 1).unwrap();
    outbox.semantics(id, Arc::new(Semantic(1))).unwrap();
    assert!(outbox.next_frame().is_some(), "the revision is written");
    outbox.semantics(id, Arc::new(Semantic(2))).unwrap();
    assert!(outbox.next_frame().is_none(), "no credit yet");
    assert!(from_client(&mut harness, ack(id, 1, 1)).unwrap().is_none());
    assert!(
        outbox.next_frame().is_some(),
        "the acknowledgement returned credit"
    );

    outbox.present(id, Box::new(Screen(5))).unwrap();
    harness.pump().unwrap();
    assert_eq!(frames(&events), [(2, Some(1), 5)], "the channel continues");

    assert_eq!(
        from_client(&mut harness, ack(id, 2, 1)).unwrap_err(),
        Fatal::ProtocolViolation,
        "a generation the channel never started"
    );
}
