//! The seam between `cp` and a route's transfers and folder reads on the selected machine.
//!
//! A route implements [`CopyBackend`] over SpaceTerm Core's Transfer primitive and its directory
//! reads. Every read is bounded by the route's own connect deadline. Nothing a read returns grants
//! local file authority: `cp` writes locally only below the DEST given on its command line.
use super::operand::IfExists;
use super::plan::PathKind;
use crate::contract::{Code, CopyDirection, Failure};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub trait CopyBackend {
    /// Fails with `unsupported` when the route offers no transfers in `direction`.
    fn available(&mut self, direction: CopyDirection) -> Result<(), Failure>;
    /// The home folder of the machine's account.
    fn home(&mut self) -> Result<PathBuf, Failure>;
    /// What is at the absolute `path` on the machine, following symlinks.
    fn classify(&mut self, path: &Path) -> Result<PathKind, Failure>;
    /// The entries of the absolute `folder` on the machine.
    fn entries(&mut self, folder: &Path) -> Result<Listing, Failure>;
    /// Starts the transfer. It is the command's first effect.
    fn start(&mut self, request: TransferRequest) -> Result<Box<dyn Transfer>, Failure>;
}

/// One transfer: every item lands in one existing folder, each under its own name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransferRequest {
    pub direction: CopyDirection,
    /// The existing folder: on the machine for an upload, local for a download. Absolute.
    pub parent: PathBuf,
    pub items: Vec<TransferItem>,
    /// Folders copy with their contents. Without it, every item is a file.
    pub recursive: bool,
    pub if_exists: IfExists,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransferItem {
    /// Absolute: local for an upload, on the machine for a download. A symlink is followed.
    pub source: PathBuf,
    /// The copy's name inside the parent folder.
    pub name: OsString,
}

/// A running transfer.
pub trait Transfer {
    /// The next event, waiting at most `wait`. `None` when none arrived in time.
    fn next(&mut self, wait: Duration) -> Option<Event>;
    /// Asks for the transfer to stop and its partial files to be discarded. Events continue
    /// until [`Event::Finished`] or [`Event::Failed`], which settle what was already placed.
    fn cancel(&mut self);
    /// Leaves the transfer without cancelling it, so its partial files stay and a rerun
    /// resumes them.
    fn detach(self: Box<Self>);
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Progress(Progress),
    /// The item at `index` of the request settled.
    Item {
        index: usize,
        outcome: ItemOutcome,
    },
    /// Every item settled.
    Finished,
    /// The transfer stopped as a whole. Items that settled before keep their outcome.
    Failed(Failure),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ItemOutcome {
    pub status: ItemStatus,
    /// Files placed for this item, counting those inside a folder.
    pub files: u64,
    /// Bytes placed for this item.
    pub bytes: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ItemStatus {
    Placed,
    /// `-n` kept what was there.
    Skipped,
    Failed(Code),
}

/// One entry of a folder on the machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    /// A folder, or a symlink to one.
    pub directory: bool,
}

/// A folder's entries, in any order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Listing {
    pub entries: Vec<Entry>,
    /// The machine stopped listing at its limit.
    pub truncated: bool,
}

/// What a transfer is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// The sending side reads its files to hash them. `bytes` counts what it read.
    Preparing,
    /// Bytes are moving.
    Transferring,
    /// The receiving side checks every file's hash.
    Verifying,
    /// The receiving side places the files.
    Finishing,
}

/// How far a transfer got, across all its items.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Progress {
    /// Items, counting each source as one, that are done.
    pub done_items: u64,
    pub total_items: u64,
    /// Bytes the receiving side confirmed.
    pub bytes: u64,
    pub total_bytes: u64,
    /// Bytes a second, recently.
    pub rate: u64,
    pub phase: Phase,
}
