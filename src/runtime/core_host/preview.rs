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
    Screen {
        session: Id,
        window: Window,
        /// The window's encoded size.
        bytes: usize,
    },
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
    /// Records one Pane's answer and drops every screen the reply can already tell it won't
    /// send, so a batch waiting on a slow Pane holds no more than one reply's screens.
    fn record(&self, index: usize, answer: Answer) {
        let mut answers = self.answers.lock().unwrap_or_else(|e| e.into_inner());
        answers[index] = answer;
        fit(&self.targets, &mut answers, REPLY_BUDGET);
    }

    fn result(self) -> Result<ReplyBody, Refusal> {
        let mut answers = self.answers.into_inner().unwrap_or_else(|e| e.into_inner());
        let fences = self.fences.into_inner().unwrap_or_else(|e| e.into_inner());
        for (answer, fence) in answers.iter_mut().zip(fences) {
            if let Answer::Screen { session, .. } = answer
                && fence.is_some_and(|fence| fence.ended())
            {
                *answer = Answer::State(WindowState::Ended {
                    session: Some(*session),
                });
            }
        }
        windows(self.targets, answers, REPLY_BUDGET).map(ReplyBody::PanePreviewWindows)
    }

    fn send(self) {
        self.reply.clone().send(self.result());
    }
}

/// Settles what the answers so far already decide. A screen the client holds is `Unchanged`.
/// Screens fill `budget` encoded bytes in request order up to the first that doesn't fit, and
/// every screen from there is `Unavailable`. The first screen in request order is sent even past
/// `budget` when it is within [`MAX_WINDOW_BYTES`]. A later answer can only add a screen, which
/// leaves less room after it, so what this decides holds.
fn fit(targets: &[Target], answers: &mut [Answer], budget: usize) {
    let mut used = 0;
    let mut sent_any = false;
    let mut full = false;
    for (target, answer) in targets.iter().zip(answers.iter_mut()) {
        let Answer::Screen {
            session,
            window,
            bytes,
        } = answer
        else {
            continue;
        };
        let capture = if target.known == Some(window.stamp) {
            Capture::Unchanged
        } else if !sent_any && *bytes <= MAX_WINDOW_BYTES {
            sent_any = true;
            used = *bytes;
            continue;
        } else if sent_any && !full && used + *bytes <= budget {
            used += *bytes;
            continue;
        } else {
            full |= sent_any;
            Capture::Unavailable
        };
        *answer = Answer::State(WindowState::Live {
            session: *session,
            capture,
        });
    }
}

/// Answers each Pane in request order, or fails when a Pane was never answered.
fn windows(
    targets: Vec<Target>,
    mut answers: Vec<Answer>,
    budget: usize,
) -> Result<Vec<PaneWindow>, Refusal> {
    fit(&targets, &mut answers, budget);
    targets
        .into_iter()
        .zip(answers)
        .map(|(target, answer)| {
            let state = match answer {
                Answer::Pending => return Err(Refusal::Failed),
                Answer::State(state) => state,
                Answer::Screen {
                    session, window, ..
                } => WindowState::Live {
                    session,
                    capture: Capture::Screen(window),
                },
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
    match capture {
        PreviewCapture::Live(Some(grid)) => match window(&grid) {
            Some((window, bytes)) => Answer::Screen {
                session,
                window,
                bytes,
            },
            None => Answer::State(WindowState::Live {
                session,
                capture: Capture::Unavailable,
            }),
        },
        PreviewCapture::Live(None) => Answer::State(WindowState::Live {
            session,
            capture: Capture::Unavailable,
        }),
        PreviewCapture::Ended => Answer::State(WindowState::Ended {
            session: Some(session),
        }),
    }
}

/// The window and its encoded size. Its stamp hashes the window's own encoding, so equal stamps
/// mean equal windows. Clients treat the stamp as opaque, so a later Core may derive it otherwise.
fn window(grid: &PreviewGrid) -> Option<(Window, usize)> {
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
    let encoded = window.encoded().ok()?;
    let digest = Sha256::digest(&encoded);
    let mut stamp = [0; 8];
    stamp.copy_from_slice(&digest[..8]);
    window.stamp = Stamp(u64::from_le_bytes(stamp));
    Some((window, encoded.len()))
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

    fn screen(stamp: u64) -> Answer {
        let window = Window {
            stamp: Stamp(stamp),
            source_columns: 80,
            source_rows: 24,
            columns: 80,
            row_count: 24,
            colors: colors(),
            reversed: false,
            rows: Vec::new(),
        };
        Answer::Screen {
            session: [stamp as u8; 32],
            bytes: window.encoded().unwrap().len(),
            window,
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
                _ => None,
            })
            .collect()
    }

    fn held(answers: &[Answer]) -> Vec<bool> {
        answers
            .iter()
            .map(|answer| matches!(answer, Answer::Screen { .. }))
            .collect()
    }

    #[test]
    fn screens_fill_the_budget_in_order_and_the_first_is_always_sent() {
        let Answer::Screen { bytes, .. } = screen(1) else {
            unreachable!()
        };
        let read = |budget| {
            windows(
                vec![
                    target(1, Some(Stamp(1))),
                    target(2, None),
                    target(3, Some(Stamp(9))),
                    target(4, None),
                    target(5, None),
                ],
                vec![
                    screen(1),
                    screen(2),
                    screen(3),
                    Answer::State(WindowState::NotStarted),
                    screen(5),
                ],
                budget,
            )
            .unwrap()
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
            captures(&read(2 * bytes)),
            [
                Some("unchanged"),
                Some("screen"),
                Some("screen"),
                None,
                Some("unavailable")
            ]
        );
        assert!(
            windows(vec![target(1, None)], vec![Answer::Pending], 0).is_err(),
            "a Pane never answered fails the read"
        );
    }

    /// Screens arrive in any order. A screen that can no longer be sent is dropped when it
    /// becomes clear, so a batch waiting on a slow Pane holds at most one reply's screens.
    #[test]
    fn a_screen_that_cannot_be_sent_is_dropped_as_soon_as_that_is_clear() {
        let Answer::Screen { bytes, .. } = screen(1) else {
            unreachable!()
        };
        let targets = [
            target(1, None),
            target(2, None),
            target(3, None),
            target(4, Some(Stamp(4))),
        ];
        let mut answers: Vec<_> = (0..4).map(|_| Answer::Pending).collect();
        let mut arrive = |index: usize, answer| {
            answers[index] = answer;
            fit(&targets, &mut answers, bytes);
            held(&answers)
        };
        // The last Pane's screen is already one the client holds.
        assert_eq!(arrive(3, screen(4)), [false; 4]);
        // Pane 3 could still be the first screen.
        assert_eq!(arrive(2, screen(3)), [false, false, true, false]);
        // Pane 2 fills the budget, so Pane 3 can never be sent.
        assert_eq!(arrive(1, screen(2)), [false, true, false, false]);
        // Pane 1 is first: Pane 2 no longer fits.
        assert_eq!(arrive(0, screen(1)), [true, false, false, false]);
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
