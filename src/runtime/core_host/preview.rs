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
use spaceterm_core::pane::MAX_ROWS;
use spaceterm_core::protocol::limits::MAX_CELL_BYTES;
use spaceterm_core::protocol::preview::{
    Anchor, Capture, MAX_WINDOW_PANES, PaneWindow, Stamp, Target, Window, WindowState,
};
use spaceterm_core::protocol::{Refusal, ReplyBody, RequestId};
use std::sync::{Arc, Mutex};

// Operating limits, not protocol bounds: tune them after measuring.
/// Most cells of one Pane's window. A wider window keeps its width and loses rows.
const MAX_WINDOW_CELLS: usize = 32 * 1024;
/// Encoded window bytes one reply carries, filled in request order.
const REPLY_BUDGET: usize = 2 * 1024 * 1024;
/// More than any window encodes to: its fields and colors, each row's header, and each cell as
/// a run of its own with an inline style and the longest cell text. The first screen of a reply
/// is sent even past [`REPLY_BUDGET`] when it is within this, so every read makes progress.
const MAX_WINDOW_BYTES: usize =
    2 * 1024 + MAX_ROWS as usize * 8 + MAX_WINDOW_CELLS * (MAX_CELL_BYTES + 32);
/// What a reply holds besides its screens: each Pane's ID and state.
const MAX_STATE_BYTES: usize = MAX_WINDOW_PANES * 128;
const _: () = assert!(
    REPLY_BUDGET <= MAX_WINDOW_BYTES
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
    fn fenced(self, ended: bool) -> Self {
        match self {
            Self::Held { session }
            | Self::Screen { session, .. }
            | Self::Rejected { session }
            | Self::State(WindowState::Live { session, .. })
                if ended =>
            {
                Self::State(WindowState::Ended {
                    session: Some(session),
                })
            }
            answer => answer,
        }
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

    fn result(self) -> Result<ReplyBody, Refusal> {
        let answers = self.answers.into_inner().unwrap_or_else(|e| e.into_inner());
        let fences = self.fences.into_inner().unwrap_or_else(|e| e.into_inner());
        let ended = fences
            .iter()
            .map(|fence| fence.as_ref().is_some_and(PreviewFence::ended))
            .collect::<Vec<_>>();
        windows(self.targets, answers, &ended, REPLY_BUDGET).map(ReplyBody::PanePreviewWindows)
    }

    fn send(self) {
        self.reply.clone().send(self.result());
    }
}

/// Answers each Pane in request order, or fails when a Pane was never answered. Screens are
/// chosen by [`fit`] before the Panes whose sessions `ended` answer `Ended`, so the answers alone
/// decide the reply, whatever order the Panes answered in. A screen the client holds is
/// `Unchanged`.
fn windows(
    targets: Vec<Target>,
    mut answers: Vec<Answer>,
    ended: &[bool],
    budget: usize,
) -> Result<Vec<PaneWindow>, Refusal> {
    fit(&mut answers, budget);
    targets
        .into_iter()
        .zip(answers)
        .zip(ended)
        .map(|((target, answer), ended)| {
            let live = |session, capture| WindowState::Live { session, capture };
            let state = match answer.fenced(*ended) {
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
            let ended = WindowState::Ended {
                session: Some(session),
            };
            batch.record(index, Answer::State(ended));
        } else if let Some(live) = &pane.pane {
            let session = live.target.session;
            batch.fences.lock().unwrap_or_else(|e| e.into_inner())[index] =
                Some(live.runtime.preview_fence());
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
                    batch.record(index, captured(session, capture));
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
            let ended = WindowState::Ended {
                session: dormant.session.map(|target| target.session),
            };
            batch.record(index, Answer::State(ended));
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

fn captured(session: Id, capture: PreviewCapture) -> Answer {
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
        PreviewCapture::Ended => Answer::State(WindowState::Ended {
            session: Some(session),
        }),
    }
}

/// The window's stamp and encoding. Its stamp hashes the window's own encoding, so equal stamps
/// mean equal windows. Clients treat the stamp as opaque, so a later Core may derive it otherwise.
fn window(grid: &PreviewGrid) -> Option<(Stamp, Vec<u8>)> {
    let mut window = Window {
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
    };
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
                WindowState::Ended { .. } => Some("ended"),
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
        let ended = (0..targets.len())
            .map(|index| ended.contains(&index))
            .collect::<Vec<_>>();
        windows(targets.to_vec(), answers, &ended, budget).unwrap()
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
            windows(vec![target(1, None)], vec![Answer::Pending], &[false], 0).is_err(),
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
        let ended = vec![false; targets.len()];
        let late = windows(targets.clone(), answers, &ended, REPLY_BUDGET).unwrap();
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

    /// Every window the Core can capture fits [`MAX_WINDOW_BYTES`], so the first screen always
    /// goes out and no reply passes [`MAX_PREVIEW_REPLY_BYTES`].
    #[test]
    fn the_densest_window_fits_the_bound_every_reply_keeps() {
        let style = StyleRef::Inline(Style {
            foreground: Color::Rgb([255; 3]),
            background: Color::Rgb([255; 3]),
            underline_color: Color::Rgb([255; 3]),
            flags: flags::INVERSE | flags::STRIKETHROUGH | flags::OVERLINE,
            underline: 5,
        });
        let cell = "\u{1f600}".repeat(MAX_CELL_BYTES / 4);
        let columns = (MAX_WINDOW_CELLS / usize::from(MAX_ROWS)) as u16;
        let window = Window {
            stamp: Stamp(u64::MAX),
            source_columns: columns,
            source_rows: MAX_ROWS,
            columns,
            row_count: MAX_ROWS,
            colors: colors(),
            reversed: true,
            rows: (0..MAX_ROWS)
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
        };
        assert!(window.encoded().unwrap().len() <= MAX_WINDOW_BYTES);
    }
}
