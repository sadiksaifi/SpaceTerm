//! The client's half of one connection: [`CoreLink`].
//!
//! Callers on any thread send requests, input and acknowledgements. The connection's I/O thread
//! moves frames between the link and its carrier with [`CoreLink::next_frame`] and
//! [`CoreLink::receive`], and judges health with [`CoreLink::check`]. The link delivers pushed
//! messages to sinks on the I/O thread, outside its lock. Sinks must not block; they forward each
//! event to their owner's queue.
//!
//! Every request, input, frame acknowledgement, view and ping travels at L0 in one FIFO, so a
//! claim never overtakes an earlier request, and a channel's input never overtakes its claim.
//! `EffectDone`, `Acknowledge` and `Cancel` travel at L1.
use super::Wake;
use super::carrier::Priority;
use super::health::{Check, Death, Liveness};
use crate::pane::{AttachmentClaim, PaneSize, PresentationStyle, accessibility, effects};
use crate::protocol::frame::{Assembler, encode_client};
use crate::protocol::{
    AccessibilityAck, AccessibilityMessage, Acknowledge, Cancel, Channel, Claim, ClientMessage,
    CoreMessage, EffectDone, Fatal, Frame, FrameAck, Input, InputEvent, InventoryRevision,
    Operation, PaneEvent, Ping, Pong, RawFrame, Refusal, Reply, ReplyBody, Request, RequestId,
    View, limits,
};
use crate::update::facts::UpdateFacts;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Instant;

mod preview;

/// Why a link stopped, or why it refused to send. Classifications only.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum LinkError {
    #[error("the connection closed")]
    Closed,
    #[error("SpaceTerm Core stopped responding")]
    Unresponsive,
    #[error("the connection stopped making progress")]
    Stalled,
    #[error("SpaceTerm Core closed the connection")]
    Goodbye(Fatal),
    #[error("SpaceTerm Core broke the protocol")]
    Violation,
    /// The link stays usable. The caller exceeded the requests in flight, the open channels, or
    /// the queued input.
    #[error("the connection is busy")]
    Busy,
    /// The link stays usable. The message exceeded a protocol bound and was not sent.
    #[error("the message exceeds a protocol bound")]
    OutOfBounds,
    /// The request requires a later work protocol. The link stays usable.
    #[error("the request is unsupported by the selected work protocol")]
    Unsupported,
    /// The link stays usable. The channel was not claimed, was claimed twice, or has ended.
    #[error("the channel is not claimed")]
    Unclaimed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RequestError {
    #[error("SpaceTerm Core refused the request")]
    Refused(Refusal),
    #[error("{0}")]
    Link(LinkError),
}

impl From<LinkError> for crate::CoreError {
    fn from(error: LinkError) -> Self {
        match error {
            LinkError::Goodbye(Fatal::Stopping) => Self::NotRunning,
            LinkError::Goodbye(Fatal::Revoked) => Self::AuthenticationRefused,
            LinkError::Goodbye(Fatal::Capacity) => Self::Capacity,
            // The link stays usable; a brief stall is worth a retry.
            LinkError::Busy => Self::Protocol,
            LinkError::Unclaimed => Self::StaleControl,
            LinkError::OutOfBounds | LinkError::Unsupported => Self::Unsupported,
            LinkError::Closed
            | LinkError::Unresponsive
            | LinkError::Stalled
            | LinkError::Violation
            | LinkError::Goodbye(_) => Self::Protocol,
        }
    }
}

