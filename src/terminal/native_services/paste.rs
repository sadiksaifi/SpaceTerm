use super::{LocalFileAccess, file_insertion};
use crate::terminal::TerminalLocalFileCapabilities;
use std::path::PathBuf;

use libghostty_vt::paste;
use std::time::{Duration, Instant};

const PASTE_CONFIRMATION_TIMEOUT: Duration = Duration::from_secs(30);

pub(crate) const MAX_PASTE_BYTES: usize = 1024 * 1024;

const BRACKETED_PASTE_END: &str = "\x1b[201~";
const STRIPPED_CONTROLS: [u8; 16] = [
    0x00, 0x08, 0x05, 0x04, 0x1b, 0x7f, 0x03, 0x1c, 0x15, 0x1a, 0x11, 0x13, 0x17, 0x16, 0x12, 0x0f,
];

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct PasteConfirmationId(u64);

impl PasteConfirmationId {
    pub const fn new(value: u64) -> Self {
        Self(value)
    }
    pub const fn value(self) -> u64 {
        self.0
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PasteRisk {
    pub multiline: bool,
    pub control_bytes: bool,
    pub closing_fence: bool,
}

impl PasteRisk {
    const fn requires_confirmation(self, bracketed_paste: bool) -> bool {
        self.closing_fence || (self.multiline && !bracketed_paste)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PasteConfirmation {
    pub id: PasteConfirmationId,
    pub byte_len: usize,
    pub line_count: usize,
    pub risk: PasteRisk,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PasteRequestOutcome {
    Written,
    Unconfirmed,
    ConfirmationRequired(PasteConfirmation),
    Rejected(PasteRejection),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PasteRejection {
    Empty,
    TooLarge {
        limit: usize,
    },
    ConfirmationPending,
    /// This client's own earlier paste or confirmation answer still waits for its reply. Only a
    /// client's link refuses this way.
    EarlierPasteUnsettled,
    TerminalUnfocused,
    /// The paste was bound to a Terminal Session the Pane no longer presents, such as the
    /// shell a dropped file's paths were for. Only a client refuses this way.
    TerminalSessionChanged,
}

impl std::fmt::Display for PasteRejection {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => formatter.write_str("The paste is empty"),
            Self::TooLarge { limit } => {
                write!(formatter, "Paste up to {limit} bytes at a time.")
            }
            Self::ConfirmationPending => {
                formatter.write_str("Confirm or cancel the previous paste first.")
            }
            Self::EarlierPasteUnsettled => {
                formatter.write_str("The previous paste was still in progress. Nothing was sent.")
            }
            Self::TerminalUnfocused => formatter.write_str("Select this Pane, then paste again."),
            Self::TerminalSessionChanged => {
                formatter.write_str("The shell this paste was for ended. Nothing was sent.")
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PasteDecision {
    Confirm,
    Cancel,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PasteResolution {
    Written,
    Unconfirmed,
    Cancelled,
    Stale,
}

#[derive(Clone, Eq, PartialEq)]
pub(in crate::terminal) struct PreparedPaste {
    text: String,
    risk: PasteRisk,
}

impl std::fmt::Debug for PreparedPaste {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PreparedPaste")
            .field("byte_len", &self.text.len())
            .field("risk", &self.risk)
            .finish_non_exhaustive()
    }
}

impl PreparedPaste {
    pub(in crate::terminal) fn prepare(text: String) -> Result<Self, PasteRejection> {
        if text.is_empty() {
            return Err(PasteRejection::Empty);
        }
        if text.len() > MAX_PASTE_BYTES {
            return Err(PasteRejection::TooLarge {
                limit: MAX_PASTE_BYTES,
            });
        }

        let text = normalize_newlines(text);
        let bytes = text.as_bytes();
        let risk = PasteRisk {
            multiline: text.contains('\n'),
            control_bytes: bytes.iter().any(|byte| STRIPPED_CONTROLS.contains(byte)),
            closing_fence: text.contains(BRACKETED_PASTE_END),
        };
        debug_assert_eq!(
            paste::is_safe(&text),
            !risk.multiline && !risk.closing_fence
        );

        Ok(Self { text, risk })
    }

    pub(in crate::terminal) const fn requires_confirmation(&self, bracketed_paste: bool) -> bool {
        self.risk.requires_confirmation(bracketed_paste)
    }

    pub(in crate::terminal) fn confirmation(&self, id: PasteConfirmationId) -> PasteConfirmation {
        PasteConfirmation {
            id,
            byte_len: self.text.len(),
            line_count: self.text.bytes().filter(|byte| *byte == b'\n').count() + 1,
            risk: self.risk,
        }
    }

    pub(in crate::terminal) fn into_text(self) -> String {
        self.text
    }
}

fn normalize_newlines(text: String) -> String {
    if !text.as_bytes().contains(&b'\r') {
        return text;
    }

    let mut normalized = String::with_capacity(text.len());
    let mut characters = text.chars().peekable();
    while let Some(character) = characters.next() {
        if character == '\r' {
            if characters.peek() == Some(&'\n') {
                characters.next();
            }
            normalized.push('\n');
        } else {
            normalized.push(character);
        }
    }
    normalized
}

struct PendingPaste {
    id: PasteConfirmationId,
    payload: PreparedPaste,
    deadline: Instant,
}

#[derive(Default)]
pub(in crate::terminal) struct PasteConfirmationSchedule {
    next_id: u64,
    pending: Option<PendingPaste>,
}

impl PasteConfirmationSchedule {
    pub(in crate::terminal) fn deadline(&self) -> Option<Instant> {
        self.pending.as_ref().map(|pending| pending.deadline)
    }

    pub(in crate::terminal) fn create(
        &mut self,
        payload: PreparedPaste,
        now: Instant,
    ) -> Option<PasteConfirmation> {
        if self.pending.is_some() {
            return None;
        }
        self.next_id = self.next_id.wrapping_add(1).max(1);
        let id = PasteConfirmationId::new(self.next_id);
        let confirmation = payload.confirmation(id);
        self.pending = Some(PendingPaste {
            id,
            payload,
            deadline: now + PASTE_CONFIRMATION_TIMEOUT,
        });
        Some(confirmation)
    }

    pub(in crate::terminal) fn take(
        &mut self,
        id: PasteConfirmationId,
        now: Instant,
    ) -> Option<PreparedPaste> {
        let pending = self.pending.take()?;
        if pending.id == id && now < pending.deadline {
            Some(pending.payload)
        } else {
            None
        }
    }

    pub(in crate::terminal) fn expire(&mut self, now: Instant) -> bool {
        if self.deadline().is_some_and(|deadline| now >= deadline) {
            self.pending = None;
            true
        } else {
            false
        }
    }

    pub(in crate::terminal) fn cancel(&mut self) {
        self.pending = None;
    }
}

#[derive(Clone, Eq, PartialEq)]
pub struct PastePayload {
    pub(super) text: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PasteIntakeError {
    TerminalUnfocused,
    InvalidFiles(&'static str),
}

impl PastePayload {
    pub fn service_text(
        text: impl Into<String>,
        terminal_input_focused: bool,
    ) -> Result<Self, PasteIntakeError> {
        if !terminal_input_focused {
            return Err(PasteIntakeError::TerminalUnfocused);
        }
        Ok(Self { text: text.into() })
    }

    pub(crate) fn prepare_dropped_files(
        policy: file_insertion::FileInsertionPolicy,
        paths: &[PathBuf],
        local_file_capabilities: TerminalLocalFileCapabilities,
    ) -> Result<Option<Self>, &'static str> {
        let Some(access) = LocalFileAccess::authorize(local_file_capabilities) else {
            return Ok(None);
        };
        access
            .insertion(policy, paths)
            .map(|text| Some(Self { text }))
    }

    /// Quotes paths on a Machine, such as a finished upload's staged paths, for a POSIX shell.
    /// A Machine path grants no local authority, so it never passes through `LocalFileAccess`.
    pub(crate) fn remote_paths(paths: &[&str]) -> Result<Self, &'static str> {
        const REFUSED: &str = "Couldn\u{2019}t paste these paths.";
        if paths.is_empty()
            || paths.len() > file_insertion::MAX_FILE_ITEMS
            || !paths.iter().all(|path| path.starts_with('/'))
        {
            return Err(REFUSED);
        }
        file_insertion::quote_posix_words(paths)
            .map(|text| Self { text })
            .map_err(|_| REFUSED)
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    #[cfg(test)]
    pub fn into_text(self) -> String {
        self.text
    }
}

impl std::fmt::Debug for PastePayload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PastePayload").finish_non_exhaustive()
    }
}

impl From<String> for PastePayload {
    fn from(text: String) -> Self {
        Self { text }
    }
}

impl PastePayload {
    pub(in crate::terminal) fn prepare(self) -> Result<PreparedPaste, PasteRejection> {
        PreparedPaste::prepare(self.text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prepared_paste_debug_never_exposes_payload_contents() {
        let paste = PreparedPaste::prepare("private clipboard content".to_owned()).unwrap();
        assert_eq!(
            format!("{paste:?}"),
            "PreparedPaste { byte_len: 25, risk: PasteRisk { multiline: false, control_bytes: false, closing_fence: false }, .. }",
        );
    }

    #[test]
    fn confirmation_expiry_consumes_pending_payload() {
        let now = Instant::now();
        let mut schedule = PasteConfirmationSchedule::default();
        let payload = PreparedPaste::prepare("first\nsecond".to_owned()).unwrap();
        let confirmation = schedule.create(payload, now).unwrap();
        let deadline = now + Duration::from_secs(30);
        assert_eq!(schedule.deadline(), Some(deadline));
        assert!(!schedule.expire(deadline - Duration::from_nanos(1)));
        assert!(schedule.expire(deadline));
        assert_eq!(schedule.take(confirmation.id, now), None);
    }

    #[test]
    fn preparation_normalizes_newlines_and_classifies_multiline_input() {
        let prepared = PreparedPaste::prepare("one\r\ntwo\rthree".to_owned()).unwrap();

        assert_eq!(prepared.text, "one\ntwo\nthree");
        assert_eq!(
            prepared.risk,
            PasteRisk {
                multiline: true,
                control_bytes: false,
                closing_fence: false,
            }
        );
        assert!(prepared.requires_confirmation(false));
        assert!(!prepared.requires_confirmation(true));
    }

    #[test]
    fn preparation_classifies_and_trusts_every_control_replaced_by_the_ghostty_encoder() {
        for byte in STRIPPED_CONTROLS {
            let prepared = PreparedPaste::prepare(String::from_utf8(vec![b'a', byte]).unwrap())
                .expect("control-bearing input remains encodable after sanitization");
            assert!(prepared.risk.control_bytes, "control byte {byte:#04x}");
            assert!(!prepared.requires_confirmation(false));
            assert!(!prepared.requires_confirmation(true));
            for (bracketed, expected) in [
                (false, b"a ".as_slice()),
                (true, b"\x1b[200~a \x1b[201~".as_slice()),
            ] {
                let mut source = prepared.clone().into_text().into_bytes();
                let mut output = [0; 32];
                let written = paste::encode(&mut source, bracketed, &mut output).unwrap();
                assert_eq!(&output[..written], expected, "control byte {byte:#04x}");
            }
        }
    }

    #[test]
    fn closing_fence_is_unsafe_even_before_bracketed_mode_is_known() {
        let prepared = PreparedPaste::prepare("safe\x1b[201~unsafe".to_owned()).unwrap();

        assert!(prepared.risk.closing_fence);
        assert!(prepared.requires_confirmation(false));
        assert!(prepared.requires_confirmation(true));
    }

    #[test]
    fn empty_and_oversized_paste_payloads_are_rejected() {
        assert_eq!(
            PreparedPaste::prepare(String::new()),
            Err(PasteRejection::Empty)
        );
        assert_eq!(
            PreparedPaste::prepare("x".repeat(1_048_576))
                .unwrap()
                .into_text(),
            "x".repeat(1_048_576)
        );
        assert_eq!(
            PreparedPaste::prepare("x".repeat(1_048_577)),
            Err(PasteRejection::TooLarge { limit: 1_048_576 })
        );
    }

    #[test]
    fn converted_file_paths_still_require_the_unified_unsafe_paste_policy() {
        let prepared = PastePayload::prepare_dropped_files(
            file_insertion::FileInsertionPolicy::fixture(),
            &[PathBuf::from("/tmp/line\nbreak")],
            TerminalLocalFileCapabilities::Enabled,
        )
        .unwrap()
        .unwrap()
        .prepare()
        .unwrap();
        assert!(prepared.requires_confirmation(false));
        assert!(prepared.risk.multiline);
    }

    #[test]
    fn machine_paths_are_quoted_without_local_file_authority() {
        let payload = PastePayload::remote_paths(&[
            "/home/a/.local/state/x/core/uploads/1/2/it's here.png",
            "/tmp/b c",
        ])
        .unwrap();
        assert_eq!(
            payload.text(),
            "'/home/a/.local/state/x/core/uploads/1/2/it'\"'\"'s here.png' '/tmp/b c'"
        );
        for refused in [&[][..], &["relative"], &["/a\0b"]] {
            assert!(PastePayload::remote_paths(refused).is_err(), "{refused:?}");
        }
    }
}
