//! Protocol versions. The work protocol, the service lane and the Desktop Channel each carry
//! their own `major.minor`, and all three follow one rule: the caller speaks its current major
//! and the previous major, the listener speaks one major, and minors are additive within a major.
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProtocolVersion {
    pub major: u16,
    pub minor: u16,
}

/// This build's work protocol version. Work 3.0 lets every client use every Pane and sizes each
/// Terminal Session by its Active Client under ADR 0069. It carries everything work 2.1 had and
/// replaces work 2 in place. Work 3.1 adds the spacer-head cells of [`MINOR_SPACER_HEADS`].
/// Work 3.2 adds the Transfers of [`MINOR_TRANSFERS`]. Work 3.3 replaces the Pane previews with the
/// client-sized windows of [`MINOR_PREVIEW_WINDOWS`]. Work 3.4 adds the ended-session causes of
/// [`MINOR_ENDED_CAUSES`].
pub const WORK: ProtocolVersion = ProtocolVersion { major: 3, minor: 4 };
/// The work protocol major carried in build documents.
pub const MAJOR: u16 = WORK.major;

/// This build's service lane version. Service 1.1 adds the update fact values of
/// [`crate::update::facts::MINOR_RESTART_FACTS`] and the `clock_behind` code. Service 1.2 adds
/// the `DetailedFacts` and `WaitDetailedFacts` requests of
/// [`crate::update::facts::MINOR_DETAILED_FACTS`]. Service 1.3 adds the final Stop grant.
/// Service 1.4 adds the Command Line Tool requests of [`MINOR_COMMAND_LINE_TOOL`]. Service 1.5
/// adds the `escaped_processes` code of [`MINOR_ESCAPED_PROCESSES`].
pub const SERVICE: ProtocolVersion = ProtocolVersion { major: 1, minor: 5 };
/// This build's Desktop Channel version.
pub const DESKTOP_CHANNEL: ProtocolVersion = ProtocolVersion { major: 1, minor: 0 };

/// The previous work major at its last minor, which this build still speaks as a caller. Work 3
/// keeps no work 2 code under ADR 0069, so a Work 3 client names a work 2 Core as the side to
/// update.
pub const PREVIOUS_WORK: Option<ProtocolVersion> = None;
/// The previous service major at its last minor.
pub const PREVIOUS_SERVICE: Option<ProtocolVersion> = None;
/// The previous Desktop Channel major at its last minor.
pub const PREVIOUS_DESKTOP_CHANNEL: Option<ProtocolVersion> = None;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Incompatible {
    /// The listener's major is below every major the caller speaks.
    ListenerTooOld,
    /// The listener's major is above every major the caller speaks.
    CallerTooOld,
}

/// The shared major at the lower of the two minors.
///
/// With no shared major, a listener above every offered major is `CallerTooOld` and any other
/// listener is `ListenerTooOld`. An empty offer shares nothing and counts as `CallerTooOld`.
pub fn negotiate(
    offered: &[ProtocolVersion],
    listener: ProtocolVersion,
) -> Result<ProtocolVersion, Incompatible> {
    if let Some(shared) = offered
        .iter()
        .find(|version| version.major == listener.major)
    {
        return Ok(ProtocolVersion {
            major: listener.major,
            minor: shared.minor.min(listener.minor),
        });
    }
    if offered.iter().all(|version| version.major < listener.major) {
        Err(Incompatible::CallerTooOld)
    } else {
        Err(Incompatible::ListenerTooOld)
    }
}

/// Work minor that sends a wide character's spacer head as a `Cells::SpacerHead` run, so a
/// client copies and finds a soft-wrapped line without a space where the character did not fit.
/// An older connection receives the cell as a blank.
pub const MINOR_SPACER_HEADS: u16 = 1;

/// Whether a work connection at `selected` carries spacer-head cells.
pub fn spacer_heads(selected: ProtocolVersion) -> bool {
    selected.major > WORK.major
        || (selected.major == WORK.major && selected.minor >= MINOR_SPACER_HEADS)
}

