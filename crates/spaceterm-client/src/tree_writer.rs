//! Tree-safe filesystem writes below one root directory, under ADR 0070.
//!
//! A manifest is untrusted input on both sides of a Transfer: SpaceTerm Core places what a client
//! uploads, and a client places what SpaceTerm Core lets it download. A [`TreeWriter`] places
//! files, directories and symlinks named by manifest paths below one root, and never writes
//! outside it:
//!
//! - Every path is relative, and no component is empty, `.` or `..` ([`EntryPath::components`]).
//! - No path repeats, no entry lies below an entry that is not a directory, and a directory is
//!   named before the entries below it ([`Claims`]).
//! - Every folder is opened relative to its parent's descriptor without following links, so a
//!   symlink among an entry's ancestors is refused, also one planted while the writer runs.
//! - A file is written under a short temporary name beside its destination, synced, given its
//!   mode and modification time, and then renamed into place, so it never appears half-written.
//!   A symlink is placed the same way.
//! - [`IfExists::Refuse`] never replaces what exists. [`IfExists::Replace`] replaces a symlink
//!   itself, never its target.
//! - An entry never lands on what the same writer placed for another entry, as two names that
//!   differ only in case do on a case-insensitive filesystem: that entry is
//!   [`Error::DestinationExists`].
//! - Modes lose setuid and setgid, and ownership is never set.
//!
//! How to write one tree:
//!
//! 1. [`TreeWriter::open`] the root, or wrap a directory with [`TreeWriter::new`].
//! 2. For each entry, a directory before the entries below it: [`TreeWriter::directory`],
//!    [`TreeWriter::symlink`], or for a file
//!    [`TreeWriter::stage`], write its bytes to [`Staged::file`], then [`TreeWriter::place`].
//!    A file that already lies in another directory of the same filesystem moves in with
//!    [`TreeWriter::adopt`].
//! 3. [`TreeWriter::finish`], which gives each directory the writer created its mode and
//!    modification time. A directory that existed keeps its own.
//!
//! Failures are typed [`Error`]s and never carry a path. This module only needs a Unix system
//! with the `*at` calls, so it builds for iOS and Android too.
use crate::transfer::{EntryPath, Error, IfExists, LinkTarget, Mtime};
use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, CString};
use std::fs::File;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::Arc;

/// Mode bits a placed file keeps: permissions, without setuid, setgid and the sticky bit.
const FILE_MODE: u32 = 0o777;
/// Mode bits a placed directory keeps: permissions and the sticky bit, without setuid and setgid.
const DIRECTORY_MODE: u32 = 0o1777;
/// The mode of a file before it is placed: its writer's alone, to read and write.
const TEMPORARY_MODE: u32 = 0o600;

/// The manifest rules that need no filesystem: no path repeats, and no entry lies below an entry
/// that is not a directory. SpaceTerm Core checks an upload's manifest with it when the upload
/// opens, and a [`TreeWriter`] checks every path it is given.
#[derive(Default)]
pub struct Claims {
    /// Each claimed path, and whether it is a directory.
    entries: HashMap<Vec<u8>, bool>,
    /// Every ancestor of a claimed path.
    parents: HashSet<Vec<u8>>,
}

impl Claims {
    /// Claims `path` for one entry. [`Error::InvalidEntry`] when the path breaks a rule of
    /// [`EntryPath::components`], repeats a claimed path, lies below a claimed entry that is
    /// not a directory, or is claimed after an entry below it. So a manifest names a directory
    /// before the entries below it, or not at all.
    pub fn claim(&mut self, path: &EntryPath, directory: bool) -> Result<(), Error> {
        let components = path.components()?;
        if self.entries.contains_key(path.0.as_slice()) || self.parents.contains(path.0.as_slice())
        {
            return Err(Error::InvalidEntry);
        }
        let ancestors = ancestors(&path.0, &components);
        if ancestors
            .iter()
            .any(|ancestor| self.entries.get(*ancestor) == Some(&false))
        {
            return Err(Error::InvalidEntry);
        }
        for ancestor in ancestors {
            if !self.parents.contains(ancestor) {
                self.parents.insert(ancestor.to_vec());
            }
        }
        self.entries.insert(path.0.clone(), directory);
        Ok(())
    }

    /// Gives up the claim on `path` of an entry that was not placed, so it may be claimed
    /// again. Its ancestors stay claimed as parents, as the next claim of `path` needs them.
    fn release(&mut self, path: &EntryPath) {
        self.entries.remove(path.0.as_slice());
    }
}

/// Every strict prefix of `path` that ends at a component boundary, shortest first.
fn ancestors<'a>(path: &'a [u8], components: &[&[u8]]) -> Vec<&'a [u8]> {
    let mut end = 0;
    components[..components.len() - 1]
        .iter()
        .map(|component| {
            end += component.len();
            let ancestor = &path[..end];
            end += 1;
            ancestor
        })
        .collect()
}

/// The mode and modification time a placed entry gets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Attributes {
    /// Permission bits. Setuid and setgid are dropped, and for a file the sticky bit too.
    pub mode: u32,
    pub mtime: Mtime,
}

