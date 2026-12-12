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

/// Runs on the connection's I/O thread just before a queued preview reply's first frame is
/// taken for writing, outside the outbox lock. A body it returns goes out instead of the reply.
pub type Recheck = Box<dyn FnOnce() -> Option<ReplyBody> + Send>;

/// One preview read in flight.
pub(super) struct Preview {
    token: Arc<()>,
    /// Set while its reply waits in the queue.
    recheck: Option<Recheck>,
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

    /// Sends `result`, and runs `recheck` just before its first frame is written, so a reply that
    /// waited in the queue can still be replaced by the body `recheck` returns.
    pub fn send_rechecked(
        self,
        result: Result<ReplyBody, Refusal>,
        recheck: impl FnOnce() -> Option<ReplyBody> + Send + 'static,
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

    /// Starts writing preview `id` after its recheck, unless End All Sessions already answered
    /// it while the recheck ran.
    pub(super) fn resume_preview(&mut self, id: RequestId, frames: Frames) -> Option<Taken> {
        if self.closing || !self.previews.contains_key(&id) {
            return None;
        }
        self.writing_preview = true;
        Some(self.first(frames, Some(id), Priority::L2))
    }
}

/// The frames to write for preview `id`, which waited in the queue as `frames`.
pub(super) fn rechecked(id: RequestId, frames: Frames, recheck: Recheck) -> Frames {
    let Some(body) = recheck() else {
        return frames;
    };
    let reply = |result| CoreMessage::Reply(Box::new(Reply { id, result }));
    encode(&reply(Ok(body)))
        .or_else(|_| encode(&reply(Err(Refusal::Failed))))
        .unwrap_or_default()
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
        let offered = carrier.offer(frame, level)?;
        if offered == Offer::Accepted {
            state.buffered_preview = true;
            if state.l2_rest.is_empty() {
                state.writing_preview = false;
            }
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
