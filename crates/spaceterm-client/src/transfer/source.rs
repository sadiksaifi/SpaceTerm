//! What an upload reads. A desktop or CLI uses [`super::FsUploadSource`]; a mobile app supplies
//! its own file access.
use super::{EntryPath, Error, Hash, LinkTarget, Mtime};

/// The files and folders one upload sends.
pub trait UploadSource: Send {
    /// Every entry, in manifest order: each item's top-level entry, then the entries below it,
    /// parents before children. Checks `cancelled` while it walks. Called once.
    fn entries(&mut self, cancelled: &dyn Fn() -> bool) -> Result<Vec<SourceItem>, Error>;
    /// Opens file entry `entry`, an index into [`UploadSource::entries`], for reading. Workers
    /// on other threads call it, one at a time.
    fn open(&mut self, entry: u32) -> Result<Box<dyn SourceFile>, Error>;
}

/// One entry of an upload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceItem {
    /// The index of the source this entry belongs to.
    pub item: u32,
    /// The entry's manifest path. Its first component is the top-level name at the destination.
    pub path: EntryPath,
    pub kind: LocalKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LocalKind {
    File {
        size: u64,
        mode: u32,
        mtime: Mtime,
        /// The file's hash when the caller already knows it, such as from an earlier attempt.
        /// Otherwise the engine reads the file once to hash it.
        hash: Option<Hash>,
    },
    Directory {
        mode: u32,
        mtime: Mtime,
    },
    Symlink {
        target: LinkTarget,
    },
}

/// One open source file.
pub trait SourceFile: Send {
    /// Reads at `offset`. `Ok(0)` means end of file.
    fn read_at(&mut self, offset: u64, into: &mut [u8]) -> Result<usize, Error>;
    /// [`Error::SourceChanged`] when the file no longer matches what
    /// [`UploadSource::entries`] listed.
    fn check(&self) -> Result<(), Error>;
}