/// What a path names before anything is placed there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Existing {
    File,
    Directory,
    /// A symlink itself, whatever it points to.
    Symlink,
    /// A device, FIFO or socket.
    Other,
}

/// What became of an entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Placed {
    Placed,
    /// The destination existed under [`IfExists::Refuse`] and stays.
    Existed,
}

/// What became of a file offered to [`TreeWriter::adopt`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Adopted {
    Placed,
    /// The destination existed under [`IfExists::Refuse`] and stays. The offered file stays
    /// where it was.
    Existed,
    /// The file lies on another filesystem and stays where it was. Copy it into a
    /// [`TreeWriter::stage`]d file instead.
    CrossDevice,
}

/// The name of a temporary file: `.spaceterm-<16 hex digits>.part`. Short and of one length, so
/// it fits beside a destination whose own name is as long as the filesystem allows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TempName([u8; 8]);

impl TempName {
    /// A name no other writer uses.
    pub fn random() -> Result<Self, Error> {
        let mut bytes = [0; 8];
        getrandom::fill(&mut bytes).map_err(|_| Error::Unavailable)?;
        Ok(Self(bytes))
    }

    /// The name `bytes` spell, so a writer finds its temporary file again to resume it.
    pub fn from_bytes(bytes: [u8; 8]) -> Self {
        Self(bytes)
    }

    /// The eight bytes the name spells.
    pub fn bytes(self) -> [u8; 8] {
        self.0
    }

    /// The temporary file name `name` spells, if it is one.
    fn parse(name: &[u8]) -> Option<Self> {
        let hex = name.strip_prefix(b".spaceterm-")?.strip_suffix(b".part")?;
        let (pairs, []) = hex.as_chunks::<2>() else {
            return None;
        };
        let mut bytes = [0; 8];
        if pairs.len() != bytes.len() {
            return None;
        }
        let digit = |byte: u8| match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            _ => None,
        };
        for (byte, [high, low]) in bytes.iter_mut().zip(pairs) {
            *byte = digit(*high)? << 4 | digit(*low)?;
        }
        Some(Self(bytes))
    }

    fn file_name(self) -> CString {
        let mut name = String::from(".spaceterm-");
        for byte in self.0 {
            name.push_str(&format!("{byte:02x}"));
        }
        name.push_str(".part");
        // Hex digits and ASCII letters hold no NUL.
        CString::new(name).unwrap_or_default()
    }
}

/// Whether [`TreeWriter::stage`] may continue a temporary file that exists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reuse {
    /// Create the file. One that exists under the name is replaced by an empty file.
    Fresh,
    /// Keep the bytes of a file that exists under the name, when this account alone owns it
    /// and nothing else links to it. Otherwise it is replaced by an empty file.
    Resume,
}

/// A temporary file beside its destination. It appears under its final name only through
/// [`TreeWriter::place`]. Dropping it leaves the temporary file, which a later
/// [`Reuse::Resume`] continues; [`Staged::discard`] removes it.
pub struct Staged {
    parent: Arc<OwnedFd>,
    leaf: CString,
    temp: CString,
    file: File,
}

impl Staged {
    /// The file to write. It opens for reading and writing, positioned at its start.
    pub fn file(&mut self) -> &mut File {
        &mut self.file
    }

    /// The bytes the temporary file holds: zero when fresh, and what an earlier writer left
    /// under [`Reuse::Resume`].
    pub fn len(&self) -> Result<u64, Error> {
        self.file
            .metadata()
            .map(|metadata| metadata.len())
            .map_err(|_| Error::Unavailable)
    }

    /// Whether the temporary file holds no bytes.
    pub fn is_empty(&self) -> Result<bool, Error> {
        self.len().map(|len| len == 0)
    }

    /// Removes the temporary file, unless its name holds another file by now.
    pub fn discard(self) {
        if self.named() {
            let _ = unlink_at(self.parent.as_fd(), &self.temp, false);
        }
    }

    /// Whether the temporary name still holds the file this writer locked and wrote.
    fn named(&self) -> bool {
        file_identity(&self.file)
            .is_some_and(|own| identity_at(self.parent.as_fd(), &self.temp) == Some(own))
    }
}

/// Places entries below one root directory. See the [module](self).
pub struct TreeWriter {
    root: Arc<OwnedFd>,
    claims: Claims,
    /// The parent directory of the last entry, since a manifest lists a directory's entries
    /// together.
    parent: Option<(Vec<u8>, Arc<OwnedFd>)>,
    /// The directories this writer created, whose mode and modification time
    /// [`Self::finish`] sets.
    directories: Vec<(EntryPath, Attributes)>,
    /// The device and inode of everything this writer placed.
    placed: HashSet<(u64, u64)>,
}

