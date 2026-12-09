//! Transfers (ADR 0070): copying files and folder trees between this client and SpaceTerm Core.
//!
//! This module holds both halves of the primitive under one path:
//!
//! - the wire types of [`spaceterm_protocol::transfer`], re-exported unchanged, and
//! - the client API that runs a transfer over them: [`Transfers`] starts uploads and downloads,
//!   and each returns a [`Transfer`] whose [`TransferEvent`]s report progress, placed paths and
//!   the outcome.
//!
//! Callers name every transfer type through `spaceterm_client::transfer`. Client types whose
//! wire counterpart shares a name carry a `Transfer` prefix, such as [`TransferProgress`] next to
//! the wire [`Progress`].
//!
//! The engine reaches SpaceTerm Core only through [`TransferRoute`], [`TransferLink`] and
//! [`DataPaths`], and local files only through [`UploadSource`] and [`DownloadSink`], so a mobile
//! app supplies its own connection and file access. [`FsUploadSource`] and [`FsDownloadSink`] are
//! the filesystem adapters.
pub use spaceterm_protocol::transfer::*;

mod download;
mod engine;
mod fs_sink;
mod fs_source;
mod link;
mod local;
mod rate;
mod route;
mod sink;
mod source;
mod upload;

#[cfg(test)]
mod tests;

pub use fs_sink::FsDownloadSink;
pub use fs_source::{FsUploadSource, UploadRoot};
pub use link::{SideDial, WorkLink};
pub use route::{
    Answer, DataError, DataPaths, DownloadStream, LinkFailure, ProgressSink, ReplySink,
    TransferLink, TransferRoute, UploadStream,
};
pub use sink::{DownloadSink, SinkFile, SinkPlaced, SinkPlan};
pub use source::{LocalKind, SourceFile, SourceItem, UploadSource};

use crate::CoreError;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How long a transfer keeps trying after a recoverable interruption before it fails.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResumePolicy {
    /// How long to keep reconnecting after the link to SpaceTerm Core ends, counted from the
    /// loss. A transfer that reconnects in time resumes from the bytes SpaceTerm Core holds.
    pub reconnect_for: Duration,
    /// How long to keep retrying while another writer holds a file's partial
    /// ([`Error::UploadInProgress`]). The default outlasts the time SpaceTerm Core takes to
    /// let go of a writer whose client vanished without closing its connection: until the
    /// connection counts as dead, and then until its last writes stall.
    pub in_progress_for: Duration,
}

impl Default for ResumePolicy {
    fn default() -> Self {
        use crate::protocol::limits::{DEAD_AFTER, STALL_AFTER};
        Self {
            reconnect_for: Duration::from_secs(60),
            in_progress_for: DEAD_AFTER + STALL_AFTER + Duration::from_secs(10),
        }
    }
}

/// Why a transfer stopped as a whole. Classifications only: never a path, a name or contents.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum TransferError {
    /// SpaceTerm Core refused a request, or the transfer exceeds one of its
    /// [`Capabilities`] limits.
    #[error("SpaceTerm Core refused the transfer")]
    Core(Error),
    /// A local source could not be read, or changed while it was read.
    #[error("a file to send could not be read")]
    Source(Error),
    /// A downloaded file could not be written locally.
    #[error("a received file could not be written")]
    Sink(Error),
    /// SpaceTerm Core offers no transfers, or not this direction, destination, hash or entry
    /// kind.
    #[error("SpaceTerm Core does not support this transfer")]
    Unsupported,
    /// The link to SpaceTerm Core kept ending and did not stay up within
    /// [`ResumePolicy::reconnect_for`].
    #[error("the connection to SpaceTerm Core ended")]
    Disconnected,
    /// No link to SpaceTerm Core came up within [`ResumePolicy::reconnect_for`].
    #[error("couldn\u{2019}t reach SpaceTerm Core")]
    Route(CoreError),
    /// [`Transfer::cancel`] stopped it, and its partial files were discarded.
    #[error("the transfer was cancelled")]
    Cancelled,
}

/// What a transfer is doing, in the order a transfer goes through them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum TransferPhase {
    /// The client reads its files to hash them, or waits for SpaceTerm Core to plan. No bytes
    /// moved yet.
    Preparing,
    /// Bytes are moving.
    Receiving,
    /// The receiving side checks every file's hash.
    Verifying,
    /// The receiving side places the files.
    Finishing,
}

