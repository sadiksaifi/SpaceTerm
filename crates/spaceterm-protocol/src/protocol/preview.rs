//! Bounded, channel-free windows onto a Pane's visible terminal text. Work 3.3 and later only.
//!
//! The client names the columns and rows it wants for each Pane. SpaceTerm Core sends up to that
//! much, never more than the session's grid, and within its own operating limits, which are
//! policy and not part of the protocol. The grid budget of [`crate::pane`] bounds every extent on
//! the wire.

use super::message::check;
use super::screen::{Cells, Colors, Row, StyleRef, flags};
use super::{Fatal, limits};
use crate::hierarchy::Id;
use crate::pane::{MAX_COLUMNS, MAX_ROWS};
use serde::{Deserialize, Serialize};

/// Most Panes one request reads.
pub const MAX_WINDOW_PANES: usize = 32;

/// One Pane to read and the window the client wants of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Target {
    pub pane: Id,
    pub anchor: Anchor,
    /// At least 1, with no upper bound: SpaceTerm Core clamps a larger request.
    pub columns: u16,
    /// At least 1, with no upper bound: SpaceTerm Core clamps a larger request.
    pub rows: u16,
    /// The stamp of the screen the client still holds, answered with [`Capture::Unchanged`] when
    /// the screen has not changed.
    pub known: Option<Stamp>,
}

/// Where the window starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Anchor {
    /// Cell (0, 0) of the active grid, alternate screen included.
    TopLeft,
}

/// Names one captured screen. Opaque: only equality means anything.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Stamp(pub u64);

/// One result for each requested Pane, in request order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneWindow {
    pub pane: Id,
    pub state: WindowState,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum WindowState {
    Missing,
    NotStarted,
    Live {
        session: Id,
        capture: Capture,
    },
    /// The session ended. Its output is never sent (ADR 0053).
    Ended {
        session: Option<Id>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Capture {
    /// No screen this time: another read of the session is waiting, the screen stayed held past
    /// the read's deadline, or the reply had no room left. Ask again later.
    Unavailable,
    /// The screen still has the stamp the request named in [`Target::known`].
    Unchanged,
    Screen(Window),
}

/// A window onto the active grid.
///
/// Rows are sparse and each row's runs stop at its last cell that is not blank in the default
/// style: missing rows and cells are blank in the default style. Runs use default or inline
/// styles and carry no links. `wrapped` describes the source row, so a client never joins two
/// cropped rows. A wide character the right edge cuts is sent as a blank cell in its style.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Window {
    pub stamp: Stamp,
    /// The session's grid, from the same read as the window.
    pub source_columns: u16,
    pub source_rows: u16,
    /// The extent sent.
    pub columns: u16,
    pub row_count: u16,
    pub colors: Colors,
    pub reversed: bool,
    pub rows: Vec<Row>,
}

pub(super) fn validate_request(targets: &[Target]) -> Result<(), Fatal> {
    check((1..=MAX_WINDOW_PANES).contains(&targets.len()))?;
    check(
        targets
            .iter()
            .all(|target| target.columns >= 1 && target.rows >= 1),
    )?;
    check(
        targets
            .iter()
            .enumerate()
            .all(|(i, target)| targets[..i].iter().all(|other| other.pane != target.pane)),
    )
}

/// Checks what a reply can be checked for without its request. Whether it answers that request
/// is the client's check.
pub(super) fn validate_reply(windows: &[PaneWindow]) -> Result<(), Fatal> {
    check((1..=MAX_WINDOW_PANES).contains(&windows.len()))?;
    for window in windows {
        if let WindowState::Live {
            capture: Capture::Screen(window),
            ..
        } = &window.state
        {
            window.validate()?;
        }
    }
    Ok(())
}

impl Window {
    /// The window's own encoding, as a reply carries it.
    pub fn encoded(&self) -> Result<Vec<u8>, super::frame::EncodeError> {
        postcard::to_allocvec(self).map_err(|_| super::frame::EncodeError::Unencodable)
    }

    /// A window from [`Window::encoded`].
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        postcard::from_bytes(bytes).ok()
    }

    fn validate(&self) -> Result<(), Fatal> {
        check((1..=MAX_COLUMNS).contains(&self.source_columns))?;
        check((1..=MAX_ROWS).contains(&self.source_rows))?;
        check((1..=MAX_COLUMNS).contains(&self.columns))?;
        check((1..=MAX_ROWS).contains(&self.row_count))?;
        check(self.colors.palette.len() == 256)?;
        check(self.rows.len() <= usize::from(self.row_count))?;
        check(
            self.rows
                .windows(2)
                .all(|pair| pair[0].index < pair[1].index),
        )?;
        for row in &self.rows {
            check(row.index < self.row_count && row.runs.len() <= usize::from(self.columns))?;
            check(row.spacer_head_placed())?;
            let mut width = 0;
            for run in &row.runs {
                check(run.link.is_none())?;
                check(match run.style {
                    StyleRef::Default => true,
                    StyleRef::Inline(style) => style.valid() && style.flags & flags::SELECTED == 0,
                    StyleRef::Id(_) => false,
                })?;
                check(run.text.len() <= usize::from(self.columns) * limits::MAX_CELL_BYTES)?;
                width += run.width();
                check(width <= usize::from(self.columns) && run.covers_text())?;
                // A spacer head fills the window's last column, as in a screen.
                check(run.cells != Cells::SpacerHead || width == usize::from(self.columns))?;
            }
        }
        Ok(())
    }
}
