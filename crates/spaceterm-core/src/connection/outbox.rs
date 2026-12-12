//! A server connection's outgoing messages, in priority order.
//!
//! | Level | Carries |
//! |---|---|
//! | L0 | Ping, Pong, Goodbye |
//! | L1 | small replies, Pane events, frames, semantic updates and inventory, in publication order |
//! | L2 | bulk replies, in frames of at most [`limits::BULK_CHUNK_BYTES`] |
//!
//! The I/O thread writes one frame per [`Outbox::next_frame`] call, so L0 interleaves between the
//! frames of a large L1 or L2 message. Inventory, update facts and each channel's presentation
//! are latest-state slots: publishing again replaces a state that is not yet written but keeps its place in L1.
//! Each channel has one frame of credit, returned by its acknowledgement, and one semantic credit
//! of its own ([`semantics`]).
//!
//! Replies, Pane events and inventory are encoded when they are queued, on the producer's thread,
//! so the producer receives any encoding error. Presentation is encoded by
//! [`Presentation::encode`] on the I/O thread, outside the `PaneService` lock and this outbox's
//! lock, and so are semantic updates, one message per L1 turn.
use super::Wake;
use super::carrier::Priority;
use crate::protocol::frame::{EncodeError, encode_core};
use crate::protocol::screen::ScreenUpdate;
use crate::protocol::version::ProtocolVersion;
use crate::protocol::{
    AccessibilityMessage, Channel, CoreMessage, Fatal, Frame, InventoryRevision, PaneEvent,
    PaneMessage, Ping, Pong, Refusal, Reply, ReplyBody, RequestId, limits,
};
use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

mod semantics;
pub use semantics::{SemanticEncoding, SemanticTicket, Semantics};
mod preview;
#[cfg(test)]
pub(crate) use preview::WHILE_ENCODING;
pub use preview::{MAX_PREVIEW_REPLY_BYTES, MAX_PREVIEWS_IN_FLIGHT, PreviewReply, Recheck};

