//! The checks a Pane preview window reply needs its request for. The protocol checks the rest
//! when the reply is decoded.

use crate::protocol::preview::{Anchor, Capture, Target, WindowState};
use crate::protocol::version::{self, ProtocolVersion};
use crate::protocol::{Operation, ReplyBody};

/// What a request's reply must answer, as far as the link checks it.
pub(super) enum Expected {
    /// The targets, and the work version the request was sent at.
    Windows(Vec<Target>, ProtocolVersion),
    /// Any reply but preview windows.
    Other,
}

impl Expected {
    pub(super) fn of(operation: &Operation, selected: ProtocolVersion) -> Self {
        match operation {
            Operation::PanePreviewWindows(targets) => Self::Windows(targets.clone(), selected),
            _ => Self::Other,
        }
    }

    pub(super) fn answered_by(&self, body: &ReplyBody) -> bool {
        match self {
            Self::Windows(targets, selected) => answers(targets, *selected, body),
            Self::Other => !matches!(body, ReplyBody::PanePreviewWindows(_)),
        }
    }
}

/// Whether `body` answers `targets`: one window per target in request order, none larger than
/// asked, a top-left window no larger than its grid, `Unchanged` only where the target named
/// the screen it holds, and an ended session's cause only at work 3.4 and later.
fn answers(targets: &[Target], selected: ProtocolVersion, body: &ReplyBody) -> bool {
    let ReplyBody::PanePreviewWindows(windows) = body else {
        return false;
    };
    windows.len() == targets.len()
        && targets.iter().zip(windows).all(|(target, window)| {
            window.pane == target.pane
                && match &window.state {
                    WindowState::Live {
                        capture: Capture::Unchanged,
                        ..
                    } => target.known.is_some(),
                    WindowState::Live {
                        capture: Capture::Screen(screen),
                        ..
                    } => {
                        let Anchor::TopLeft = target.anchor;
                        screen.columns <= target.columns
                            && screen.row_count <= target.rows
                            && screen.columns <= screen.source_columns
                            && screen.row_count <= screen.source_rows
                    }
                    WindowState::EndedWithCause { .. } => version::ended_causes(selected),
                    _ => true,
                }
        })
}
