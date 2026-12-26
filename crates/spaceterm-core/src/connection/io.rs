//! Serves work requests over an admitted carrier.
use super::admitted::{AdmittedConnection, Inbound};
use super::carrier::{Carrier, CarrierError, Flush, Offer, Priority, Readiness};
use super::outbox::Outbox;
use super::service::SharedPaneService;
use crate::protocol::{Fatal, RawFrame, limits};
pub use spaceterm_client::connection::io::{Waker, spawn_link, wait_fd};
use spaceterm_client::connection::io::{drain, wait, write};
use std::os::fd::RawFd;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

/// Reads and discards what the peer sent that this end never read, without waiting, before the
/// socket closes. A Unix or TCP socket closed with unread input resets the connection on Linux,
/// and a reset can make the peer drop a goodbye it has not read yet. Bounded, so a peer that keeps
/// sending cannot hold the close.
pub(crate) fn discard_unread(fd: RawFd) {
    let mut buffer = [0u8; 16 * 1024];
    for _ in 0..64 {
        // SAFETY: recv writes at most `buffer.len()` bytes into the live local buffer, from the
        // caller's live descriptor, without blocking.
        let count = unsafe {
            libc::recv(
                fd,
                buffer.as_mut_ptr().cast(),
                buffer.len(),
                libc::MSG_DONTWAIT,
            )
        };
        if count <= 0 {
            return;
        }
    }
}

/// Serves one admitted connection on the calling thread until it ends, then reports
/// [`super::service::PaneService::disconnected`]. The caller already called
/// [`super::service::PaneService::admitted`] with `connection`'s outbox.
///
/// When `stopping` is set and the thread woken, the connection stops reading, writes everything
/// already queued, including pending replies, and ends with `Goodbye(Stopping)`.
///
/// When the peer's access is revoked, the connection ends at once, whatever else was ending it. It
/// writes nothing more, and its transfers end without waiting for the carrier.
pub fn serve(
    mut carrier: Box<dyn Carrier>,
    mut connection: AdmittedConnection,
    waker: &Waker,
    service: &SharedPaneService,
    stopping: &AtomicBool,
) {
    let ended = Ended {
        outbox: connection.outbox().clone(),
        service: Arc::clone(service),
        peer: *connection.peer(),
    };
    let mut held = Vec::new();
    let mut receiving = true;
    let mut stopped: Option<Instant> = None;
    while !ended.outbox.revoked() {
        let now = Instant::now();
        let outbox = connection.outbox().clone();
        if stopping.load(Ordering::Acquire) {
            receiving = false;
            stopped.get_or_insert(now);
        }
        // A turn that stopped at its receive bound continues without waiting: the socket, or the
        // QUIC streams hold, may already have more.
        let mut more = false;
        if receiving {
            match receive(carrier.as_mut(), &mut connection, service, now) {
                Ok(remaining) => more = remaining,
                Err(Some(fatal)) => {
                    let _ = outbox.goodbye(fatal);
                    receiving = false;
                }
                // The peer closed or the socket's read side was severed. Only a goodbye that is
                // already queued still leaves.
                Err(None) if outbox.is_closing() || stopping.load(Ordering::Acquire) => {
                    receiving = false
                }
                Err(None) => break,
            }
        }
        // File bytes move after the frames, so a request never waits behind them on this
        // thread. A stream that stopped at its bound for one turn continues without waiting.
        if let Some(transfers) = connection.transfers()
            && let Some(table) = transfers.table()
            && let Some(streams) = carrier.data_streams()
        {
            let (received, again) =
                table.pump(streams, Some(&mut |stream| transfers.serve(stream)));
            more |= again;
            if received > 0 {
                connection.received_data(now);
            }
        }
        // A Terminal Session bound to this connection has something new. Publishing here, under
        // the `PaneService` lock, puts its frame in this turn's writes without the host's tick.
        // A closing connection still hands the request over, so the service can pass it on.
        if outbox.take_publication() {
            service
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .publish(connection.peer());
        }
        let mut writer = PreviewWriter {
            carrier: carrier.as_mut(),
            outbox: &outbox,
        };
        let written = match write(&mut writer, &mut held, |lowest| {
            outbox.next_carrier_frame(lowest)
        }) {
            Ok(written) => written,
            Err(_) => break,
        };
        connection.wrote(now, written.progressed, written.pending);
        if !written.pending && !receiving {
            if !outbox.is_closing() {
                // Stopping: replies the sync worker still owes go out first, for at most
                // `STALL_AFTER`, so the goodbye goes last.
                if let Some(since) = stopped
                    && outbox.owes_replies()
                    && now < since + limits::STALL_AFTER
                {
                    wait(
                        carrier.as_ref(),
                        (false, false),
                        waker,
                        Some(since + limits::STALL_AFTER),
                    );
                    continue;
                }
                let _ = outbox.goodbye(Fatal::Stopping);
                continue;
            }
            break;
        }
        let deadline = match connection.check(now) {
            Ok(deadline) => Some(deadline),
            Err(_) if !outbox.is_closing() => {
                let _ = outbox.goodbye(Fatal::Stalled);
                receiving = false;
                continue;
            }
            // A goodbye that cannot leave either ends the connection now.
            Err(_) => break,
        };
        if more {
            continue;
        }
        wait(
            carrier.as_ref(),
            (receiving, written.buffered),
            waker,
            deadline,
        );
    }
    if !ended.outbox.aborted() {
        drain(
            &mut PreviewWriter {
                carrier: carrier.as_mut(),
                outbox: &ended.outbox,
            },
            waker,
        );
    }
    if ended.outbox.revoked() {
        // The close leaves and the transfer workers let go now, before `ended` waits for the
        // service.
        drop(carrier);
        drop(connection);
    }
}

/// Keeps a refused preview frame subject to End All Sessions while the I/O loop holds it.
struct PreviewWriter<'a> {
    carrier: &'a mut dyn Carrier,
    outbox: &'a Outbox,
}

impl Carrier for PreviewWriter<'_> {
    fn offer(&mut self, frame: &[u8], priority: Priority) -> Result<Offer, CarrierError> {
        self.outbox.offer(self.carrier, frame, priority)
    }

    fn flush(&mut self) -> Result<Flush, CarrierError> {
        self.outbox.flush(self.carrier)
    }

    fn receive(&mut self) -> Result<Option<RawFrame>, CarrierError> {
        self.carrier.receive()
    }

    fn readiness(&self) -> Readiness {
        self.carrier.readiness()
    }

    fn close(&mut self) {
        self.carrier.close();
    }
}

/// Reports a connection's end to its outbox and service, also when its thread panics, so its
/// state never stays registered.
struct Ended {
    outbox: super::outbox::Outbox,
    service: SharedPaneService,
    peer: super::service::Peer,
}

impl Drop for Ended {
    fn drop(&mut self) {
        self.outbox.disconnected();
        self.service
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .disconnected(&self.peer);
    }
}

/// Frames one turn receives before it dispatches, writes and checks health, so a peer that never
/// stops sending cannot grow the turn without bound or starve writing.
const TURN_FRAMES: usize = 256;
/// Frame bytes one turn receives before it dispatches.
const TURN_BYTES: usize = limits::MAX_FRAME_BYTES;