impl TreeWriter {
    /// Opens the existing directory `root`. The root itself may be a symlink or lie below one:
    /// the person named it. [`Error::ParentMissing`] when nothing is there, and
    /// [`Error::NotADirectory`] when it is no directory.
    pub fn open(root: &Path) -> Result<Self, Error> {
        let path = CString::new(root.as_os_str().as_bytes()).map_err(|_| Error::InvalidEntry)?;
        loop {
            // SAFETY: `path` is a live NUL-terminated string, and open returns a new
            // descriptor or -1.
            let fd = unsafe {
                libc::open(
                    path.as_ptr(),
                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
                )
            };
            if fd >= 0 {
                // SAFETY: `fd` is a descriptor this call just opened and nothing else owns.
                return Ok(Self::new(unsafe { OwnedFd::from_raw_fd(fd) }));
            }
            match errno() {
                libc::EINTR => {}
                libc::ENOENT => return Err(Error::ParentMissing),
                code => return Err(classify(code)),
            }
        }
    }

    /// Places entries below the open directory `root`.
    pub fn new(root: OwnedFd) -> Self {
        Self {
            root: Arc::new(root),
            claims: Claims::default(),
            parent: None,
            directories: Vec::new(),
            placed: HashSet::new(),
        }
    }

    /// Refuses to place an entry at `leaf` when `leaf` names what this writer placed for an
    /// earlier entry.
    fn unclaimed(&self, parent: BorrowedFd<'_>, leaf: &CStr) -> Result<(), Error> {
        match identity_at(parent, leaf) {
            Some(identity) if self.placed.contains(&identity) => Err(Error::DestinationExists),
            _ => Ok(()),
        }
    }

    /// Remembers what lies at `leaf` as placed by this writer.
    fn remember(&mut self, parent: BorrowedFd<'_>, leaf: &CStr) {
        if let Some(identity) = identity_at(parent, leaf) {
            self.placed.insert(identity);
        }
    }

    /// Creates the directory `path`, and any missing directory above it, and has
    /// [`Self::finish`] give it `attributes`. A directory that exists stays as it is, with its
    /// own mode and time: [`IfExists::Refuse`] reports it as existed, and
    /// [`IfExists::Replace`] as placed, so the entries below it land in it. `Replace` also
    /// replaces a symlink there by the directory. [`Error::NotADirectory`] when a file is in
    /// the way.
    pub fn directory(
        &mut self,
        path: &EntryPath,
        attributes: Attributes,
        if_exists: IfExists,
    ) -> Result<Placed, Error> {
        check_time(attributes.mtime)?;
        self.claims.claim(path, true)?;
        let (parent, leaf) = self.enter(path)?;
        self.unclaimed(parent.as_fd(), &leaf)?;
        let mut tries = 0;
        // What became of the entry, and whether this writer created the directory.
        let (placed, created) = loop {
            // Something keeps replacing the name between the two calls below.
            tries += 1;
            if tries > 8 {
                return Err(Error::Unavailable);
            }
            match make_directory(parent.as_fd(), &leaf) {
                Ok(()) => {
                    sync(parent.as_fd());
                    break (Placed::Placed, true);
                }
                Err(libc::EEXIST) => {}
                Err(code) => return Err(classify(code)),
            }
            match kind_at(parent.as_fd(), &leaf) {
                Some(libc::S_IFDIR) if if_exists == IfExists::Refuse => {
                    break (Placed::Existed, false);
                }
                Some(libc::S_IFDIR) => break (Placed::Placed, false),
                Some(libc::S_IFLNK) if if_exists == IfExists::Replace => {
                    unlink_at(parent.as_fd(), &leaf, false).map_err(classify)?;
                }
                Some(libc::S_IFLNK) => break (Placed::Existed, false),
                Some(_) => return Err(Error::NotADirectory),
                // Removed since the refusal: create it again.
                None => {}
            }
        };
        if placed == Placed::Placed {
            self.remember(parent.as_fd(), &leaf);
        }
        if created {
            self.directories.push((path.clone(), attributes));
        }
        Ok(placed)
    }

    /// Places a symlink to `target` at `path`. The target is kept as given and never followed.
    pub fn symlink(
        &mut self,
        path: &EntryPath,
        target: &LinkTarget,
        if_exists: IfExists,
    ) -> Result<Placed, Error> {
        if target.0.is_empty() {
            return Err(Error::InvalidEntry);
        }
        let target = CString::new(target.0.as_slice()).map_err(|_| Error::InvalidEntry)?;
        self.claims.claim(path, false)?;
        let (parent, leaf) = self.enter(path)?;
        self.unclaimed(parent.as_fd(), &leaf)?;
        let temp = loop {
            let temp = TempName::random()?.file_name();
            // SAFETY: both names are live NUL-terminated strings, and `parent` is an open
            // directory.
            let result =
                unsafe { libc::symlinkat(target.as_ptr(), parent.as_raw_fd(), temp.as_ptr()) };
            if result == 0 {
                break temp;
            }
            match errno() {
                libc::EEXIST | libc::EINTR => {}
                code => return Err(classify(code)),
            }
        };
        let placed = finish_rename(parent.as_fd(), &temp, parent.as_fd(), &leaf, if_exists)
            .inspect_err(|_| {
                let _ = unlink_at(parent.as_fd(), &temp, false);
            })?;
        if placed == Placed::Placed {
            self.remember(parent.as_fd(), &leaf);
        }
        Ok(placed)
    }