impl From<RequestError> for crate::CoreError {
    fn from(error: RequestError) -> Self {
        match error {
            RequestError::Refused(refusal) => refusal.into(),
            RequestError::Link(error) => error.into(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Health {
    Live,
    /// Final. The owner reconnects with a new link under ADR 0045.
    Closed(LinkError),
}

pub enum LinkEvent {
    Inventory(Arc<InventoryRevision>),
    Health(Health),
    /// The Core's newest update facts: the first after admission, then each change.
    UpdateFacts(Arc<UpdateFacts>),
}

pub enum ChannelEvent {
    /// Apply it, then call [`ChannelHandle::acknowledge`] before rendering.
    Frame(Box<Frame>),
    /// An event for which [`PaneEvent::last`] holds is the channel's last. Every frame before it
    /// is still applied and acknowledged.
    Pane(PaneEvent),
    /// One message of a semantic revision on a channel with standing demand (ADR 0062). The
    /// owner stages a revision's messages in order with the channel's other events and applies
    /// them at the tail.
    Accessibility(Box<accessibility::Update>),
    /// The link ended. Final; the owner reconnects with a new link under ADR 0045.
    Closed(LinkError),
}

pub trait LinkSink: Send + Sync {
    fn deliver(&self, event: LinkEvent);
}
impl<F: Fn(LinkEvent) + Send + Sync> LinkSink for F {
    fn deliver(&self, event: LinkEvent) {
        self(event)
    }
}

pub trait ChannelSink: Send + Sync {
    fn deliver(&self, event: ChannelEvent);
}
impl<F: Fn(ChannelEvent) + Send + Sync> ChannelSink for F {
    fn deliver(&self, event: ChannelEvent) {
        self(event)
    }
}

type Callback = Box<dyn FnOnce(Result<ReplyBody, RequestError>) + Send>;

enum Waiter {
    Slot(Arc<ReplySlot>),
    Callback(Callback),
}

/// A request in flight: who waits for its reply, and what that reply must answer.
struct InFlight {
    waiter: Waiter,
    expected: preview::Expected,
}

#[derive(Default)]
struct ReplySlot {
    value: Mutex<Settled>,
    ready: Condvar,
}

#[derive(Default)]
struct Settled {
    /// The reply, until its caller takes it.
    reply: Option<Result<ReplyBody, RequestError>>,
    /// The caller let the reply go, so it is dropped when it arrives.
    discarded: bool,
    /// The reply arrived, or the link ended.
    done: bool,
}

/// Clones share one connection.
#[derive(Clone)]
pub struct CoreLink {
    shared: Arc<Shared>,
}

struct Shared {
    state: Mutex<State>,
    /// Notified when an inventory revision arrives or the link ends.
    revisions: Condvar,
    wake: Arc<dyn Wake>,
    events: Arc<dyn LinkSink>,
}

impl Drop for Shared {
    /// The last handle is gone: the I/O thread wakes, finds no link and closes the carrier. A
    /// reply no handle waits for any more, such as a [`DiscardedReply`]'s, settles as closed.
    fn drop(&mut self) {
        let state = self.state.get_mut().unwrap_or_else(|e| e.into_inner());
        let error = state.closed.unwrap_or(LinkError::Closed);
        for in_flight in std::mem::take(&mut state.requests).into_values() {
            if let Waiter::Slot(_) = in_flight.waiter {
                in_flight.waiter.complete(Err(RequestError::Link(error)));
            }
        }
        self.wake.wake();
    }
}

/// The I/O thread's reference. It keeps no link alive, so dropping every [`CoreLink`] ends the
/// connection.
pub(crate) struct WeakLink(std::sync::Weak<Shared>);

impl WeakLink {
    pub(crate) fn upgrade(&self) -> Option<CoreLink> {
        self.0.upgrade().map(|shared| CoreLink { shared })
    }

    pub(crate) fn matches(&self, link: &CoreLink) -> bool {
        std::ptr::eq(self.0.as_ptr(), Arc::as_ptr(&link.shared))
    }
}

struct State {
    next_id: u32,
    requests: HashMap<RequestId, InFlight>,
    next_channel: u32,
    /// Handles reserved locally but not yet introduced on the wire.
    unbound: usize,
    channels: HashMap<Channel, ChannelState>,
    unconfirmed_input: HashMap<Channel, Vec<InputEvent>>,
    unsent_input: HashMap<Channel, Vec<InputEvent>>,
    /// Channels whose handle dropped while their `Release` waits for request capacity.
    releases: VecDeque<Channel>,
    l0: VecDeque<Queued>,
    /// Bytes of queued L0 frames other than requests, which the in-flight limit bounds.
    l0_bytes: usize,
    l1: VecDeque<Vec<u8>>,
    assembler: Assembler,
    liveness: Liveness,
    closed: Option<LinkError>,
    /// The newest inventory revision, and how many this link received.
    inventory: Option<(u64, Arc<InventoryRevision>)>,
    /// The newest update facts this link received.
    update_facts: Option<Arc<UpdateFacts>>,
    /// The newest detailed update facts this link received.
    detailed_update_facts: Option<Arc<crate::update::facts::DetailedUpdateFacts>>,
    /// Bytes of every frame received, headers included.
    received_bytes: u64,
    /// The work version this link's admission selected, once its owner records it.
    work: Option<crate::protocol::version::ProtocolVersion>,
    /// The link's Transfer data streams, on a carrier that has them.
    data: Option<super::data::DataTable>,
    /// Who follows each Transfer's progress.
    transfers: HashMap<crate::transfer::TransferId, TransferFollower>,
}

/// Receives one Transfer's progress on the I/O thread.
type TransferFollower = Arc<dyn Fn(crate::transfer::Progress) + Send + Sync>;

struct Queued {
    frame: Vec<u8>,
    counted: bool,
}

struct ChannelState {
    sink: Arc<dyn ChannelSink>,
    serial: u32,
    /// Original input, retained until the Core proves it applied or refused it.
    input: std::collections::BTreeMap<u32, Vec<InputEvent>>,
    /// The server sent the channel's last event, so dropping the handle sends no `Release`.
    ended: bool,
}

impl CoreLink {
    pub fn new(events: Arc<dyn LinkSink>, wake: Arc<dyn Wake>, now: Instant) -> Self {
        Self {
            shared: Arc::new(Shared {
                state: Mutex::new(State {
                    next_id: 0,
                    requests: HashMap::new(),
                    next_channel: 0,
                    unbound: 0,
                    channels: HashMap::new(),
                    unconfirmed_input: HashMap::new(),
                    unsent_input: HashMap::new(),
                    releases: VecDeque::new(),
                    l0: VecDeque::new(),
                    l0_bytes: 0,
                    l1: VecDeque::new(),
                    assembler: Assembler::default(),
                    liveness: Liveness::new(now),
                    closed: None,
                    inventory: None,
                    update_facts: None,
                    detailed_update_facts: None,
                    received_bytes: 0,
                    work: None,
                    data: None,
                    transfers: HashMap::new(),
                }),
                revisions: Condvar::new(),
                wake,
                events,
            }),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.shared.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn downgrade(&self) -> WeakLink {
        WeakLink(Arc::downgrade(&self.shared))
    }

    fn wake(&self) {
        self.shared.wake.wake();
    }

    pub fn health(&self) -> Health {
        match self.lock().closed {
            Some(error) => Health::Closed(error),
            None => Health::Live,
        }
    }

    /// Every byte the server wrote on this connection since admission: each frame of every
    /// message, with its header, as it crossed the carrier.
    pub fn received_bytes(&self) -> u64 {
        self.lock().received_bytes
    }

    /// The newest Workspace Inventory revision this link received, with how many it received.
    /// The server pushes one when it admits the link, and each one before the reply to the edit
    /// it holds.
    pub fn inventory(&self) -> Option<(u64, Arc<InventoryRevision>)> {
        self.lock().inventory.clone()
    }

    /// Records the work version this link's admission selected. Requests a minor added stay
    /// unsent on a link that selected an older one (ADR 0035).
    pub fn select_work(&self, work: crate::protocol::version::ProtocolVersion) {
        self.lock().work = Some(work);
    }

    /// The work version this link's admission selected, when its owner recorded it.
    pub fn work(&self) -> Option<crate::protocol::version::ProtocolVersion> {
        self.lock().work
    }

    /// The link's Transfer data streams (ADR 0070), on which a client opens upload streams and
    /// takes the download streams SpaceTerm Core opens. `None` when the link's carrier has no
    /// data streams of its own, as on account-local IPC, where each data stream is a second
    /// connection on the Transfer lane; and `None` unless the admission selected a work
    /// version with Transfers.
    pub fn data(&self) -> Option<super::data::DataTable> {
        self.lock().data.clone()
    }

    /// Delivers the progress SpaceTerm Core pushes for `transfer` to `progress`, replacing an
    /// earlier follower of it, until [`Self::unfollow_transfer`] or the link ends. `progress`
    /// runs on the I/O thread and must not block.
    pub fn follow_transfer(
        &self,
        transfer: crate::transfer::TransferId,
        progress: impl Fn(crate::transfer::Progress) + Send + Sync + 'static,
    ) {
        let mut state = self.lock();
        if state.closed.is_none() {
            state.transfers.insert(transfer, Arc::new(progress));
        }
    }

    pub fn unfollow_transfer(&self, transfer: crate::transfer::TransferId) {
        self.lock().transfers.remove(&transfer);
    }

    /// Allows data streams on `carrier` when it has them and the selected work version carries
    /// Transfers. Called once, before the I/O thread starts.
    pub(crate) fn start_data(
        &self,
        carrier: &mut dyn super::carrier::Carrier,
    ) -> Option<super::data::DataTable> {
        let mut state = self.lock();
        if !state.work.is_some_and(crate::protocol::version::transfers) {
            return None;
        }
        carrier
            .data_streams()?
            .enable(super::data::MAX_DATA_STREAMS);
        let table = super::data::DataTable::new(Arc::clone(&self.shared.wake));
        state.data = Some(table.clone());
        Some(table)
    }

    /// I/O thread: file bytes arrived on a data stream, which shows the Core alive as a frame
    /// does, so a pong that waits behind a large download never reads as a dead path.
    pub(crate) fn received_data(&self, now: Instant) {
        self.lock().liveness.received(now);
    }

    /// The newest update facts this link received. The Core pushes them as its first message
    /// after admission and again after every change.
    pub fn update_facts(&self) -> Option<Arc<UpdateFacts>> {
        self.lock().update_facts.clone()
    }

    /// The newest detailed update facts. None before the first.
    pub fn detailed_update_facts(&self) -> Option<Arc<crate::update::facts::DetailedUpdateFacts>> {
        self.lock().detailed_update_facts.clone()
    }

    /// Waits until this link received more than `seen` revisions, and returns the newest. Fails
    /// once the link ends. Never call it on the I/O thread.
    pub fn next_inventory(&self, seen: u64) -> Result<(u64, Arc<InventoryRevision>), LinkError> {
        self.inventory_after(seen, None)?.ok_or(LinkError::Closed)
    }

    /// Like [`Self::next_inventory`], with an absolute deadline. A timeout leaves the link open.
    pub fn next_inventory_by(
        &self,
        seen: u64,
        deadline: Instant,
    ) -> Result<Option<(u64, Arc<InventoryRevision>)>, LinkError> {
        self.inventory_after(seen, Some(deadline))
    }

    fn inventory_after(
        &self,
        seen: u64,
        deadline: Option<Instant>,
    ) -> Result<Option<(u64, Arc<InventoryRevision>)>, LinkError> {
        let mut state = self.lock();
        loop {
            if let Some((count, revision)) = &state.inventory
                && *count > seen
            {
                return Ok(Some((*count, Arc::clone(revision))));
            }
            if let Some(error) = state.closed {
                return Err(error);
            }
            state = match deadline {
                Some(deadline) => {
                    let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                        return Ok(None);
                    };
                    self.shared
                        .revisions
                        .wait_timeout(state, remaining)
                        .unwrap_or_else(|error| error.into_inner())
                        .0
                }
                None => self
                    .shared
                    .revisions
                    .wait(state)
                    .unwrap_or_else(|error| error.into_inner()),
            };
        }
    }

    /// Sends a request whose reply the caller waits for.
    pub fn request(&self, operation: Operation) -> Result<PendingReply, LinkError> {
        let slot = Arc::new(ReplySlot::default());
        let id = self.send_request(operation, Waiter::Slot(Arc::clone(&slot)))?;
        Ok(PendingReply {
            link: self.clone(),
            id,
            slot,
        })
    }

    /// Reads a window onto the visible text of each of up to
    /// [`crate::protocol::preview::MAX_WINDOW_PANES`] distinct Panes on this Machine, without
    /// opening a channel. The reply is [`ReplyBody::PanePreviewWindows`] and answers `targets`
    /// in order: every request checks this, and a reply that doesn't ends the link as
    /// [`LinkError::Violation`]. A connection below work 3.3 refuses it as
    /// [`LinkError::Unsupported`].
    pub fn read_pane_preview_windows(
        &self,
        targets: Vec<crate::protocol::preview::Target>,
    ) -> Result<PendingReply, LinkError> {
        self.request(Operation::PanePreviewWindows(targets))
    }

    /// Sends a request whose reply `then` receives on the I/O thread. `then` must not block.
    pub fn request_then(
        &self,
        operation: Operation,
        then: impl FnOnce(Result<ReplyBody, RequestError>) + Send + 'static,
    ) -> Result<RequestId, LinkError> {
        self.send_request(operation, Waiter::Callback(Box::new(then)))
    }

    fn send_request(&self, operation: Operation, waiter: Waiter) -> Result<RequestId, LinkError> {
        let mut state = self.lock();
        state.usable()?;
        // Releases of dropped channels go first, so they never wait behind new requests.
        state.send_releases();
        let id = state.send_request(operation, waiter)?;
        drop(state);
        self.wake();
        Ok(id)
    }

    /// Reserves a handle whose frames and Pane events go to `sink`. Its wire channel is assigned
    /// when [`ChannelHandle::claim`] or [`ChannelHandle::observe`] submits its introduction.
    /// Dropping an introduced handle sends `Release` unless the channel ended.
    pub fn open_channel(&self, sink: Arc<dyn ChannelSink>) -> Result<ChannelHandle, LinkError> {
        let mut state = self.lock();
        state.usable()?;
        if state.channels.len() + state.unbound + state.releases.len() >= limits::MAX_CHANNELS {
            return Err(LinkError::Busy);
        }
        state.unbound += 1;
        Ok(ChannelHandle {
            link: self.clone(),
            channel: std::sync::OnceLock::new(),
            sink,
        })
    }

    /// Retires a resolved Workspace edit.
    pub fn acknowledge(&self, sequence: u64) -> Result<(), LinkError> {
        self.send(&ClientMessage::Acknowledge(Acknowledge { sequence }), false)
    }

    fn send(&self, message: &ClientMessage, urgent: bool) -> Result<(), LinkError> {
        let mut state = self.lock();
        state.usable()?;
        state.queue(message, urgent)?;
        drop(state);
        self.wake();
        Ok(())
    }

    /// Ends the link, failing every pending request. Idempotent.
    pub fn close(&self) {
        self.fail(LinkError::Closed);
    }

    /// I/O thread: the next whole frame to write and its level.
    pub fn next_frame(&self) -> Option<(Vec<u8>, Priority)> {
        let mut state = self.lock();
        if state.closed.is_some() {
            return None;
        }
        if let Some(queued) = state.l0.pop_front() {
            if queued.counted {
                state.l0_bytes -= queued.frame.len();
            }
            return Some((queued.frame, Priority::L0));
        }
        state.l1.pop_front().map(|frame| (frame, Priority::L1))
    }

    /// I/O thread: records a write attempt; see [`Liveness::wrote`].
    pub fn wrote(&self, now: Instant, progressed: bool, pending: bool) {
        self.lock().liveness.wrote(now, progressed, pending);
    }

    /// I/O thread: applies one received frame. An error is final and already reported as health.
    pub fn receive(&self, frame: RawFrame, now: Instant) -> Result<(), LinkError> {
        let message = {
            let mut state = self.lock();
            state.usable()?;
            state.liveness.received(now);
            state.received_bytes += (limits::HEADER_BYTES + frame.body.len()) as u64;
            state.assembler.core(frame)
        };
        match message {
            Ok(Some(message)) => self.dispatch(message),
            Ok(None) => Ok(()),
            Err(_) => {
                self.fail(LinkError::Violation);
                Err(LinkError::Violation)
            }
        }
    }

    fn applied_input(&self, channel: Channel, serial: u32) {
        if let Some(channel) = self.lock().channels.get_mut(&channel) {
            channel.input.retain(|number, _| *number > serial);
        }
    }
    /// Returns input the Core explicitly refused before applying any of it. It is never replayed.
    pub fn take_unaccepted_input(&self, channel: Channel, serial: u32) -> Option<Vec<InputEvent>> {
        self.lock()
            .channels
            .get_mut(&channel)?
            .input
            .remove(&serial)
    }
    pub fn take_unsent_input(&self, channel: Channel) -> Vec<InputEvent> {
        self.lock()
            .unsent_input
            .remove(&channel)
            .unwrap_or_default()
    }
    /// Takes input whose delivery could not be confirmed before the link closed. It is never
    /// inferred to be unsent and never replayed across a reconnect.
    pub fn take_unconfirmed_input(&self, channel: Channel) -> Vec<InputEvent> {
        self.lock()
            .unconfirmed_input
            .remove(&channel)
            .unwrap_or_default()
    }
    fn dispatch(&self, message: CoreMessage) -> Result<(), LinkError> {
        match message {
            CoreMessage::Reply(reply) => {
                let Reply { id, result } = *reply;
                let in_flight = {
                    let mut state = self.lock();
                    let in_flight = state.requests.remove(&id);
                    if state.send_releases() {
                        drop(state);
                        self.wake();
                    }
                    in_flight
                };
                let Some(InFlight { waiter, expected }) = in_flight else {
                    self.fail(LinkError::Violation);
                    return Err(LinkError::Violation);
                };
                if let Ok(body) = &result
                    && !expected.answered_by(body)
                {
                    // The link ends as a violation before the waiter's callback can close it.
                    self.fail(LinkError::Violation);
                    waiter.complete(Err(RequestError::Link(LinkError::Violation)));
                    return Err(LinkError::Violation);
                }
                waiter.complete(result.map_err(RequestError::Refused));
            }
            CoreMessage::Frame(frame) => {
                self.applied_input(frame.channel, frame.input);
                match self.sink(frame.channel, false) {
                    Some(sink) => sink.deliver(ChannelEvent::Frame(frame)),
                    // Nobody holds the channel any more. Acknowledging keeps its credit from stalling
                    // the connection until the server processes the `Release`.
                    // A full L0 drops this acknowledgement; the server frees the credit when it
                    // processes the `Release`. Either way the link stays usable.
                    None => {
                        let _ = self.send(
                            &ClientMessage::FrameAck(FrameAck {
                                channel: frame.channel,
                                frame: frame.frame,
                            }),
                            true,
                        );
                    }
                }
            }
            // Nobody holds the channel any more. The server drops its semantic store when it
            // processes the `Release`, so the message needs no acknowledgement.
            CoreMessage::Accessibility(message) => {
                let AccessibilityMessage { channel, update } = *message;
                if let Some(sink) = self.sink(channel, false) {
                    sink.deliver(ChannelEvent::Accessibility(Box::new(update)));
                }
            }
            CoreMessage::Pane(pane) => {
                match pane.event {
                    PaneEvent::Progress { input, .. } => self.applied_input(pane.channel, input),
                    PaneEvent::Input { serial, .. } => {
                        self.take_unaccepted_input(pane.channel, serial);
                    }
                    PaneEvent::InputRestarting { channel, .. } if channel != pane.channel => {
                        return Err(LinkError::Violation);
                    }
                    _ => {}
                }
                let last = pane.event.last();
                if let Some(sink) = self.sink(pane.channel, last) {
                    sink.deliver(ChannelEvent::Pane(pane.event));
                }
            }
            CoreMessage::Inventory(revision) => {
                let revision: Arc<InventoryRevision> = Arc::from(revision);
                {
                    let mut state = self.lock();
                    let count = state.inventory.as_ref().map_or(0, |(count, _)| *count) + 1;
                    state.inventory = Some((count, Arc::clone(&revision)));
                }
                self.shared.revisions.notify_all();
                self.shared.events.deliver(LinkEvent::Inventory(revision));
            }
            // A full L0 drops the pong. The traffic that filled it renews the server's liveness.
            CoreMessage::Ping(Ping { nonce }) => {
                let _ = self.send(&ClientMessage::Pong(Pong { nonce }), true);
            }
            CoreMessage::Pong(_) => {}
            // Every reader of the facts reads them from the detailed facts too.
            CoreMessage::DetailedUpdateFacts(detailed) => {
                let facts = Arc::new(detailed.facts.clone());
                {
                    let mut state = self.lock();
                    state.update_facts = Some(Arc::clone(&facts));
                    state.detailed_update_facts = Some(Arc::from(detailed));
                }
                self.shared.events.deliver(LinkEvent::UpdateFacts(facts));
            }
            CoreMessage::Goodbye(fatal) => {
                self.fail(LinkError::Goodbye(fatal));
                return Err(LinkError::Goodbye(fatal));
            }
            // Progress of a Transfer nobody follows any more is dropped. A Core that pushes
            // progress on a connection that lacks Transfers broke the protocol.
            CoreMessage::TransferProgress(progress) => {
                let follower = {
                    let state = self.lock();
                    if !crate::protocol::version::transfers(state.selected_work()) {
                        drop(state);
                        self.fail(LinkError::Violation);
                        return Err(LinkError::Violation);
                    }
                    state.transfers.get(&progress.transfer).cloned()
                };
                if let Some(follower) = follower {
                    follower(*progress);
                }
            }
        }
        Ok(())
    }

    fn sink(&self, channel: Channel, last: bool) -> Option<Arc<dyn ChannelSink>> {
        let mut state = self.lock();
        let owned = state.channels.get_mut(&channel)?;
        owned.ended |= last;
        let sink = Arc::clone(&owned.sink);
        if last {
            let input = std::mem::take(&mut owned.input)
                .into_values()
                .flatten()
                .collect::<Vec<_>>();
            if !input.is_empty() {
                state
                    .unconfirmed_input
                    .entry(channel)
                    .or_default()
                    .extend(input);
            }
        }
        Some(sink)
    }

    /// I/O thread: pings or ends the link from traffic, and returns when to check again.
    pub fn check(&self, now: Instant) -> Option<Instant> {
        let check = {
            let mut state = self.lock();
            if state.closed.is_some() {
                return None;
            }
            state.liveness.check(now, None)
        };
        match check {
            Check::Live { next } => Some(next),
            Check::Ping { nonce, next } => {
                match self.send(&ClientMessage::Ping(Ping { nonce }), true) {
                    Ok(()) | Err(LinkError::Busy) => Some(next),
                    Err(_) => None,
                }
            }
            Check::Dead(death) => {
                self.fail(match death {
                    Death::Silent => LinkError::Unresponsive,
                    Death::Stalled => LinkError::Stalled,
                });
                None
            }
        }
    }

    /// I/O thread: whether the server left a ping unanswered long enough that the network path
    /// may be gone. True once per ping.
    pub fn suspect(&self, now: Instant) -> bool {
        self.lock().liveness.suspect(now)
    }

    /// I/O thread: ends the link after a carrier failure. Pending requests fail with `error`;
    /// their operations may or may not have run, and nothing is replayed.
    pub fn fail(&self, error: LinkError) {
        let (waiters, channels) = {
            let mut state = self.lock();
            if state.closed.is_some() {
                return;
            }
            state.closed = Some(error);
            if let Some(data) = &state.data {
                data.close();
            }
            state.l0.clear();
            state.l1.clear();
            state.releases.clear();
            state.transfers.clear();
            let unconfirmed = state
                .channels
                .iter_mut()
                .map(|(id, channel)| {
                    (
                        *id,
                        std::mem::take(&mut channel.input)
                            .into_values()
                            .flatten()
                            .collect::<Vec<_>>(),
                    )
                })
                .collect::<Vec<_>>();
            for (channel, events) in unconfirmed {
                state
                    .unconfirmed_input
                    .entry(channel)
                    .or_default()
                    .extend(events);
            }
            let channels: Vec<_> = state
                .channels
                .values_mut()
                .filter(|channel| !channel.ended)
                .map(|channel| {
                    channel.ended = true;
                    Arc::clone(&channel.sink)
                })
                .collect();
            (std::mem::take(&mut state.requests), channels)
        };
        for in_flight in waiters.into_values() {
            in_flight.waiter.complete(Err(RequestError::Link(error)));
        }
        self.shared.revisions.notify_all();
        for sink in channels {
            sink.deliver(ChannelEvent::Closed(error));
        }
        self.shared
            .events
            .deliver(LinkEvent::Health(Health::Closed(error)));
        self.wake();
    }

    fn release(&self, channel: Channel) {
        let mut state = self.lock();
        let Some(dropped) = state.remove_channel(channel) else {
            return;
        };
        if dropped.ended || state.closed.is_some() {
            return;
        }
        state.releases.push_back(channel);
        if state.send_releases() {
            drop(state);
            self.wake();
        }
    }
}

impl State {
    /// The work version this link's admission selected, or the first minor of this build's work
    /// major before its owner recorded one.
    fn selected_work(&self) -> crate::protocol::version::ProtocolVersion {
        self.work
            .unwrap_or(crate::protocol::version::ProtocolVersion {
                major: crate::protocol::version::WORK.major,
                minor: 0,
            })
    }

    fn remove_channel(&mut self, id: Channel) -> Option<ChannelState> {
        let channel = self.channels.get_mut(&id)?;
        let remaining = std::mem::take(&mut channel.input)
            .into_values()
            .flatten()
            .collect::<Vec<_>>();
        if !remaining.is_empty() {
            self.unconfirmed_input
                .entry(id)
                .or_default()
                .extend(remaining);
        }
        self.channels.remove(&id)
    }

    fn usable(&self) -> Result<(), LinkError> {
        match self.closed {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    fn send_request(
        &mut self,
        operation: Operation,
        waiter: Waiter,
    ) -> Result<RequestId, LinkError> {
        let operation = match operation {
            Operation::Mutate {
                sequence,
                mutation:
                    crate::hierarchy::Mutation::Close {
                        target,
                        confirmation,
                    },
            } if confirmation.is_close_if_idle() => Operation::CloseIfIdle {
                sequence,
                target,
                confirmation,
            },
            operation => operation,
        };
        if !operation.supported_at(self.selected_work()) {
            return Err(LinkError::Unsupported);
        }
        if self.requests.len() >= limits::MAX_REQUESTS_IN_FLIGHT {
            return Err(LinkError::Busy);
        }
        let id = loop {
            self.next_id = self.next_id.wrapping_add(1);
            let id = RequestId(self.next_id);
            if !self.requests.contains_key(&id) {
                break id;
            }
        };
        let expected = preview::Expected::of(&operation, self.selected_work());
        let message = ClientMessage::Request(Box::new(Request { id, operation }));
        message.validate().map_err(|_| LinkError::OutOfBounds)?;
        let wire = encode_client(&message).map_err(|_| LinkError::OutOfBounds)?;
        self.l0.extend(wire.frames.into_iter().map(|frame| Queued {
            frame,
            counted: false,
        }));
        self.requests.insert(id, InFlight { waiter, expected });
        Ok(id)
    }

    /// Sends queued releases while request capacity allows. Returns whether any was sent.
    fn send_releases(&mut self) -> bool {
        let mut sent = false;
        while self.requests.len() < limits::MAX_REQUESTS_IN_FLIGHT
            && let Some(channel) = self.releases.pop_front()
        {
            let ignore = Waiter::Callback(Box::new(|_| {}));
            sent |= self
                .send_request(Operation::Release { channel }, ignore)
                .is_ok();
        }
        sent
    }

    /// Queues one message, or none on error.
    fn queue(&mut self, message: &ClientMessage, urgent: bool) -> Result<(), LinkError> {
        self.queue_all(std::slice::from_ref(message), urgent)
    }

    /// Queues every message or none, so a paste is never partly sent.
    fn queue_all(&mut self, messages: &[ClientMessage], urgent: bool) -> Result<(), LinkError> {
        let mut frames = Vec::new();
        for message in messages {
            message.validate().map_err(|_| LinkError::OutOfBounds)?;
            frames.extend(
                encode_client(message)
                    .map_err(|_| LinkError::OutOfBounds)?
                    .frames,
            );
        }
        if !urgent {
            self.l1.extend(frames);
            return Ok(());
        }
        let bytes: usize = frames.iter().map(Vec::len).sum();
        if self.l0.len() + frames.len() > limits::MAX_L0_FRAMES + limits::MAX_REQUESTS_IN_FLIGHT
            || self.l0_bytes + bytes > limits::MAX_CLIENT_L0_BYTES
        {
            return Err(LinkError::Busy);
        }
        self.l0_bytes += bytes;
        self.l0.extend(frames.into_iter().map(|frame| Queued {
            frame,
            counted: true,
        }));
        Ok(())
    }
}

impl Waiter {
    fn complete(self, result: Result<ReplyBody, RequestError>) {
        match self {
            Self::Slot(slot) => {
                let mut settled = slot.value.lock().unwrap_or_else(|e| e.into_inner());
                settled.done = true;
                let dropped = if settled.discarded {
                    Some(result)
                } else {
                    settled.reply = Some(result);
                    None
                };
                drop(settled);
                slot.ready.notify_all();
                drop(dropped);
            }
            Self::Callback(then) => then(result),
        }
    }
}

/// The reply to one request. Dropping it, or [`PendingReply::discard`], drops the reply when it
/// arrives.
pub struct PendingReply {
    link: CoreLink,
    id: RequestId,
    slot: Arc<ReplySlot>,
}

impl PendingReply {
    pub fn id(&self) -> RequestId {
        self.id
    }

    /// Blocks until the reply arrives or the link ends. Never call it on the I/O thread.
    pub fn wait(self) -> Result<ReplyBody, RequestError> {
        let mut value = self.slot.value.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(result) = value.reply.take() {
                return result;
            }
            value = self
                .slot
                .ready
                .wait(value)
                .unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Waits up to `timeout` for the reply. `None` means it has not arrived.
    pub fn wait_for(
        &self,
        timeout: std::time::Duration,
    ) -> Option<Result<ReplyBody, RequestError>> {
        self.wait_until(Instant::now() + timeout)
    }

    pub(crate) fn wait_until(&self, deadline: Instant) -> Option<Result<ReplyBody, RequestError>> {
        let mut value = self.slot.value.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(result) = value.reply.take() {
                return Some(result);
            }
            let remaining = deadline.checked_duration_since(Instant::now())?;
            value = self
                .slot
                .ready
                .wait_timeout(value, remaining)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    /// The reply, if it arrived.
    pub fn try_take(&self) -> Option<Result<ReplyBody, RequestError>> {
        self.slot
            .value
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .reply
            .take()
    }

    /// Lets the reply go: it is dropped when it arrives, or now if it already arrived. The
    /// request stays in flight on the link until its reply arrives or the link ends, which the
    /// returned handle tells without holding the reply.
    pub fn discard(self) -> DiscardedReply {
        let mut settled = self.slot.value.lock().unwrap_or_else(|e| e.into_inner());
        settled.discarded = true;
        let dropped = settled.reply.take();
        drop(settled);
        drop(dropped);
        DiscardedReply { slot: self.slot }
    }

    /// Abandons a cancellable read. Its reply still arrives and is dropped.
    pub fn cancel(self) {
        let _ = self
            .link
            .send(&ClientMessage::Cancel(Cancel { id: self.id }), false);
    }
}

/// A request whose reply its caller let go with [`PendingReply::discard`].
pub struct DiscardedReply {
    slot: Arc<ReplySlot>,
}

impl DiscardedReply {
    /// Whether the reply arrived, or the link ended.
    pub fn settled(&self) -> bool {
        self.slot
            .value
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .done
    }

    /// Waits up to `timeout` for the reply to arrive or the link to end. `false` when neither
    /// happened.
    pub fn wait_for(&self, timeout: std::time::Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut settled = self.slot.value.lock().unwrap_or_else(|e| e.into_inner());
        while !settled.done {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return false;
            };
            settled = self
                .slot
                .ready
                .wait_timeout(settled, remaining)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        true
    }
}

/// One claimable Pane on one link.
pub struct ChannelHandle {
    link: CoreLink,
    channel: std::sync::OnceLock<Channel>,
    sink: Arc<dyn ChannelSink>,
}

impl ChannelHandle {
    /// The wire channel assigned when its claim or observation was submitted.
    pub fn channel(&self) -> Result<Channel, LinkError> {
        self.channel.get().copied().ok_or(LinkError::Unclaimed)
    }

    /// Claims a Pane for this channel, once. Frames may arrive before the reply. A reply other
    /// than `ClaimReply::Attached` leaves the channel unbound; drop the handle. A `size` of `None`
    /// keeps the running Session's size.
    pub fn claim(
        &self,
        attachment: crate::attachments::Attachment,
        pane: crate::hierarchy::Id,
        claim: AttachmentClaim,
        size: impl Into<Option<PaneSize>>,
        style: Option<PresentationStyle>,
    ) -> Result<PendingReply, LinkError> {
        let size = size.into();
        self.bind(|channel| {
            Operation::Claim(Claim {
                channel,
                attachment,
                pane,
                claim,
                size,
                style,
            })
        })
    }

    /// Observes a Pane on this channel, once, without control. `session` fences the observed
    /// Terminal Session. A reply other than `ObserveReply::Observing` leaves the channel unbound;
    /// drop the handle. Dropping an observing handle sends `Release`, which ends the observation.
    pub fn observe(
        &self,
        pane: crate::hierarchy::Id,
        session: Option<crate::hierarchy::Id>,
    ) -> Result<PendingReply, LinkError> {
        self.bind(|channel| Operation::Observe {
            channel,
            pane,
            session,
        })
    }

    /// Assigns a wire channel and queues its introduction in the same turn. Handle creation
    /// order need not match claim order when several Pane workers share the link.
    fn bind(
        &self,
        operation: impl FnOnce(Channel) -> Operation,
    ) -> Result<PendingReply, LinkError> {
        let slot = Arc::new(ReplySlot::default());
        let mut state = self.link.lock();
        state.usable()?;
        if self.channel.get().is_some() {
            return Err(LinkError::Unclaimed);
        }
        let channel = Channel(state.next_channel.checked_add(1).ok_or(LinkError::Busy)?);
        state.send_releases();
        let id = state.send_request(operation(channel), Waiter::Slot(Arc::clone(&slot)))?;
        state.next_channel = channel.0;
        state.unbound -= 1;
        state.channels.insert(
            channel,
            ChannelState {
                sink: Arc::clone(&self.sink),
                serial: 0,
                input: Default::default(),
                ended: false,
            },
        );
        let _ = self.channel.set(channel);
        drop(state);
        self.link.wake();
        Ok(PendingReply {
            link: self.link.clone(),
            id,
            slot,
        })
    }

    /// Queues messages on this claimed, live channel. `build` receives the next serial.
    fn send_channel(
        &self,
        urgent: bool,
        build: impl FnOnce(u32) -> Result<(Vec<ClientMessage>, u32), LinkError>,
    ) -> Result<u32, LinkError> {
        let mut state = self.link.lock();
        state.usable()?;
        let channel = state
            .channels
            .get(&self.channel()?)
            .ok_or(LinkError::Unclaimed)?;
        if channel.ended {
            return Err(LinkError::Unclaimed);
        }
        let (messages, serial) = build(channel.serial)?;
        // Bound retained data independently of transport backpressure. A refused send queues nothing.
        let retained = state
            .channels
            .values()
            .flat_map(|channel| channel.input.values())
            .map(|events| {
                events
                    .iter()
                    .map(|event| match event {
                        InputEvent::Key(key) => {
                            key.logical.len() + key.text.as_ref().map_or(0, String::len) + 128
                        }
                        InputEvent::Paste { text, .. } => text.len() + 128,
                        _ => 128,
                    })
                    .sum::<usize>()
            })
            .sum::<usize>();
        let added = messages
            .iter()
            .filter_map(|message| {
                if let ClientMessage::Input(input) = message {
                    Some(
                        input
                            .events
                            .iter()
                            .map(|event| match event {
                                InputEvent::Key(key) => {
                                    key.logical.len()
                                        + key.text.as_ref().map_or(0, String::len)
                                        + 128
                                }
                                InputEvent::Paste { text, .. } => text.len() + 128,
                                _ => 128,
                            })
                            .sum::<usize>(),
                    )
                } else {
                    None
                }
            })
            .sum::<usize>();
        if retained.saturating_add(added) > 8 * limits::MAX_PASTE_BYTES {
            return Err(LinkError::Busy);
        }
        state.queue_all(&messages, urgent)?;
        for message in &messages {
            if let ClientMessage::Input(input) = message
                && let Some(channel) = state.channels.get_mut(&input.channel)
            {
                channel.input.insert(input.serial, input.events.clone());
            }
        }
        if let Some(channel) = state.channels.get_mut(&self.channel()?) {
            channel.serial = serial;
        }
        drop(state);
        self.link.wake();
        Ok(serial)
    }

    /// Sends one Input message at L0 and returns its serial. Input is fire-and-forget: frames
    /// report the serials they reflect, and `PaneEvent::Input` reports a discard. Use
    /// [`ChannelHandle::paste`] for paste text.
    pub fn input(&self, generation: u64, events: Vec<InputEvent>) -> Result<u32, LinkError> {
        let channel = self.channel()?;
        let unsent = events.clone();
        let result = self.send_channel(true, move |last| {
            let serial = last.checked_add(1).ok_or(LinkError::OutOfBounds)?;
            let message = ClientMessage::Input(Input {
                channel,
                serial,
                generation,
                events,
            });
            Ok((vec![message], serial))
        });
        if result.is_err() {
            self.link
                .lock()
                .unsent_input
                .entry(channel)
                .or_default()
                .extend(unsent);
        }
        result
    }

    /// Sends a whole paste of at most [`limits::MAX_PASTE_BYTES`] as consecutive Input messages,
    /// all or none, and returns the serial of the last one, which its outcome names.
    pub fn paste(&self, generation: u64, text: &str) -> Result<u32, LinkError> {
        if text.len() > limits::MAX_PASTE_BYTES {
            return Err(LinkError::OutOfBounds);
        }
        let chunks = chunks(text, limits::MAX_PASTE_CHUNK_BYTES);
        let channel = self.channel()?;
        let unsent = vec![InputEvent::Paste {
            text: text.to_owned(),
            last: true,
        }];
        let result = self.send_channel(true, move |mut serial| {
            let count = chunks.len();
            let mut messages = Vec::with_capacity(count);
            for (index, chunk) in chunks.into_iter().enumerate() {
                serial = serial.checked_add(1).ok_or(LinkError::OutOfBounds)?;
                messages.push(ClientMessage::Input(Input {
                    channel,
                    serial,
                    generation,
                    events: vec![InputEvent::Paste {
                        text: chunk.to_owned(),
                        last: index + 1 == count,
                    }],
                }));
            }
            Ok((messages, serial))
        });
        if result.is_err() {
            self.link
                .lock()
                .unsent_input
                .entry(channel)
                .or_default()
                .extend(unsent);
        }
        result
    }

    fn send_simple(&self, message: ClientMessage, urgent: bool) -> Result<(), LinkError> {
        self.send_channel(urgent, |serial| Ok((vec![message], serial)))
            .map(|_| ())
    }

    pub fn acknowledge(&self, frame: u64) -> Result<(), LinkError> {
        self.send_simple(
            ClientMessage::FrameAck(FrameAck {
                channel: self.channel()?,
                frame,
            }),
            true,
        )
    }

    /// Acknowledges the semantic revision whose tail the owner applied, returning the channel's
    /// semantic credit (ADR 0062). The server ends a channel without waiting for that credit, so
    /// the owner may apply a tail queued before the end after the channel ended. The server
    /// ignores an acknowledgement on a closed channel, so this one is not sent and succeeds.
    pub fn acknowledge_accessibility(
        &self,
        demand_generation: u64,
        revision: u64,
    ) -> Result<(), LinkError> {
        let sent = self.send_simple(
            ClientMessage::AccessibilityAck(AccessibilityAck {
                channel: self.channel()?,
                demand_generation,
                revision,
            }),
            true,
        );
        match sent {
            // `ended` never clears, so the end the send saw is still recorded.
            Err(LinkError::Unclaimed) if self.ended()? => Ok(()),
            sent => sent,
        }
    }

    /// Whether the server sent this claimed channel's last event.
    fn ended(&self) -> Result<bool, LinkError> {
        let channel = self.channel()?;
        Ok(self
            .link
            .lock()
            .channels
            .get(&channel)
            .is_some_and(|state| state.ended))
    }

    pub fn view(&self, visible: bool, max_hz: u8) -> Result<(), LinkError> {
        self.send_simple(
            ClientMessage::View(View {
                channel: self.channel()?,
                visible,
                max_hz,
            }),
            true,
        )
    }

    pub fn effect_done(
        &self,
        generation: u64,
        effect: u64,
        completion: effects::Completion,
    ) -> Result<(), LinkError> {
        self.send_simple(
            ClientMessage::EffectDone(EffectDone {
                channel: self.channel()?,
                generation,
                effect,
                completion,
            }),
            false,
        )
    }

    pub fn request(&self, operation: Operation) -> Result<PendingReply, LinkError> {
        self.link.request(operation)
    }
}

impl ChannelHandle {
    /// Forgets the channel here without releasing its Pane, so the claim's control remains, as
    /// for a dismissed presentation. The server keeps the binding until a later claim of the same
    /// Pane on this connection replaces it or the connection ends. Frames that still arrive are
    /// acknowledged by the link.
    pub fn detach(self) {
        // Dropping finds no channel to release.
        if let Ok(channel) = self.channel() {
            self.link.lock().remove_channel(channel);
        }
    }
}

impl Drop for ChannelHandle {
    /// Sends `Release` for a claimed channel that has not ended, so the server frees its slot.
    fn drop(&mut self) {
        match self.channel() {
            Ok(channel) => self.link.release(channel),
            Err(_) => self.link.lock().unbound -= 1,
        }
    }
}

/// Splits `text` at character boundaries into pieces of at most `limit` bytes. An empty paste is
/// one empty piece, which the server rejects as `Empty`.
fn chunks(text: &str, limit: usize) -> Vec<&str> {
    let mut pieces = Vec::new();
    let mut rest = text;
    loop {
        if rest.len() <= limit {
            pieces.push(rest);
            return pieces;
        }
        let mut end = limit;
        while !rest.is_char_boundary(end) {
            end -= 1;
        }
        let (piece, tail) = rest.split_at(end);
        pieces.push(piece);
        rest = tail;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{PaneMessage, frame::encode_core};

    /// The server may end a channel without waiting for semantic credit (ADR 0062), so its owner
    /// can apply a revision tail queued before the end after the I/O thread has seen it.
    #[test]
    fn a_semantic_acknowledgement_after_the_channels_end_is_harmless_and_unsent() {
        let now = Instant::now();
        let link = CoreLink::new(Arc::new(|_: LinkEvent| {}), Arc::new(|| {}), now);
        let channel = link.open_channel(Arc::new(|_: ChannelEvent| {})).unwrap();
        let _claim = channel
            .claim(
                crate::attachments::Attachment {
                    workspace: [1; 32],
                    generation: 1,
                },
                [2; 32],
                AttachmentClaim::Select { explicit: true },
                PaneSize {
                    columns: 80,
                    rows: 24,
                    cell_width: 8,
                    cell_height: 16,
                },
                None,
            )
            .unwrap();
        while link.next_frame().is_some() {}
        let ended = encode_core(&CoreMessage::Pane(PaneMessage {
            channel: channel.channel().unwrap(),
            event: PaneEvent::Ended,
        }))
        .unwrap();
        for bytes in &ended.frames {
            link.receive(RawFrame::parse(bytes).unwrap(), now).unwrap();
        }

        assert_eq!(channel.acknowledge_accessibility(1, 1), Ok(()));
        assert!(
            link.next_frame().is_none(),
            "the server ignores it on a closed channel, so nothing is sent"
        );
        assert_eq!(
            channel.view(true, 60),
            Err(LinkError::Unclaimed),
            "every other message still refuses an ended channel"
        );
    }
    #[test]
    fn a_preview_window_reply_that_does_not_answer_its_request_ends_the_link() {
        use crate::protocol::preview::{
            Anchor, Capture, PaneWindow, Stamp, Target, Window, WindowState,
        };
        use crate::protocol::screen::Colors;

        let now = Instant::now();
        let targets = vec![
            Target {
                pane: [1; 32],
                anchor: Anchor::TopLeft,
                columns: 40,
                rows: 10,
                known: None,
            },
            Target {
                pane: [2; 32],
                anchor: Anchor::TopLeft,
                columns: 40,
                rows: 10,
                known: Some(Stamp(7)),
            },
        ];
        let window = Window {
            stamp: Stamp(1),
            source_columns: 80,
            source_rows: 24,
            columns: 40,
            row_count: 10,
            colors: Colors {
                foreground: [0; 3],
                background: [0; 3],
                cursor: [0; 3],
                cursor_text: [0; 3],
                palette: vec![[0; 3]; 256],
                foreground_overridden: false,
                background_overridden: false,
                cursor_overridden: false,
                palette_overrides: [0; 4],
            },
            reversed: false,
            rows: Vec::new(),
        };
        let live = |pane: u8, capture| PaneWindow {
            pane: [pane; 32],
            state: WindowState::Live {
                session: [9; 32],
                capture,
            },
        };
        let answered = vec![
            live(1, Capture::Screen(window.clone())),
            live(2, Capture::Unchanged),
        ];
        let reply_to = |operation: Operation, body: ReplyBody| {
            let link = CoreLink::new(Arc::new(|_: LinkEvent| {}), Arc::new(|| {}), now);
            link.select_work(crate::protocol::version::WORK);
            let pending = link.request(operation).unwrap();
            let wire = encode_core(&CoreMessage::Reply(Box::new(Reply {
                id: pending.id(),
                result: Ok(body),
            })))
            .unwrap();
            let received = wire
                .frames
                .iter()
                .try_for_each(|bytes| link.receive(RawFrame::parse(bytes).unwrap(), now));
            (received, pending.try_take().unwrap())
        };
        // Every request path checks the reply, not only `read_pane_preview_windows`.
        let reply = |body| reply_to(Operation::PanePreviewWindows(targets.clone()), body);

        let (received, result) = reply(ReplyBody::PanePreviewWindows(answered.clone()));
        assert_eq!(received, Ok(()));
        assert!(
            matches!(result, Ok(ReplyBody::PanePreviewWindows(windows)) if windows == answered)
        );

        let wider = Window {
            columns: 41,
            ..window.clone()
        };
        let past_grid = Window {
            source_rows: 9,
            ..window.clone()
        };
        for body in [
            ReplyBody::Done,
            ReplyBody::PanePreviewWindows(answered[..1].to_vec()),
            ReplyBody::PanePreviewWindows(vec![answered[1].clone(), answered[0].clone()]),
            ReplyBody::PanePreviewWindows(vec![
                live(1, Capture::Screen(wider)),
                answered[1].clone(),
            ]),
            ReplyBody::PanePreviewWindows(vec![
                live(1, Capture::Screen(past_grid)),
                answered[1].clone(),
            ]),
            ReplyBody::PanePreviewWindows(vec![live(1, Capture::Unchanged), answered[1].clone()]),
        ] {
            let (received, result) = reply(body);
            assert_eq!(received, Err(LinkError::Violation));
            assert!(matches!(
                result,
                Err(RequestError::Link(LinkError::Violation))
            ));
        }

        // Preview windows never answer another operation.
        let (received, _) = reply_to(
            Operation::Sessions { fence: false },
            ReplyBody::PanePreviewWindows(answered.clone()),
        );
        assert_eq!(received, Err(LinkError::Violation));

        // A callback that closes the link can't hide the violation from other requests or from
        // health observers.
        let health = Arc::new(Mutex::new(Vec::new()));
        let link = CoreLink::new(
            Arc::new({
                let health = Arc::clone(&health);
                move |event: LinkEvent| {
                    if let LinkEvent::Health(state) = event {
                        health.lock().unwrap().push(state);
                    }
                }
            }),
            Arc::new(|| {}),
            now,
        );
        link.select_work(crate::protocol::version::WORK);
        let other = link.request(Operation::Sessions { fence: false }).unwrap();
        let id = link
            .request_then(Operation::Sessions { fence: false }, {
                let link = link.clone();
                move |_| link.close()
            })
            .unwrap();
        let wire = encode_core(&CoreMessage::Reply(Box::new(Reply {
            id,
            result: Ok(ReplyBody::PanePreviewWindows(answered.clone())),
        })))
        .unwrap();
        let received = wire
            .frames
            .iter()
            .try_for_each(|bytes| link.receive(RawFrame::parse(bytes).unwrap(), now));
        assert_eq!(received, Err(LinkError::Violation));
        assert_eq!(link.health(), Health::Closed(LinkError::Violation));
        assert_eq!(
            *health.lock().unwrap(),
            [Health::Closed(LinkError::Violation)]
        );
        assert!(matches!(
            other.try_take(),
            Some(Err(RequestError::Link(LinkError::Violation)))
        ));

        let older = CoreLink::new(Arc::new(|_: LinkEvent| {}), Arc::new(|| {}), now);
        older.select_work(crate::protocol::version::ProtocolVersion { major: 3, minor: 2 });
        assert!(matches!(
            older.read_pane_preview_windows(targets.clone()),
            Err(LinkError::Unsupported)
        ));
    }

    /// An ended session's cause answers a request sent at work 3.4 or later, and breaks the
    /// protocol on an older connection, which never carries it.
    #[test]
    fn an_ended_cause_answers_only_a_work_3_4_preview_request() {
        use crate::pane::SessionEnd;
        use crate::protocol::preview::{Anchor, PaneWindow, Target, WindowState};
        use crate::protocol::version::ProtocolVersion;

        let now = Instant::now();
        let target = Target {
            pane: [1; 32],
            anchor: Anchor::TopLeft,
            columns: 40,
            rows: 10,
            known: None,
        };
        let ended = PaneWindow {
            pane: [1; 32],
            state: WindowState::EndedWithCause {
                session: Some([9; 32]),
                cause: Some(SessionEnd::Exited { code: 1 }),
            },
        };
        let reply_at = |minor| {
            let link = CoreLink::new(Arc::new(|_: LinkEvent| {}), Arc::new(|| {}), now);
            link.select_work(ProtocolVersion { major: 3, minor });
            let pending = link.read_pane_preview_windows(vec![target]).unwrap();
            let wire = encode_core(&CoreMessage::Reply(Box::new(Reply {
                id: pending.id(),
                result: Ok(ReplyBody::PanePreviewWindows(vec![ended.clone()])),
            })))
            .unwrap();
            wire.frames
                .iter()
                .try_for_each(|bytes| link.receive(RawFrame::parse(bytes).unwrap(), now))
        };
        assert_eq!(reply_at(4), Ok(()));
        assert_eq!(reply_at(3), Err(LinkError::Violation));
    }

    /// A Work 3.3 build's reply for an ended session, frozen as it went on the wire, still
    /// answers a request on a connection that selected Work 3.3.
    #[test]
    fn a_work_3_3_reply_with_an_ended_session_answers_at_work_3_3() {
        use crate::protocol::preview::{Anchor, PaneWindow, Target, WindowState};
        use crate::protocol::version::ProtocolVersion;

        let now = Instant::now();
        let link = CoreLink::new(Arc::new(|_: LinkEvent| {}), Arc::new(|| {}), now);
        link.select_work(ProtocolVersion { major: 3, minor: 3 });
        let pending = link
            .read_pane_preview_windows(vec![Target {
                pane: [2; 32],
                anchor: Anchor::TopLeft,
                columns: 40,
                rows: 10,
                known: None,
            }])
            .unwrap();
        // The protocol crate's `work_3_3_ended_reply`, with this request's id: one window for
        // Pane `[2; 32]`, whose session `[7; 32]` ended.
        let id = u8::try_from(pending.id().0).unwrap();
        assert!(id < 0x80, "the id is one varint byte");
        let mut bytes = vec![0, 0, 0, 71, 0x42, id, 0, 11, 1];
        bytes.extend_from_slice(&[2; 32]);
        bytes.extend_from_slice(&[3, 1]);
        bytes.extend_from_slice(&[7; 32]);

        link.receive(RawFrame::parse(&bytes).unwrap(), now).unwrap();

        assert!(matches!(
            pending.try_take(),
            Some(Ok(ReplyBody::PanePreviewWindows(windows)))
                if windows == [PaneWindow {
                    pane: [2; 32],
                    state: WindowState::Ended { session: Some([7; 32]) },
                }]
        ));
    }

    /// A reply its caller let go is dropped when it arrives, and the handle still tells when
    /// the request settled.
    #[test]
    fn a_discarded_reply_is_dropped_when_it_arrives() {
        let now = Instant::now();
        let link = CoreLink::new(Arc::new(|_: LinkEvent| {}), Arc::new(|| {}), now);
        link.select_work(crate::protocol::version::WORK);
        let answer = |id| {
            let wire = encode_core(&CoreMessage::Reply(Box::new(Reply {
                id,
                result: Ok(ReplyBody::Sessions(vec![[1; 32]])),
            })))
            .unwrap();
            for bytes in &wire.frames {
                link.receive(RawFrame::parse(bytes).unwrap(), now).unwrap();
            }
        };
        let held =
            |discarded: &DiscardedReply| discarded.slot.value.lock().unwrap().reply.is_some();

        let pending = link.request(Operation::Sessions { fence: false }).unwrap();
        let id = pending.id();
        let discarded = pending.discard();
        assert!(!discarded.settled());
        assert!(!discarded.wait_for(std::time::Duration::ZERO));
        answer(id);
        assert!(discarded.wait_for(std::time::Duration::ZERO));
        assert!(!held(&discarded), "the late reply is dropped on arrival");

        // A reply that already arrived goes when its caller lets it go.
        let pending = link.request(Operation::Sessions { fence: false }).unwrap();
        answer(pending.id());
        let discarded = pending.discard();
        assert!(discarded.settled());
        assert!(!held(&discarded));

        // The link ending settles a request it never answered.
        let discarded = link
            .request(Operation::Sessions { fence: false })
            .unwrap()
            .discard();
        link.close();
        assert!(discarded.settled());
        assert!(!held(&discarded));

        // So does dropping the last handle to the link, with nothing left to answer it.
        let link = CoreLink::new(Arc::new(|_: LinkEvent| {}), Arc::new(|| {}), now);
        link.select_work(crate::protocol::version::WORK);
        let discarded = link
            .request(Operation::Sessions { fence: false })
            .unwrap()
            .discard();
        let waiter = std::thread::spawn({
            let slot = Arc::clone(&discarded.slot);
            move || DiscardedReply { slot }.wait_for(std::time::Duration::from_secs(10))
        });
        drop(link);
        assert!(waiter.join().unwrap(), "a waiter is woken");
        assert!(discarded.settled());
        assert!(!held(&discarded));
    }

    #[test]
    fn transfer_progress_reaches_only_the_follower_of_its_transfer_until_it_unfollows() {
        use crate::transfer::{EntryProgress, Phase, Progress, TransferId};

        let now = Instant::now();
        let link = CoreLink::new(Arc::new(|_: LinkEvent| {}), Arc::new(|| {}), now);
        link.select_work(crate::protocol::version::WORK);
        let push = |transfer: u8, confirmed: u64| {
            let progress = encode_core(&CoreMessage::TransferProgress(Box::new(Progress {
                transfer: TransferId([transfer; 16]),
                entries: vec![EntryProgress {
                    entry: 0,
                    confirmed,
                    phase: Phase::Receiving,
                }],
            })))
            .unwrap();
            for bytes in &progress.frames {
                link.receive(RawFrame::parse(bytes).unwrap(), now).unwrap();
            }
        };
        let seen = Arc::new(Mutex::new(Vec::new()));
        for transfer in [1, 2] {
            let seen = Arc::clone(&seen);
            link.follow_transfer(TransferId([transfer; 16]), move |progress| {
                seen.lock()
                    .unwrap()
                    .push((transfer, progress.entries[0].confirmed));
            });
        }
        push(1, 10);
        push(2, 20);
        // Progress of a transfer nobody follows is dropped.
        push(3, 30);
        link.unfollow_transfer(TransferId([1; 16]));
        push(1, 11);
        push(2, 21);
        assert_eq!(*seen.lock().unwrap(), [(1, 10), (2, 20), (2, 21)]);

        // A connection without Transfers never carries their progress.
        let older = CoreLink::new(Arc::new(|_: LinkEvent| {}), Arc::new(|| {}), now);
        older.select_work(crate::protocol::version::ProtocolVersion { major: 3, minor: 1 });
        let progress = encode_core(&CoreMessage::TransferProgress(Box::new(Progress {
            transfer: TransferId([1; 16]),
            entries: Vec::new(),
        })))
        .unwrap();
        assert_eq!(
            older.receive(RawFrame::parse(&progress.frames[0]).unwrap(), now),
            Err(LinkError::Violation)
        );
    }
    #[test]
    fn a_restarting_refusal_keeps_the_original_input_and_never_replays_it() {
        let now = Instant::now();
        let link = CoreLink::new(Arc::new(|_: LinkEvent| {}), Arc::new(|| {}), now);
        let seen = Arc::new(Mutex::new(false));
        let received = seen.clone();
        let channel = link
            .open_channel(Arc::new(move |event: ChannelEvent| {
                if matches!(event, ChannelEvent::Pane(PaneEvent::InputRestarting { .. })) {
                    *received.lock().unwrap() = true;
                }
            }))
            .unwrap();
        let _claim = channel
            .claim(
                crate::attachments::Attachment {
                    workspace: [1; 32],
                    generation: 1,
                },
                [2; 32],
                AttachmentClaim::Select { explicit: true },
                PaneSize {
                    columns: 80,
                    rows: 24,
                    cell_width: 8,
                    cell_height: 16,
                },
                None,
            )
            .unwrap();
        let serial = channel
            .input(
                1,
                vec![InputEvent::Paste {
                    text: "keep these bytes".into(),
                    last: true,
                }],
            )
            .unwrap();
        while link.next_frame().is_some() {}
        let wire = encode_core(&CoreMessage::Pane(PaneMessage {
            channel: channel.channel().unwrap(),
            event: PaneEvent::InputRestarting {
                channel: channel.channel().unwrap(),
                serial,
            },
        }))
        .unwrap();
        for frame in &wire.frames {
            link.receive(RawFrame::parse(frame).unwrap(), now).unwrap();
        }
        assert!(*seen.lock().unwrap());
        let retained = link
            .take_unaccepted_input(channel.channel().unwrap(), serial)
            .expect("the refused input");
        assert!(
            matches!(&retained[..], [InputEvent::Paste { text, last: true }] if text == "keep these bytes")
        );
        assert!(
            link.next_frame().is_none(),
            "a new shell never receives these bytes automatically"
        );
    }
    #[test]
    fn a_lost_refusal_keeps_input_unconfirmed_after_the_channel_drops() {
        for ended in [false, true] {
            let now = Instant::now();
            let link = CoreLink::new(Arc::new(|_: LinkEvent| {}), Arc::new(|| {}), now);
            let channel = link.open_channel(Arc::new(|_: ChannelEvent| {})).unwrap();
            let _claim = channel
                .claim(
                    crate::attachments::Attachment {
                        workspace: [1; 32],
                        generation: 1,
                    },
                    [2; 32],
                    AttachmentClaim::Select { explicit: true },
                    PaneSize {
                        columns: 80,
                        rows: 24,
                        cell_width: 8,
                        cell_height: 16,
                    },
                    None,
                )
                .unwrap();
            let id = channel.channel().unwrap();
            channel
                .input(
                    1,
                    vec![InputEvent::Paste {
                        text: "delivery unknown".into(),
                        last: true,
                    }],
                )
                .unwrap();
            if ended {
                link.dispatch(CoreMessage::Pane(PaneMessage {
                    channel: id,
                    event: PaneEvent::Ended,
                }))
                .unwrap();
            } else {
                link.fail(LinkError::Closed);
            }
            drop(channel);
            let retained = link.take_unconfirmed_input(id);
            assert!(
                matches!(&retained[..], [InputEvent::Paste { text, .. }] if text == "delivery unknown")
            );
        }
    }
    #[test]
    fn a_local_channel_removal_keeps_later_input_after_only_the_first_refusal() {
        for detach in [false, true] {
            for closed in [false, true] {
                let now = Instant::now();
                let link = CoreLink::new(Arc::new(|_: LinkEvent| {}), Arc::new(|| {}), now);
                let channel = link.open_channel(Arc::new(|_: ChannelEvent| {})).unwrap();
                let _claim = channel
                    .claim(
                        crate::attachments::Attachment {
                            workspace: [1; 32],
                            generation: 1,
                        },
                        [2; 32],
                        AttachmentClaim::Select { explicit: true },
                        PaneSize {
                            columns: 80,
                            rows: 24,
                            cell_width: 8,
                            cell_height: 16,
                        },
                        None,
                    )
                    .unwrap();
                let id = channel.channel().unwrap();
                let first = channel
                    .input(
                        1,
                        vec![InputEvent::Paste {
                            text: "first".into(),
                            last: true,
                        }],
                    )
                    .unwrap();
                let second = channel
                    .input(
                        1,
                        vec![InputEvent::Paste {
                            text: "second".into(),
                            last: true,
                        }],
                    )
                    .unwrap();
                link.dispatch(CoreMessage::Pane(PaneMessage {
                    channel: id,
                    event: PaneEvent::InputRestarting {
                        channel: id,
                        serial: first,
                    },
                }))
                .unwrap();
                let refused = link.take_unaccepted_input(id, first).unwrap();
                if detach {
                    channel.detach();
                } else {
                    drop(channel);
                }
                if closed {
                    link.fail(LinkError::Closed);
                } else {
                    link.dispatch(CoreMessage::Pane(PaneMessage {
                        channel: id,
                        event: PaneEvent::InputRestarting {
                            channel: id,
                            serial: second,
                        },
                    }))
                    .unwrap();
                }
                let unknown = link.take_unconfirmed_input(id);
                assert!(
                    matches!(&refused[..], [InputEvent::Paste { text, .. }] if text == "first")
                );
                assert!(
                    matches!(&unknown[..], [InputEvent::Paste { text, .. }] if text == "second")
                );
            }
        }
    }
}