/// A Pane's screen state captured under the `PaneService` lock and encoded later outside it.
/// It owns its snapshot, for example through an `Arc`, and never borrows service state.
pub trait Presentation: Send {
    /// Encodes this state against `ticket.base`, or as a keyframe when `base` is `None`.
    /// `None` means the state equals the base: no frame is written, credit stays available, and
    /// the encoder must not advance its baseline.
    fn encode(self: Box<Self>, ticket: FrameTicket) -> Option<Presented>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameTicket {
    pub channel: Channel,
    pub frame: u64,
    /// The last acknowledged frame, which the client still holds. `None` requires a keyframe.
    pub base: Option<u64>,
}

#[derive(Clone, Debug)]
pub struct Presented {
    /// The highest input serial written to the PTY before the state was captured.
    pub input: u32,
    pub update: ScreenUpdate,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum OutboxError {
    /// A queue passed its bound. The outbox already queued `Goodbye(Stalled)` and closed itself.
    #[error("the connection stalled")]
    Stalled,
    /// The connection has too many channels open.
    #[error("the connection reached capacity")]
    Capacity,
    /// The peer broke an ordering rule, such as acknowledging a frame it was not sent.
    #[error("the peer broke the protocol")]
    Violation,
    /// The connection is closing. Nothing more is queued except what already was.
    #[error("the connection is closing")]
    Closed,
    /// This server could not encode its own message. Nothing was queued, and a reply id stays
    /// owed, so the producer can answer with a refusal instead.
    #[error("the message could not be encoded")]
    Encode(EncodeError),
    /// The server misused the outbox, such as replying to an id it does not owe.
    #[error("SpaceTerm Core misused the connection")]
    Misuse,
}

impl From<OutboxError> for Fatal {
    fn from(error: OutboxError) -> Self {
        match error {
            OutboxError::Stalled => Self::Stalled,
            OutboxError::Capacity => Self::Capacity,
            OutboxError::Violation => Self::ProtocolViolation,
            OutboxError::Closed => Self::Stopping,
            OutboxError::Encode(_) | OutboxError::Misuse => Self::Internal,
        }
    }
}

/// Clones share one connection's queues. Every method is safe to call from any thread.
#[derive(Clone)]
pub struct Outbox {
    shared: Arc<Shared>,
}

struct Shared {
    state: Mutex<State>,
    wake: Arc<dyn Wake>,
    /// The work version this connection's admission selected.
    work: ProtocolVersion,
    /// Set by [`Outbox::request_publication`] until the I/O thread takes it.
    publication: AtomicBool,
}

type Frames = Vec<Vec<u8>>;

#[derive(Default)]
struct State {
    l0: VecDeque<Vec<u8>>,
    l0_bytes: usize,
    l1: VecDeque<Entry>,
    /// Bytes of the queued `Entry::Message`s.
    l1_bytes: usize,
    l1_rest: VecDeque<Vec<u8>>,
    /// The reply whose last frame is the last of `l1_rest`.
    l1_rest_reply: Option<RequestId>,
    l2: VecDeque<(RequestId, Frames)>,
    /// Bytes of the queued bulk replies other than previews, which have room of their own.
    l2_bytes: usize,
    l2_rest: VecDeque<Vec<u8>>,
    l2_rest_reply: Option<RequestId>,
    previews: BTreeMap<RequestId, preview::Preview>,
    /// The in-progress L2 message is a preview that has started to leave: the carrier accepted its
    /// first frame, or a writer without a carrier took it.
    writing_preview: bool,
    /// The carrier can still send preview bytes. QUIC does not expose acknowledgements for bytes
    /// on an open stream, so its first offered preview keeps this set until the connection ends.
    buffered_preview: bool,
    /// The preview whose first frame the carrier has not accepted yet. It can still be replaced.
    unaccepted: Option<preview::Unaccepted>,
    /// The writer's held frame belongs to a preview that was settled or dropped before the
    /// carrier accepted it, so its next bulk offer drops it unwritten.
    drop_held: bool,
    /// A partially sent preview cannot be replaced by a refusal on the same stream.
    aborted: bool,
    /// The peer's access was revoked: it receives nothing more but L0 frames and the goodbye,
    /// not even a frame the writer took before. Set even when another close came first.
    revoked: bool,
    /// The last frame of `l0` is a goodbye the writer has not taken yet. Nothing joins `l0` once
    /// the connection is closing, so the goodbye stays last until it is taken.
    goodbye: bool,
    inventory: Option<Frames>,
    inventory_queued: bool,
    update_facts: Option<Frames>,
    update_facts_queued: bool,
    channels: BTreeMap<Channel, Slot>,
    /// Channels closed since the connection last asked, for its serial bookkeeping.
    closed: Vec<Channel>,
    /// Requests the peer began, until their reply's last frame is taken for writing, so
    /// [`limits::MAX_REQUESTS_IN_FLIGHT`] also bounds replies queued but not yet written. `true`
    /// once the reply is queued.
    requests: BTreeMap<RequestId, bool>,
    closing: bool,
}

enum Entry {
    /// A whole message, and the request its last frame answers.
    Message(Frames, Option<RequestId>),
    Inventory,
    UpdateFacts,
    Frame(Channel),
    /// The channel's next semantic message, encoded when taken.
    Semantics(Channel),
}

struct Slot {
    pending: Option<Box<dyn Presentation>>,
    queued: bool,
    visible: bool,
    next: u64,
    /// The frame awaiting acknowledgement, and when its first wire frame was written.
    in_flight: Option<(u64, Option<Instant>)>,
    acknowledged: Option<u64>,
    keyframe: bool,
    /// Set by [`Outbox::end`]: written after the final frame, then the slot is removed.
    end: Option<Frames>,
    semantics: semantics::Slot,
}

enum Taken {
    Frame(Vec<u8>, Priority),
    Present(FrameTicket, Box<dyn Presentation>, Option<Frames>),
    Semantics(semantics::Work),
    /// A queued preview reply to check again before its first frame is written.
    Recheck(RequestId, Frames, Recheck),
    Skip,
}

impl Outbox {
    /// The outbox of a connection whose admission selected the work version `work`. It sends
    /// each message as that version has it.
    pub fn new(wake: Arc<dyn Wake>, work: ProtocolVersion) -> Self {
        Self {
            shared: Arc::new(Shared {
                state: Mutex::new(State::default()),
                wake,
                work,
                publication: AtomicBool::new(false),
            }),
        }
    }