    /// Opens the temporary file `name` in the directory `path` will lie in, creating any
    /// missing directory above it. Write the file's bytes to it, then [`Self::place`] it.
    ///
    /// The [`Staged`] file holds an exclusive lock on the temporary file until it is placed,
    /// discarded or dropped, so one writer at a time writes, verifies and places it. Another
    /// writer of the same name is [`Error::UploadInProgress`], and changes nothing.
    pub fn stage(
        &mut self,
        path: &EntryPath,
        name: TempName,
        reuse: Reuse,
    ) -> Result<Staged, Error> {
        self.claims.claim(path, false)?;
        let (parent, leaf) = self.enter(path)?;
        let temp = name.file_name();
        let file = match reuse {
            Reuse::Resume => resume(parent.as_fd(), &temp)?,
            Reuse::Fresh => None,
        };
        let file = match file {
            Some(file) => file,
            None => create(parent.as_fd(), &temp)?,
        };
        lock(&file)?;
        let staged = Staged {
            parent,
            leaf,
            temp,
            file,
        };
        // Another writer may have replaced the name between opening and locking.
        if !staged.named() {
            return Err(Error::UploadInProgress);
        }
        Ok(staged)
    }

    /// Syncs `staged`, gives it `attributes`, and renames it to its path. Under
    /// [`IfExists::Refuse`] a destination that exists stays, and the temporary file is removed.
    /// A failure removes the temporary file too. A temporary name that no longer holds the
    /// file written is [`Error::UploadInProgress`], and that name stays.
    pub fn place(
        &mut self,
        staged: Staged,
        attributes: Attributes,
        if_exists: IfExists,
    ) -> Result<Placed, Error> {
        // The lock is held, so the name keeps its file from here until the rename.
        if !staged.named() {
            return Err(Error::UploadInProgress);
        }
        let result = self
            .unclaimed(staged.parent.as_fd(), &staged.leaf)
            .and_then(|()| seal(&staged.file, attributes))
            .and_then(|()| {
                finish_rename(
                    staged.parent.as_fd(),
                    &staged.temp,
                    staged.parent.as_fd(),
                    &staged.leaf,
                    if_exists,
                )
            });
        match result {
            Ok(Placed::Placed) => self.remember(staged.parent.as_fd(), &staged.leaf),
            Ok(Placed::Existed) => {}
            Err(_) => {
                let _ = unlink_at(staged.parent.as_fd(), &staged.temp, false);
            }
        }
        result
    }

    /// Moves the whole file `name` of the directory `source` to `path`, after syncing it and
    /// giving it `attributes` through `file`, its open descriptor. The file keeps its place
    /// when it lies on another filesystem or the destination stays under
    /// [`IfExists::Refuse`]; see [`Adopted`]. After [`Adopted::CrossDevice`] the entry is
    /// still unplaced, so [`Self::stage`] takes it. A file that keeps its place, also after a
    /// failure, is left readable and writable by its owner alone.
    pub fn adopt(
        &mut self,
        source: BorrowedFd<'_>,
        name: &CStr,
        file: &File,
        path: &EntryPath,
        attributes: Attributes,
        if_exists: IfExists,
    ) -> Result<Adopted, Error> {
        check_time(attributes.mtime)?;
        self.claims.claim(path, false)?;
        let (parent, leaf) = self.enter(path)?;
        self.unclaimed(parent.as_fd(), &leaf)?;
        let adopted = match seal(file, attributes) {
            Err(error) => Err(error),
            Ok(()) => match rename(source, name, parent.as_fd(), &leaf, if_exists) {
                Ok(Placed::Placed) => {
                    sync(parent.as_fd());
                    self.remember(parent.as_fd(), &leaf);
                    Ok(Adopted::Placed)
                }
                Ok(Placed::Existed) => Ok(Adopted::Existed),
                Err(libc::EXDEV) => {
                    // The copy that follows stages the same entry.
                    self.claims.release(path);
                    Ok(Adopted::CrossDevice)
                }
                Err(code) => Err(classify(code)),
            },
        };
        if adopted != Ok(Adopted::Placed) {
            // The file stays where it was, so its writer can open it to write again, also
            // when the entry's own mode is read-only.
            let _ = set_mode(file.as_fd(), TEMPORARY_MODE);
        }
        adopted
    }

    /// What `path` names now, never following a link. Claims and creates nothing. `None` when
    /// nothing is there, also when a directory above it is missing. A symlink above it is
    /// [`Error::InvalidEntry`], and a file above it [`Error::NotADirectory`].
    pub fn existing(&mut self, path: &EntryPath) -> Result<Option<Existing>, Error> {
        let Some((parent, leaf)) = self.locate(path, false)? else {
            return Ok(None);
        };
        Ok(kind_at(parent.as_fd(), &leaf).map(|kind| match kind {
            libc::S_IFREG => Existing::File,
            libc::S_IFDIR => Existing::Directory,
            libc::S_IFLNK => Existing::Symlink,
            _ => Existing::Other,
        }))
    }

