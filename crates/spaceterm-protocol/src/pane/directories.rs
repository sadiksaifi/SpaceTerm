//! Owning-server directory values. None of these paths grant client-local filesystem authority.
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Target {
    pub boot: [u8; 32],
    pub pane: [u8; 32],
    pub original: PathBuf,
}
impl std::fmt::Debug for Target {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DirectoryRecoveryTarget(<redacted>)")
    }
}
/// Creates a directory and any missing parents: an explicit, idempotent filesystem write,
/// independent of Workspace or pin edits.
#[derive(Clone, Serialize, Deserialize)]
pub struct Creation {
    pub path: PathBuf,
}
impl std::fmt::Debug for Creation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DirectoryCreation(<redacted>)")
    }
}
#[derive(Clone, Serialize, Deserialize)]
pub enum Operation {
    Home,
    Ancestor {
        path: PathBuf,
    },
    List {
        path: PathBuf,
    },
    Validate {
        path: PathBuf,
    },
    /// The first candidate identifying the chosen directory on the owning server.
    /// Paths carry no client-local authority, and no filesystem identity leaves the server.
    Match {
        path: PathBuf,
        candidates: Vec<PathBuf>,
    },
    /// Every entry of the directory `path`, at most [`MAX_ENTRY_ROWS`] and
    /// [`MAX_ENTRIES_BYTES`] of names. Work 3.2 and later only, for the patterns a Transfer
    /// expands (ADR 0070).
    Entries {
        path: crate::transfer::MachinePath,
    },
}
impl std::fmt::Debug for Operation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DirectoryRead(<redacted>)")
    }
}
#[derive(Clone, Serialize, Deserialize)]
pub enum Value {
    Directory(PathBuf),
    Match {
        index: Option<u16>,
    },
    Listing {
        names: Vec<String>,
        truncated: bool,
    },
    Entries {
        entries: Vec<DirectoryEntry>,
        /// Whether the directory holds more entries than were listed.
        truncated: bool,
    },
}
impl std::fmt::Debug for Value {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DirectoryValue(<redacted>)")
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Error {
    Missing,
    NotDirectory,
    PermissionDenied,
    Unavailable,
    Capacity,
    Cancelled,
}
/// One entry of [`Value::Entries`]. The name is bytes, so names that aren't UTF-8 survive.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirectoryEntry {
    #[serde(with = "serde_bytes")]
    pub name: Vec<u8>,
    pub kind: EntryType,
}
impl std::fmt::Debug for DirectoryEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DirectoryEntry")
            .field("name", &"<redacted>")
            .field("kind", &self.kind)
            .finish()
    }
}
/// What an entry is, read without following a symlink.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum EntryType {
    File,
    Directory,
    /// `directory` tells whether the target is a directory.
    Symlink {
        directory: bool,
    },
    /// A device, FIFO, socket or other special file.
    Other,
}
pub const MAX_ROWS: usize = 1024;
pub const MAX_PATH_BYTES: usize = 4096;
pub const MAX_LIST_BYTES: usize = 256 * 1024;
/// Most entries in one [`Value::Entries`].
pub const MAX_ENTRY_ROWS: usize = 16_384;
/// Most name bytes in one [`Value::Entries`].
pub const MAX_ENTRIES_BYTES: usize = 1024 * 1024;

/// Checks the bounds postcard cannot express.
pub(crate) fn validate(value: &Value) -> Result<(), crate::protocol::Fatal> {
    match value {
        Value::Entries { entries, .. } => crate::protocol::message::check(
            entries.len() <= MAX_ENTRY_ROWS
                && entries.iter().map(|entry| entry.name.len()).sum::<usize>() <= MAX_ENTRIES_BYTES,
        ),
        Value::Directory(_) | Value::Match { .. } | Value::Listing { .. } => Ok(()),
    }
}
