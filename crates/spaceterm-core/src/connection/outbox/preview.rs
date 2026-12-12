//! A Pane preview stays revocable while the connection can send more of it.

use super::*;
use crate::connection::carrier::{Carrier, CarrierError, Flush, Offer};

/// Preview replies one connection holds at once, from the read until its last frame is taken for
/// writing. A read past it is refused with `Capacity`, which the client can retry.
pub const MAX_PREVIEWS_IN_FLIGHT: usize = 4;
/// The largest preview reply a producer may send. One past it is refused with `Capacity`.
///
/// Preview replies wait in the bulk queue in room of their own, apart from
/// [`limits::MAX_L2_BYTES`], which the in-flight bound and this bound limit. So Scrollback pages
/// never crowd a preview out, and a preview never takes room another bulk reply needs.
pub const MAX_PREVIEW_REPLY_BYTES: usize = 4 * 1024 * 1024;
const _: () = assert!(MAX_PREVIEWS_IN_FLIGHT * MAX_PREVIEW_REPLY_BYTES <= limits::MAX_L2_BYTES / 2);
const _: () = assert!(MAX_PREVIEWS_IN_FLIGHT <= limits::MAX_L2_MESSAGES / 2);

/// Runs on the connection's I/O thread, outside the outbox lock, until nothing of a queued
/// preview reply has left: when its first frame is taken for writing, or with a carrier before
/// each offer of that frame. A body it returns goes out instead of the reply. Its bound is
/// [`MAX_PREVIEW_REPLY_BYTES`], as the reply's.
pub type Recheck = Box<dyn FnMut() -> Option<ReplyBody> + Send>;

/// One preview read in flight.
pub(super) struct Preview {
    token: Arc<()>,
    /// Set while its reply waits in the queue.
    recheck: Option<Recheck>,
}

/// The preview being written whose first frame the carrier has not accepted yet.
pub(super) struct Unaccepted {
    id: RequestId,
    recheck: Recheck,
    /// The first frame of the body that replaced the reply, offered instead of the held frame.
    replaced: Option<Vec<u8>>,
}

/// The encoded body that replaces a preview reply.
pub(super) struct Replacement {
    frames: Frames,
    /// A bulk reply takes the preview's place on L2. Any other reply, such as a refusal, is framed
    /// as a normal reply and goes on L1 like every other one: on L2 its frames could join a normal
    /// reply still open on L1.
    bulk: bool,
}

/// Settles a specific preview read. End All Sessions can retire it before the worker answers.
#[derive(Clone)]
pub struct PreviewReply {
    outbox: Outbox,
    id: RequestId,
    token: Arc<()>,
}

impl PreviewReply {
    pub fn send(self, result: Result<ReplyBody, Refusal>) {
        self.send_rechecked(result, || None);
    }

    /// Sends `result`, and runs `recheck` before its first frame is written, so a reply that
    /// waited in the queue can still be replaced by the body `recheck` returns. See [`Recheck`].
    pub fn send_rechecked(
        self,
        result: Result<ReplyBody, Refusal>,
        recheck: impl FnMut() -> Option<ReplyBody> + Send + 'static,
    ) {
        let sent =
            self.outbox
                .reply_with_preview(self.id, result, Some((&self.token, Box::new(recheck))));
        let refusal = match sent {
            Err(OutboxError::Encode(EncodeError::TooLarge) | OutboxError::Capacity) => {
                Some(Refusal::Capacity)
            }
            Err(OutboxError::Encode(EncodeError::Unencodable)) => Some(Refusal::Failed),
            _ => None,
        };
        if let Some(refusal) = refusal {
            let _ = self.outbox.reply_with_preview(
                self.id,
                Err(refusal),
                Some((&self.token, Box::new(|| None))),
            );
        }
    }
}