/// Work minor that carries Transfers under ADR 0070: `Operation::Transfer`, `ReplyBody::Transfer`,
/// `CoreMessage::TransferProgress`, the data stream header kinds, `Lane::Transfer` and the
/// `Entries` directory read. A sender never sends them on an older connection.
pub const MINOR_TRANSFERS: u16 = 2;

/// Whether a work connection at `selected` carries Transfers.
pub fn transfers(selected: ProtocolVersion) -> bool {
    selected.major > WORK.major
        || (selected.major == WORK.major && selected.minor >= MINOR_TRANSFERS)
}

/// Work minor that carries `Operation::PanePreviewWindows` and `ReplyBody::PanePreviewWindows`.
/// They replaced work 3.2's Pane previews in place, a one-time exception that ADR 0035 records.
/// A sender never sends them on an older connection.
pub const MINOR_PREVIEW_WINDOWS: u16 = 3;

/// Whether a work connection at `selected` carries Pane preview windows.
pub fn preview_windows(selected: ProtocolVersion) -> bool {
    selected.major > WORK.major
        || (selected.major == WORK.major && selected.minor >= MINOR_PREVIEW_WINDOWS)
}

/// Work minor that carries `preview::WindowState::EndedWithCause`, which says why a Pane's
/// session ended. An older connection receives `preview::WindowState::Ended` instead.
pub const MINOR_ENDED_CAUSES: u16 = 4;

/// Whether a work connection at `selected` carries why a previewed Pane's session ended.
pub fn ended_causes(selected: ProtocolVersion) -> bool {
    selected.major > WORK.major
        || (selected.major == WORK.major && selected.minor >= MINOR_ENDED_CAUSES)
}

/// Service minor that adds the Stop grant.
pub const MINOR_IDLE_RESTART: u16 = 3;

/// Service minor that reads, installs and removes the Machine's Command Line Tool, so a paired
/// client can install the command on that Machine.
pub const MINOR_COMMAND_LINE_TOOL: u16 = 4;

/// Service minor that reports `escaped_processes` when processes that left their Terminal
/// Sessions keep SpaceTerm Core from stopping. An older connection reads `operation_failed`.
pub const MINOR_ESCAPED_PROCESSES: u16 = 5;

#[cfg(test)]
mod tests {
    use super::*;

    const fn v(major: u16, minor: u16) -> ProtocolVersion {
        ProtocolVersion { major, minor }
    }

    #[test]
    fn negotiation_selects_the_shared_major_at_the_lower_minor() {
        assert_eq!(negotiate(&[v(2, 3), v(1, 7)], v(2, 1)), Ok(v(2, 1)));
        assert_eq!(negotiate(&[v(2, 3), v(1, 7)], v(2, 5)), Ok(v(2, 3)));
        assert_eq!(negotiate(&[v(2, 3), v(1, 7)], v(1, 9)), Ok(v(1, 7)));
    }

    #[test]
    fn only_work_3_2_and_later_carry_transfers() {
        assert!(!transfers(v(3, 0)));
        assert!(!transfers(v(3, 1)));
        assert!(transfers(v(3, 2)));
        assert!(transfers(v(3, 7)));
        assert!(!transfers(v(2, 9)));
    }

    #[test]
    fn only_work_3_4_and_later_carry_ended_causes() {
        assert!(!ended_causes(v(3, 3)));
        assert!(ended_causes(v(3, 4)));
        assert!(ended_causes(v(3, 9)));
        assert!(ended_causes(v(4, 0)));
        assert!(!ended_causes(v(2, 9)));
    }

    #[test]
    fn negotiation_names_the_older_side_when_no_major_is_shared() {
        assert_eq!(
            negotiate(&[v(3, 0), v(2, 4)], v(1, 9)),
            Err(Incompatible::ListenerTooOld)
        );
        assert_eq!(
            negotiate(&[v(3, 0), v(2, 4)], v(4, 0)),
            Err(Incompatible::CallerTooOld)
        );
        assert_eq!(negotiate(&[], v(1, 0)), Err(Incompatible::CallerTooOld));
    }
}