    pub fn work(&self) -> ProtocolVersion {
        self.shared.work
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.shared.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether some thread holds the outbox lock, for a test carrier to see that it runs under it.
    #[cfg(test)]
    pub(crate) fn locked(&self) -> bool {
        matches!(
            self.shared.state.try_lock(),
            Err(std::sync::TryLockError::WouldBlock)
        )
    }

    fn with<T>(
        &self,
        change: impl FnOnce(&mut State) -> Result<T, OutboxError>,
    ) -> Result<T, OutboxError> {
        let result = change(&mut self.lock());
        if matches!(result, Ok(_) | Err(OutboxError::Stalled)) {
            self.shared.wake.wake();
        }
        result
    }

    /// Registers a request id from the peer. An id is in flight until its reply's last frame is
    /// taken for writing. A duplicate in-flight id, or more than
    /// [`limits::MAX_REQUESTS_IN_FLIGHT`], is a violation.
    pub fn begin(&self, id: RequestId) -> Result<(), OutboxError> {
        let mut state = self.lock();
        if state.requests.len() >= limits::MAX_REQUESTS_IN_FLIGHT
            || state.requests.insert(id, false).is_some()
        {
            return Err(OutboxError::Violation);
        }
        Ok(())
    }

    /// Queues the one reply to `id`, bulk bodies at L2. On `Encode`, nothing is queued and the
    /// reply stays owed; prefer [`Outbox::reply_or_refuse`].
    pub fn reply(
        &self,
        id: RequestId,
        result: Result<ReplyBody, Refusal>,
    ) -> Result<(), OutboxError> {
        self.reply_with_preview(id, result, None)
    }

    fn reply_with_preview(
        &self,
        id: RequestId,
        result: Result<ReplyBody, Refusal>,
        preview: Option<(&Arc<()>, Recheck)>,
    ) -> Result<(), OutboxError> {
        let bulk = matches!(&result, Ok(body) if body.bulk());
        let frames = encode(&CoreMessage::Reply(Box::new(Reply { id, result })))?;
        if preview.is_some() && size(&frames) > MAX_PREVIEW_REPLY_BYTES {
            return Err(OutboxError::Encode(EncodeError::TooLarge));
        }
        self.with(|state| {
            state.open()?;
            if let Some((token, _)) = &preview
                && !state.preview_current(id, token)
            {
                // End All Sessions already settled this read. The request id may have been reused.
                return Ok(());
            }
            if state.requests.get(&id) != Some(&false) {
                return Err(OutboxError::Misuse);
            }
            if bulk {
                match preview {
                    // A preview waits in room of its own, which its bounds limit.
                    Some((_, recheck)) => state.queue_preview(id, recheck),
                    None => {
                        let bytes = size(&frames);
                        if state.l2.len() >= limits::MAX_L2_MESSAGES
                            || state.l2_bytes + bytes > limits::MAX_L2_BYTES
                        {
                            return Err(state.overflow());
                        }
                        state.l2_bytes += bytes;
                    }
                }
                state.l2.push_back((id, frames));
            } else {
                state.push_l1(Entry::Message(frames, Some(id)))?;
                if preview.is_some() {
                    // A preview refusal carries no terminal output to revoke.
                    state.previews.remove(&id);
                }
            }
            // The id stays in flight until the reply's last frame is taken for writing.
            state.requests.insert(id, true);
            Ok(())
        })
    }

    /// Queues `result`, or a refusal if `result` cannot be encoded: `Capacity` for a body over its
    /// bound, otherwise `Failed`. The reply id is never lost.
    pub fn reply_or_refuse(
        &self,
        id: RequestId,
        result: Result<ReplyBody, Refusal>,
    ) -> Result<(), OutboxError> {
        match self.reply(id, result) {
            Err(OutboxError::Encode(error)) => self.reply(
                id,
                Err(match error {
                    EncodeError::TooLarge => Refusal::Capacity,
                    EncodeError::Unencodable => Refusal::Failed,
                }),
            ),
            result => result,
        }
    }

    /// Queues a Pane event that leaves the channel open. Use [`Outbox::end`] for `Ended`,
    /// `SessionEnded`, `Failed` and `DirectoryUnavailable`.
    pub fn pane(&self, channel: Channel, event: PaneEvent) -> Result<(), OutboxError> {
        let frames = encode(&CoreMessage::Pane(PaneMessage { channel, event }))?;
        self.with(|state| state.push_l1(Entry::Message(frames, None)))
    }

    /// Replaces any inventory revision not yet written. A reply queued after this call is
    /// written after the revision, so a deferred outcome never precedes the revision holding it.
    pub fn inventory(&self, revision: InventoryRevision) -> Result<(), OutboxError> {
        let frames = encode(&CoreMessage::Inventory(Box::new(revision)))?;
        self.with(|state| {
            state.open()?;
            if !state.inventory_queued {
                state.push_l1(Entry::Inventory)?;
                state.inventory_queued = true;
            }
            state.inventory = Some(frames);
            Ok(())
        })
    }

    /// Replaces any update facts not yet written with `detailed`, keeping their place in L1.
    pub fn detailed_update_facts(
        &self,
        detailed: crate::update::facts::DetailedUpdateFacts,
    ) -> Result<(), OutboxError> {
        let frames = encode(&CoreMessage::DetailedUpdateFacts(Box::new(detailed)))?;
        self.with(|state| {
            state.open()?;
            if !state.update_facts_queued {
                state.push_l1(Entry::UpdateFacts)?;
                state.update_facts_queued = true;
            }
            state.update_facts = Some(frames);
            Ok(())
        })
    }

    /// Queues a Transfer's progress (ADR 0070). A connection whose work version has no
    /// Transfers is sent nothing. Progress only feeds a display, so it is dropped rather than
    /// queued while half of L1 is taken: it never stalls a connection, and replies carry
    /// every error.
    pub fn transfer_progress(
        &self,
        progress: spaceterm_protocol::transfer::Progress,
    ) -> Result<(), OutboxError> {
        if !crate::protocol::version::transfers(self.shared.work) {
            return Ok(());
        }
        let frames = encode(&CoreMessage::TransferProgress(Box::new(progress)))?;
        self.with(|state| {
            state.open()?;
            if state.l1.len() >= limits::MAX_L1_MESSAGES / 2
                || state.l1_bytes + size(&frames) > limits::MAX_L1_BYTES / 2
            {
                return Ok(());
            }
            state.push_l1(Entry::Message(frames, None))
        })
    }

    /// The handle that wakes this connection's I/O thread.
    pub(crate) fn waker(&self) -> Arc<dyn Wake> {
        Arc::clone(&self.shared.wake)
    }

    pub fn ping(&self, nonce: u64) -> Result<(), OutboxError> {
        self.with(|state| state.push_l0(&CoreMessage::Ping(Ping { nonce })))
    }

    pub fn pong(&self, nonce: u64) -> Result<(), OutboxError> {
        self.with(|state| state.push_l0(&CoreMessage::Pong(Pong { nonce })))
    }

    /// Queues the final message. Afterwards only L0 frames already queued and this one are
    /// written, and producers receive `Closed`. A frame the writer already took still goes out,
    /// except after `Revoked`.
    ///
    /// A connection gets one goodbye. `Revoked` still takes effect when another close came first:
    /// it replaces that goodbye while the writer has not taken it, and otherwise returns `Closed`
    /// with only the frames already queued at L0 left to write.
    pub fn goodbye(&self, fatal: Fatal) -> Result<(), OutboxError> {
        let frames = encode(&CoreMessage::Goodbye(fatal))?;
        self.with(|state| {
            let revoked = fatal == Fatal::Revoked;
            if state.closing && revoked {
                state.revoked = true;
                if !state.goodbye || state.aborted || frames.len() != 1 {
                    return Err(OutboxError::Closed);
                }
                state.l0.pop_back();
            } else {
                state.open()?;
            }
            state.l0.extend(frames);
            state.goodbye = true;
            state.closing = true;
            state.revoked = revoked;
            Ok(())
        })
    }

    /// Asks the connection's I/O thread to call
    /// [`super::service::PaneService::publish`] before it next writes, for example because a
    /// Terminal Session bound to one of its channels has something new. It takes no lock, so any
    /// thread may call it, also under the `PaneService` lock.
    pub fn request_publication(&self) {
        self.shared.publication.store(true, Ordering::Release);
        self.shared.wake.wake();
    }

    /// Whether publication was requested since the last call. Only the connection's I/O thread
    /// calls this, before it publishes, so a request made while it publishes is never lost.
    pub fn take_publication(&self) -> bool {
        self.shared.publication.swap(false, Ordering::AcqRel)
    }

    /// Whether a request this connection began still waits for its reply, for example from the
    /// sync worker.
    pub fn owes_replies(&self) -> bool {
        !self.lock().requests.is_empty()
    }

    /// Whether `goodbye` was queued, a queue passed its bound, or the connection ended. The
    /// connection stops dispatching once it is.
    pub fn is_closing(&self) -> bool {
        self.lock().closing
    }

    /// Records that the connection's I/O thread exited. Producers receive `Closed` from now on,
    /// and sync jobs of this connection skip their work.
    pub fn disconnected(&self) {
        self.lock().closing = true;
    }

    /// Starts presenting `channel`, visible and owing a keyframe.
    pub fn open(&self, channel: Channel) -> Result<(), OutboxError> {
        self.with(|state| {
            if state.channels.len() >= limits::MAX_CHANNELS {
                return Err(OutboxError::Capacity);
            }
            if state.channels.contains_key(&channel) {
                return Err(OutboxError::Misuse);
            }
            state.channels.insert(
                channel,
                Slot {
                    pending: None,
                    queued: false,
                    visible: true,
                    next: 1,
                    in_flight: None,
                    acknowledged: None,
                    keyframe: true,
                    end: None,
                    semantics: semantics::Slot::default(),
                },
            );
            Ok(())
        })
    }

    /// Forgets `channel` at once, dropping its pending state, for a client `Release` or `Close`.
    /// Also call it when a claim ends without binding the channel, so the connection forgets it.
    pub fn close(&self, channel: Channel) {
        let mut state = self.lock();
        state.channels.remove(&channel);
        state.closed.push(channel);
    }

    /// Ends `channel` from the server side with a last event (`PaneEvent::last`).
    /// A pending final state is written first, after the in-flight frame's acknowledgement if one
    /// is in flight; then `event`; then the channel is forgotten. Later presentations are ignored.
    pub fn end(&self, channel: Channel, event: PaneEvent) -> Result<(), OutboxError> {
        let frames = encode(&CoreMessage::Pane(PaneMessage { channel, event }))?;
        self.with(|state| {
            state.open()?;
            let Some(slot) = state.channels.get_mut(&channel) else {
                state.closed.push(channel);
                return state.push_l1(Entry::Message(frames, None));
            };
            if slot.end.is_some() {
                return Ok(());
            }
            // The last event waits for frame credit only, never for a semantic acknowledgement.
            slot.semantics.end();
            if slot.pending.is_none() && slot.in_flight.is_none() {
                state.channels.remove(&channel);
                state.closed.push(channel);
                return state.push_l1(Entry::Message(frames, None));
            }
            slot.end = Some(frames);
            Ok(())
        })
    }

    /// Drains the channels closed since the last call.
    pub fn take_closed(&self) -> Vec<Channel> {
        std::mem::take(&mut self.lock().closed)
    }

    /// A hidden channel drops its pending state and receives no frames or semantic updates.
    /// Revealing keeps the acknowledged baseline; the publisher presents the current state again.
    /// A semantic revision whose messages started stays suspended while hidden, keeping its model
    /// and credit, and continues through its tail when shown.
    pub fn view(&self, channel: Channel, visible: bool) {
        let mut state = self.lock();
        let mut ended = None;
        if let Some(slot) = state.channels.get_mut(&channel) {
            slot.visible = visible;
            if !visible {
                slot.pending = None;
                if slot.in_flight.is_none() {
                    ended = slot.end.take();
                }
            }
        }
        let before = (state.l1.len(), state.closing);
        if let Some(frames) = ended {
            state.channels.remove(&channel);
            state.closed.push(channel);
            // A full L1 closes the outbox with `Goodbye(Stalled)`, so the event is not lost
            // silently: the whole connection ends.
            let _ = state.push_l1(Entry::Message(frames, None));
        } else if visible {
            // A full L1 closes the outbox with `Goodbye(Stalled)`.
            let _ = state.queue_semantics(channel);
        }
        if (state.l1.len(), state.closing) != before {
            drop(state);
            self.shared.wake.wake();
        }
    }

    /// Replaces the channel's pending state. Ignored for a hidden, ending or closed channel.
    pub fn present(
        &self,
        channel: Channel,
        presentation: Box<dyn Presentation>,
    ) -> Result<(), OutboxError> {
        self.with(|state| {
            state.open()?;
            let Some(slot) = state.channels.get_mut(&channel) else {
                return Ok(());
            };
            if !slot.visible || slot.end.is_some() {
                return Ok(());
            }
            slot.pending = Some(presentation);
            if !slot.queued && slot.in_flight.is_none() {
                slot.queued = true;
                state.push_l1(Entry::Frame(channel))?;
            }
            Ok(())
        })
    }

    /// The next frame on `channel` is a keyframe, for example after a geometry change.
    pub fn require_keyframe(&self, channel: Channel) {
        if let Some(slot) = self.lock().channels.get_mut(&channel) {
            slot.keyframe = true;
        }
    }

    /// Returns the channel's credit. Acknowledging a frame that is not in flight is a violation;
    /// an acknowledgement for a channel the server already forgot is ignored.
    pub fn acknowledge(&self, channel: Channel, frame: u64) -> Result<(), OutboxError> {
        self.with(|state| {
            let Some(slot) = state.channels.get_mut(&channel) else {
                return Ok(());
            };
            if slot.in_flight.map(|(sent, _)| sent) != Some(frame) {
                return Err(OutboxError::Violation);
            }
            slot.in_flight = None;
            slot.acknowledged = Some(frame);
            if slot.pending.is_some() {
                if !slot.queued {
                    slot.queued = true;
                    state.push_l1(Entry::Frame(channel))?;
                }
            } else if let Some(frames) = slot.end.take() {
                state.channels.remove(&channel);
                state.closed.push(channel);
                state.push_l1(Entry::Message(frames, None))?;
            }
            Ok(())
        })
    }

    /// Starts semantic demand generation `generation` on `channel`: forgets the acknowledged
    /// base, abandons an unfinished revision without waiting for its credit, and sends the next
    /// model as a complete document. A generation not above the channel's last start is a
    /// violation. Ignored for a channel the outbox does not hold.
    pub fn start_semantics(&self, channel: Channel, generation: u64) -> Result<(), OutboxError> {
        self.with(|state| state.start_semantics(channel, generation))
    }

    /// Ends semantic demand on `channel`: drops its store and abandons an unfinished revision
    /// without waiting for its credit.
    pub fn end_semantics(&self, channel: Channel) {
        self.lock().end_semantics(channel);
    }

    /// Replaces the channel's semantic model not yet started. Ignored while the channel has no
    /// demand, and for an ending or closed channel. A hidden channel keeps it until shown.
    pub fn semantics(
        &self,
        channel: Channel,
        model: Arc<dyn Semantics>,
    ) -> Result<(), OutboxError> {
        self.with(|state| {
            state.open()?;
            state.offer_semantics(channel, model)
        })
    }

    /// Returns the channel's semantic credit under the acknowledgement rule of ADR 0062. An
    /// acknowledgement for a channel the server already forgot is ignored.
    pub fn acknowledge_semantics(
        &self,
        channel: Channel,
        demand_generation: u64,
        revision: u64,
    ) -> Result<(), OutboxError> {
        self.with(|state| state.acknowledge_semantics(channel, demand_generation, revision))
    }

    /// Records that the I/O thread wrote a frame. Starts the acknowledgement timer of every frame
    /// taken but not yet written.
    pub fn written(&self, now: Instant) {
        for slot in self.lock().channels.values_mut() {
            if let Some((_, since @ None)) = &mut slot.in_flight {
                *since = Some(now);
            }
        }
    }

    /// When the oldest unacknowledged frame was written, for [`super::health::Liveness::check`].
    pub fn unacknowledged_since(&self) -> Option<Instant> {
        self.lock()
            .channels
            .values()
            .filter_map(|slot| slot.in_flight.and_then(|(_, since)| since))
            .min()
    }

    /// The next whole frame to write and its level. Only the connection's I/O thread calls this.
    /// It encodes presentation outside the outbox lock. A frame this server cannot encode ends
    /// its channel with `PaneEvent::Failed`; the connection continues. The caller writes the frame
    /// outside the lock, so a goodbye can come between the two. A connection's I/O thread writes
    /// through its carrier instead, whose offers the lock orders with every goodbye.
    pub fn next_frame(&self) -> Option<(Vec<u8>, Priority)> {
        self.next_frame_within(Priority::L2)
    }

    /// Like [`Self::next_frame`], taking only levels at `lowest` or above, so a refused bulk
    /// frame never holds back a reply or a ping.
    pub fn next_frame_within(&self, lowest: Priority) -> Option<(Vec<u8>, Priority)> {
        self.take_frame(lowest, false)
    }

    pub(crate) fn next_carrier_frame(&self, lowest: Priority) -> Option<(Vec<u8>, Priority)> {
        self.take_frame(lowest, true)
    }

    fn take_frame(&self, lowest: Priority, carrier: bool) -> Option<(Vec<u8>, Priority)> {
        loop {
            let taken = {
                let mut state = self.lock();
                let taken = state.take(lowest);
                state.took(&taken, carrier);
                taken
            };
            let (ticket, presentation, end) = match taken? {
                Taken::Frame(frame, priority) => return Some((frame, priority)),
                Taken::Skip => continue,
                Taken::Recheck(id, frames, mut recheck) => {
                    // A carrier's writer checks right before each offer of the first frame
                    // instead, until the carrier accepts it.
                    let replaced = match carrier {
                        true => None,
                        false => recheck().map(|body| preview::replacement(id, body)),
                    };
                    let mut state = self.lock();
                    let taken =
                        state.resume_preview(id, frames, replaced, carrier.then_some(recheck));
                    state.took(&taken, carrier);
                    match taken {
                        Some(Taken::Frame(frame, priority)) => return Some((frame, priority)),
                        _ => continue,
                    }
                }
                Taken::Semantics(work) => match self.semantics_frame(work) {
                    Some(frame) => return Some((frame, Priority::L1)),
                    None => continue,
                },
                Taken::Present(ticket, presentation, end) => (ticket, presentation, end),
            };
            let encoded = match presentation.encode(ticket) {
                Some(presented) => Some(encode(&CoreMessage::Frame(Box::new(Frame {
                    channel: ticket.channel,
                    frame: ticket.frame,
                    base: ticket.base,
                    input: presented.input,
                    update: presented.update,
                })))),
                None => None,
            };
            let mut state = self.lock();
            let frames = match encoded {
                Some(Ok(frames)) => frames,
                None if end.is_none() => {
                    state.unsent(ticket);
                    continue;
                }
                // The channel is ending: its own last event follows instead of `Failed`.
                None | Some(Err(_)) if end.is_some() => Vec::new(),
                None => Vec::new(),
                Some(Err(_)) => {
                    state.channels.remove(&ticket.channel);
                    state.closed.push(ticket.channel);
                    let failed = encode(&CoreMessage::Pane(PaneMessage {
                        channel: ticket.channel,
                        event: PaneEvent::Failed,
                    }));
                    failed.unwrap_or_default()
                }
            };
            let mut frames = frames.into_iter().chain(end.into_iter().flatten());
            let Some(first) = frames.next() else {
                continue;
            };
            for (index, frame) in frames.enumerate() {
                state.l1_rest.insert(index, frame);
            }
            return Some((first, Priority::L1));
        }
    }
}

impl Outbox {
    /// Encodes one semantic message outside the outbox lock and returns its frame. `None` means
    /// there is nothing to write: the model equalled its base, or its revision was abandoned
    /// while it encoded. A message this server cannot encode ends its channel with
    /// `PaneEvent::Failed`, as a frame does.
    fn semantics_frame(&self, work: semantics::Work) -> Option<Vec<u8>> {
        let semantics::Encoded {
            channel,
            serial,
            update,
            rest,
        } = match work.run() {
            Ok(encoded) => encoded,
            Err((channel, serial)) => {
                self.lock().semantics_unsent(channel, serial);
                return None;
            }
        };
        let message = encode(&CoreMessage::Accessibility(Box::new(
            AccessibilityMessage { channel, update },
        )));
        let mut state = self.lock();
        let frames = match message {
            // Dropped when its revision was abandoned meanwhile, or when the outbox closed.
            Ok(frames) => match state.semantics_taken(channel, serial, rest) {
                Ok(true) => frames,
                Ok(false) | Err(_) => return None,
            },
            Err(_) => {
                state.channels.remove(&channel)?;
                state.closed.push(channel);
                encode(&CoreMessage::Pane(PaneMessage {
                    channel,
                    event: PaneEvent::Failed,
                }))
                .ok()?
            }
        };
        let mut frames = frames.into_iter();
        let first = frames.next()?;
        state.l1_rest.extend(frames);
        Some(first)
    }
}

fn size(frames: &Frames) -> usize {
    frames.iter().map(Vec::len).sum()
}

fn encode(message: &CoreMessage) -> Result<Frames, OutboxError> {
    encode_core(message)
        .map(|wire| wire.frames)
        .map_err(OutboxError::Encode)
}

impl State {
    fn open(&self) -> Result<(), OutboxError> {
        if self.closing {
            Err(OutboxError::Closed)
        } else {
            Ok(())
        }
    }

