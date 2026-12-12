//! A read of windows onto visible terminal text without attaching a channel to any Pane.

use super::CorePaneHost;
use super::screen_encoder::{window_colors, window_rows};
use crate::terminal::emulator::{PreviewExtent, PreviewGrid};
use crate::terminal::session::{PreviewCapture, PreviewFence};
use sha2::{Digest, Sha256};
use spaceterm_core::connection::outbox::{
    MAX_PREVIEW_REPLY_BYTES, Outbox, OutboxError, PreviewReply,
};
use spaceterm_core::connection::service::Dispatch;
use spaceterm_core::connection::sync::SyncWorker;
use spaceterm_core::hierarchy::Id;
use spaceterm_core::pane::{MAX_COLUMNS, SessionEnd};
use spaceterm_core::protocol::limits::MAX_CELL_BYTES;
use spaceterm_core::protocol::preview::{
    Anchor, Capture, MAX_WINDOW_PANES, PaneWindow, Stamp, Target, Window, WindowState,
};
use spaceterm_core::protocol::version::{self, ProtocolVersion};
use spaceterm_core::protocol::{Refusal, ReplyBody, RequestId};
use std::sync::{Arc, Mutex};

// Operating limits, not protocol bounds: tune them after measuring.
/// Most cells of one Pane's window. A wider window keeps its width and loses rows. It covers a
/// card that shows a 1,400 by 1,600 point window at 7.5 points.
const MAX_WINDOW_CELLS: usize = 72 * 1024;
/// Encoded window bytes one reply carries, filled in request order.
const REPLY_BUDGET: usize = 2 * 1024 * 1024;
/// Most bytes one window encodes to. A denser window loses rows from the bottom until it fits,
/// so the first screen of a reply, which is sent even past [`REPLY_BUDGET`], always goes out.
const MAX_WINDOW_BYTES: usize = 3 * 1024 * 1024;
/// More than any window's fields and colors, and its widest row: each cell a run of its own with
/// an inline style and the longest cell text. A window always keeps its top row.
const MAX_ROW_WINDOW_BYTES: usize = 2 * 1024 + 8 + MAX_COLUMNS as usize * (MAX_CELL_BYTES + 32);
/// What a reply holds besides its screens: each Pane's ID and state.
const MAX_STATE_BYTES: usize = MAX_WINDOW_PANES * 128;
const _: () = assert!(
    MAX_ROW_WINDOW_BYTES <= MAX_WINDOW_BYTES
        && REPLY_BUDGET <= MAX_WINDOW_BYTES
        && MAX_WINDOW_BYTES + MAX_STATE_BYTES <= MAX_PREVIEW_REPLY_BYTES
);

pub(super) enum Source<'a> {
    Missing,
    NotStarted,
    Pane(&'a CorePaneHost),
}

/// One Pane's answer before the reply is assembled.
enum Answer {
    /// Not answered yet.
    Pending,
    State(WindowState),
    /// A screen the client already holds. Only its session is kept.
    Held {
        session: Id,
    },
    /// A captured screen, kept as its encoding in an allocation of exactly its length: the
    /// memory it holds is the bytes the budget counts.
    Screen {
        session: Id,
        stamp: Stamp,
        encoded: Box<[u8]>,
    },
    /// A screen past the budget. Only its session is kept.
    Rejected {
        session: Id,
    },
}

impl Answer {
    fn screen(session: Id, stamp: Stamp, encoded: Vec<u8>) -> Self {
        Self::Screen {
            session,
            stamp,
            // An encoder's buffer grows past its length; the batch keeps only the length.
            encoded: encoded.into_boxed_slice(),
        }
    }

    /// A screen the client already holds needs no body.
    fn arrived(self, target: &Target) -> Self {
        match self {
            Self::Screen { session, stamp, .. } if target.known == Some(stamp) => {
                Self::Held { session }
            }
            answer => answer,
        }
    }

    /// An ended Terminal Session's output is never sent (ADR 0053), not even as `Unchanged`.
    fn fenced(self, fence: Fenced) -> Self {
        match self {
            Self::Held { session }
            | Self::Screen { session, .. }
            | Self::Rejected { session }
            | Self::State(WindowState::Live { session, .. }) => match fence {
                Fenced::Running => self,
                Fenced::Ended(cause) => Self::State(ended(session, cause)),
            },
            answer => answer,
        }
    }
}

/// What a live Pane's Terminal Session says when its answer is sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fenced {
    Running,
    /// Why, when this SpaceTerm Core saw it.
    Ended(Option<SessionEnd>),
}