/// How far one item, and the whole transfer, got. An item is one source of an upload or one
/// requested path of a download, with everything below it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TransferProgress {
    /// The item's index among the transfer's sources or requested paths.
    pub item: u32,
    /// Bytes of the item handed to data streams, or received from them. While
    /// [`TransferPhase::Preparing`], bytes of the item read for hashing.
    pub sent: u64,
    /// Bytes of the item the receiving side holds durably. Progress only feeds a display: the
    /// outcome comes from [`TransferEvent::Finished`].
    pub confirmed: u64,
    pub item_total: u64,
    /// Confirmed bytes across the transfer. While [`TransferPhase::Preparing`], bytes hashed.
    pub transfer_done: u64,
    pub transfer_total: u64,
    /// Bytes a second, smoothed over a few seconds.
    pub rate: u64,
    /// The time left at the current rate, once there is one.
    pub eta: Option<Duration>,
    pub phase: TransferPhase,
}

/// An entry's kind in a [`TransferSummary`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ItemKind {
    File,
    Directory,
    Symlink,
}

/// One manifest entry's outcome.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EntrySummary {
    /// The item the entry belongs to.
    pub item: u32,
    pub kind: ItemKind,
    /// The file's size; zero for directories and symlinks.
    pub bytes: u64,
    pub status: EntryStatus,
}

/// Every entry's outcome, in manifest order. Placement stops at the first failure, so entries
/// after it are [`EntryStatus::NotPlaced`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TransferSummary {
    pub entries: Vec<EntrySummary>,
}

/// What a running transfer reports. `P` is where a placed item is: a [`MachinePath`] for an
/// upload, a local [`std::path::PathBuf`] for a download.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TransferEvent<P> {
    Progress(TransferProgress),
    /// Item `item` landed at `path`.
    Placed {
        item: u32,
        path: P,
    },
    /// Final. Every entry settled; some may have failed.
    Finished(TransferSummary),
    /// Final. The transfer stopped as a whole. Items placed before keep their place.
    Failed(TransferError),
}

/// A running transfer. Its events arrive on [`Transfer::events`] until a final
/// [`TransferEvent::Finished`] or [`TransferEvent::Failed`], or until it is detached.
///
/// Dropping it detaches it.
pub struct Transfer<P> {
    events: async_channel::Receiver<TransferEvent<P>>,
    control: Arc<engine::Control>,
}

impl<P> Transfer<P> {
    /// The event stream. It serves blocking callers through `recv_blocking` and async callers
    /// through `recv`, and closes after the final event or a detach.
    pub fn events(&self) -> &async_channel::Receiver<TransferEvent<P>> {
        &self.events
    }

    /// Stops the transfer and discards its partial files, on SpaceTerm Core and locally. The
    /// final event is [`TransferError::Cancelled`] unless the transfer already settled.
    pub fn cancel(&self) {
        self.control.stop(engine::Stop::Cancel);
    }

    /// Stops the transfer without cancelling it: partial files stay, so a later transfer of the
    /// same files resumes them. No further events arrive.
    pub fn detach(&self) {
        self.control.stop(engine::Stop::Detach);
    }
}

impl<P> Drop for Transfer<P> {
    fn drop(&mut self) {
        self.detach();
    }
}

/// Starts transfers to and from one Machine's SpaceTerm Core.
#[derive(Clone)]
pub struct Transfers {
    route: Arc<dyn TransferRoute>,
    policy: ResumePolicy,
}

impl Transfers {
    pub fn new(route: Arc<dyn TransferRoute>, policy: ResumePolicy) -> Self {
        Self { route, policy }
    }

    /// What SpaceTerm Core supports, connecting by `deadline` if needed.
    pub fn capabilities(&self, deadline: Instant) -> Result<Capabilities, TransferError> {
        engine::capabilities(self.route.as_ref(), deadline)
    }

    /// Uploads `source` to `destination`. Each [`TransferEvent::Placed`] names a top-level
    /// entry's path on the Machine.
    pub fn upload(
        &self,
        source: Box<dyn UploadSource>,
        destination: Destination,
    ) -> Transfer<MachinePath> {
        engine::spawn(Arc::clone(&self.route), self.policy, move |run| {
            upload::run(run, source, destination)
        })
    }

    /// Downloads `paths` into `sink`, each with its contents when `recurse`. Each
    /// [`TransferEvent::Placed`] names where a requested path landed locally. Cancelling also
    /// discards the sink's partial files; detaching keeps them, so the same download resumes.
    pub fn download(
        &self,
        paths: Vec<MachinePath>,
        recurse: bool,
        mut sink: Box<dyn DownloadSink>,
    ) -> Transfer<PathBuf> {
        engine::spawn(Arc::clone(&self.route), self.policy, move |run| {
            let outcome = download::run(run, paths, recurse, sink.as_mut());
            if matches!(outcome, Err(engine::Halt::Stopped(engine::Stop::Cancel))) {
                sink.discard();
            }
            outcome
        })
    }
}
