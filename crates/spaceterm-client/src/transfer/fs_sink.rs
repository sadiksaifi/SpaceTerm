//! Downloads into the local filesystem.
//!
//! - Each requested path lands in one existing parent folder under the name the caller gives
//!   it, never a name from the manifest.
//! - The manifest is untrusted. Before anything is written, every entry must sit below its
//!   root, below an entry that is a directory, and appear once. Writing walks folders relative
//!   to open descriptors and never follows a link (see [`super::tree`]).
//! - A file downloads into a hidden partial `.spaceterm-<16 hex>.part` beside its destination,
//!   named from the destination and the source's identity, so a rerun of the same download
//!   resumes it. Placing a file renames its partial into place atomically and removes stale
//!   partials of the same destination.
//! - Placed files and created folders keep their mode without setuid and setgid, and their
//!   modification time.
use super::local::plain_name;
use super::sink::{DownloadSink, SinkFile, SinkPlaced, SinkPlan};
use super::tree::{DirTree, KEPT_MODE, Node, TreeWriter};
use super::{EntryPath, Error, IfExists, Mtime, SourceEntry, SourceKind};
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs::File;
use std::io::{Seek, SeekFrom, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::FileExt;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const PARTIAL_PREFIX: &[u8] = b".spaceterm-";
const PARTIAL_SUFFIX: &[u8] = b".part";
const LINK_SUFFIX: &[u8] = b".link";

/// Writes a download below `parent`. Requested path `i` lands at `parent/names[i]`.
pub struct FsDownloadSink {
    parent: PathBuf,
    names: Vec<OsString>,
    if_exists: IfExists,
    tree: Option<Box<dyn TreeWriter>>,
    entries: Vec<Planned>,
    /// Open partial files by entry.
    open: HashMap<u32, File>,
    /// Partial files written and not yet placed.
    partials: HashSet<u32>,
    /// Directories this download created, for their final mode and time.
    created: Vec<u32>,
}

struct Planned {
    /// Every component from the parent folder down, starting with the requested name.
    path: Vec<Vec<u8>>,
    kind: SourceKind,
    /// The partial's name, for a file.
    partial: Option<Vec<u8>>,
}

impl Planned {
    fn components(&self) -> Vec<&[u8]> {
        self.path.iter().map(Vec::as_slice).collect()
    }

    fn split(&self) -> (Vec<&[u8]>, &[u8]) {
        let mut components = self.components();
        let leaf = components.pop().expect("a path has a name");
        (components, leaf)
    }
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
            open: HashMap::new(),
            partials: HashSet::new(),
            created: Vec::new(),
        }
    }

    fn tree(&self) -> Result<&dyn TreeWriter, Error> {
        self.tree.as_deref().ok_or(Error::NotFound)
    }

    fn entry(&self, entry: u32) -> Result<&Planned, Error> {
        self.entries.get(entry as usize).ok_or(Error::NotFound)
    }

    /// Checks the manifest and resolves each entry to its local components.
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
            let mut path = vec![name.clone()];
            match &entry.path {
                None => {}
                Some(below) => {
                    let components = EntryPath::components(below)?;
                    for component in components {
                        // Every ancestor of an entry is a directory entry listed before it.
                        if !directories.contains(&path) {
                            return Err(Error::InvalidEntry);
                        }
                        path.push(component.to_vec());
                    }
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
                SourceKind::File { size, source, .. } => Some(partial_name(
                    path.last().expect("a path has a name"),
                    &source.0,
                    *size,
                )),
                SourceKind::Symlink { .. } => None,
                SourceKind::Unknown(_) => return Err(Error::Unsupported),
            };
            planned.push(Planned {
                path,
                kind: entry.kind.clone(),
                partial,
            });
        }
        Ok(planned)
    }

    fn mtime(mtime: Mtime) -> SystemTime {
        let since = Duration::new(mtime.seconds.unsigned_abs(), mtime.nanos.min(999_999_999));
        if mtime.seconds >= 0 {
            UNIX_EPOCH + since
        } else {
            UNIX_EPOCH - since
        }
    }
}

/// The hidden partial for a destination named `leaf`: fixed length, so a long name never
/// exceeds the filesystem's name limit. Its first half depends on the destination alone, so
/// placing it can find stale partials of the same destination.
fn partial_name(leaf: &[u8], source: &[u8], size: u64) -> Vec<u8> {
    let mut version = blake3::Hasher::new();
    version.update(source);
    version.update(&size.to_le_bytes());
    version.update(leaf);
    let version = version.finalize();
    let mut name = partial_prefix(leaf);
    for byte in &version.as_bytes()[..4] {
        name.extend_from_slice(format!("{byte:02x}").as_bytes());
    }
    name.extend_from_slice(PARTIAL_SUFFIX);
    name
}

fn partial_prefix(leaf: &[u8]) -> Vec<u8> {
    let mut name = PARTIAL_PREFIX.to_vec();
    for byte in &blake3::hash(leaf).as_bytes()[..4] {
        name.extend_from_slice(format!("{byte:02x}").as_bytes());
    }
    name
}

