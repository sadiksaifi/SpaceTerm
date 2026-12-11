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
    Screen {
        session: Id,
        window: Window,
        /// The window's encoded size.
        bytes: usize,
    },
}

impl Answer {
    /// A screen the client already holds needs no body.
    fn arrived(self, target: &Target) -> Self {
        match self {
            Self::Screen {
                session, window, ..
            } if target.known == Some(window.stamp) => Self::Held { session },
            answer => answer,
        }
    }

    /// An ended Terminal Session's output is never sent (ADR 0053), not even as `Unchanged`.
    fn fenced(self, ended: bool) -> Self {
        match self {
            Self::Held { session }
            | Self::Screen { session, .. }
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

/// A reply is owed even when some of the Panes' workers end before handling the read.
///
/// The batch keeps every captured screen until the reply is assembled. Which screens fit the
/// budget depends on every earlier Pane, and an earlier screen's session can still end and free
/// its room, so no screen is provably unsendable before then. That holds at most one window per
/// Pane, each within [`MAX_WINDOW_BYTES`].
struct Batch {
    reply: PreviewReply,
    targets: Vec<Target>,
    answers: Mutex<Vec<Answer>>,
    /// Each live Pane's Terminal Session, which may end while the batch waits on another Pane.
    fences: Mutex<Vec<Option<PreviewFence>>>,
}

impl Batch {
    fn record(&self, index: usize, answer: Answer) {
        self.answers.lock().unwrap_or_else(|e| e.into_inner())[index] =
            answer.arrived(&self.targets[index]);
    }

    fn result(self) -> Result<ReplyBody, Refusal> {
        let answers = self.answers.into_inner().unwrap_or_else(|e| e.into_inner());
        let fences = self.fences.into_inner().unwrap_or_else(|e| e.into_inner());
        let answers = answers
            .into_iter()
            .zip(fences)
            .map(|(answer, fence)| answer.fenced(fence.is_some_and(|fence| fence.ended())))
            .collect();
        windows(self.targets, answers, REPLY_BUDGET).map(ReplyBody::PanePreviewWindows)
    }

    fn send(self) {
        self.reply.clone().send(self.result());
    }
}

/// Answers each Pane in request order, or fails when a Pane was never answered. A screen the
/// client holds is `Unchanged`. Screens fill `budget` encoded bytes in request order up to the
/// first that doesn't fit, and every screen from there is `Unavailable`. The first screen is
/// sent even past `budget` when it is within [`MAX_WINDOW_BYTES`]. The answers alone decide the
/// reply, so the order in which Panes answered never changes it.
fn windows(
    targets: Vec<Target>,
    answers: Vec<Answer>,
    budget: usize,
) -> Result<Vec<PaneWindow>, Refusal> {
    let mut used = 0;
    let mut sent_any = false;
    let mut full = false;
    targets
        .into_iter()
        .zip(answers)
        .map(|(target, answer)| {
            let state = match answer {
                Answer::Pending => return Err(Refusal::Failed),
                Answer::State(state) => state,
                Answer::Held { session } => WindowState::Live {
                    session,
                    capture: Capture::Unchanged,
                },
                Answer::Screen {
                    session,
                    window,
                    bytes,
                } => {
                    let fits = if sent_any {
                        !full && used + bytes <= budget
                    } else {
                        bytes <= MAX_WINDOW_BYTES
                    };
                    let capture = if fits {
                        sent_any = true;
                        used += bytes;
                        Capture::Screen(window)
                    } else {
                        full |= sent_any;
                        Capture::Unavailable
                    };
                    WindowState::Live { session, capture }
                }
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

    #[test]
    fn screens_fill_the_budget_in_order_and_the_first_is_always_sent() {
        let Answer::Screen { bytes, .. } = screen(1) else {
            unreachable!()
        };
        let read = |budget| {
            let targets = vec![
                target(1, Some(Stamp(1))),
                target(2, None),
                target(3, Some(Stamp(9))),
                target(4, None),
                target(5, None),
            ];
            let answers = vec![
                screen(1),
                screen(2),
                screen(3),
                Answer::State(WindowState::NotStarted),
                screen(5),
            ];
            let answers = targets
                .iter()
                .zip(answers)
                .map(|(target, answer)| answer.arrived(target))
                .collect();
            windows(targets, answers, budget).unwrap()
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

    /// A Pane's index and the answer it gives.
    type Arrival = (usize, fn() -> Answer);

    /// Records `arrivals` in their order as a batch does, ends the sessions of the Panes in
    /// `ended`, then assembles the reply.
    fn assemble(
        targets: &[Target],
        arrivals: &[Arrival],
        ended: &[usize],
        budget: usize,
    ) -> Vec<Option<&'static str>> {
        let mut answers: Vec<_> = targets.iter().map(|_| Answer::Pending).collect();
        for (index, answer) in arrivals {
            answers[*index] = answer().arrived(&targets[*index]);
        }
        let answers = answers
            .into_iter()
            .enumerate()
            .map(|(index, answer)| answer.fenced(ended.contains(&index)))
            .collect();
        let windows = windows(targets.to_vec(), answers, budget).unwrap();
        windows
            .iter()
            .map(|window| match &window.state {
                WindowState::Ended { .. } => Some("ended"),
                _ => captures(std::slice::from_ref(window))[0],
            })
            .collect()
    }

    /// The reply depends on the answers in request order, never on which Pane answered first,
    /// and an earlier Pane whose session ended leaves its room to the next screens.
    #[test]
    fn the_reply_is_decided_in_request_order_whatever_order_panes_answer_in() {
        const MIB: usize = 1024 * 1024;
        fn sized(bytes: usize) -> Answer {
            let Answer::Screen {
                session, window, ..
            } = screen(1)
            else {
                unreachable!()
            };
            Answer::Screen {
                session,
                window,
                bytes,
            }
        }
        let targets = [target(1, None), target(2, None), target(3, None)];
        let a: fn() -> Answer = || sized(3 * MIB / 2);
        let b: fn() -> Answer = || sized(MIB);
        let c: fn() -> Answer = || sized(MIB / 4);
        let first_only = [Some("screen"), Some("unavailable"), Some("unavailable")];
        assert_eq!(
            assemble(&targets, &[(0, a), (1, b), (2, c)], &[], 2 * MIB),
            first_only
        );
        assert_eq!(
            assemble(&targets, &[(0, a), (2, c), (1, b)], &[], 2 * MIB),
            first_only
        );
        assert_eq!(
            assemble(&targets, &[(2, c), (1, b), (0, a)], &[], 2 * MIB),
            first_only
        );
        // The first Pane's session ends before the reply is assembled.
        let rest = [Some("ended"), Some("screen"), Some("screen")];
        assert_eq!(
            assemble(&targets, &[(0, a), (1, b), (2, c)], &[0], 2 * MIB),
            rest
        );
        assert_eq!(
            assemble(&targets, &[(2, c), (1, b), (0, a)], &[0], 2 * MIB),
            rest
        );
    }

    /// A screen the client holds is `Unchanged` while its session runs, and `Ended` once it
    /// has ended: the client must stop showing it.
    #[test]
    fn a_held_screen_of_an_ended_session_is_ended() {
        let targets = [target(1, Some(Stamp(1))), target(2, None)];
        let arrivals: [Arrival; 2] = [
            (0, || screen(1)),
            (1, || {
                Answer::State(WindowState::Live {
                    session: [2; 32],
                    capture: Capture::Unavailable,
                })
            }),
        ];
        assert_eq!(
            assemble(&targets, &arrivals, &[], 0),
            [Some("unchanged"), Some("unavailable")]
        );
        assert_eq!(
            assemble(&targets, &arrivals, &[0, 1], 0),
            [Some("ended"), Some("ended")]
        );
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