impl Fenced {
    fn of(fence: Option<&PreviewFence>) -> Self {
        match fence {
            Some(fence) if fence.ended() => Self::Ended(cause(fence)),
            _ => Self::Running,
        }
    }
}

/// Why the session behind `fence` ended, as a claim's `Restored::session_ended` would say.
fn cause(fence: &PreviewFence) -> Option<SessionEnd> {
    fence.exit().and_then(super::pane_host::kept_exit)
}

fn ended(session: Id, cause: Option<SessionEnd>) -> WindowState {
    WindowState::EndedWithCause {
        session: Some(session),
        cause,
    }
}

/// Rejects every screen the budget already rules out. Captured screens fill `budget` encoded
/// bytes in request order up to the first that doesn't fit, and every screen from there is
/// rejected. The first screen is sent even past `budget`. A screen counts against the budget even
/// if its session ends before the reply is assembled.
///
/// A Pane that hasn't answered can only add a screen ahead of later ones, which leaves them less
/// room, so a screen rejected here stays rejected. A batch waiting on a slow Pane therefore holds
/// at most its first screen and `budget` bytes of later ones.
fn fit(answers: &mut [Answer], budget: usize) {
    let mut first = true;
    let mut used = 0;
    let mut full = false;
    for answer in answers {
        match answer {
            Answer::Rejected { .. } => full = true,
            Answer::Screen {
                session, encoded, ..
            } => {
                used += encoded.len();
                if first {
                    first = false;
                } else if full || used > budget {
                    *answer = Answer::Rejected { session: *session };
                    full = true;
                }
            }
            Answer::Pending | Answer::State(_) | Answer::Held { .. } => {}
        }
    }
}

/// A reply is owed even when some of the Panes' workers end before handling the read.
struct Batch {
    reply: PreviewReply,
    /// The work version the connection's admission selected.
    work: ProtocolVersion,
    targets: Vec<Target>,
    answers: Mutex<Vec<Answer>>,
    /// Each live Pane's Terminal Session, which may end while the batch waits on another Pane.
    fences: Mutex<Vec<Option<PreviewFence>>>,
}

impl Batch {
    fn record(&self, index: usize, answer: Answer) {
        let mut answers = self.answers.lock().unwrap_or_else(|e| e.into_inner());
        answers[index] = answer.arrived(&self.targets[index]);
        fit(&mut answers, REPLY_BUDGET);
    }

    /// Sends the reply, and checks its sessions again until the carrier accepts its first frame,
    /// so one that ended while the reply waited is never sent as live.
    fn send(self) {
        let answers = self.answers.into_inner().unwrap_or_else(|e| e.into_inner());
        let fences = self.fences.into_inner().unwrap_or_else(|e| e.into_inner());
        let fenced = fences
            .iter()
            .map(|fence| Fenced::of(fence.as_ref()))
            .collect::<Vec<_>>();
        let work = self.work;
        match windows(self.targets, answers, &fenced, REPLY_BUDGET) {
            Ok(windows) => {
                let unsent = Unsent::of(&windows, fences, work);
                self.reply.send_rechecked(
                    Ok(ReplyBody::PanePreviewWindows(at(windows, work))),
                    move || unsent.recheck(),
                );
            }
            Err(refusal) => self.reply.send(Err(refusal)),
        }
    }
}

fn at(windows: Vec<PaneWindow>, work: ProtocolVersion) -> Vec<PaneWindow> {
    windows
        .into_iter()
        .map(|window| PaneWindow {
            pane: window.pane,
            state: window.state.at(work),
        })
        .collect()
}

/// A queued reply's states, so a session that ends before the reply is written is never sent as
/// live. It keeps no screen, except in a work 3.4 reply that answers a Pane as ended without a
/// cause yet: the cause may arrive while the reply waits, and the reply then goes out with it and
/// with every screen it had.
struct Unsent {
    windows: Vec<PaneWindow>,
    /// The fence of each Pane the reply sends as live, or, at work 3.4 and later, as ended
    /// without a cause yet.
    fences: Vec<Option<PreviewFence>>,
    work: ProtocolVersion,
}

impl Unsent {
    fn of(
        windows: &[PaneWindow],
        fences: Vec<Option<PreviewFence>>,
        work: ProtocolVersion,
    ) -> Self {
        let causes = version::ended_causes(work);
        let fences: Vec<_> = windows
            .iter()
            .zip(fences)
            .map(|(window, fence)| {
                fence.filter(|_| match window.state {
                    WindowState::Live { .. } => true,
                    WindowState::EndedWithCause { cause: None, .. } => causes,
                    _ => false,
                })
            })
            .collect();
        let awaits_cause = windows.iter().zip(&fences).any(|(window, fence)| {
            fence.is_some() && matches!(window.state, WindowState::EndedWithCause { .. })
        });
        Self {
            windows: match awaits_cause {
                true => windows.to_vec(),
                false => without_screens(windows.iter().cloned()),
            },
            fences,
            work,
        }
    }