impl State {
    /// Whether `token` still names preview read `id`. End All Sessions settles a read early, and
    /// its request id may be reused after.
    pub(super) fn preview_current(&self, id: RequestId, token: &Arc<()>) -> bool {
        self.previews
            .get(&id)
            .is_some_and(|preview| Arc::ptr_eq(&preview.token, token))
    }

    /// Keeps `recheck` with the queued preview `id`.
    pub(super) fn queue_preview(&mut self, id: RequestId, recheck: Recheck) {
        if let Some(preview) = self.previews.get_mut(&id) {
            preview.recheck = Some(recheck);
        }
    }

    /// Takes the recheck of the preview `id` that was just taken from the queue.
    pub(super) fn take_recheck(&mut self, id: RequestId) -> Option<Recheck> {
        self.previews.get_mut(&id)?.recheck.take()
    }

    /// Starts writing preview `id`, or the body that replaced it, unless End All Sessions
    /// already answered it while the recheck ran. A carrier's I/O thread passes `recheck` on, to
    /// run before each offer of the first frame.
    pub(super) fn resume_preview(
        &mut self,
        id: RequestId,
        frames: Frames,
        replaced: Option<Replacement>,
        recheck: Option<Recheck>,
    ) -> Option<Taken> {
        if self.closing || !self.previews.contains_key(&id) {
            return None;
        }
        let frames = match replaced {
            Some(Replacement {
                frames,
                bulk: false,
            }) => {
                self.answer_on_l1(id, frames);
                return Some(Taken::Skip);
            }
            Some(replaced) => replaced.frames,
            None => frames,
        };
        self.writing_preview = true;
        let taken = self.first(frames, Some(id), Priority::L2);
        if let (Taken::Frame(..), Some(recheck)) = (&taken, recheck) {
            self.unaccepted = Some(Unaccepted {
                id,
                recheck,
                replaced: None,
            });
        }
        Some(taken)
    }

    /// Writes `replaced` in place of the preview being written, whose first frame is still held.
    /// Returns the first frame to offer instead, or `None` when nothing of it goes on L2, so the
    /// held frame is dropped.
    fn replace_preview(&mut self, id: RequestId, replaced: Replacement) -> Option<Vec<u8>> {
        let reply = self.l2_rest_reply.take();
        if !replaced.bulk {
            self.l2_rest.clear();
            self.writing_preview = false;
            self.answer_on_l1(id, replaced.frames);
            return None;
        }
        let mut frames = replaced.frames.into_iter();
        let first = frames.next();
        self.l2_rest = frames.collect();
        if self.l2_rest.is_empty() {
            self.answered(reply);
        } else {
            self.l2_rest_reply = reply;
        }
        first
    }

    /// Answers preview `id` with `frames` of a normal reply, which go on L1.
    fn answer_on_l1(&mut self, id: RequestId, frames: Frames) {
        self.previews.remove(&id);
        // In flight until the reply's last frame is taken, even if the preview's frame left it.
        self.requests.insert(id, true);
        let _ = self.push_l1(Entry::Message(frames, Some(id)));
    }
}

/// Preview `id` answered with `body` instead, or refused with `Capacity` when `body` is over the
/// bound every preview reply keeps.
pub(super) fn replacement(id: RequestId, body: ReplyBody) -> Replacement {
    let bulk = body.bulk();
    let reply = |result| encode(&CoreMessage::Reply(Box::new(Reply { id, result })));
    let refusal = |refusal| Replacement {
        frames: reply(Err(refusal)).unwrap_or_default(),
        bulk: false,
    };
    match reply(Ok(body)) {
        Ok(frames) if size(&frames) <= MAX_PREVIEW_REPLY_BYTES => Replacement { frames, bulk },
        Ok(_) | Err(OutboxError::Encode(EncodeError::TooLarge)) => refusal(Refusal::Capacity),
        Err(_) => refusal(Refusal::Failed),
    }
}