/// Receives until the carrier has nothing or the turn's bound is reached, then dispatches under one
/// lock. `Ok(true)` means the turn stopped at its bound and more may be waiting. `Err(None)` means
/// the socket closed; `Err(Some)` is the goodbye to send.
fn receive(
    carrier: &mut dyn Carrier,
    connection: &mut AdmittedConnection,
    service: &SharedPaneService,
    now: Instant,
) -> Result<bool, Option<Fatal>> {
    let mut inbound: Vec<Inbound> = Vec::new();
    let mut result = Ok(false);
    let (mut frames, mut bytes) = (0, 0);
    loop {
        if frames >= TURN_FRAMES || bytes >= TURN_BYTES {
            result = Ok(true);
            break;
        }
        match carrier.receive() {
            Ok(Some(frame)) => {
                frames += 1;
                bytes += limits::HEADER_BYTES + frame.body.len();
                match connection.receive(frame, now) {
                    Ok(Some(message)) => inbound.push(message),
                    Ok(None) => {}
                    Err(fatal) => {
                        result = Err(Some(fatal));
                        break;
                    }
                }
            }
            Ok(None) => break,
            Err(CarrierError::Decode(_)) => {
                result = Err(Some(Fatal::ProtocolViolation));
                break;
            }
            Err(CarrierError::Closed | CarrierError::Failed | CarrierError::Revoked) => {
                result = Err(None);
                break;
            }
        }
    }
    if !inbound.is_empty() {
        let mut service = service.lock().unwrap_or_else(|e| e.into_inner());
        for message in inbound {
            if let Err(fatal) = connection.dispatch(message, service.as_mut()) {
                return Err(Some(fatal));
            }
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::super::carrier::{Offer, Priority};
    use super::*;
    use crate::connection::carrier::{Flush, Readiness};
    use crate::protocol::RawFrame;
    use std::os::fd::AsRawFd;
    use std::os::unix::net::UnixStream;
    use std::sync::atomic::AtomicUsize;
    use std::sync::mpsc;
    use std::time::Duration;

    /// A carrier full until its next flush, which writes nothing because the backlog already left
    /// while it received, as a carrier answering the peer does.
    struct Backpressured {
        room: bool,
        accepted: usize,
        pending: bool,
        retransmits_bulk: bool,
        closed: bool,
        /// Receives one message for each flush after `close`.
        drained: mpsc::Sender<()>,
        /// Never readable, because this carrier never has a frame to receive. Its peer stays open:
        /// a closed peer would keep the descriptor readable and wake the live loop at once.
        bell: UnixStream,
        _peer: UnixStream,
    }

    impl Backpressured {
        fn new(pending: bool) -> (Self, mpsc::Receiver<()>) {
            let (drained, flushes) = mpsc::channel();
            let (bell, peer) = UnixStream::pair().unwrap();
            let carrier = Self {
                room: false,
                accepted: 0,
                pending,
                retransmits_bulk: false,
                closed: false,
                drained,
                bell,
                _peer: peer,
            };
            (carrier, flushes)
        }
    }

    impl Carrier for Backpressured {
        fn offer(&mut self, _: &[u8], _: Priority) -> Result<Offer, CarrierError> {
            if !self.room {
                return Ok(Offer::Full);
            }
            self.accepted += 1;
            Ok(Offer::Accepted)
        }
        fn flush(&mut self) -> Result<Flush, CarrierError> {
            if self.closed {
                let _ = self.drained.send(());
            }
            self.room = true;
            Ok(Flush {
                progressed: false,
                pending: self.pending,
            })
        }
        fn bulk_may_retransmit(&self) -> bool {
            self.retransmits_bulk
        }
        fn receive(&mut self) -> Result<Option<RawFrame>, CarrierError> {
            Ok(None)
        }
        fn readiness(&self) -> Readiness {
            Readiness {
                read: self.bell.as_raw_fd(),
                write: None,
                progress: None,
                deadline: None,
                signal: None,
            }
        }
        fn close(&mut self) {
            self.closed = true;
        }
    }

    #[test]
    fn a_frame_refused_while_the_carrier_emptied_itself_is_offered_again_at_once() {
        let (mut carrier, _) = Backpressured::new(false);
        let mut held = Vec::new();
        let mut frames = vec![(vec![0; 8], Priority::L1)].into_iter();
        let written = write(&mut carrier, &mut held, |_| frames.next()).unwrap();
        assert!(held.is_empty(), "the frame must not wait for a later wake");
        assert_eq!(carrier.accepted, 1);
        assert!(!written.pending);
    }

    /// A carrier whose L2 stream waits on flow control: it refuses bulk and takes the rest.
    struct BulkBlocked {
        accepted: Vec<Priority>,
        bell: UnixStream,
    }

    impl Carrier for BulkBlocked {
        fn offer(&mut self, _: &[u8], priority: Priority) -> Result<Offer, CarrierError> {
            if priority == Priority::L2 {
                return Ok(Offer::Full);
            }
            self.accepted.push(priority);
            Ok(Offer::Accepted)
        }
        fn flush(&mut self) -> Result<Flush, CarrierError> {
            Ok(Flush {
                progressed: false,
                pending: true,
            })
        }
        fn receive(&mut self) -> Result<Option<RawFrame>, CarrierError> {
            Ok(None)
        }
        fn readiness(&self) -> Readiness {
            Readiness {
                read: self.bell.as_raw_fd(),
                write: None,
                progress: None,
                deadline: None,
                signal: None,
            }
        }
        fn close(&mut self) {}
    }

    #[test]
    fn an_end_all_clear_drops_a_preview_frame_held_by_the_writer() {
        let (bell, _) = UnixStream::pair().unwrap();
        let mut carrier = BulkBlocked {
            accepted: Vec::new(),
            bell,
        };
        let outbox = Outbox::new(Arc::new(|| {}));
        let id = crate::protocol::RequestId(1);
        outbox.begin(id).unwrap();
        outbox
            .preview_reply(id)
            .unwrap()
            .send(Ok(crate::protocol::ReplyBody::PanePreviewWindows(vec![
                crate::protocol::preview::PaneWindow {
                    pane: [1; 32],
                    state: crate::protocol::preview::WindowState::NotStarted,
                },
            ])));
        let mut writer = PreviewWriter {
            carrier: &mut carrier,
            outbox: &outbox,
        };
        let mut held = Vec::new();
        write(&mut writer, &mut held, |lowest| {
            outbox.next_carrier_frame(lowest)
        })
        .unwrap();
        assert_eq!(held.len(), 1, "the bulk frame waits outside the outbox");

        outbox.discard_previews();

        // Nothing of the preview left, so its frame is dropped and the read answered `Stale`.
        write(&mut writer, &mut held, |lowest| {
            outbox.next_carrier_frame(lowest)
        })
        .unwrap();
        assert!(held.is_empty());
        assert!(!outbox.aborted());
        assert_eq!(carrier.accepted, [Priority::L1]);
    }

    /// A carrier that refuses bulk frames until opened, and keeps the frames it accepts.
    struct BulkGate {
        open: bool,
        accepted: Vec<Vec<u8>>,
        bell: UnixStream,
    }

    impl Carrier for BulkGate {
        fn offer(&mut self, frame: &[u8], priority: Priority) -> Result<Offer, CarrierError> {
            if priority == Priority::L2 && !self.open {
                return Ok(Offer::Full);
            }
            self.accepted.push(frame.to_vec());
            Ok(Offer::Accepted)
        }
        fn flush(&mut self) -> Result<Flush, CarrierError> {
            Ok(Flush {
                progressed: false,
                pending: !self.open,
            })
        }
        fn receive(&mut self) -> Result<Option<RawFrame>, CarrierError> {
            Ok(None)
        }
        fn readiness(&self) -> Readiness {
            Readiness {
                read: self.bell.as_raw_fd(),
                write: None,
                progress: None,
                deadline: None,
                signal: None,
            }
        }
        fn close(&mut self) {}
    }

    /// Nothing of a preview has left while the carrier refuses its first frame, so a session that
    /// ends meanwhile is never sent as live.
    #[test]
    fn a_session_that_ends_while_the_carrier_refuses_its_preview_is_sent_as_ended() {
        use crate::protocol::preview::{Capture, PaneWindow, WindowState};
        use crate::protocol::{CoreMessage, ReplyBody, RequestId, frame::Assembler};
        let windows = |state, panes| {
            ReplyBody::PanePreviewWindows(vec![
                PaneWindow {
                    pane: [1; 32],
                    state
                };
                panes
            ])
        };
        let live = WindowState::Live {
            session: [2; 32],
            capture: Capture::Unavailable,
        };
        let gone = WindowState::Ended {
            session: Some([2; 32]),
            cause: Some(crate::pane::SessionEnd::Exited { code: 3 }),
        };
        // A reply of one frame, and one of several whose later frames must never follow.
        for panes in [1, 3000] {
            let (bell, _peer) = UnixStream::pair().unwrap();
            let mut carrier = BulkGate {
                open: false,
                accepted: Vec::new(),
                bell,
            };
            let outbox = Outbox::new(Arc::new(|| {}));
            let id = RequestId(1);
            outbox.begin(id).unwrap();
            let ended = Arc::new(AtomicBool::new(false));
            let checked = Arc::clone(&ended);
            let replacement = windows(gone.clone(), 1);
            outbox
                .preview_reply(id)
                .unwrap()
                .send_rechecked(Ok(windows(live.clone(), panes)), move || {
                    checked.load(Ordering::SeqCst).then(|| replacement.clone())
                });
            let mut held = Vec::new();
            let write_once = |carrier: &mut BulkGate, held: &mut Vec<(Vec<u8>, Priority)>| {
                let mut writer = PreviewWriter {
                    carrier,
                    outbox: &outbox,
                };
                write(&mut writer, held, |lowest| {
                    outbox.next_carrier_frame(lowest)
                })
                .unwrap();
            };
            write_once(&mut carrier, &mut held);
            assert_eq!(held.len(), 1, "the carrier refused the first frame");

            ended.store(true, Ordering::SeqCst);
            carrier.open = true;
            write_once(&mut carrier, &mut held);

            assert!(held.is_empty());
            let mut assembler = Assembler::default();
            let messages: Vec<_> = carrier
                .accepted
                .iter()
                .filter_map(|frame| assembler.core(RawFrame::parse(frame).unwrap()).unwrap())
                .collect();
            assert_eq!(carrier.accepted.len(), 1, "{panes} panes");
            assert!(
                matches!(&messages[..], [CoreMessage::Reply(reply)]
                    if reply.id == id
                        && matches!(&reply.result, Ok(ReplyBody::PanePreviewWindows(windows))
                            if windows == &[PaneWindow { pane: [1; 32], state: gone.clone() }])),
                "{messages:?}"
            );
            assert!(!outbox.owes_replies());
        }
    }

    /// The replies whole messages in `frames` carry, in order. A frame that joins the wrong
    /// message fails to decode.
    fn replies(frames: &[Vec<u8>]) -> Vec<crate::protocol::Reply> {
        let mut assembler = crate::protocol::frame::Assembler::default();
        frames
            .iter()
            .filter_map(|frame| assembler.core(RawFrame::parse(frame).unwrap()).unwrap())
            .map(|message| match message {
                crate::protocol::CoreMessage::Reply(reply) => *reply,
                other => panic!("{other:?}"),
            })
            .collect()
    }

    /// A session that ends after its preview's first frame is taken, and before a carrier with
    /// room accepts it at once, is still never sent as live.
    #[test]
    fn a_session_that_ends_before_the_first_offer_of_its_preview_is_sent_as_ended() {
        use crate::protocol::preview::{Capture, PaneWindow, WindowState};
        use crate::protocol::{ReplyBody, RequestId};
        let windows = |state| {
            ReplyBody::PanePreviewWindows(vec![PaneWindow {
                pane: [1; 32],
                state,
            }])
        };
        let gone = WindowState::Ended {
            session: Some([2; 32]),
            cause: None,
        };
        let (bell, _peer) = UnixStream::pair().unwrap();
        let mut carrier = BulkGate {
            open: true,
            accepted: Vec::new(),
            bell,
        };
        let outbox = Outbox::new(Arc::new(|| {}));
        let id = RequestId(1);
        outbox.begin(id).unwrap();
        let ended = Arc::new(AtomicBool::new(false));
        let checked = Arc::clone(&ended);
        let replacement = windows(gone.clone());
        outbox.preview_reply(id).unwrap().send_rechecked(
            Ok(windows(WindowState::Live {
                session: [2; 32],
                capture: Capture::Unavailable,
            })),
            move || checked.load(Ordering::SeqCst).then(|| replacement.clone()),
        );

        let (frame, level) = outbox.next_carrier_frame(Priority::L2).unwrap();
        ended.store(true, Ordering::SeqCst);
        assert_eq!(
            outbox.offer(&mut carrier, &frame, level).unwrap(),
            Offer::Accepted
        );

        let replies = replies(&carrier.accepted);
        assert!(
            matches!(&replies[..], [reply] if reply.id == id
                && matches!(&reply.result, Ok(ReplyBody::PanePreviewWindows(windows))
                    if windows[0].state == gone)),
            "{replies:?}"
        );
        assert!(!outbox.owes_replies());
    }

    /// A queued preview whose check runs `during` once, and the outbox it waits in.
    fn preview_checked_with(during: impl Fn(&Outbox) + Send + 'static) -> Outbox {
        use crate::protocol::preview::{PaneWindow, WindowState};
        use crate::protocol::{ReplyBody, RequestId};
        let outbox = Outbox::new(Arc::new(|| {}));
        let id = RequestId(1);
        outbox.begin(id).unwrap();
        let inside = outbox.clone();
        let mut ran = false;
        outbox.preview_reply(id).unwrap().send_rechecked(
            Ok(ReplyBody::PanePreviewWindows(vec![PaneWindow {
                pane: [1; 32],
                state: WindowState::NotStarted,
            }])),
            move || {
                if !std::mem::replace(&mut ran, true) {
                    during(&inside);
                }
                None
            },
        );
        outbox
    }

    /// End All Sessions while the first offer checks a preview settles that read with `Stale`.
    /// Nothing of it has left, so the connection and its other requests carry on.
    #[test]
    fn an_end_all_clear_while_a_preview_is_checked_leaves_the_connection_open() {
        use crate::pane::Refusal;
        use crate::protocol::{ReplyBody, RequestId};
        let outbox = preview_checked_with(Outbox::discard_previews);
        let other = RequestId(2);
        outbox.begin(other).unwrap();
        let (bell, _peer) = UnixStream::pair().unwrap();
        let mut carrier = BulkGate {
            open: true,
            accepted: Vec::new(),
            bell,
        };
        let mut held = Vec::new();
        let mut writer = PreviewWriter {
            carrier: &mut carrier,
            outbox: &outbox,
        };
        write(&mut writer, &mut held, |lowest| {
            outbox.next_carrier_frame(lowest)
        })
        .unwrap();
        outbox
            .reply(other, Ok(ReplyBody::Sessions(vec![[3; 32]])))
            .unwrap();
        write(&mut writer, &mut held, |lowest| {
            outbox.next_carrier_frame(lowest)
        })
        .unwrap();

        assert!(!outbox.aborted());
        assert!(!outbox.is_closing());
        let replies = replies(&carrier.accepted);
        assert!(
            matches!(&replies[..], [stale, answered]
                if stale.id == RequestId(1) && matches!(stale.result, Err(Refusal::Stale))
                    && answered.id == other
                    && matches!(answered.result, Ok(ReplyBody::Sessions(_)))),
            "{replies:?}"
        );
        assert!(!outbox.owes_replies());
    }

    /// A pairing revoked while the first offer checks a preview never gets the preview.
    #[test]
    fn a_connection_revoked_while_a_preview_is_checked_never_sends_it() {
        let outbox = preview_checked_with(Outbox::revoke);
        let (bell, _peer) = UnixStream::pair().unwrap();
        let mut carrier = BulkGate {
            open: true,
            accepted: Vec::new(),
            bell,
        };
        let mut held = Vec::new();
        let mut writer = PreviewWriter {
            carrier: &mut carrier,
            outbox: &outbox,
        };
        let written = write(&mut writer, &mut held, |lowest| {
            outbox.next_carrier_frame(lowest)
        });

        assert!(matches!(written, Err(CarrierError::Closed)));
        assert!(carrier.accepted.is_empty());
    }

    /// A revocation or End All Sessions while the first offer encodes a preview's replacement
    /// never waits for it, and wins: the revoked connection gets nothing, and a clear answers the
    /// read `Stale` and leaves the connection open.
    #[test]
    fn a_revocation_or_clear_while_a_replacement_encodes_wins_over_it() {
        use crate::connection::outbox::WHILE_ENCODING;
        use crate::pane::Refusal;
        use crate::protocol::preview::{PaneWindow, WindowState};
        use crate::protocol::{CoreMessage, ReplyBody, RequestId, frame::Assembler};
        type Act = fn(&Outbox);
        let revoke: Act = Outbox::revoke;
        let clear: Act = Outbox::discard_previews;
        for (revoking, act) in [(true, revoke), (false, clear)] {
            let outbox = Outbox::new(Arc::new(|| {}));
            let id = RequestId(1);
            outbox.begin(id).unwrap();
            let windows = |state| {
                ReplyBody::PanePreviewWindows(vec![PaneWindow {
                    pane: [1; 32],
                    state,
                }])
            };
            let replacement = windows(WindowState::Ended {
                session: Some([2; 32]),
                cause: None,
            });
            outbox
                .preview_reply(id)
                .unwrap()
                .send_rechecked(Ok(windows(WindowState::NotStarted)), move || {
                    Some(replacement.clone())
                });
            // Another thread acts while this one encodes. It must not wait for the encoding.
            let waited = Arc::new(AtomicBool::new(false));
            let during = outbox.clone();
            let late = Arc::clone(&waited);
            WHILE_ENCODING.set(Some(Box::new(move || {
                let (acted, done) = mpsc::channel();
                let outbox = during.clone();
                std::thread::spawn(move || {
                    act(&outbox);
                    let _ = acted.send(());
                });
                if done.recv_timeout(Duration::from_secs(5)).is_err() {
                    late.store(true, Ordering::SeqCst);
                }
            })));
            let (bell, _peer) = UnixStream::pair().unwrap();
            let mut carrier = BulkGate {
                open: true,
                accepted: Vec::new(),
                bell,
            };
            let mut writer = PreviewWriter {
                carrier: &mut carrier,
                outbox: &outbox,
            };
            let written = write(&mut writer, &mut Vec::new(), |lowest| {
                outbox.next_carrier_frame(lowest)
            });
            WHILE_ENCODING.set(None);
            assert_eq!(written.is_err(), revoking);
            assert!(
                !waited.load(Ordering::SeqCst),
                "the act waited for the encoding"
            );

            let mut assembler = Assembler::default();
            let messages: Vec<_> = carrier
                .accepted
                .iter()
                .filter_map(|frame| assembler.core(RawFrame::parse(frame).unwrap()).unwrap())
                .collect();
            if revoking {
                assert!(carrier.accepted.is_empty(), "{messages:?}");
            } else {
                assert!(
                    matches!(&messages[..], [CoreMessage::Reply(reply)]
                        if reply.id == id && matches!(reply.result, Err(Refusal::Stale))),
                    "{messages:?}"
                );
                assert!(!outbox.aborted() && !outbox.is_closing());
            }
        }
    }

    /// A revocation between taking and offering the last frame of a bulk reply, a preview being
    /// written or any other, drops that frame, so the revoked peer never gets the whole reply.
    /// Without the revocation, the same reply arrives whole.
    #[test]
    fn a_revocation_before_the_last_frame_of_a_bulk_reply_drops_it() {
        use crate::connection::outbox::tests::{preview_body, scrollback_page};
        use crate::protocol::{ReplyBody, RequestId, frame::Assembler};
        let body = |preview| match preview {
            true => preview_body(4),
            false => scrollback_page(4),
        };
        for preview in [true, false] {
            // The writer offers each frame before it takes the next. `revoke_before` is the frame
            // a revocation comes right before, after the writer took it.
            let run = |revoke_before: Option<usize>| {
                let outbox = Outbox::new(Arc::new(|| {}));
                let id = RequestId(1);
                outbox.begin(id).unwrap();
                if preview {
                    outbox
                        .preview_reply(id)
                        .unwrap()
                        .send_rechecked(body(true), || None);
                } else {
                    outbox.reply(id, body(false)).unwrap();
                }
                let (bell, _peer) = UnixStream::pair().unwrap();
                let mut carrier = BulkGate {
                    open: true,
                    accepted: Vec::new(),
                    bell,
                };
                let mut taken = 0;
                while let Some((frame, level)) = outbox.next_carrier_frame(Priority::L2) {
                    let revoked = revoke_before == Some(taken);
                    if revoked {
                        outbox.revoke();
                    }
                    taken += 1;
                    let offered = outbox.offer(&mut carrier, &frame, level);
                    if revoked {
                        assert!(matches!(offered, Err(CarrierError::Closed)));
                    } else {
                        assert_eq!(offered.unwrap(), Offer::Accepted);
                    }
                }
                (taken, carrier.accepted)
            };

            let (frames, whole) = run(None);
            assert!(frames > 2, "a reply of several frames");
            let replies = replies(&whole);
            assert!(
                matches!(&replies[..], [reply] if reply.id == RequestId(1)
                && match (&reply.result, body(preview)) {
                    (Ok(ReplyBody::PanePreviewWindows(got)), Ok(ReplyBody::PanePreviewWindows(sent))) => *got == sent,
                    (Ok(ReplyBody::Page(got)), Ok(ReplyBody::Page(sent))) => *got == sent,
                    _ => false,
                }),
                "preview: {preview}"
            );

            let (taken, accepted) = run(Some(frames - 1));
            assert_eq!(taken, frames, "no frame follows the reply's");
            assert_eq!(accepted.len(), frames - 1, "preview: {preview}");
            let mut assembler = Assembler::default();
            let messages: Vec<_> = accepted
                .iter()
                .filter_map(|frame| assembler.core(RawFrame::parse(frame).unwrap()).unwrap())
                .collect();
            assert!(messages.is_empty(), "preview: {preview}: {messages:?}");
        }
    }

    /// A carrier that refuses bulk frames until opened, keeps the frames it accepts, and records
    /// whether the outbox lock was held each time it accepted one.
    struct LockProbe {
        outbox: Outbox,
        open: bool,
        unlocked: usize,
        accepted: Vec<Vec<u8>>,
        bell: UnixStream,
    }

    impl LockProbe {
        fn new(outbox: &Outbox) -> (Self, UnixStream) {
            let (bell, peer) = UnixStream::pair().unwrap();
            let probe = Self {
                outbox: outbox.clone(),
                open: true,
                unlocked: 0,
                accepted: Vec::new(),
                bell,
            };
            (probe, peer)
        }

        fn messages(&self) -> Vec<crate::protocol::CoreMessage> {
            let mut assembler = crate::protocol::frame::Assembler::default();
            self.accepted
                .iter()
                .filter_map(|frame| assembler.core(RawFrame::parse(frame).unwrap()).unwrap())
                .collect()
        }
    }

    impl Carrier for LockProbe {
        fn offer(&mut self, frame: &[u8], priority: Priority) -> Result<Offer, CarrierError> {
            if priority == Priority::L2 && !self.open {
                return Ok(Offer::Full);
            }
            if !self.outbox.locked() {
                self.unlocked += 1;
            }
            self.accepted.push(frame.to_vec());
            Ok(Offer::Accepted)
        }
        fn flush(&mut self) -> Result<Flush, CarrierError> {
            Ok(Flush {
                progressed: false,
                pending: false,
            })
        }
        fn receive(&mut self) -> Result<Option<RawFrame>, CarrierError> {
            Ok(None)
        }
        fn readiness(&self) -> Readiness {
            Readiness {
                read: self.bell.as_raw_fd(),
                write: None,
                progress: None,
                deadline: None,
                signal: None,
            }
        }
        fn close(&mut self) {}
    }

    /// Writes everything `outbox` has for `carrier`, as the I/O thread does.
    fn write_all(carrier: &mut LockProbe, outbox: &Outbox, held: &mut Vec<(Vec<u8>, Priority)>) {
        let mut writer = PreviewWriter { carrier, outbox };
        write(&mut writer, held, |lowest| {
            outbox.next_carrier_frame(lowest)
        })
        .unwrap();
    }

    /// As [`write_all`], after a revocation. Returns whether the I/O thread would carry on.
    fn write_revoked(
        carrier: &mut LockProbe,
        outbox: &Outbox,
        held: &mut Vec<(Vec<u8>, Priority)>,
    ) -> bool {
        let mut writer = PreviewWriter { carrier, outbox };
        write(&mut writer, held, |lowest| {
            outbox.next_carrier_frame(lowest)
        })
        .is_ok()
    }

    /// The carrier takes every frame, of every level, under the outbox lock, so a revocation
    /// comes either before an offer, which then fails, or after the carrier took it. The carrier
    /// takes nothing after the revocation, not even a goodbye.
    #[test]
    fn the_carrier_takes_every_frame_under_the_outbox_lock() {
        use crate::connection::outbox::tests::{preview_body, scrollback_page};
        use crate::pane::Refusal;
        use crate::protocol::{CoreMessage, RequestId};
        #[derive(Debug, Clone, Copy, PartialEq)]
        enum Kind {
            Normal,
            Page,
            Preview,
        }
        for kind in [Kind::Normal, Kind::Page, Kind::Preview] {
            let outbox = Outbox::new(Arc::new(|| {}));
            let id = RequestId(1);
            outbox.begin(id).unwrap();
            match kind {
                Kind::Normal => outbox.reply(id, Err(Refusal::Stale)).unwrap(),
                Kind::Page => outbox.reply(id, scrollback_page(4)).unwrap(),
                Kind::Preview => outbox.preview_reply(id).unwrap().send(preview_body(4)),
            }
            let (mut carrier, _peer) = LockProbe::new(&outbox);
            let (frame, level) = outbox.next_carrier_frame(Priority::L2).unwrap();
            assert_eq!(level == Priority::L1, kind == Kind::Normal);
            assert_eq!(
                outbox.offer(&mut carrier, &frame, level).unwrap(),
                Offer::Accepted
            );
            outbox.revoke();
            assert!(!write_revoked(&mut carrier, &outbox, &mut Vec::new()));

            assert_eq!(
                carrier.unlocked, 0,
                "{kind:?}: a frame taken without the lock"
            );
            assert_eq!(carrier.accepted.len(), 1, "{kind:?}: the first frame");
            let messages = carrier.messages();
            match kind {
                Kind::Normal => assert!(
                    matches!(&messages[..], [CoreMessage::Reply(reply)]
                        if reply.id == id && matches!(reply.result, Err(Refusal::Stale))),
                    "{messages:?}"
                ),
                _ => assert!(messages.is_empty(), "{kind:?}: {messages:?}"),
            }
        }
    }

    /// A revocation after another goodbye, such as `Stalled` while the writer holds the last
    /// frame of a reply the carrier refused, still drops that frame, and the other goodbye too
    /// while it waits.
    #[test]
    fn a_revocation_after_another_goodbye_still_drops_a_held_frame() {
        use crate::connection::outbox::tests::scrollback_page;
        use crate::protocol::{CoreMessage, RequestId};
        for taken in [false, true] {
            let outbox = Outbox::new(Arc::new(|| {}));
            let id = RequestId(1);
            outbox.begin(id).unwrap();
            outbox.reply(id, scrollback_page(4)).unwrap();
            let (mut carrier, _peer) = LockProbe::new(&outbox);
            // Every frame but the last leaves; the carrier refuses the last, which the writer
            // holds.
            let mut frames = Vec::new();
            while let Some((frame, level)) = outbox.next_carrier_frame(Priority::L2) {
                frames.push((frame, level));
                if frames.len() > 1 {
                    let (frame, level) = frames.remove(0);
                    outbox.offer(&mut carrier, &frame, level).unwrap();
                }
            }
            let (last, level) = frames.pop().unwrap();
            assert!(carrier.accepted.len() > 1, "a reply of several frames");
            carrier.open = false;
            assert_eq!(
                outbox.offer(&mut carrier, &last, level).unwrap(),
                Offer::Full
            );
            let mut held = vec![(last, level)];

            outbox.goodbye(Fatal::Stalled).unwrap();
            if taken {
                // The writer takes the goodbye, which leaves before the held frame.
                write_all(&mut carrier, &outbox, &mut held);
            }
            let left = carrier.accepted.len();
            outbox.revoke();
            carrier.open = true;
            assert!(!write_revoked(&mut carrier, &outbox, &mut held));

            assert_eq!(carrier.accepted.len(), left, "taken: {taken}");
            let messages = carrier.messages();
            assert!(
                match taken {
                    true => matches!(&messages[..], [CoreMessage::Goodbye(Fatal::Stalled)]),
                    false => messages.is_empty(),
                },
                "taken: {taken}: {messages:?}"
            );
        }
    }

    /// End All Sessions before or after a revocation, while the carrier may still hold bytes of a
    /// preview, lets nothing more leave either.
    #[test]
    fn an_end_all_clear_with_a_revocation_sends_nothing_more() {
        use crate::connection::outbox::tests::{preview_body, scrollback_page};
        use crate::protocol::RequestId;
        for (whole, clear_first) in [(true, true), (true, false), (false, true), (false, false)] {
            let outbox = Outbox::new(Arc::new(|| {}));
            let id = RequestId(1);
            outbox.begin(id).unwrap();
            // A preview the carrier took whole, or only the first frame of.
            let body = preview_body(if whole { 1 } else { 4 });
            outbox
                .preview_reply(id)
                .unwrap()
                .send_rechecked(body, || None);
            let (mut carrier, _peer) = LockProbe::new(&outbox);
            let (frame, level) = outbox.next_carrier_frame(Priority::L2).unwrap();
            assert_eq!(
                outbox.offer(&mut carrier, &frame, level).unwrap(),
                Offer::Accepted
            );
            let other = RequestId(2);
            outbox.begin(other).unwrap();
            outbox.reply(other, scrollback_page(1)).unwrap();

            if clear_first {
                outbox.discard_previews();
                outbox.revoke();
            } else {
                outbox.revoke();
                outbox.discard_previews();
            }

            assert!(outbox.revoked(), "whole: {whole}, clear: {clear_first}");
            assert!(!write_revoked(&mut carrier, &outbox, &mut Vec::new()));
            assert_eq!(
                carrier.accepted.len(),
                1,
                "whole: {whole}, clear: {clear_first}: only the preview's first frame"
            );
        }
    }

    /// A carrier whose normal stream takes `normal` more frames, and whose bulk stream has room
    /// only once the normal stream refused a frame.
    struct NormalGate {
        normal: usize,
        normal_refused: bool,
        accepted: Vec<Vec<u8>>,
        bell: UnixStream,
    }

    impl Carrier for NormalGate {
        fn offer(&mut self, frame: &[u8], priority: Priority) -> Result<Offer, CarrierError> {
            match priority {
                Priority::L2 if !self.normal_refused => return Ok(Offer::Full),
                Priority::L1 if self.normal == 0 => {
                    self.normal_refused = true;
                    return Ok(Offer::Full);
                }
                Priority::L1 => self.normal -= 1,
                _ => {}
            }
            self.accepted.push(frame.to_vec());
            Ok(Offer::Accepted)
        }
        fn flush(&mut self) -> Result<Flush, CarrierError> {
            Ok(Flush {
                progressed: false,
                pending: self.normal == 0,
            })
        }
        fn receive(&mut self) -> Result<Option<RawFrame>, CarrierError> {
            Ok(None)
        }
        fn readiness(&self) -> Readiness {
            Readiness {
                read: self.bell.as_raw_fd(),
                write: None,
                progress: None,
                deadline: None,
                signal: None,
            }
        }
        fn close(&mut self) {}
    }

    /// A preview replaced by a refusal is answered as a normal reply, after a normal reply whose
    /// later frames still wait, never inside it.
    #[test]
    fn a_preview_refused_while_a_normal_reply_is_half_written_follows_that_reply() {
        use crate::pane::Refusal;
        use crate::protocol::preview::{PaneWindow, WindowState};
        use crate::protocol::{ReplyBody, RequestId};
        let (bell, _peer) = UnixStream::pair().unwrap();
        let mut carrier = NormalGate {
            normal: 0,
            normal_refused: false,
            accepted: Vec::new(),
            bell,
        };
        let outbox = Outbox::new(Arc::new(|| {}));
        let preview = RequestId(1);
        outbox.begin(preview).unwrap();
        let over = Arc::new(AtomicBool::new(false));
        let checked = Arc::clone(&over);
        // Over the preview bound and inside the message bound.
        let oversized = ReplyBody::PanePreviewWindows(vec![
            PaneWindow {
                pane: [1; 32],
                state: WindowState::NotStarted,
            };
            5 * 1024 * 1024 / 33
        ]);
        outbox.preview_reply(preview).unwrap().send_rechecked(
            Ok(ReplyBody::PanePreviewWindows(vec![PaneWindow {
                pane: [1; 32],
                state: WindowState::NotStarted,
            }])),
            move || checked.load(Ordering::SeqCst).then(|| oversized.clone()),
        );
        let write_once = |carrier: &mut NormalGate, held: &mut Vec<(Vec<u8>, Priority)>| {
            let mut writer = PreviewWriter {
                carrier,
                outbox: &outbox,
            };
            write(&mut writer, held, |lowest| {
                outbox.next_carrier_frame(lowest)
            })
            .unwrap();
        };
        let mut held = Vec::new();
        write_once(&mut carrier, &mut held);
        assert_eq!(held.len(), 1, "the preview's first frame waits");

        // A normal reply of two frames: the first leaves, the second waits, and then the bulk
        // stream has room for the preview, which a body over its bound replaces.
        let normal = RequestId(2);
        outbox.begin(normal).unwrap();
        outbox
            .reply(normal, Ok(ReplyBody::Sessions(vec![[3; 32]; 48 * 1024])))
            .unwrap();
        carrier.normal = 1;
        over.store(true, Ordering::SeqCst);
        write_once(&mut carrier, &mut held);
        carrier.normal = usize::MAX;
        write_once(&mut carrier, &mut held);

        let replies = replies(&carrier.accepted);
        assert!(
            matches!(&replies[..], [first, second]
                if first.id == normal && matches!(first.result, Ok(ReplyBody::Sessions(_)))
                    && second.id == preview
                    && matches!(second.result, Err(Refusal::Capacity))),
            "{replies:?}"
        );
        assert!(!outbox.owes_replies());
    }

    #[test]
    fn an_end_all_clear_aborts_a_carrier_that_can_still_retransmit_a_preview() {
        for retransmits_bulk in [false, true] {
            let (mut carrier, _) = Backpressured::new(false);
            carrier.room = true;
            carrier.retransmits_bulk = retransmits_bulk;
            let outbox = Outbox::new(Arc::new(|| {}));
            let id = crate::protocol::RequestId(1);
            outbox.begin(id).unwrap();
            outbox.preview_reply(id).unwrap().send(Ok(
                crate::protocol::ReplyBody::PanePreviewWindows(vec![
                    crate::protocol::preview::PaneWindow {
                        pane: [1; 32],
                        state: crate::protocol::preview::WindowState::NotStarted,
                    },
                ]),
            ));
            let mut writer = PreviewWriter {
                carrier: &mut carrier,
                outbox: &outbox,
            };
            let written = write(&mut writer, &mut Vec::new(), |lowest| {
                outbox.next_carrier_frame(lowest)
            })
            .unwrap();
            assert!(!written.pending);

            outbox.discard_previews();

            assert_eq!(outbox.aborted(), retransmits_bulk);
            assert_eq!(writer.flush().is_err(), retransmits_bulk);
        }
    }

    /// Queued frames by level, taken in priority order down to the level asked for, as the
    /// outbox does.
    fn queued(frames: &[Priority]) -> impl FnMut(Priority) -> Option<(Vec<u8>, Priority)> {
        let mut queue: Vec<Priority> = frames.to_vec();
        move |lowest| {
            let (index, _) = queue
                .iter()
                .enumerate()
                .filter(|(_, level)| **level <= lowest)
                .min_by_key(|(index, level)| (**level, *index))?;
            let level = queue.remove(index);
            Some((vec![level as u8; 8], level))
        }
    }

    #[test]
    fn refused_bulk_frames_never_hold_back_replies_or_pings() {
        let (bell, _) = UnixStream::pair().unwrap();
        let mut carrier = BulkBlocked {
            accepted: Vec::new(),
            bell,
        };
        let mut held = Vec::new();
        // Several bulk frames queued ahead of a reply and a ping.
        let mut next = queued(&[
            Priority::L2,
            Priority::L2,
            Priority::L2,
            Priority::L1,
            Priority::L0,
        ]);
        // The first turn takes a bulk frame before the others arrive.
        let mut first = Some((vec![2; 8], Priority::L2));
        let written = write(&mut carrier, &mut held, |lowest| {
            first.take().or_else(|| next(lowest))
        })
        .unwrap();
        assert_eq!(carrier.accepted, [Priority::L0, Priority::L1]);
        assert_eq!(held.len(), 1, "at most one refused bulk frame is held");
        assert_eq!(held[0].1, Priority::L2);
        assert!(written.pending);
    }

    #[test]
    fn a_draining_link_without_handles_waits_instead_of_spinning() {
        let (carrier, flushes) = Backpressured::new(true);
        let link = spawn_link(Box::new(carrier), Arc::new(|_| {})).unwrap();
        drop(link);
        flushes
            .recv_timeout(Duration::from_secs(10))
            .expect("the drain flushes when it starts");
        // Then it flushes only when woken, until the stall deadline `STALL_AFTER` away. The one
        // wake left is the last handle's, which may arrive after the drain started. A spinning
        // drain flushes again at once.
        let again = std::iter::from_fn(|| flushes.recv_timeout(Duration::from_millis(200)).ok())
            .take(2)
            .count();
        assert!(again <= 1, "the drain flushed without a wake");
    }

    /// A peer that sends without pause: acknowledgements forever, which need no reply.
    struct Flood {
        frame: Vec<u8>,
        sent: usize,
        dispatched: Arc<AtomicUsize>,
        bell: UnixStream,
    }

    impl Carrier for Flood {
        fn offer(&mut self, _: &[u8], _: Priority) -> Result<Offer, CarrierError> {
            Ok(Offer::Accepted)
        }
        fn flush(&mut self) -> Result<Flush, CarrierError> {
            Ok(Flush {
                progressed: false,
                pending: false,
            })
        }
        fn receive(&mut self) -> Result<Option<RawFrame>, CarrierError> {
            if self.sent == 4 * TURN_FRAMES {
                return Err(CarrierError::Closed);
            }
            // Every turn dispatches before it reads further.
            assert!(self.sent - self.dispatched.load(Ordering::SeqCst) <= TURN_FRAMES);
            self.sent += 1;
            Ok(Some(RawFrame::parse(&self.frame).unwrap()))
        }
        fn readiness(&self) -> Readiness {
            Readiness {
                read: self.bell.as_raw_fd(),
                write: None,
                progress: None,
                deadline: None,
                signal: None,
            }
        }
        fn close(&mut self) {}
    }

    struct Counting(Arc<AtomicUsize>);
    impl super::super::service::PaneService for Counting {
        fn admitted(
            &mut self,
            _: &super::super::service::Peer,
            _: crate::pane::control::ClientName,
            _: super::super::outbox::Outbox,
        ) {
        }
        fn request(
            &mut self,
            _: &super::super::service::Peer,
            _: crate::protocol::RequestId,
            _: crate::protocol::Operation,
        ) -> super::super::service::Dispatch {
            super::super::service::Dispatch::reply(Err(crate::protocol::Refusal::Unsupported))
        }
        fn input(&mut self, _: &super::super::service::Peer, _: crate::protocol::Input) {}
        fn view(&mut self, _: &super::super::service::Peer, _: crate::protocol::View) {}
        fn effect_done(&mut self, _: &super::super::service::Peer, _: crate::protocol::EffectDone) {
        }
        fn acknowledge(&mut self, _: &super::super::service::Peer, _: u64) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
        fn disconnected(&mut self, _: &super::super::service::Peer) {}
        fn shutdown(&mut self) -> Result<(), crate::CoreError> {
            Ok(())
        }
    }

    /// Data streams that take every byte written to them.
    #[derive(Default)]
    struct DataSink {
        opened: u64,
        written: Arc<std::sync::Mutex<Vec<u8>>>,
    }

    impl spaceterm_client::connection::data::DataStreams for DataSink {
        fn enable(&mut self, _: usize) {}
        fn accept(&mut self) -> Option<spaceterm_client::connection::data::DataStream> {
            None
        }
        fn read(
            &mut self,
            _: spaceterm_client::connection::data::DataStream,
            _: &mut Vec<u8>,
            _: usize,
        ) -> spaceterm_client::connection::data::DataRead {
            spaceterm_client::connection::data::DataRead::Blocked
        }
        fn open(&mut self) -> Option<spaceterm_client::connection::data::DataStream> {
            self.opened += 1;
            Some(spaceterm_client::connection::data::DataStream(self.opened))
        }
        fn write(
            &mut self,
            _: spaceterm_client::connection::data::DataStream,
            bytes: &[u8],
        ) -> spaceterm_client::connection::data::DataWrite {
            self.written.lock().unwrap().extend_from_slice(bytes);
            spaceterm_client::connection::data::DataWrite::Wrote(bytes.len())
        }
        fn finish(&mut self, _: spaceterm_client::connection::data::DataStream) {}
        fn abandon(&mut self, _: spaceterm_client::connection::data::DataStream) {}
    }

    /// A carrier with data streams whose peer stopped sending, as a severed one reads.
    struct Severed {
        data: DataSink,
        accepted: Arc<std::sync::Mutex<Vec<Vec<u8>>>>,
        bell: UnixStream,
    }

    impl Carrier for Severed {
        fn offer(&mut self, frame: &[u8], _: Priority) -> Result<Offer, CarrierError> {
            self.accepted.lock().unwrap().push(frame.to_vec());
            Ok(Offer::Accepted)
        }
        fn flush(&mut self) -> Result<Flush, CarrierError> {
            Ok(Flush {
                progressed: false,
                pending: false,
            })
        }
        fn receive(&mut self) -> Result<Option<RawFrame>, CarrierError> {
            Err(CarrierError::Closed)
        }
        fn readiness(&self) -> Readiness {
            Readiness {
                read: self.bell.as_raw_fd(),
                write: None,
                progress: None,
                deadline: None,
                signal: None,
            }
        }
        fn close(&mut self) {}
        fn data_streams(
            &mut self,
        ) -> Option<&mut dyn spaceterm_client::connection::data::DataStreams> {
            Some(&mut self.data)
        }
    }

    /// A revoked connection moves no more bytes of a download and says no goodbye. Every other close moves them as before: `Stalled`, `Stopping`, and a
    /// peer that closed, which ends the connection before any bytes move.
    #[test]
    fn a_revoked_connection_moves_no_more_file_bytes() {
        use crate::protocol::{CoreMessage, frame::Assembler};
        use std::io::Write;
        #[derive(Debug, Clone, Copy, PartialEq)]
        enum Close {
            Revoked,
            Stalled,
            Stopping,
            PeerClosed,
        }
        let uploads = crate::migration::fixtures::scratch("revoked-transfers");
        let host = crate::transfer::TransferHost::open(
            &uploads,
            Arc::new(crate::transfer::SystemClock),
            Arc::new(crate::transfer::SystemSpace),
            crate::transfer::Limits::default(),
        )
        .unwrap();
        for close in [
            Close::Revoked,
            Close::Stalled,
            Close::Stopping,
            Close::PeerClosed,
        ] {
            let (waker, wake) = Waker::new().unwrap();
            let (sync, _) = super::super::sync::SyncWorker::spawn().unwrap();
            let outbox = Outbox::new(wake);
            let peer = super::super::service::Peer {
                client: [1; 32],
                connection: [2; 32],
                pairing: None,
            };
            let table = spaceterm_client::connection::data::DataTable::new(outbox.waker());
            // A download already wrote bytes for the carrier to move.
            let mut download = table.open().unwrap();
            download.write_all(b"file bytes").unwrap();
            let connection =
                AdmittedConnection::new(peer, outbox.clone(), sync, None, Instant::now())
                    .with_transfers(crate::transfer::ConnectionTransfers::new(
                        Arc::clone(&host),
                        &peer,
                        &outbox,
                        Some(table),
                    ));
            match close {
                Close::Revoked => outbox.revoke(),
                Close::Stalled => outbox.goodbye(Fatal::Stalled).unwrap(),
                Close::Stopping | Close::PeerClosed => {}
            }
            let (bell, _peer) = UnixStream::pair().unwrap();
            let written = Arc::default();
            let accepted = Arc::default();
            let carrier = Severed {
                data: DataSink {
                    opened: 0,
                    written: Arc::clone(&written),
                },
                accepted: Arc::clone(&accepted),
                bell,
            };
            let service: SharedPaneService =
                Arc::new(std::sync::Mutex::new(Box::new(Counting(Arc::default()))));
            serve(
                Box::new(carrier),
                connection,
                &waker,
                &service,
                &AtomicBool::new(close == Close::Stopping),
            );

            let moved = written.lock().unwrap().clone();
            let expected: &[u8] = match close {
                Close::Revoked | Close::PeerClosed => b"",
                Close::Stalled | Close::Stopping => b"file bytes",
            };
            assert_eq!(moved, expected, "{close:?}");
            let mut assembler = Assembler::default();
            let messages: Vec<_> = accepted
                .lock()
                .unwrap()
                .iter()
                .filter_map(|frame| assembler.core(RawFrame::parse(frame).unwrap()).unwrap())
                .collect();
            let goodbye = match close {
                Close::Stalled => Some(Fatal::Stalled),
                Close::Stopping => Some(Fatal::Stopping),
                Close::Revoked | Close::PeerClosed => None,
            };
            let goodbyes: Vec<_> = messages
                .iter()
                .map(|message| match message {
                    CoreMessage::Goodbye(fatal) => Some(*fatal),
                    _ => None,
                })
                .collect();
            assert_eq!(
                goodbyes,
                goodbye.into_iter().map(Some).collect::<Vec<_>>(),
                "{close:?}"
            );
            drop(download);
        }
        host.stop();
        let _ = std::fs::remove_dir_all(&uploads);
    }

    /// A carrier whose peer acknowledges nothing: it takes frames, but a flush always leaves some
    /// waiting, and its data streams take no bytes. `closed` receives a message
    /// when it is dropped.
    struct Jammed {
        peer_closed: bool,
        data: JammedData,
        closed: mpsc::Sender<()>,
        bell: UnixStream,
        _peer: UnixStream,
    }

    #[derive(Default)]
    struct JammedData(u64);

    impl spaceterm_client::connection::data::DataStreams for JammedData {
        fn enable(&mut self, _: usize) {}
        fn accept(&mut self) -> Option<spaceterm_client::connection::data::DataStream> {
            None
        }
        fn read(
            &mut self,
            _: spaceterm_client::connection::data::DataStream,
            _: &mut Vec<u8>,
            _: usize,
        ) -> spaceterm_client::connection::data::DataRead {
            spaceterm_client::connection::data::DataRead::Blocked
        }
        fn open(&mut self) -> Option<spaceterm_client::connection::data::DataStream> {
            self.0 += 1;
            Some(spaceterm_client::connection::data::DataStream(self.0))
        }
        fn write(
            &mut self,
            _: spaceterm_client::connection::data::DataStream,
            _: &[u8],
        ) -> spaceterm_client::connection::data::DataWrite {
            spaceterm_client::connection::data::DataWrite::Blocked
        }
        fn finish(&mut self, _: spaceterm_client::connection::data::DataStream) {}
        fn abandon(&mut self, _: spaceterm_client::connection::data::DataStream) {}
    }

    impl Carrier for Jammed {
        fn offer(&mut self, _: &[u8], _: Priority) -> Result<Offer, CarrierError> {
            Ok(Offer::Accepted)
        }
        fn flush(&mut self) -> Result<Flush, CarrierError> {
            Ok(Flush {
                progressed: false,
                pending: true,
            })
        }
        fn receive(&mut self) -> Result<Option<RawFrame>, CarrierError> {
            match self.peer_closed {
                true => Err(CarrierError::Closed),
                false => Ok(None),
            }
        }
        fn readiness(&self) -> Readiness {
            Readiness {
                read: self.bell.as_raw_fd(),
                write: None,
                progress: None,
                deadline: None,
                signal: None,
            }
        }
        fn close(&mut self) {}
        fn data_streams(
            &mut self,
        ) -> Option<&mut dyn spaceterm_client::connection::data::DataStreams> {
            Some(&mut self.data)
        }
    }

    impl Drop for Jammed {
        fn drop(&mut self) {
            let _ = self.closed.send(());
        }
    }

    /// Whatever else is ending a connection whose peer acknowledges nothing, a revocation closes
    /// it at once and lets go of its transfer workers, one with a full pipe and one waiting for
    /// its last bytes to leave. None of it waits for the carrier or for a busy service.
    #[test]
    fn a_revocation_ends_a_jammed_connection_and_its_transfer_workers_at_once() {
        use std::io::Write;
        #[derive(Debug, Clone, Copy, PartialEq)]
        enum Before {
            Live,
            Stalled,
            Stopping,
            Expired,
            PeerClosed,
            WaitingForService,
        }
        let uploads = crate::migration::fixtures::scratch("revoked-workers");
        let host = crate::transfer::TransferHost::open(
            &uploads,
            Arc::new(crate::transfer::SystemClock),
            Arc::new(crate::transfer::SystemSpace),
            crate::transfer::Limits::default(),
        )
        .unwrap();
        for before in [
            Before::Live,
            Before::Stalled,
            Before::Stopping,
            Before::Expired,
            Before::PeerClosed,
            Before::WaitingForService,
        ] {
            let (waker, wake) = Waker::new().unwrap();
            let (sync, _) = super::super::sync::SyncWorker::spawn().unwrap();
            let outbox = Outbox::new(wake);
            let peer = super::super::service::Peer {
                client: [1; 32],
                connection: [2; 32],
                pairing: None,
            };
            let table = spaceterm_client::connection::data::DataTable::new(outbox.waker());
            let (released, releases) = mpsc::channel();
            for finishing in [false, true] {
                let mut download = table.open().unwrap();
                let released = released.clone();
                std::thread::spawn(move || {
                    let ended = if finishing {
                        download.write_all(b"file bytes").unwrap();
                        download.finish()
                    } else {
                        let block = [7; 64 * 1024];
                        std::iter::repeat_with(|| download.write_all(&block))
                            .find(Result::is_err)
                            .unwrap()
                    };
                    let _ = released.send(ended.is_err());
                });
            }
            // Long enough ago that the peer already missed its liveness deadline.
            let heard = match before {
                Before::Expired => Instant::now() - Duration::from_secs(3600),
                _ => Instant::now(),
            };
            let connection = AdmittedConnection::new(peer, outbox.clone(), sync, None, heard)
                .with_transfers(crate::transfer::ConnectionTransfers::new(
                    Arc::clone(&host),
                    &peer,
                    &outbox,
                    Some(table),
                ));
            if before == Before::Stalled {
                outbox.goodbye(Fatal::Stalled).unwrap();
            }
            let (bell, _peer) = UnixStream::pair().unwrap();
            let (closed, closes) = mpsc::channel();
            let carrier = Jammed {
                peer_closed: before == Before::PeerClosed,
                data: JammedData::default(),
                closed,
                bell,
                _peer,
            };
            let service: SharedPaneService =
                Arc::new(std::sync::Mutex::new(Box::new(Counting(Arc::default()))));
            let busy = Arc::clone(&service);
            // Another connection's request keeps the service busy. In the last case the I/O
            // thread already waits for it when the revocation comes.
            let mut held = None;
            if before == Before::WaitingForService {
                held = Some(busy.lock().unwrap());
                outbox.request_publication();
            }
            let serving = std::thread::spawn(move || {
                serve(
                    Box::new(carrier),
                    connection,
                    &waker,
                    &service,
                    &AtomicBool::new(before == Before::Stopping),
                );
            });
            assert!(
                releases.recv_timeout(Duration::from_millis(100)).is_err(),
                "{before:?}: the workers wait for the carrier"
            );
            let held = held.unwrap_or_else(|| busy.lock().unwrap());
            outbox.revoke();
            for _ in 0..2 {
                assert_eq!(
                    releases.recv_timeout(limits::STALL_AFTER / 2),
                    Ok(true),
                    "{before:?}: a worker is still held"
                );
            }
            if before != Before::WaitingForService {
                let close = closes.recv_timeout(limits::STALL_AFTER / 2);
                assert_eq!(close, Ok(()), "{before:?}: the close waits for the service");
            }
            drop(held);
            serving.join().unwrap();
        }
        host.stop();
        let _ = std::fs::remove_dir_all(&uploads);
    }

    #[test]
    fn a_peer_that_never_pauses_is_served_in_bounded_turns() {
        use crate::protocol::{Acknowledge, ClientMessage, frame::encode_client};
        let dispatched = Arc::new(AtomicUsize::new(0));
        let frame = encode_client(&ClientMessage::Acknowledge(Acknowledge { sequence: 1 }))
            .unwrap()
            .frames
            .remove(0);
        let (bell, _) = UnixStream::pair().unwrap();
        let carrier = Flood {
            frame,
            sent: 0,
            dispatched: Arc::clone(&dispatched),
            bell,
        };
        let service: SharedPaneService = Arc::new(std::sync::Mutex::new(Box::new(Counting(
            Arc::clone(&dispatched),
        ))));
        let (waker, wake) = Waker::new().unwrap();
        let (sync, _) = super::super::sync::SyncWorker::spawn().unwrap();
        let connection = AdmittedConnection::new(
            super::super::service::Peer {
                client: [1; 32],
                connection: [2; 32],
                pairing: None,
            },
            super::super::outbox::Outbox::new(wake),
            sync,
            None,
            Instant::now(),
        );
        serve(
            Box::new(carrier),
            connection,
            &waker,
            &service,
            &AtomicBool::new(false),
        );
        assert_eq!(dispatched.load(Ordering::SeqCst), 4 * TURN_FRAMES);
    }
}