    /// The bytes a [`Self::stage`] of `path` under `name` would continue with
    /// [`Reuse::Resume`]: zero when no temporary file is there or it is not this writer's own
    /// plain file. Claims and creates nothing.
    pub fn resumable(&mut self, path: &EntryPath, name: TempName) -> Result<u64, Error> {
        let Some((parent, _)) = self.locate(path, false)? else {
            return Ok(0);
        };
        match resume(parent.as_fd(), &name.file_name())? {
            Some(file) => file
                .metadata()
                .map(|metadata| metadata.len())
                .map_err(|_| Error::Unavailable),
            None => Ok(0),
        }
    }

    /// Removes the temporary files beside `path` that `stale` picks: what earlier writers of
    /// the same destination left. Best effort. Only a file a writer could have left goes: a
    /// plain file this account owns, that nothing else links to, and whose lock no live
    /// writer holds.
    pub fn sweep(&mut self, path: &EntryPath, stale: impl Fn(TempName) -> bool) {
        let Ok(Some((parent, _))) = self.locate(path, false) else {
            return;
        };
        for name in temporary_names(parent.as_fd()) {
            if stale(name) {
                let name = name.file_name();
                // The lock stays held while the name goes, so no writer takes the file over.
                if let Ok(Some(file)) = resume(parent.as_fd(), &name)
                    && lock(&file).is_ok()
                {
                    let _ = unlink_at(parent.as_fd(), &name, false);
                }
            }
        }
    }

    /// Gives every directory [`Self::directory`] created its mode and modification time,
    /// deepest first, so writing below a directory never changes the time it ends with. A
    /// directory that fails does not stop the others: `Err` holds each one that failed, with
    /// its typed failure.
    pub fn finish(mut self) -> Result<(), Vec<(EntryPath, Error)>> {
        let mut directories = std::mem::take(&mut self.directories);
        directories.sort_by_key(|(path, _)| std::cmp::Reverse(path.0.len()));
        self.parent = None;
        let mut failed = Vec::new();
        for (path, attributes) in directories {
            let set = self.enter(&path).and_then(|(parent, leaf)| {
                let directory =
                    open_at(parent.as_fd(), &leaf, DIRECTORY_FLAGS, 0).map_err(classify)?;
                set_mode(directory.as_fd(), attributes.mode & DIRECTORY_MODE)?;
                set_time(directory.as_fd(), attributes.mtime)?;
                sync(directory.as_fd());
                Ok(())
            });
            if let Err(error) = set {
                failed.push((path, error));
            }
        }
        if failed.is_empty() {
            Ok(())
        } else {
            Err(failed)
        }
    }

    /// The open directory `path` lies in, and its last component. Missing directories on the
    /// way are created.
    fn enter(&mut self, path: &EntryPath) -> Result<(Arc<OwnedFd>, CString), Error> {
        self.locate(path, true)?.ok_or(Error::Unavailable)
    }

    /// The open directory `path` lies in, and its last component. A missing directory on the
    /// way is created with `create`, and otherwise the result is `None`.
    fn locate(
        &mut self,
        path: &EntryPath,
        create: bool,
    ) -> Result<Option<(Arc<OwnedFd>, CString)>, Error> {
        let components = path.components()?;
        let (leaf, above) = components.split_last().ok_or(Error::InvalidEntry)?;
        let leaf = CString::new(*leaf).map_err(|_| Error::InvalidEntry)?;
        let parent = &path.0[..path.0.len() - leaf.as_bytes().len()];
        let parent = parent.strip_suffix(b"/").unwrap_or(parent);
        if let Some((cached, directory)) = &self.parent
            && cached == parent
        {
            return Ok(Some((Arc::clone(directory), leaf)));
        }
        let mut directory = Arc::clone(&self.root);
        for component in above {
            let name = CString::new(*component).map_err(|_| Error::InvalidEntry)?;
            directory = match descend(directory.as_fd(), &name, create)? {
                Some(below) => Arc::new(below),
                None => return Ok(None),
            };
        }
        self.parent = Some((parent.to_vec(), Arc::clone(&directory)));
        Ok(Some((directory, leaf)))
    }
}

const DIRECTORY_FLAGS: libc::c_int = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW;

fn errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

/// The typed failure of an operating system error.
fn classify(code: i32) -> Error {
    match code {
        libc::ENOTDIR | libc::EISDIR => Error::NotADirectory,
        libc::EEXIST | libc::ENOTEMPTY => Error::DestinationExists,
        libc::EACCES | libc::EPERM | libc::EROFS => Error::NotPermitted,
        libc::ENOSPC | libc::EDQUOT => Error::InsufficientSpace,
        // A link where none may be followed, or a name the filesystem cannot hold.
        libc::ELOOP | libc::ENAMETOOLONG | libc::EILSEQ => Error::InvalidEntry,
        _ => Error::Unavailable,
    }
}

