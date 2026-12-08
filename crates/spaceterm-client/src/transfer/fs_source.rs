//! Uploads from the local filesystem.
//!
//! - A symlink named as a source is followed. A symlink inside a folder is sent as a link.
//! - Devices, FIFOs and sockets inside a folder are skipped; one named as a source is
//!   [`Error::Unsupported`].
//! - Files open without blocking and without following links below a source, and each file is
//!   checked against what the walk saw before and after it is read, so a file that changes or is
//!   swapped for a FIFO or a link fails with [`Error::SourceChanged`] instead of sending other
//!   bytes or hanging.
use super::local::{io_error, plain_name};
use super::source::{LocalKind, SourceFile, SourceItem, UploadSource};
use super::{EntryPath, Error, LinkTarget, Mtime};
use std::ffi::OsString;
use std::fs::{File, Metadata, OpenOptions};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt};
use std::path::PathBuf;

/// One source the person named, and the top-level name it lands under, which lets a caller
/// rename it, as `cp a.png :~/p/hero.png` does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UploadRoot {
    pub path: PathBuf,
    /// One plain path component.
    pub name: OsString,
}

/// Uploads files and folders from local paths. Each [`UploadRoot`] is one item.
pub struct FsUploadSource {
    roots: Vec<UploadRoot>,
    recurse: bool,
    /// Each listed entry's local path, how it opens, and what the walk saw.
    walked: Vec<Walked>,
}

struct Walked {
    path: PathBuf,
    /// Named by the person, so a symlink to it is followed.
    root: bool,
    stamp: Option<Stamp>,
}

impl Walked {
    fn below(path: PathBuf, stamp: Option<Stamp>) -> Self {
        Self {
            path,
            root: false,
            stamp,
        }
    }
}

/// What identifies one version of a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stamp {
    device: u64,
    inode: u64,
    size: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

impl Stamp {
    fn of(metadata: &Metadata) -> Self {
        Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            size: metadata.size(),
            modified: (metadata.mtime(), metadata.mtime_nsec()),
            changed: (metadata.ctime(), metadata.ctime_nsec()),
        }
    }
}

impl FsUploadSource {
    /// Uploads `roots`. Without `recurse`, a folder is refused as [`Error::InvalidEntry`].
    pub fn new(roots: Vec<UploadRoot>, recurse: bool) -> Self {
        Self {
            roots,
            recurse,
            walked: Vec::new(),
        }
    }

    fn walk(
        &mut self,
        folder: &std::path::Path,
        prefix: &[u8],
        item: u32,
        items: &mut Vec<SourceItem>,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), Error> {
        let mut names = std::fs::read_dir(folder)
            .map_err(|error| io_error(&error))?
            .map(|entry| entry.map(|entry| entry.file_name()))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| io_error(&error))?;
        names.sort();
        for name in names {
            if cancelled() {
                return Err(Error::Cancelled);
            }
            let path = folder.join(&name);
            let metadata = match std::fs::symlink_metadata(&path) {
                Ok(metadata) => metadata,
                // Removed since the folder was read.
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(io_error(&error)),
            };
            let mut entry = prefix.to_vec();
            entry.push(b'/');
            entry.extend_from_slice(name.as_bytes());
            let kind = metadata.file_type();
            if kind.is_symlink() {
                let target = std::fs::read_link(&path).map_err(|error| io_error(&error))?;
                let kind = LocalKind::Symlink {
                    target: LinkTarget(target.into_os_string().into_vec()),
                };
                self.push(items, Walked::below(path, None), item, &entry, kind);
            } else if kind.is_dir() {
                let walked = Walked::below(path.clone(), None);
                self.push(items, walked, item, &entry, directory(&metadata));
                self.walk(&path, &entry, item, items, cancelled)?;
            } else if kind.is_file() {
                let walked = Walked::below(path, Some(Stamp::of(&metadata)));
                self.push(items, walked, item, &entry, file(&metadata));
            }
        }
        Ok(())
    }

    fn push(
        &mut self,
        items: &mut Vec<SourceItem>,
        walked: Walked,
        item: u32,
        entry: &[u8],
        kind: LocalKind,
    ) {
        self.walked.push(walked);
        items.push(SourceItem {
            item,
            path: EntryPath(entry.to_vec()),
            kind,
        });
    }
}

fn mode(metadata: &Metadata) -> u32 {
    metadata.mode() & 0o7777
}

fn mtime(metadata: &Metadata) -> Mtime {
    Mtime {
        seconds: metadata.mtime(),
        nanos: metadata.mtime_nsec().clamp(0, 999_999_999) as u32,
    }
}

fn file(metadata: &Metadata) -> LocalKind {
    LocalKind::File {
        size: metadata.size(),
        mode: mode(metadata),
        mtime: mtime(metadata),
        hash: None,
    }
}

fn directory(metadata: &Metadata) -> LocalKind {
    LocalKind::Directory {
        mode: mode(metadata),
        mtime: mtime(metadata),
    }
}

impl UploadSource for FsUploadSource {
    fn entries(&mut self, cancelled: &dyn Fn() -> bool) -> Result<Vec<SourceItem>, Error> {
        self.walked.clear();
        let mut items = Vec::new();
        for (index, root) in self.roots.clone().into_iter().enumerate() {
            let name = root.name.as_bytes();
            if !plain_name(name) {
                return Err(Error::InvalidEntry);
            }
            let item = index as u32;
            let metadata = std::fs::metadata(&root.path).map_err(|error| io_error(&error))?;
            let kind = metadata.file_type();
            if kind.is_dir() {
                if !self.recurse {
                    return Err(Error::InvalidEntry);
                }
                let walked = Walked {
                    path: root.path.clone(),
                    root: true,
                    stamp: None,
                };
                self.push(&mut items, walked, item, name, directory(&metadata));
                self.walk(&root.path, name, item, &mut items, cancelled)?;
            } else if kind.is_file() {
                let walked = Walked {
                    path: root.path,
                    root: true,
                    stamp: Some(Stamp::of(&metadata)),
                };
                self.push(&mut items, walked, item, name, file(&metadata));
            } else {
                return Err(Error::Unsupported);
            }
        }
        Ok(items)
    }

    fn open(&mut self, entry: u32) -> Result<Box<dyn SourceFile>, Error> {
        let walked = self.walked.get(entry as usize).ok_or(Error::NotFound)?;
        let stamp = walked.stamp.ok_or(Error::InvalidEntry)?;
        let mut flags = libc::O_NONBLOCK | libc::O_CLOEXEC;
        if !walked.root {
            flags |= libc::O_NOFOLLOW;
        }
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(flags)
            .open(&walked.path)
            .map_err(|error| match io_error(&error) {
                Error::InvalidEntry | Error::NotFound => Error::SourceChanged,
                error => error,
            })?;
        let opened = FsFile { file, stamp };
        opened.check()?;
        Ok(Box::new(opened))
    }
}

struct FsFile {
    file: File,
    stamp: Stamp,
}

impl SourceFile for FsFile {
    fn read_at(&mut self, offset: u64, into: &mut [u8]) -> Result<usize, Error> {
        loop {
            match self.file.read_at(into, offset) {
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                result => return result.map_err(|error| io_error(&error)),
            }
        }
    }

    fn check(&self) -> Result<(), Error> {
        let metadata = self.file.metadata().map_err(|error| io_error(&error))?;
        if metadata.is_file() && Stamp::of(&metadata) == self.stamp {
            Ok(())
        } else {
            Err(Error::SourceChanged)
        }
    }
}