    /// A queue passed its bound: the outbox queues `Goodbye(Stalled)` past every bound and
    /// closes itself, so no producer's error is lost silently.
    fn overflow(&mut self) -> OutboxError {
        if !self.closing {
            if let Ok(frames) = encode(&CoreMessage::Goodbye(Fatal::Stalled)) {
                self.l0.extend(frames);
                self.goodbye = true;
            }
            self.closing = true;
        }
        OutboxError::Stalled
    }

    fn push_l0(&mut self, message: &CoreMessage) -> Result<(), OutboxError> {
        self.open()?;
        let frames = encode(message)?;
        let bytes: usize = frames.iter().map(Vec::len).sum();
        if self.l0.len() + frames.len() > limits::MAX_L0_FRAMES
            || self.l0_bytes + bytes > limits::MAX_L0_BYTES
        {
            return Err(self.overflow());
        }
        self.l0_bytes += bytes;
        self.l0.extend(frames);
        Ok(())
    }

    fn push_l1(&mut self, entry: Entry) -> Result<(), OutboxError> {
        self.open()?;
        let bytes = match &entry {
            Entry::Message(frames, _) => size(frames),
            Entry::Inventory | Entry::UpdateFacts | Entry::Frame(_) | Entry::Semantics(_) => 0,
        };
        if self.l1.len() >= limits::MAX_L1_MESSAGES || self.l1_bytes + bytes > limits::MAX_L1_BYTES
        {
            return Err(self.overflow());
        }
        self.l1_bytes += bytes;
        self.l1.push_back(entry);
        Ok(())
    }