/// `openat` with `O_CLOEXEC`, again after an interruption.
fn open_at(
    directory: BorrowedFd<'_>,
    name: &CStr,
    flags: libc::c_int,
    mode: libc::c_uint,
) -> Result<OwnedFd, i32> {
    loop {
        // SAFETY: `name` is a live NUL-terminated string and `directory` an open descriptor.
        // openat returns a new descriptor or -1.
        let fd = unsafe {
            libc::openat(
                directory.as_raw_fd(),
                name.as_ptr(),
                flags | libc::O_CLOEXEC,
                mode,
            )
        };
        if fd >= 0 {
            // SAFETY: `fd` is a descriptor this call just opened and nothing else owns.
            return Ok(unsafe { OwnedFd::from_raw_fd(fd) });
        }
        match errno() {
            libc::EINTR => {}
            code => return Err(code),
        }
    }
}

/// Creates the directory `name`. The process's umask applies, so [`TreeWriter::finish`] sets
/// the mode an entry asked for.
fn make_directory(directory: BorrowedFd<'_>, name: &CStr) -> Result<(), i32> {
    // SAFETY: `name` is a live NUL-terminated string and `directory` an open descriptor.
    if unsafe { libc::mkdirat(directory.as_raw_fd(), name.as_ptr(), 0o777) } == 0 {
        Ok(())
    } else {
        Err(errno())
    }
}

/// The file type bits of `name` itself, never of a link's target. `None` when nothing is there.
fn kind_at(directory: BorrowedFd<'_>, name: &CStr) -> Option<libc::mode_t> {
    // SAFETY: an all-zero `stat` is valid, and fstatat writes one into the live local.
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `name` is a live NUL-terminated string and `directory` an open descriptor.
    let result = unsafe {
        libc::fstatat(
            directory.as_raw_fd(),
            name.as_ptr(),
            &mut stat,
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    (result == 0).then_some(stat.st_mode & libc::S_IFMT)
}

/// The device and inode of `name` itself, never of a link's target. `None` when nothing is there.
fn identity_at(directory: BorrowedFd<'_>, name: &CStr) -> Option<(u64, u64)> {
    // SAFETY: an all-zero `stat` is valid, and fstatat writes one into the live local.
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `name` is a live NUL-terminated string and `directory` an open descriptor.
    let result = unsafe {
        libc::fstatat(
            directory.as_raw_fd(),
            name.as_ptr(),
            &mut stat,
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    #[allow(
        clippy::unnecessary_cast,
        reason = "the device's type differs by platform"
    )]
    (result == 0).then_some((stat.st_dev as u64, stat.st_ino))
}

/// Opens the directory `name` without following a link. A missing one is created with `create`,
/// and otherwise the result is `None`. A symlink there is [`Error::InvalidEntry`], and a file
/// [`Error::NotADirectory`].
fn descend(directory: BorrowedFd<'_>, name: &CStr, create: bool) -> Result<Option<OwnedFd>, Error> {
    let refused = |code| match kind_at(directory, name) {
        Some(libc::S_IFLNK) => Error::InvalidEntry,
        Some(kind) if kind != libc::S_IFDIR => Error::NotADirectory,
        _ => classify(code),
    };
    match open_at(directory, name, DIRECTORY_FLAGS, 0) {
        Ok(opened) => Ok(Some(opened)),
        Err(libc::ENOENT) if !create => Ok(None),
        Err(libc::ENOENT) => {
            match make_directory(directory, name) {
                Ok(()) => sync(directory),
                // Another writer made it first.
                Err(libc::EEXIST) => {}
                Err(code) => return Err(classify(code)),
            }
            open_at(directory, name, DIRECTORY_FLAGS, 0)
                .map(Some)
                .map_err(refused)
        }
        Err(code) => Err(refused(code)),
    }
}

/// The temporary file names in `directory`.
fn temporary_names(directory: BorrowedFd<'_>) -> Vec<TempName> {
    let mut names = Vec::new();
    // A stream owns its descriptor, so it gets one of its own, opened anew: a duplicate
    // would share the directory's read position with every other listing.
    let Ok(listing) = open_at(directory, c".", DIRECTORY_FLAGS, 0) else {
        return names;
    };
    // SAFETY: `listing` is an open directory descriptor, which fdopendir takes over when it
    // succeeds.
    let stream = unsafe { libc::fdopendir(listing.as_raw_fd()) };
    if stream.is_null() {
        return names;
    }
    std::mem::forget(listing);
    loop {
        // SAFETY: `stream` is the open stream from above.
        let entry = unsafe { libc::readdir(stream) };
        if entry.is_null() {
            break;
        }
        // SAFETY: readdir returned an entry whose name is NUL-terminated and lives until the
        // next call on the stream.
        let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) };
        names.extend(TempName::parse(name.to_bytes()));
    }
    // SAFETY: `stream` is open and closed exactly once, which also closes its descriptor.
    unsafe { libc::closedir(stream) };
    names
}

fn unlink_at(directory: BorrowedFd<'_>, name: &CStr, is_directory: bool) -> Result<(), i32> {
    let flags = if is_directory { libc::AT_REMOVEDIR } else { 0 };
    // SAFETY: `name` is a live NUL-terminated string and `directory` an open descriptor.
    if unsafe { libc::unlinkat(directory.as_raw_fd(), name.as_ptr(), flags) } == 0 {
        Ok(())
    } else {
        Err(errno())
    }
}