    /// The reply to send instead, when a session it sends as live has ended, or one it sends as
    /// ended has said why since. A live session that ended takes every screen out of the reply;
    /// a cause alone changes only its own Pane. The outbox may ask again while the carrier
    /// refuses the reply's first frame.
    fn recheck(&self) -> Option<ReplyBody> {
        let fenced = self
            .fences
            .iter()
            .map(|fence| Fenced::of(fence.as_ref()))
            .collect::<Vec<_>>();
        if !fenced.iter().any(|fence| matches!(fence, Fenced::Ended(_))) {
            return None;
        }
        let live_ended = self.windows.iter().zip(&fenced).any(|(window, fence)| {
            matches!(
                (&window.state, fence),
                (WindowState::Live { .. }, Fenced::Ended(_))
            )
        });
        let windows = match live_ended {
            true => without_screens(self.windows.iter().cloned()),
            false => self.windows.clone(),
        };
        amended(windows, &fenced)
            .map(|windows| ReplyBody::PanePreviewWindows(at(windows, self.work)))
    }
}

/// `windows` with every captured screen `Unavailable`, so the client reads those Panes again.
fn without_screens(windows: impl Iterator<Item = PaneWindow>) -> Vec<PaneWindow> {
    windows
        .map(|window| PaneWindow {
            pane: window.pane,
            state: match window.state {
                WindowState::Live {
                    session,
                    capture: Capture::Screen(_),
                } => WindowState::Live {
                    session,
                    capture: Capture::Unavailable,
                },
                state => state,
            },
        })
        .collect()
}

/// `unsent` with each live Pane whose session `fenced` says ended answering `Ended`, and each
/// ended Pane without a cause taking the cause `fenced` now knows, or `None` when nothing
/// changed. Other Panes keep their state.
fn amended(unsent: Vec<PaneWindow>, fenced: &[Fenced]) -> Option<Vec<PaneWindow>> {
    let mut changed = false;
    let windows = unsent
        .into_iter()
        .zip(fenced)
        .map(|(window, fence)| match (&window.state, fence) {
            (WindowState::Live { session, .. }, Fenced::Ended(cause)) => {
                changed = true;
                PaneWindow {
                    pane: window.pane,
                    state: ended(*session, *cause),
                }
            }
            (
                WindowState::EndedWithCause {
                    session,
                    cause: None,
                },
                Fenced::Ended(Some(cause)),
            ) => {
                changed = true;
                PaneWindow {
                    pane: window.pane,
                    state: WindowState::EndedWithCause {
                        session: *session,
                        cause: Some(*cause),
                    },
                }
            }
            _ => window,
        })
        .collect();
    changed.then_some(windows)
}

/// Answers each Pane in request order, or fails when a Pane was never answered. Screens are
/// chosen by [`fit`] before the Panes whose sessions `fenced` says ended answer `Ended`, so the
/// answers alone decide the reply, whatever order the Panes answered in. A screen the client
/// holds is `Unchanged`.
fn windows(
    targets: Vec<Target>,
    mut answers: Vec<Answer>,
    fenced: &[Fenced],
    budget: usize,
) -> Result<Vec<PaneWindow>, Refusal> {
    fit(&mut answers, budget);
    targets
        .into_iter()
        .zip(answers)
        .zip(fenced)
        .map(|((target, answer), fence)| {
            let live = |session, capture| WindowState::Live { session, capture };
            let state = match answer.fenced(*fence) {
                Answer::Pending => return Err(Refusal::Failed),
                Answer::State(state) => state,
                Answer::Held { session } => live(session, Capture::Unchanged),
                Answer::Rejected { session } => live(session, Capture::Unavailable),
                Answer::Screen {
                    session, encoded, ..
                } => live(
                    session,
                    Window::decode(&encoded).map_or(Capture::Unavailable, Capture::Screen),
                ),
            };
            Ok(PaneWindow {
                pane: target.pane,
                state,
            })
        })
        .collect()
}