impl Outbox {
    /// Starts preview read `id`. `Capacity` when [`MAX_PREVIEWS_IN_FLIGHT`] are already held.
    pub fn preview_reply(&self, id: RequestId) -> Result<PreviewReply, OutboxError> {
        let mut state = self.lock();
        state.open()?;
        if state.requests.get(&id) != Some(&false) || state.previews.contains_key(&id) {
            return Err(OutboxError::Misuse);
        }
        if state.previews.len() >= MAX_PREVIEWS_IN_FLIGHT {
            return Err(OutboxError::Capacity);
        }
        let token = Arc::new(());
        state.previews.insert(
            id,
            Preview {
                token: Arc::clone(&token),
                recheck: None,
            },
        );
        Ok(PreviewReply {
            outbox: self.clone(),
            id,
            token,
        })
    }

    /// End All Sessions clears every preview that was still in flight when it took effect.
    pub fn discard_previews(&self) {
        let _ = self.with(|state| {
            let previews = std::mem::take(&mut state.previews);
            state.unaccepted = None;
            if state.writing_preview || state.buffered_preview {
                // A partial bulk message must never be completed after the clear. There is no
                // frame that can replace its suffix, so the connection ends without draining.
                state.aborted = true;
                state.closing = true;
                state.l2_rest.clear();
            }
            // Queued previews take none of the room other bulk replies count.
            state.l2.retain(|(id, _)| !previews.contains_key(id));
            if !state.closing {
                for id in previews.into_keys() {
                    let frames = encode(&CoreMessage::Reply(Box::new(Reply {
                        id,
                        result: Err(Refusal::Stale),
                    })))?;
                    state.push_l1(Entry::Message(frames, Some(id)))?;
                    state.requests.insert(id, true);
                }
            }
            Ok(())
        });
    }

    pub(crate) fn aborted(&self) -> bool {
        self.lock().aborted
    }

    /// The clear and an L2 offer share the queue lock, including retries of a held frame.
    ///
    /// Until the carrier accepts a preview's first frame, nothing of it has left, so each offer
    /// checks the reply again first and may offer the first frame of its replacement instead. A
    /// replacement that goes on L1 drops the held frame unwritten.
    pub(crate) fn offer(
        &self,
        carrier: &mut dyn Carrier,
        frame: &[u8],
        level: Priority,
    ) -> Result<Offer, CarrierError> {
        let mut state = self.lock();
        if state.aborted {
            return Err(CarrierError::Closed);
        }
        if level != Priority::L2 || !state.writing_preview {
            drop(state);
            return carrier.offer(frame, level);
        }
        // Only the held first frame is offered at L2 while this is set: the writer takes no
        // other bulk frame while it holds one.
        let mut unaccepted = state.unaccepted.take();
        if let Some(first) = unaccepted.as_mut() {
            drop(state);
            let body = (first.recheck)();
            state = self.lock();
            if state.aborted {
                return Err(CarrierError::Closed);
            }
            if let Some(body) = body {
                first.replaced = state.replace_preview(first.id, replacement(first.id, body));
                if first.replaced.is_none() {
                    return Ok(Offer::Accepted);
                }
            }
        }
        let offered = match unaccepted
            .as_ref()
            .and_then(|first| first.replaced.as_deref())
        {
            Some(replaced) => carrier.offer(replaced, level)?,
            None => carrier.offer(frame, level)?,
        };
        if offered == Offer::Accepted {
            state.buffered_preview = true;
            if state.l2_rest.is_empty() {
                state.writing_preview = false;
            }
        } else {
            state.unaccepted = unaccepted;
        }
        Ok(offered)
    }

    pub(crate) fn flush(&self, carrier: &mut dyn Carrier) -> Result<Flush, CarrierError> {
        let mut state = self.lock();
        if state.aborted {
            return Err(CarrierError::Closed);
        }
        if !state.buffered_preview {
            drop(state);
            return carrier.flush();
        }
        let flushed = carrier.flush()?;
        state.buffered_preview = flushed.pending || carrier.bulk_may_retransmit();
        Ok(flushed)
    }
}
