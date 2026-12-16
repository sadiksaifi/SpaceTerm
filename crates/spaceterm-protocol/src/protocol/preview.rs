//! Bounded, channel-free windows onto a Pane's visible terminal text. Work 3.3 and later only.
//! Work 3.4 adds why a Pane's session ended.
//!
//! The client names the columns and rows it wants for each Pane. SpaceTerm Core sends up to that
//! much, never more than the session's grid, and within its own operating limits, which are
//! policy and not part of the protocol. The grid budget of [`crate::pane`] bounds every extent on
//! the wire.

use super::message::check;
use super::screen::{Cells, Colors, Row, StyleRef, flags};
use super::{Fatal, limits};
use crate::hierarchy::Id;
use crate::pane::{MAX_COLUMNS, MAX_ROWS, SessionEnd};
use crate::version::{self, ProtocolVersion};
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
    /// The session ended. Its output is never sent (ADR 0053). Below work 3.4 only: later
    /// connections receive [`WindowState::EndedWithCause`] instead.
    Ended {
        session: Option<Id>,
    },
    /// The session ended, and why, as `Restored::session_ended` says it. `cause` is `None` when
    /// this SpaceTerm Core did not see why, such as for a shell that exited with code 0 or after
    /// its own prompt, whose Pane closes. Its output is never sent (ADR 0053). Work 3.4 and later only.
    EndedWithCause {
        session: Option<Id>,
        cause: Option<SessionEnd>,
    },
}

impl WindowState {
    /// The state as a connection at `selected` has it: below work 3.4 an ended session's cause
    /// is left out.
    pub fn at(self, selected: ProtocolVersion) -> Self {
        match self {
            Self::EndedWithCause { session, .. } if !version::ended_causes(selected) => {
                Self::Ended { session }
            }
            state => state,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Capture {
    /// No screen this time: another read of the session is waiting, the screen stayed held past
    /// the read's deadline, the reply had no room left, or another Pane's session in the reply
    /// ended while the reply waited to be written. Ask again later.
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

    /// Drops the window's bottom rows until it encodes to at most `bytes` with any stamp. It
    /// keeps its width. `false` when not even its top row fits.
    pub fn cut_to(&mut self, bytes: usize) -> bool {
        let stamp = std::mem::replace(&mut self.stamp, Stamp(u64::MAX));
        let whole = size(&*self);
        self.stamp = stamp;
        let Some(mut over) = whole.checked_sub(bytes).filter(|over| *over > 0) else {
            return true;
        };
        loop {
            // Blank rows below the last stored row cost nothing but the row count's varint. When
            // dropping just enough of them to shorten it fits, every stored row stays.
            let width = size(&self.row_count);
            let below = (width > 1).then(|| (1u32 << (7 * (width - 1))) - 1);
            let floor = self.rows.last().map_or(1, |row| u32::from(row.index) + 1);
            if let Some(below) = below.filter(|below| *below >= floor)
                && width - size(&below) >= over
            {
                self.row_count = u16::try_from(below).unwrap_or(self.row_count);
                return true;
            }
            let Some(row) = self.rows.pop() else {
                return false;
            };
            let count = std::mem::replace(&mut self.row_count, row.index);
            // The row, and whatever its two counts' varints shrink by.
            let freed = size(&row) + size(&count) - size(&self.row_count)
                + size(&(self.rows.len() + 1))
                - size(&self.rows.len());
            if freed >= over {
                return self.row_count > 0;
            }
            over -= freed;
        }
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

/// The encoded length of `value`, as a reply carries it.
fn size(value: &impl Serialize) -> usize {
    postcard::experimental::serialized_size(value).unwrap_or(usize::MAX)
}
