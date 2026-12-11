//! A read of windows onto visible terminal text without attaching a channel to any Pane.

use super::CorePaneHost;
use super::screen_encoder::{window_colors, window_rows};
use crate::terminal::emulator::{PreviewExtent, PreviewGrid};
use crate::terminal::session::PreviewCapture;
use sha2::{Digest, Sha256};
use spaceterm_core::connection::outbox::{Outbox, PreviewReply};
use spaceterm_core::connection::service::Dispatch;
use spaceterm_core::connection::sync::SyncWorker;
use spaceterm_core::hierarchy::Id;
use spaceterm_core::protocol::preview::{
    Anchor, Capture, PaneWindow, Stamp, Target, Window, WindowState,
};
use spaceterm_core::protocol::{Refusal, ReplyBody, RequestId};
use std::sync::{Arc, Mutex};

// Operating limits, not protocol bounds: tune them after measuring.
/// Most cells of one Pane's window. A wider window keeps its width and loses rows.
const MAX_WINDOW_CELLS: usize = 32 * 1024;
/// Encoded window bytes one reply carries, filled in request order. The first screen to send is
/// always sent, so every read makes progress.
const REPLY_BUDGET: usize = 2 * 1024 * 1024;

pub(super) enum Source<'a> {
    Missing,
    NotStarted,
    Pane(&'a CorePaneHost),
}

/// One Pane's answer before the reply is assembled.
enum Answer {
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
    answers: Mutex<Vec<Result<Answer, Refusal>>>,
}

impl Batch {
    fn record(&self, index: usize, answer: Result<Answer, Refusal>) {
        self.answers.lock().unwrap_or_else(|e| e.into_inner())[index] = answer;
    }

    fn result(self) -> Result<ReplyBody, Refusal> {
        let answers = self.answers.into_inner().unwrap_or_else(|e| e.into_inner());
        let answers = answers.into_iter().collect::<Result<Vec<_>, _>>()?;
        Ok(ReplyBody::PanePreviewWindows(windows(
            self.targets,
            answers,
            REPLY_BUDGET,
        )))
    }

    fn send(self) {
        self.reply.clone().send(self.result());
    }
}

/// Answers each Pane in request order. A screen the client holds is `Unchanged`. Screens fill
/// `budget` encoded bytes in order and a screen past it is `Unavailable`, except the first screen
/// to send, which is always sent.
fn windows(targets: Vec<Target>, answers: Vec<Answer>, budget: usize) -> Vec<PaneWindow> {
    let mut remaining = budget;
    let mut sent_any = false;
    targets
        .into_iter()
        .zip(answers)
        .map(|(target, answer)| {
            let state = match answer {
                Answer::State(state) => state,
                Answer::Screen {
                    session,
                    window,
                    bytes,
                } => {
                    let capture = if target.known == Some(window.stamp) {
                        Capture::Unchanged
                    } else if !sent_any || bytes <= remaining {
                        sent_any = true;
                        remaining = remaining.saturating_sub(bytes);
                        Capture::Screen(window)
                    } else {
                        Capture::Unavailable
                    };
                    WindowState::Live { session, capture }
                }
            };
            PaneWindow {
                pane: target.pane,
                state,
            }
        })
        .collect()
}

pub(super) fn read<'a>(
    targets: Vec<Target>,
    source: impl Fn(Id) -> Source<'a>,
    request: RequestId,
    outbox: &Outbox,
    sync: &SyncWorker,
) -> Dispatch {
    let Ok(reply) = outbox.preview_reply(request) else {
        return Dispatch::reply(Err(Refusal::Failed));
    };
    let batch = Arc::new(Batch {
        reply,
        answers: Mutex::new((0..targets.len()).map(|_| Err(Refusal::Failed)).collect()),
        targets,
    });
    for (index, target) in batch.targets.iter().copied().enumerate() {
        let pane = match source(target.pane) {
            Source::Missing => {
                batch.record(index, Ok(Answer::State(WindowState::Missing)));
                continue;
            }
            Source::NotStarted => {
                batch.record(index, Ok(Answer::State(WindowState::NotStarted)));
                continue;
            }
            Source::Pane(pane) => pane,
        };
        if let Some(session) = pane.preview_cleared {
            let ended = WindowState::Ended {
                session: Some(session),
            };
            batch.record(index, Ok(Answer::State(ended)));
        } else if let Some(live) = &pane.pane {
            let session = live.target.session;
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
                    batch.record(index, Ok(captured(session, capture)));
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
                batch.record(index, Ok(Answer::State(busy)));
            }
        } else if let Some(dormant) = &pane.dormant {
            let ended = WindowState::Ended {
                session: dormant.session.map(|target| target.session),
            };
            batch.record(index, Ok(Answer::State(ended)));
        } else {
            batch.record(index, Ok(Answer::State(WindowState::NotStarted)));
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
    use spaceterm_core::protocol::screen::Colors;

    fn target(pane: u8, known: Option<Stamp>) -> Target {
        Target {
            pane: [pane; 32],
            anchor: Anchor::TopLeft,
            columns: 80,
            rows: 24,
            known,
        }
    }

    fn screen(stamp: u64) -> Answer {
        let window = Window {
            stamp: Stamp(stamp),
            source_columns: 80,
            source_rows: 24,
            columns: 80,
            row_count: 24,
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
    }
}
