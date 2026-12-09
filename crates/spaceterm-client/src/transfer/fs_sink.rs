//! Downloads into the local filesystem.
//!
//! - Each requested path lands in one existing parent folder under the name the caller gives
//!   it, never a name from the manifest.
//! - The manifest is untrusted. Before anything is written, every entry must sit below its
//!   root, below an entry that is a directory, and appear once. Writing walks folders relative
//!   to open descriptors and never follows a link, through the [`TreeWriter`] SpaceTerm Core
//!   places uploads with.
//! - A file downloads into a hidden partial `.spaceterm-<16 hex>.part` beside its destination,
//!   named from the destination and the source's identity, so a rerun of the same download
//!   resumes it. Placing a file renames its partial into place atomically and removes stale
//!   partials of the same destination that this account owns, nothing else links to and no
//!   live writer holds.
//! - One download writes a partial at a time: the sink holds the partial's lock from opening it
//!   until it is placed, and a second download of the same file gets
//!   [`Error::UploadInProgress`].
//! - Placed files and created folders keep their mode without setuid and setgid, and their
//!   modification time.
use super::local::plain_name;
use super::sink::{DownloadSink, SinkFile, SinkPlaced, SinkPlan};
use super::{EntryPath, Error, IfExists, SourceEntry, SourceKind};
use crate::tree_writer::{Attributes, Existing, Placed, Reuse, Staged, TempName, TreeWriter};
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs::File;
use std::io::{Seek, SeekFrom, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::FileExt;
use std::path::PathBuf;

/// Writes a download below `parent`. Requested path `i` lands at `parent/names[i]`.
pub struct FsDownloadSink {
    parent: PathBuf,
    names: Vec<OsString>,
    if_exists: IfExists,
    tree: Option<TreeWriter>,
    entries: Vec<Planned>,
    /// Partial files opened and not yet placed, by entry.
    staged: HashMap<u32, Staged>,
}

struct Planned {
    /// The path below the parent folder, starting with the requested name.
    path: EntryPath,
    kind: SourceKind,
    /// The partial's name, for a file.
    partial: Option<TempName>,
}

impl FsDownloadSink {
    /// Downloads into the existing folder `parent`. `names` holds one plain name for each
    /// requested path, in request order.
    pub fn new(parent: PathBuf, names: Vec<OsString>, if_exists: IfExists) -> Self {
        Self {
            parent,
            names,
            if_exists,
            tree: None,
            entries: Vec::new(),
            staged: HashMap::new(),
        }
    }

    fn tree(&mut self) -> Result<&mut TreeWriter, Error> {
        self.tree.as_mut().ok_or(Error::NotFound)
    }

    fn entry(&self, entry: u32) -> Result<&Planned, Error> {
        self.entries.get(entry as usize).ok_or(Error::NotFound)
    }

    /// Checks the manifest and resolves each entry to its path below the parent folder.
    fn resolve(&self, manifest: &[SourceEntry]) -> Result<Vec<Planned>, Error> {
        let names = self
            .names
            .iter()
            .map(|name| {
                let name = name.as_bytes();
                plain_name(name)
                    .then(|| name.to_vec())
                    .ok_or(Error::InvalidEntry)
            })
            .collect::<Result<Vec<_>, _>>()?;
        if names.iter().collect::<HashSet<_>>().len() != names.len() {
            return Err(Error::InvalidEntry);
        }
        let mut seen = HashSet::new();
        let mut directories = HashSet::new();
        let mut planned = Vec::with_capacity(manifest.len());
        for entry in manifest {
            let name = names.get(entry.root as usize).ok_or(Error::InvalidEntry)?;
            let mut path = name.clone();
            let mut leaf = name.as_slice();
            if let Some(below) = &entry.path {
                for component in below.components()? {
                    // Every ancestor of an entry is a directory entry listed before it.
                    if !directories.contains(&path) {
                        return Err(Error::InvalidEntry);
                    }
                    path.push(b'/');
                    path.extend_from_slice(component);
                    leaf = component;
                }
            }
            if !seen.insert(path.clone()) {
                return Err(Error::InvalidEntry);
            }
            let partial = match &entry.kind {
                SourceKind::Directory { .. } => {
                    directories.insert(path.clone());
                    None
                }
                SourceKind::File { size, source, .. } => Some(partial_name(leaf, &source.0, *size)),
                SourceKind::Symlink { .. } => None,
                SourceKind::Unknown(_) => return Err(Error::Unsupported),
            };
            planned.push(Planned {
                path: EntryPath(path),
                kind: entry.kind.clone(),
                partial,
            });
        }
        Ok(planned)
    }
}

/// The hidden partial for a destination named `leaf`. Its first half depends on the destination
/// alone, so placing it can find stale partials of the same destination. Its second half
/// depends on the source's identity, so a changed source never continues an old partial.
fn partial_name(leaf: &[u8], source: &[u8], size: u64) -> TempName {
    let mut version = blake3::Hasher::new();
    version.update(source);
    version.update(&size.to_le_bytes());
    version.update(leaf);
    let mut name = [0; 8];
    name[..4].copy_from_slice(&destination_half(leaf));
    name[4..].copy_from_slice(&version.finalize().as_bytes()[..4]);
    TempName::from_bytes(name)
}

fn destination_half(leaf: &[u8]) -> [u8; 4] {
    let mut half = [0; 4];
    half.copy_from_slice(&blake3::hash(leaf).as_bytes()[..4]);
    half
}

fn placed(placed: Placed) -> SinkPlaced {
    match placed {
        Placed::Placed => SinkPlaced::Placed,
        Placed::Existed => SinkPlaced::Existed,
    }
}

impl DownloadSink for FsDownloadSink {
    fn prepare(&mut self, manifest: &[SourceEntry]) -> Result<Vec<SinkPlan>, Error> {
        let entries = self.resolve(manifest)?;
        let mut tree = TreeWriter::open(&self.parent)?;
        let mut plans = Vec::with_capacity(entries.len());
        // Requested folders whose symlink `replace` swaps for a new folder, so nothing lies
        // below them yet.
        let mut swapped: Vec<Vec<u8>> = Vec::new();
        for entry in &entries {
            let fresh = swapped.iter().any(|root| {
                entry.path.0.starts_with(root) && entry.path.0.get(root.len()) == Some(&b'/')
            });
            let existing = if fresh {
                None
            } else {
                tree.existing(&entry.path)?
            };
            let refuse = self.if_exists == IfExists::Refuse && existing.is_some();
            let root = !entry.path.0.contains(&b'/');
            let plan = match &entry.kind {
                SourceKind::Directory { .. } => match existing {
                    None | Some(Existing::Directory) => SinkPlan::Write { offset: 0 },
                    // `replace` swaps a link at a requested folder itself, never its target.
                    Some(Existing::Symlink) if root && self.if_exists == IfExists::Replace => {
                        swapped.push(entry.path.0.clone());
                        SinkPlan::Write { offset: 0 }
                    }
                    // Never write below a link, and never turn a file into a folder.
                    Some(Existing::Symlink) => return Err(Error::InvalidEntry),
                    Some(Existing::File | Existing::Other) => return Err(Error::NotADirectory),
                },
                SourceKind::File { .. } if fresh => SinkPlan::Write { offset: 0 },
                SourceKind::File { size, .. } if !refuse => {
                    let partial = entry.partial.expect("a file has a partial");
                    let held = tree.resumable(&entry.path, partial)?;
                    SinkPlan::Write {
                        offset: if held <= *size { held } else { 0 },
                    }
                }
                SourceKind::Symlink { .. } if !refuse => SinkPlan::Write { offset: 0 },
                _ => SinkPlan::Keep,
            };
            if existing == Some(Existing::Directory)
                && !matches!(entry.kind, SourceKind::Directory { .. })
                && plan != SinkPlan::Keep
            {
                return Err(Error::DestinationExists);
            }
            plans.push(plan);
        }
        self.entries = entries;
        self.tree = Some(tree);
        Ok(plans)
    }

    fn create(&mut self, entry: u32) -> Result<SinkPlaced, Error> {
        let if_exists = self.if_exists;
        let planned = self.entry(entry)?;
        let (path, kind) = (planned.path.clone(), planned.kind.clone());
        match kind {
            SourceKind::Directory { mode, mtime } => {
                // A folder that exists takes the entries below it, so it counts as placed.
                self.tree()?
                    .directory(&path, Attributes { mode, mtime }, if_exists)?;
                Ok(SinkPlaced::Placed)
            }
            SourceKind::Symlink { target } => {
                self.tree()?.symlink(&path, &target, if_exists).map(placed)
            }
            _ => Err(Error::InvalidEntry),
        }
    }

    fn open(&mut self, entry: u32, offset: u64) -> Result<Box<dyn SinkFile>, Error> {
        let planned = self.entry(entry)?;
        let partial = planned.partial.ok_or(Error::InvalidEntry)?;
        let path = planned.path.clone();
        // A file opened again, as after a lost link, continues the partial it holds.
        if !self.staged.contains_key(&entry) {
            let staged = self.tree()?.stage(&path, partial, Reuse::Resume)?;
            self.staged.insert(entry, staged);
        }
        let staged = self.staged.get_mut(&entry).ok_or(Error::NotFound)?;
        // Bytes an earlier attempt never wrote cannot be this file's prefix.
        if staged.len()? < offset {
            return Err(Error::InvalidEntry);
        }
        let io = |error: std::io::Error| super::local::io_error(&error);
        staged.file().set_len(offset).map_err(io)?;
        let mut file = staged.file().try_clone().map_err(io)?;
        file.seek(SeekFrom::Start(offset)).map_err(io)?;
        Ok(Box::new(FsSinkFile { file }))
    }

    fn place(&mut self, entry: u32, file: Box<dyn SinkFile>) -> Result<SinkPlaced, Error> {
        drop(file);
        let if_exists = self.if_exists;
        let staged = self.staged.remove(&entry).ok_or(Error::NotFound)?;
        let planned = self.entry(entry)?;
        let SourceKind::File { mode, mtime, .. } = planned.kind else {
            return Err(Error::InvalidEntry);
        };
        let path = planned.path.clone();
        let family = planned.partial.map(|partial| partial.bytes());
        let tree = self.tree()?;
        let result = tree.place(staged, Attributes { mode, mtime }, if_exists)?;
        // Partials of the same destination from other versions of the source.
        tree.sweep(&path, |name| {
            family.is_some_and(|family| name.bytes()[..4] == family[..4])
        });
        Ok(placed(result))
    }

    fn finish(&mut self) -> Result<Vec<PathBuf>, Error> {
        if let Some(tree) = self.tree.take()
            && let Err(failed) = tree.finish()
            && let Some((_, error)) = failed.first()
        {
            return Err(*error);
        }
        Ok(self
            .names
            .iter()
            .map(|name| self.parent.join(name))
            .collect())
    }

    fn discard(&mut self) {
        for (_, staged) in self.staged.drain() {
            staged.discard();
        }
    }
}

struct FsSinkFile {
    file: File,
}

impl SinkFile for FsSinkFile {
    fn read_at(&mut self, offset: u64, into: &mut [u8]) -> Result<usize, Error> {
        self.file
            .read_at(into, offset)
            .map_err(|error| super::local::io_error(&error))
    }

    fn write(&mut self, bytes: &[u8]) -> Result<(), Error> {
        self.file
            .write_all(bytes)
            .map_err(|error| super::local::io_error(&error))
    }
}
