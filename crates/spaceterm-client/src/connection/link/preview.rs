//! The checks a Pane preview window reply needs its request for. The protocol checks the rest
//! when the reply is decoded.

use crate::protocol::ReplyBody;
use crate::protocol::preview::{Anchor, Capture, Target, WindowState};

/// Whether `body` answers `targets`: one window per target in request order, none larger than
/// asked, a top-left window no larger than its grid, and `Unchanged` only where the target named
/// the screen it holds.
pub(super) fn answers(targets: &[Target], body: &ReplyBody) -> bool {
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
                    _ => true,
                }
        })
}