impl DownloadSink for FsDownloadSink {
    fn prepare(&mut self, manifest: &[SourceEntry]) -> Result<Vec<SinkPlan>, Error> {
        let entries = self.resolve(manifest)?;
        let tree = DirTree::open(&self.parent)?;
        let mut plans = Vec::with_capacity(entries.len());
        for entry in &entries {
            let components = entry.components();
            let existing = tree.node(&components)?;
            let refuse = self.if_exists == IfExists::Refuse && existing.is_some();
            let plan = match &entry.kind {
                SourceKind::Directory { .. } => match existing {
                    None | Some(Node::Directory) => SinkPlan::Write { offset: 0 },
                    // Never write below a link, and never turn a file into a folder.
                    Some(Node::Symlink) => return Err(Error::InvalidEntry),
                    Some(Node::File | Node::Other) => return Err(Error::NotADirectory),
                },
                SourceKind::File { size, .. } if !refuse => {
                    let (parent, _) = entry.split();
                    let partial = entry.partial.as_deref().expect("a file has a partial");
                    let held = tree.temp_len(&parent, partial)?.unwrap_or(0);
                    SinkPlan::Write {
                        offset: if held <= *size { held } else { 0 },
                    }
                }
                SourceKind::Symlink { .. } if !refuse => SinkPlan::Write { offset: 0 },
                _ => SinkPlan::Keep,
            };
            if existing == Some(Node::Directory)
                && !matches!(entry.kind, SourceKind::Directory { .. })
                && plan != SinkPlan::Keep
            {
                return Err(Error::DestinationExists);
            }
            plans.push(plan);
        }
        self.entries = entries;
        self.tree = Some(Box::new(tree));
        Ok(plans)
    }

    fn create(&mut self, entry: u32) -> Result<SinkPlaced, Error> {
        let planned = self.entry(entry)?;
        match &planned.kind {
            SourceKind::Directory { .. } => {
                let created = self.tree()?.directory(&planned.components())?;
                if created {
                    self.created.push(entry);
                }
                Ok(SinkPlaced::Placed)
            }
            SourceKind::Symlink { target } => {
                let (parent, leaf) = planned.split();
                let mut temp = partial_prefix(leaf);
                temp.extend_from_slice(LINK_SUFFIX);
                self.tree()?.directory(&parent)?;
                self.tree()?
                    .symlink(&parent, leaf, &target.0, &temp, self.if_exists)
            }
            _ => Err(Error::InvalidEntry),
        }
    }

    fn open(&mut self, entry: u32, offset: u64) -> Result<Box<dyn SinkFile>, Error> {
        let planned = self.entry(entry)?;
        let (parent, _) = planned.split();
        let partial = planned.partial.clone().ok_or(Error::InvalidEntry)?;
        self.tree()?.directory(&parent)?;
        let mut file = self.tree()?.temp(&parent, &partial, offset)?;
        file.seek(SeekFrom::Start(offset))
            .map_err(|error| super::local::io_error(&error))?;
        let writer = file
            .try_clone()
            .map_err(|error| super::local::io_error(&error))?;
        self.open.insert(entry, file);
        self.partials.insert(entry);
        Ok(Box::new(FsSinkFile { file: writer }))
    }

    fn place(&mut self, entry: u32, file: Box<dyn SinkFile>) -> Result<SinkPlaced, Error> {
        drop(file);
        let open = self.open.remove(&entry).ok_or(Error::NotFound)?;
        let planned = self.entry(entry)?;
        let SourceKind::File { mode, mtime, .. } = planned.kind else {
            return Err(Error::InvalidEntry);
        };
        use std::os::unix::fs::PermissionsExt;
        let io = |error: std::io::Error| super::local::io_error(&error);
        open.set_permissions(std::fs::Permissions::from_mode(mode & KEPT_MODE))
            .map_err(io)?;
        open.set_times(std::fs::FileTimes::new().set_modified(Self::mtime(mtime)))
            .map_err(io)?;
        open.sync_all().map_err(io)?;
        drop(open);
        let (parent, leaf) = planned.split();
        let partial = planned.partial.as_deref().ok_or(Error::InvalidEntry)?;
        let placed = self.tree()?.place(&parent, partial, leaf, self.if_exists)?;
        self.tree()?
            .sweep(&parent, &partial_prefix(leaf), PARTIAL_SUFFIX);
        self.partials.remove(&entry);
        Ok(placed)
    }

    fn finish(&mut self) -> Result<Vec<PathBuf>, Error> {
        for &entry in self.created.iter().rev() {
            let planned = self.entry(entry)?;
            if let SourceKind::Directory { mode, mtime } = planned.kind {
                self.tree()?
                    .finish_directory(&planned.components(), mode, Self::mtime(mtime))?;
            }
        }
        Ok(self
            .names
            .iter()
            .map(|name| self.parent.join(name))
            .collect())
    }

    fn discard(&mut self) {
        self.open.clear();
        let Some(tree) = self.tree.as_deref() else {
            return;
        };
        for entry in self.partials.drain() {
            if let Some(planned) = self.entries.get(entry as usize)
                && let Some(partial) = &planned.partial
            {
                let (parent, _) = planned.split();
                tree.discard(&parent, partial);
            }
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