    /// The reply's last frame was taken for writing, so its id leaves flight.
    fn answered(&mut self, reply: Option<RequestId>) {
        if let Some(id) = reply {
            self.requests.remove(&id);
            self.previews.remove(&id);
        }
    }

    fn take(&mut self, lowest: Priority) -> Option<Taken> {
        if let Some(frame) = self.l0.pop_front() {
            self.l0_bytes = self.l0_bytes.saturating_sub(frame.len());
            self.goodbye &= !self.l0.is_empty();
            return Some(Taken::Frame(frame, Priority::L0));
        }
        if self.closing {
            return None;
        }
        if let Some(frame) = self.l1_rest.pop_front() {
            if self.l1_rest.is_empty() {
                let reply = self.l1_rest_reply.take();
                self.answered(reply);
            }
            return Some(Taken::Frame(frame, Priority::L1));
        }
        if let Some(entry) = self.l1.pop_front() {
            let (frames, reply) = match entry {
                Entry::Message(frames, reply) => {
                    self.l1_bytes = self.l1_bytes.saturating_sub(size(&frames));
                    (frames, reply)
                }
                Entry::Inventory => {
                    self.inventory_queued = false;
                    (self.inventory.take().unwrap_or_default(), None)
                }
                Entry::UpdateFacts => {
                    self.update_facts_queued = false;
                    (self.update_facts.take().unwrap_or_default(), None)
                }
                Entry::Frame(channel) => return Some(self.present(channel)),
                Entry::Semantics(channel) => {
                    return Some(
                        self.take_semantics(channel)
                            .map_or(Taken::Skip, Taken::Semantics),
                    );
                }
            };
            return Some(self.first(frames, reply, Priority::L1));
        }
        if lowest < Priority::L2 {
            return None;
        }
        if let Some(frame) = self.l2_rest.pop_front() {
            if self.l2_rest.is_empty() {
                let reply = self.l2_rest_reply.take();
                self.answered(reply);
            }
            return Some(Taken::Frame(frame, Priority::L2));
        }
        let (id, frames) = self.l2.pop_front()?;
        self.writing_preview = self.previews.contains_key(&id);
        if !self.writing_preview {
            self.l2_bytes = self.l2_bytes.saturating_sub(size(&frames));
        } else if let Some(recheck) = self.take_recheck(id) {
            // Not writing yet: End All Sessions may still settle it while the recheck runs.
            self.writing_preview = false;
            return Some(Taken::Recheck(id, frames, recheck));
        }
        Some(self.first(frames, Some(id), Priority::L2))
    }