/// Syncs a directory, so a rename or a new name in it survives a crash. Best effort: some
/// filesystems refuse to sync a directory.
fn sync(directory: BorrowedFd<'_>) {
    // SAFETY: `directory` is an open descriptor.
    unsafe {
        libc::fsync(directory.as_raw_fd());
    }
}

/// Creates the temporary file `name` empty. A writer's own file under the name is emptied
/// once its lock is taken, and is [`Error::UploadInProgress`] while another writer holds it.
/// Anything else that holds the name is replaced.
fn create(directory: BorrowedFd<'_>, name: &CStr) -> Result<File, Error> {
    let flags = libc::O_RDWR | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW;
    loop {
        match open_at(directory, name, flags, TEMPORARY_MODE as libc::c_uint) {
            Ok(file) => return Ok(File::from(file)),
            Err(libc::EEXIST) => match resume(directory, name) {
                Ok(Some(file)) => {
                    if let Some(file) = empty_own(directory, name, file)? {
                        return Ok(file);
                    }
                }
                _ => match unlink_at(directory, name, false) {
                    Ok(()) | Err(libc::ENOENT) => {}
                    Err(code) => return Err(classify(code)),
                },
            },
            Err(code) => return Err(classify(code)),
        }
    }
}

/// Locks and empties `file`, a writer's own temporary file that [`resume`] opened as `name`.
/// `None`, with nothing changed, when the name no longer holds the file by the time the lock
/// is taken: its writer placed it meanwhile, and it may be a destination now.
fn empty_own(directory: BorrowedFd<'_>, name: &CStr, file: File) -> Result<Option<File>, Error> {
    lock(&file)?;
    let named = file_identity(&file).is_some_and(|own| identity_at(directory, name) == Some(own));
    let single = file.metadata().is_ok_and(|metadata| metadata.nlink() == 1);
    if !named || !single {
        return Ok(None);
    }
    file.set_len(0)
        .map_err(|error| classify(error.raw_os_error().unwrap_or(0)))?;
    Ok(Some(file))
}

/// The device and inode of the open `file`.
fn file_identity(file: &File) -> Option<(u64, u64)> {
    let metadata = file.metadata().ok()?;
    Some((metadata.dev(), metadata.ino()))
}

/// Takes the exclusive lock of a temporary file, without waiting. [`Error::UploadInProgress`]
/// while another writer holds it. A filesystem without locks writes unlocked.
fn lock(file: &File) -> Result<(), Error> {
    loop {
        // SAFETY: `file` is an open descriptor.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(());
        }
        match errno() {
            libc::EINTR => {}
            libc::EWOULDBLOCK => return Err(Error::UploadInProgress),
            libc::ENOLCK | libc::EOPNOTSUPP | libc::ENOSYS => return Ok(()),
            code => return Err(classify(code)),
        }
    }
}

/// Opens the temporary file `name` to continue it. `None` when nothing usable is there: a
/// missing file, or one another account owns, something else links to, or that is no regular
/// file, which could make this writer change a file it was never given.
fn resume(directory: BorrowedFd<'_>, name: &CStr) -> Result<Option<File>, Error> {
    let flags = libc::O_RDWR | libc::O_NOFOLLOW | libc::O_NONBLOCK;
    let file = match open_at(directory, name, flags, 0) {
        Ok(file) => File::from(file),
        Err(libc::ENOENT | libc::ELOOP | libc::ENXIO) => return Ok(None),
        Err(code) => return Err(classify(code)),
    };
    // SAFETY: an all-zero `stat` is valid, and fstat writes one into the live local for the
    // open descriptor.
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: as above.
    if unsafe { libc::fstat(file.as_raw_fd(), &mut stat) } != 0 {
        return Err(Error::Unavailable);
    }
    // SAFETY: geteuid has no preconditions.
    let own = stat.st_uid == unsafe { libc::geteuid() };
    if stat.st_mode & libc::S_IFMT != libc::S_IFREG || stat.st_nlink != 1 || !own {
        return Ok(None);
    }
    Ok(Some(file))
}

fn check_time(mtime: Mtime) -> Result<(), Error> {
    if mtime.nanos < 1_000_000_000 {
        Ok(())
    } else {
        Err(Error::InvalidEntry)
    }
}

fn set_mode(file: BorrowedFd<'_>, mode: u32) -> Result<(), Error> {
    // SAFETY: `file` is an open descriptor.
    if unsafe { libc::fchmod(file.as_raw_fd(), mode as libc::mode_t) } == 0 {
        Ok(())
    } else {
        Err(classify(errno()))
    }
}

/// Sets the modification time and leaves the access time.
fn set_time(file: BorrowedFd<'_>, mtime: Mtime) -> Result<(), Error> {
    check_time(mtime)?;
    let times = [
        libc::timespec {
            tv_sec: 0,
            tv_nsec: libc::UTIME_OMIT,
        },
        libc::timespec {
            tv_sec: mtime.seconds as libc::time_t,
            tv_nsec: mtime.nanos as _,
        },
    ];
    // SAFETY: `times` holds the two entries futimens reads, and `file` is an open descriptor.
    if unsafe { libc::futimens(file.as_raw_fd(), times.as_ptr()) } == 0 {
        Ok(())
    } else {
        Err(classify(errno()))
    }
}

