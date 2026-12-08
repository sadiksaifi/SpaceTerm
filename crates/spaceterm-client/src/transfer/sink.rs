//! Where a download writes. A desktop or CLI uses [`super::FsDownloadSink`]; a mobile app
//! supplies its own file access. The manifest comes from SpaceTerm Core and is untrusted input:
//! a sink names each root after the path the caller requested and never writes outside it.
use super::{Error, SourceEntry};
use std::path::PathBuf;

/// The local side of one download. The engine calls it from one thread, in this order:
/// [`DownloadSink::prepare`], [`DownloadSink::create`] for directories and symlinks in manifest
/// order, then [`DownloadSink::open`] and [`DownloadSink::place`] for each file, then
/// [`DownloadSink::finish`]. [`DownloadSink::discard`] may come at any point instead.
pub trait DownloadSink: Send {
    /// Checks the whole manifest before anything is written and plans each entry, in manifest
    /// order. A manifest that names a path outside its root, repeats a path, or puts an entry
    /// below one that is not a directory is [`Error::InvalidEntry`].
    fn prepare(&mut self, manifest: &[SourceEntry]) -> Result<Vec<SinkPlan>, Error>;
    /// Creates directory or symlink entry `entry`. Under `refuse`, a symlink whose destination
    /// appeared since `prepare` stays, and the result is [`SinkPlaced::Existed`].
    fn create(&mut self, entry: u32) -> Result<SinkPlaced, Error>;
    /// Opens file entry `entry` to write from `offset`. Its bytes before `offset` are the
    /// file's prefix from an earlier attempt; an offset of zero starts the file over.
    fn open(&mut self, entry: u32, offset: u64) -> Result<Box<dyn SinkFile>, Error>;
    /// Places a file whose hash the engine verified. Under `refuse`, a destination that appeared
    /// since `prepare` stays, and the result is [`SinkPlaced::Existed`].
    fn place(&mut self, entry: u32, file: Box<dyn SinkFile>) -> Result<SinkPlaced, Error>;
    /// Gives directories their mode and modification time, and returns where each requested
    /// path landed, in request order.
    fn finish(&mut self) -> Result<Vec<PathBuf>, Error>;
    /// Removes every partial file the sink wrote, as when the person cancels.
    fn discard(&mut self);
}

/// What a sink does with one manifest entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SinkPlan {
    /// Write it. For a file, `offset` bytes from an earlier attempt are already held.
    Write { offset: u64 },
    /// Keep what exists at its destination, under `refuse`.
    Keep,
}

/// How a verified file was placed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SinkPlaced {
    Placed,
    Existed,
}

/// One partial download file.
pub trait SinkFile: Send {
    /// Reads back bytes written before, to verify a resumed prefix.
    fn read_at(&mut self, offset: u64, into: &mut [u8]) -> Result<usize, Error>;
    /// Appends `bytes`.
    fn write(&mut self, bytes: &[u8]) -> Result<(), Error>;
}