    /// Without a carrier, the in-progress preview is written once its last frame is taken.
    fn took(&mut self, taken: &Option<Taken>, carrier: bool) {
        if !carrier
            && matches!(taken, Some(Taken::Frame(_, Priority::L2)))
            && self.l2_rest.is_empty()
        {
            self.writing_preview = false;
        }
    }

    /// Returns the first frame of a message and keeps the rest ahead of its level's queue. A
    /// reply leaves flight with its last frame.
    fn first(&mut self, frames: Frames, reply: Option<RequestId>, priority: Priority) -> Taken {
        let mut frames = frames.into_iter();
        let Some(first) = frames.next() else {
            self.answered(reply);
            return Taken::Skip;
        };
        let rest = match priority {
            Priority::L2 => &mut self.l2_rest,
            _ => &mut self.l1_rest,
        };
        rest.extend(frames);
        if rest.is_empty() {
            self.answered(reply);
        } else if priority == Priority::L2 {
            self.l2_rest_reply = reply;
        } else {
            self.l1_rest_reply = reply;
        }
        Taken::Frame(first, priority)
    }

    fn present(&mut self, channel: Channel) -> Taken {
        let Some(slot) = self.channels.get_mut(&channel) else {
            return Taken::Skip;
        };
        slot.queued = false;
        if !slot.visible || slot.in_flight.is_some() {
            return Taken::Skip;
        }
        let Some(presentation) = slot.pending.take() else {
            return Taken::Skip;
        };
        let ticket = FrameTicket {
            channel,
            frame: slot.next,
            base: if slot.keyframe {
                None
            } else {
                slot.acknowledged
            },
        };
        slot.next += 1;
        slot.keyframe = false;
        slot.in_flight = Some((ticket.frame, None));
        let end = slot.end.take();
        if end.is_some() {
            self.channels.remove(&channel);
            self.closed.push(channel);
        }
        Taken::Present(ticket, presentation, end)
    }

    /// Undoes `present` for a state that equalled its base.
    fn unsent(&mut self, ticket: FrameTicket) {
        if let Some(slot) = self.channels.get_mut(&ticket.channel)
            && slot.in_flight.map(|(sent, _)| sent) == Some(ticket.frame)
        {
            slot.in_flight = None;
            slot.keyframe |= ticket.base.is_none();
            if slot.pending.is_some() && !slot.queued {
                slot.queued = true;
                // A full L1 closes the outbox with `Goodbye(Stalled)`, so the slot is never
                // left queued without an entry on a live connection.
                let _ = self.push_l1(Entry::Frame(ticket.channel));
            }
        }
    }
}

#[cfg(test)]
pub(super) mod tests;