/// Reads `targets`. A connection already holding its most preview replies is refused with
/// `Capacity`, which the client can retry.
pub(super) fn read<'a>(
    targets: Vec<Target>,
    source: impl Fn(Id) -> Source<'a>,
    request: RequestId,
    outbox: &Outbox,
    sync: &SyncWorker,
) -> Dispatch {
    let reply = match outbox.preview_reply(request) {
        Ok(reply) => reply,
        Err(OutboxError::Capacity) => return Dispatch::reply(Err(Refusal::Capacity)),
        Err(_) => return Dispatch::reply(Err(Refusal::Failed)),
    };
    let batch = Arc::new(Batch {
        reply,
        work: outbox.work(),
        answers: Mutex::new((0..targets.len()).map(|_| Answer::Pending).collect()),
        fences: Mutex::new(vec![None; targets.len()]),
        targets,
    });
    for (index, target) in batch.targets.iter().copied().enumerate() {
        let pane = match source(target.pane) {
            Source::Missing => {
                batch.record(index, Answer::State(WindowState::Missing));
                continue;
            }
            Source::NotStarted => {
                batch.record(index, Answer::State(WindowState::NotStarted));
                continue;
            }
            Source::Pane(pane) => pane,
        };
        if let Some(session) = pane.preview_cleared {
            // End All Sessions leaves the cause of a Pane it ended no Session in.
            let cause = pane
                .dormant
                .map_or(SessionEnd::EndAllSessions, |dormant| dormant.end);
            batch.record(index, Answer::State(ended(session, Some(cause))));
        } else if let Some(live) = &pane.pane {
            let session = live.target.session;
            let fence = live.runtime.preview_fence();
            batch.fences.lock().unwrap_or_else(|e| e.into_inner())[index] = Some(fence.clone());
            // Each anchor reads its own part of the grid.
            let Anchor::TopLeft = target.anchor;
            let extent = PreviewExtent {
                columns: target.columns,
                rows: target.rows,
                max_cells: MAX_WINDOW_CELLS,
            };
            let result = live.runtime.read_preview(extent, {
                let batch = Arc::clone(&batch);
                move |capture| {
                    batch.record(index, captured(session, capture, &fence));
                    if let Some(batch) = Arc::into_inner(batch) {
                        batch.send();
                    }
                }
            });
            if result.is_err() {
                // Another read of this Terminal Session is waiting.
                let busy = WindowState::Live {
                    session,
                    capture: Capture::Unavailable,
                };
                batch.record(index, Answer::State(busy));
            }
        } else if let Some(dormant) = &pane.dormant {
            let state = WindowState::EndedWithCause {
                session: dormant.session.map(|target| target.session),
                cause: Some(dormant.end),
            };
            batch.record(index, Answer::State(state));
        } else {
            batch.record(index, Answer::State(WindowState::NotStarted));
        }
    }
    // The last owner replies. If everything settled immediately, the sync worker encodes it
    // without holding the service lock. Otherwise the last terminal worker replies.
    if let Some(batch) = Arc::into_inner(batch) {
        let reply = batch.reply.clone();
        if sync.submit(move || batch.send()).is_err() {
            reply.send(Err(Refusal::Failed));
        }
    }
    Dispatch::Deferred
}

fn captured(session: Id, capture: PreviewCapture, fence: &PreviewFence) -> Answer {
    let unavailable = Answer::State(WindowState::Live {
        session,
        capture: Capture::Unavailable,
    });
    match capture {
        PreviewCapture::Live(Some(grid)) => match window(&grid) {
            Some((stamp, encoded)) if encoded.len() <= MAX_WINDOW_BYTES => {
                Answer::screen(session, stamp, encoded)
            }
            _ => unavailable,
        },
        PreviewCapture::Live(None) => unavailable,
        PreviewCapture::Ended => Answer::State(ended(session, cause(fence))),
    }
}

/// The window's stamp and encoding. Its stamp hashes the window's own encoding, so equal stamps
/// mean equal windows. Clients treat the stamp as opaque, so a later Core may derive it otherwise.
fn window(grid: &PreviewGrid) -> Option<(Stamp, Vec<u8>)> {
    stamped(Window {
        stamp: Stamp(0),
        source_columns: grid.source_columns,
        source_rows: grid.source_rows,
        columns: grid.columns,
        row_count: grid.rows.len() as u16,
        colors: window_colors(&grid.colors),
        reversed: grid.reversed,
        rows: window_rows(
            grid.rows
                .iter()
                .map(|(row, wrapped)| (row.as_ref(), *wrapped)),
            grid.columns,
        ),
    })
}