/// Gives a finished file its mode and modification time and syncs it, so its bytes are durable
/// before its name appears.
fn seal(file: &File, attributes: Attributes) -> Result<(), Error> {
    set_mode(file.as_fd(), attributes.mode & FILE_MODE)?;
    set_time(file.as_fd(), attributes.mtime)?;
    file.sync_all()
        .map_err(|error| classify(error.raw_os_error().unwrap_or(0)))
}

/// Renames within one parent or into it, syncs the parent, and types the failure.
fn finish_rename(
    source: BorrowedFd<'_>,
    from: &CStr,
    parent: BorrowedFd<'_>,
    leaf: &CStr,
    if_exists: IfExists,
) -> Result<Placed, Error> {
    match rename(source, from, parent, leaf, if_exists) {
        Ok(Placed::Placed) => {
            sync(parent);
            Ok(Placed::Placed)
        }
        Ok(Placed::Existed) => {
            let _ = unlink_at(source, from, false);
            Ok(Placed::Existed)
        }
        Err(code) => Err(classify(code)),
    }
}

/// Renames `from` to `to`. [`IfExists::Replace`] replaces what `to` names, a symlink itself.
/// [`IfExists::Refuse`] keeps it and reports [`Placed::Existed`], leaving `from`.
fn rename(
    source: BorrowedFd<'_>,
    from: &CStr,
    parent: BorrowedFd<'_>,
    to: &CStr,
    if_exists: IfExists,
) -> Result<Placed, i32> {
    if if_exists == IfExists::Replace {
        // SAFETY: both names are live NUL-terminated strings and both descriptors are open.
        let result = unsafe {
            libc::renameat(
                source.as_raw_fd(),
                from.as_ptr(),
                parent.as_raw_fd(),
                to.as_ptr(),
            )
        };
        return if result == 0 {
            Ok(Placed::Placed)
        } else {
            Err(errno())
        };
    }
    match rename_exclusive(source, from, parent, to) {
        Ok(()) => return Ok(Placed::Placed),
        Err(libc::EEXIST) => return Ok(Placed::Existed),
        // The system or the filesystem has no exclusive rename.
        Err(libc::EINVAL | libc::ENOSYS | libc::ENOTSUP) => {}
        Err(code) => return Err(code),
    }
    // A hard link is exclusive too: it fails when the name exists.
    // SAFETY: both names are live NUL-terminated strings and both descriptors are open.
    let linked = unsafe {
        libc::linkat(
            source.as_raw_fd(),
            from.as_ptr(),
            parent.as_raw_fd(),
            to.as_ptr(),
            0,
        )
    };
    if linked == 0 {
        let _ = unlink_at(source, from, false);
        return Ok(Placed::Placed);
    }
    match errno() {
        libc::EEXIST => Ok(Placed::Existed),
        libc::EXDEV => Err(libc::EXDEV),
        // A filesystem without hard links, where nothing exclusive is left: look, then rename.
        // A name that appears in between is replaced.
        _ if kind_at(parent, to).is_some() => Ok(Placed::Existed),
        _ => rename(source, from, parent, to, IfExists::Replace),
    }
}

/// A rename that fails with `EEXIST` when `to` exists.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn rename_exclusive(
    source: BorrowedFd<'_>,
    from: &CStr,
    parent: BorrowedFd<'_>,
    to: &CStr,
) -> Result<(), i32> {
    // The system call itself, since not every C library wraps it.
    // SAFETY: both names are live NUL-terminated strings and both descriptors are open.
    let result = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            source.as_raw_fd(),
            from.as_ptr(),
            parent.as_raw_fd(),
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if result == 0 { Ok(()) } else { Err(errno()) }
}

/// A rename that fails with `EEXIST` when `to` exists.
#[cfg(target_vendor = "apple")]
fn rename_exclusive(
    source: BorrowedFd<'_>,
    from: &CStr,
    parent: BorrowedFd<'_>,
    to: &CStr,
) -> Result<(), i32> {
    // SAFETY: both names are live NUL-terminated strings and both descriptors are open.
    let result = unsafe {
        libc::renameatx_np(
            source.as_raw_fd(),
            from.as_ptr(),
            parent.as_raw_fd(),
            to.as_ptr(),
            libc::RENAME_EXCL,
        )
    };
    if result == 0 { Ok(()) } else { Err(errno()) }
}

/// No exclusive rename on this system, so the caller links instead.
#[cfg(not(any(target_os = "linux", target_os = "android", target_vendor = "apple")))]
fn rename_exclusive(_: BorrowedFd<'_>, _: &CStr, _: BorrowedFd<'_>, _: &CStr) -> Result<(), i32> {
    Err(libc::ENOSYS)
}

#[cfg(test)]
mod tests;