/// `window` within [`MAX_WINDOW_BYTES`], stamped, and its encoding.
fn stamped(mut window: Window) -> Option<(Stamp, Vec<u8>)> {
    if !window.cut_to(MAX_WINDOW_BYTES) {
        return None;
    }
    let digest = Sha256::digest(window.encoded().ok()?);
    let mut stamp = [0; 8];
    stamp.copy_from_slice(&digest[..8]);
    window.stamp = Stamp(u64::from_le_bytes(stamp));
    Some((window.stamp, window.encoded().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use spaceterm_core::pane::Color;
    use spaceterm_core::protocol::screen::{Cells, Colors, Row, Run, Style, StyleRef, flags};
    use spaceterm_core::protocol::version::WORK;

    fn target(pane: u8, known: Option<Stamp>) -> Target {
        Target {
            pane: [pane; 32],
            anchor: Anchor::TopLeft,
            columns: 80,
            rows: 24,
            known,
        }
    }

    fn colors() -> Colors {
        Colors {
            foreground: [0; 3],
            background: [0; 3],
            cursor: [0; 3],
            cursor_text: [0; 3],
            palette: vec![[255; 3]; 256],
            foreground_overridden: true,
            background_overridden: true,
            cursor_overridden: true,
            palette_overrides: [u64::MAX; 4],
        }
    }

    /// A captured screen of `rows`, for the Pane whose session is `[pane; 32]`.
    fn captured_screen(pane: u8, stamp: u64, rows: Vec<Row>) -> Answer {
        let window = Window {
            stamp: Stamp(stamp),
            source_columns: 512,
            source_rows: 256,
            columns: 512,
            row_count: 256,
            colors: colors(),
            reversed: false,
            rows,
        };
        Answer::screen([pane; 32], window.stamp, window.encoded().unwrap())
    }

    fn screen(stamp: u64) -> Answer {
        captured_screen(stamp as u8, stamp, Vec::new())
    }

    /// A screen whose one row holds `text` bytes.
    fn sized(pane: u8, text: usize) -> Answer {
        captured_screen(
            pane,
            u64::from(pane),
            vec![Row {
                index: 0,
                wrapped: false,
                runs: vec![Run {
                    style: StyleRef::Default,
                    link: None,
                    text: "x".repeat(text),
                    cells: Cells::Narrow,
                }],
            }],
        )
    }

    /// The memory a screen's encoding holds: its whole allocation, not only its length.
    fn bytes(answer: &Answer) -> usize {
        match answer {
            Answer::Screen { encoded, .. } => std::mem::size_of_val::<[u8]>(encoded),
            _ => 0,
        }
    }

    fn captures(windows: &[PaneWindow]) -> Vec<Option<&'static str>> {
        windows
            .iter()
            .map(|window| match &window.state {
                WindowState::Live { capture, .. } => Some(match capture {
                    Capture::Unavailable => "unavailable",
                    Capture::Unchanged => "unchanged",
                    Capture::Screen(_) => "screen",
                }),
                WindowState::EndedWithCause { .. } => Some("ended"),
                _ => None,
            })
            .collect()
    }

    /// Records `arrivals` in their order as a batch does, then assembles the reply with the
    /// sessions of the Panes in `ended` ended.
    fn assemble(
        targets: &[Target],
        arrivals: Vec<(usize, Answer)>,
        ended: &[usize],
        budget: usize,
    ) -> Vec<PaneWindow> {
        let mut answers: Vec<_> = targets.iter().map(|_| Answer::Pending).collect();
        for (index, answer) in arrivals {
            answers[index] = answer.arrived(&targets[index]);
            fit(&mut answers, budget);
        }
        let fenced = (0..targets.len())
            .map(|index| {
                if ended.contains(&index) {
                    Fenced::Ended(None)
                } else {
                    Fenced::Running
                }
            })
            .collect::<Vec<_>>();
        windows(targets.to_vec(), answers, &fenced, budget).unwrap()
    }

    #[test]
    fn screens_fill_the_budget_in_order_and_the_first_is_always_sent() {
        let one = bytes(&screen(2));
        let read = |budget| {
            let targets = [
                target(1, Some(Stamp(1))),
                target(2, None),
                target(3, Some(Stamp(9))),
                target(4, None),
                target(5, None),
            ];
            let arrivals = vec![
                (0, screen(1)),
                (1, screen(2)),
                (2, screen(3)),
                (3, Answer::State(WindowState::NotStarted)),
                (4, screen(5)),
            ];
            assemble(&targets, arrivals, &[], budget)
        };
        let none = read(0);
        assert_eq!(
            none.iter().map(|window| window.pane[0]).collect::<Vec<_>>(),
            [1, 2, 3, 4, 5]
        );
        assert_eq!(
            captures(&none),
            [
                Some("unchanged"),
                Some("screen"),
                Some("unavailable"),
                None,
                Some("unavailable")
            ]
        );
        assert_eq!(none[3].state, WindowState::NotStarted);
        assert_eq!(
            captures(&read(2 * one)),
            [
                Some("unchanged"),
                Some("screen"),
                Some("screen"),
                None,
                Some("unavailable")
            ]
        );
        assert!(
            windows(
                vec![target(1, None)],
                vec![Answer::Pending],
                &[Fenced::Running],
                0
            )
            .is_err(),
            "a Pane never answered fails the read"
        );
    }

    /// The reply depends on the answers in request order, never on which Pane answered first.
    /// A screen counts against the budget even when its session ends before the reply is sent.
    #[test]
    fn the_reply_is_decided_in_request_order_whatever_order_panes_answer_in() {
        let targets = [target(1, None), target(2, None), target(3, None)];
        let (a, b, c) = (|| sized(1, 6000), || sized(2, 4000), || sized(3, 1000));
        // The first and the third fit, the second does not, so nothing after it is sent.
        let budget = bytes(&a()) + bytes(&c());
        let first_only = [Some("screen"), Some("unavailable"), Some("unavailable")];
        for arrivals in [
            vec![(0, a()), (1, b()), (2, c())],
            vec![(0, a()), (2, c()), (1, b())],
            vec![(2, c()), (1, b()), (0, a())],
            vec![(1, b()), (2, c()), (0, a())],
        ] {
            assert_eq!(
                captures(&assemble(&targets, arrivals, &[], budget)),
                first_only
            );
        }
        let ended = [Some("ended"), Some("unavailable"), Some("unavailable")];
        for arrivals in [
            vec![(0, a()), (1, b()), (2, c())],
            vec![(2, c()), (1, b()), (0, a())],
        ] {
            assert_eq!(captures(&assemble(&targets, arrivals, &[0], budget)), ended);
        }
    }

    /// While one Pane waits, the batch holds at most its first screen and the budget's worth of
    /// later ones, however many dense screens the other Panes send.
    #[test]
    fn a_delayed_pane_leaves_the_batch_holding_one_reply_of_dense_screens() {
        // Every cell its own run in its own style: the most a window's rows can hold per cell.
        let dense_rows = (0..(MAX_WINDOW_CELLS / 512) as u16)
            .map(|index| Row {
                index,
                wrapped: false,
                runs: (0..512u16)
                    .map(|column| Run {
                        style: StyleRef::Inline(Style {
                            foreground: Color::Rgb([column as u8, index as u8, 1]),
                            background: Color::Rgb([1, column as u8, index as u8]),
                            underline_color: Color::Rgb([index as u8, 1, column as u8]),
                            flags: flags::INVERSE | flags::OVERLINE,
                            underline: 1,
                        }),
                        link: None,
                        text: "x".into(),
                        cells: Cells::Explicit(vec![1]),
                    })
                    .collect(),
            })
            .collect::<Vec<_>>();
        let dense = |pane| captured_screen(pane, u64::from(pane), dense_rows.clone());
        let window = bytes(&dense(0));
        assert!(window * 4 > REPLY_BUDGET, "each window is dense: {window}");

        let targets: Vec<_> = (0..MAX_WINDOW_PANES as u8)
            .map(|pane| target(pane, None))
            .collect();
        // Pane 0 waits on synchronized output while every other Pane answers.
        let mut answers: Vec<_> = targets.iter().map(|_| Answer::Pending).collect();
        for pane in 1..MAX_WINDOW_PANES {
            answers[pane] = dense(pane as u8);
            fit(&mut answers, REPLY_BUDGET);
            // The first screen is sent even past the budget, so the batch may hold it and one
            // budget of later screens.
            let held: usize = answers.iter().map(bytes).sum();
            assert!(
                held <= window + REPLY_BUDGET,
                "after Pane {pane} the batch holds {held} bytes"
            );
        }
        let held = answers
            .iter()
            .filter(|answer| matches!(answer, Answer::Screen { .. }))
            .count();
        assert_eq!(held, REPLY_BUDGET / window);

        // Pane 0 answers last, and the reply is the same as if it had answered first.
        answers[0] = dense(0);
        let fenced = vec![Fenced::Running; targets.len()];
        let late = windows(targets.clone(), answers, &fenced, REPLY_BUDGET).unwrap();
        let mut arrivals = vec![(0, dense(0))];
        arrivals.extend((1..MAX_WINDOW_PANES).map(|pane| (pane, dense(pane as u8))));
        let early = assemble(&targets, arrivals, &[], REPLY_BUDGET);
        assert_eq!(late, early);
        let sent = captures(&late)
            .iter()
            .filter(|capture| **capture == Some("screen"))
            .count();
        assert_eq!(sent, REPLY_BUDGET / window);
    }

    /// A window as dense as the Core can capture, every cell its own run in an inline style
    /// with the longest cell text.
    fn densest(columns: u16, rows: u16) -> Window {
        let style = StyleRef::Inline(Style {
            foreground: Color::Rgb([255; 3]),
            background: Color::Rgb([255; 3]),
            underline_color: Color::Rgb([255; 3]),
            flags: flags::INVERSE | flags::STRIKETHROUGH | flags::OVERLINE,
            underline: 5,
        });
        let cell = "\u{1f600}".repeat(MAX_CELL_BYTES / 4);
        Window {
            stamp: Stamp(0),
            source_columns: columns,
            source_rows: rows,
            columns,
            row_count: rows,
            colors: colors(),
            reversed: true,
            rows: (0..rows)
                .map(|index| Row {
                    index,
                    wrapped: true,
                    runs: (0..columns)
                        .map(|_| Run {
                            style,
                            link: None,
                            text: cell.clone(),
                            cells: Cells::Explicit(vec![MAX_CELL_BYTES as u16]),
                        })
                        .collect(),
                })
                .collect(),
        }
    }

    /// A window at the cell limit that encodes past [`MAX_WINDOW_BYTES`] loses rows from the
    /// bottom until it fits, so the first screen always goes out and no reply passes
    /// [`MAX_PREVIEW_REPLY_BYTES`]. A window that fits, and the widest row alone, stay whole.
    #[test]
    fn the_densest_window_loses_rows_to_fit_the_bound_every_reply_keeps() {
        let columns = (MAX_WINDOW_CELLS / usize::from(spaceterm_core::pane::MAX_ROWS)) as u16;
        let rows = spaceterm_core::pane::MAX_ROWS;
        let window = densest(columns, rows);
        assert!(window.encoded().unwrap().len() > MAX_WINDOW_BYTES);
        let (stamp, encoded) = stamped(window).unwrap();
        assert!(encoded.len() <= MAX_WINDOW_BYTES);
        let sent = Window::decode(&encoded).unwrap();
        assert_eq!(sent.stamp, stamp);
        assert_eq!(sent.columns, columns, "the window keeps its width");
        assert!(sent.row_count > 1 && sent.row_count < rows);
        assert_eq!(sent.rows.len(), usize::from(sent.row_count));

        let (_, encoded) = stamped(densest(columns, 8)).unwrap();
        assert_eq!(Window::decode(&encoded).unwrap().row_count, 8);
        let (_, encoded) = stamped(densest(MAX_COLUMNS, 1)).unwrap();
        assert_eq!(Window::decode(&encoded).unwrap().row_count, 1);
    }

    /// The phone reads as much of each Pane as fits its own window at a card's 7.5 point text:
    /// a column half the font size wide, a row 1.2 times as tall, each count rounded up to a
    /// multiple of 8, as `previewSize` in spaceterm-mobile asks.
    #[test]
    fn a_large_tablet_window_at_the_smallest_card_text_fits_one_window() {
        let count = |points: f64, cell: f64| ((points / cell / 8.0).ceil() * 8.0) as usize;
        let cells = count(1400.0, 7.5 * 0.5) * count(1600.0, 7.5 * 1.2);
        assert!(cells <= MAX_WINDOW_CELLS, "{cells} cells");
    }

    /// A reply still queued when a session in it ends answers that Pane `Ended` with its cause
    /// instead, and sends no screen at all. A reply whose sessions all still run goes out as it
    /// is.
    #[test]
    fn a_session_that_ends_while_its_reply_waits_is_not_sent_as_live() {
        let live = |pane: u8, capture| PaneWindow {
            pane: [pane; 32],
            state: WindowState::Live {
                session: [pane; 32],
                capture,
            },
        };
        let Answer::Screen { encoded, .. } = sized(1, 10) else {
            unreachable!()
        };
        let screen = || Capture::Screen(Window::decode(&encoded).unwrap());
        let windows = vec![
            live(1, screen()),
            live(2, Capture::Unchanged),
            live(3, screen()),
            PaneWindow {
                pane: [4; 32],
                state: WindowState::NotStarted,
            },
        ];
        let unsent = Unsent::of(&windows, vec![None, None, None, None], WORK).windows;
        assert_eq!(
            captures(&unsent),
            [
                Some("unavailable"),
                Some("unchanged"),
                Some("unavailable"),
                None
            ],
            "a queued reply keeps none of its screens twice"
        );
        assert_eq!(amended(unsent.clone(), &[Fenced::Running; 4]), None);

        let exited = Some(SessionEnd::Exited { code: 1 });
        let fenced = [
            Fenced::Running,
            Fenced::Ended(exited),
            Fenced::Running,
            Fenced::Ended(None),
        ];
        let sent = amended(unsent, &fenced).unwrap();
        assert_eq!(
            captures(&sent),
            [
                Some("unavailable"),
                Some("ended"),
                Some("unavailable"),
                None
            ]
        );
        assert_eq!(
            sent[1].state,
            WindowState::EndedWithCause {
                session: Some([2; 32]),
                cause: exited,
            }
        );
        assert_eq!(sent[3].state, WindowState::NotStarted);
        // A work 3.3 connection receives the ended Pane without its cause.
        let older = ProtocolVersion { major: 3, minor: 3 };
        assert_eq!(
            at(sent, older)[1].state,
            WindowState::Ended {
                session: Some([2; 32])
            }
        );
    }

    /// A reply that answers a Pane ended before its session said why sends the cause it gives
    /// while the reply waits to be written, and keeps every other Pane's screen. A work 3.3
    /// reply carries no cause to wait for.
    #[test]
    fn a_cause_given_while_an_ended_reply_waits_reaches_the_wire() {
        use crate::terminal::session::TerminalSessionExit;
        use spaceterm_core::protocol::frame::Assembler;
        use spaceterm_core::protocol::{CoreMessage, RawFrame};

        let Answer::Screen { encoded, .. } = sized(1, 10) else {
            unreachable!()
        };
        let live = PaneWindow {
            pane: [1; 32],
            state: WindowState::Live {
                session: [1; 32],
                capture: Capture::Screen(Window::decode(&encoded).unwrap()),
            },
        };
        let windows = vec![
            live.clone(),
            PaneWindow {
                pane: [2; 32],
                state: ended([2; 32], None),
            },
        ];
        let (fence, exit) = PreviewFence::stopped_for_test();
        let older = ProtocolVersion { major: 3, minor: 3 };
        assert!(Unsent::of(&windows, vec![None, Some(fence.clone())], older).fences[1].is_none());

        let outbox = Outbox::new(Arc::new(|| {}), WORK);
        outbox.begin(RequestId(1)).unwrap();
        let unsent = Unsent::of(&windows, vec![None, Some(fence)], WORK);
        outbox.preview_reply(RequestId(1)).unwrap().send_rechecked(
            Ok(ReplyBody::PanePreviewWindows(at(windows.clone(), WORK))),
            move || unsent.recheck(),
        );
        exit(TerminalSessionExit::ExitCode(3));

        let mut assembler = Assembler::default();
        let mut sent = None;
        while let Some((frame, _)) = outbox.next_frame() {
            if let Some(CoreMessage::Reply(reply)) =
                assembler.core(RawFrame::parse(&frame).unwrap()).unwrap()
            {
                sent = Some(reply.result);
            }
        }
        let Some(Ok(ReplyBody::PanePreviewWindows(sent))) = sent else {
            panic!("expected a preview: {sent:?}");
        };
        assert_eq!(
            sent,
            [
                live,
                PaneWindow {
                    pane: [2; 32],
                    state: ended([2; 32], Some(SessionEnd::Exited { code: 3 })),
                }
            ]
        );

        // A live session that ends still takes every screen out of such a reply.
        let (ending, _) = PreviewFence::stopped_for_test();
        let (waiting, _) = PreviewFence::stopped_for_test();
        let mut three = windows;
        three.insert(
            0,
            PaneWindow {
                pane: [3; 32],
                state: WindowState::Live {
                    session: [3; 32],
                    capture: Capture::Unavailable,
                },
            },
        );
        let unsent = Unsent::of(&three, vec![Some(ending), None, Some(waiting)], WORK);
        let Some(ReplyBody::PanePreviewWindows(sent)) = unsent.recheck() else {
            panic!("the ended live session changes the reply");
        };
        assert_eq!(
            captures(&sent),
            [Some("ended"), Some("unavailable"), Some("ended")]
        );
    }

    /// A screen captured before its session ended answers `Ended` with the cause the session
    /// gave, not with the screen.
    #[test]
    fn an_ended_session_answers_with_its_cause() {
        let signaled = Fenced::Ended(Some(SessionEnd::Signaled));
        for answer in [
            screen(1),
            Answer::Held { session: [1; 32] },
            Answer::Rejected { session: [1; 32] },
        ] {
            let Answer::State(state) = answer.fenced(signaled) else {
                panic!("an ended session's answer stays");
            };
            assert_eq!(
                state,
                WindowState::EndedWithCause {
                    session: Some([1; 32]),
                    cause: Some(SessionEnd::Signaled),
                }
            );
        }
        assert!(matches!(
            screen(1).fenced(Fenced::Running),
            Answer::Screen { .. }
        ));
    }
}
