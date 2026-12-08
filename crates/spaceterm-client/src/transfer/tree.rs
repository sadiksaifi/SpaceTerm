//! Writing below one local directory without ever following a link the manifest could plant.
//!
//! [`TreeWriter`] lists the operations [`super::FsDownloadSink`] needs. Every path is a list of
//! plain components below the root: the caller validated them, and the writer still refuses a
//! symlink or non-directory among their ancestors. [`DirTree`] implements it with descriptors:
//! each component opens relative to its parent with `O_NOFOLLOW`, and every create, rename and
//! unlink happens relative to a held directory descriptor.
//!
//! The shared tree-safe writer of ADR 0070 replaces [`DirTree`] when it lands; it must offer
//! each operation below with the same semantics.
use super::local::io_error;
use super::sink::SinkPlaced;
use super::{Error, IfExists};
use std::ffi::{CStr, CString};
use std::fs::File;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

/// What exists at a path, without following a final symlink.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Node {
    File,
    Directory,
    Symlink,
    Other,
}

pub(super) trait TreeWriter: Send {
    /// What exists at `path`, or `None` when nothing does, including when an ancestor is
    /// missing.
    fn node(&self, path: &[&[u8]]) -> Result<Option<Node>, Error>;
    /// Creates the directory `path` and missing ancestors with mode 0700. Returns whether
    /// `path` itself was created. An existing directory is kept.
    fn directory(&self, path: &[&[u8]]) -> Result<bool, Error>;
    /// Opens the temporary file `temp` in the existing directory `parent` for writing at
    /// `offset`: created with mode 0600 when missing, its first `offset` bytes kept and the
    /// rest dropped. A symlink there is refused.
    fn temp(&self, parent: &[&[u8]], temp: &[u8], offset: u64) -> Result<File, Error>;
    /// The length of the regular file `temp` in `parent`, if there is one.
    fn temp_len(&self, parent: &[&[u8]], temp: &[u8]) -> Result<Option<u64>, Error>;
    /// Renames `temp` to `leaf` in `parent`, atomically. Under `Refuse` an existing `leaf`
    /// stays, the temporary file is removed, and the result is [`SinkPlaced::Existed`]. Under
    /// `Replace` a file or symlink at `leaf` is replaced itself, never its target, and a
    /// directory there is [`Error::DestinationExists`].
    fn place(
        &self,
        parent: &[&[u8]],
        temp: &[u8],
        leaf: &[u8],
        if_exists: IfExists,
    ) -> Result<SinkPlaced, Error>;
    /// Creates the symlink `leaf` to `target` in `parent`, with the rules of
    /// [`TreeWriter::place`]. `temp` names the link while it is staged under `Replace`.
    fn symlink(
        &self,
        parent: &[&[u8]],
        leaf: &[u8],
        target: &[u8],
        temp: &[u8],
        if_exists: IfExists,
    ) -> Result<SinkPlaced, Error>;
    /// Removes the temporary file `temp` in `parent`, if it is there.
    fn discard(&self, parent: &[&[u8]], temp: &[u8]);
    /// Removes the regular files in `parent` whose names start with `prefix` and end with
    /// `suffix`: stale temporary files of earlier attempts.
    fn sweep(&self, parent: &[&[u8]], prefix: &[u8], suffix: &[u8]);
    /// Gives the directory `path` its mode, without setuid and setgid, and modification time.
    fn finish_directory(
        &self,
        path: &[&[u8]],
        mode: u32,
        mtime: std::time::SystemTime,
    ) -> Result<(), Error>;
}

/// [`TreeWriter`] over directory descriptors, rooted at a directory the caller named.
pub(super) struct DirTree {
    root: OwnedFd,
}

/// Mode bits a placed entry keeps: permissions and sticky, never setuid or setgid.
pub(super) const KEPT_MODE: u32 = 0o1777;

fn last_error() -> std::io::Error {
    std::io::Error::last_os_error()
}

fn c_name(component: &[u8]) -> Result<CString, Error> {
    CString::new(component).map_err(|_| Error::InvalidEntry)
}

/// Retries a call that `EINTR` interrupted.
fn retry(mut call: impl FnMut() -> libc::c_int) -> libc::c_int {
    loop {
        let result = call();
        if result != -1 || last_error().raw_os_error() != Some(libc::EINTR) {
            return result;
        }
    }
}

impl DirTree {
    /// Opens `root`. A symlink naming it is followed, because the caller named it.
    pub(super) fn open(root: &Path) -> Result<Self, Error> {
        let path = CString::new(root.as_os_str().as_bytes()).map_err(|_| Error::InvalidEntry)?;
        // SAFETY: `path` is NUL-terminated and outlives the call.
        let fd = retry(|| unsafe {
            libc::open(
                path.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
            )
        });
        if fd < 0 {
            return Err(match io_error(&last_error()) {
                Error::NotFound => Error::ParentMissing,
                error => error,
            });
        }
        // SAFETY: `open` returned a new descriptor this value now owns.
        Ok(Self {
            root: unsafe { OwnedFd::from_raw_fd(fd) },
        })
    }

    fn open_child(parent: RawFd, component: &[u8]) -> std::io::Result<OwnedFd> {
        let name =
            c_name(component).map_err(|_| std::io::Error::from_raw_os_error(libc::EINVAL))?;
        // SAFETY: `name` is NUL-terminated and outlives the call; `parent` is open.
        let fd = retry(|| unsafe {
            libc::openat(
                parent,
                name.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        });
        if fd < 0 {
            let error = last_error();
            // Platforms differ on which error a symlink gets here; a symlink is always ELOOP.
            return Err(match error.raw_os_error() {
                Some(libc::ENOTDIR | libc::ELOOP) => match Self::stat(parent, &name) {
                    Ok(Some(stat)) if stat.st_mode & libc::S_IFMT == libc::S_IFLNK => {
                        std::io::Error::from_raw_os_error(libc::ELOOP)
                    }
                    _ => std::io::Error::from_raw_os_error(libc::ENOTDIR),
                },
                _ => error,
            });
        }
        // SAFETY: `openat` returned a new descriptor this value now owns.
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }

    /// The directory `path`, walked without following links. With `create`, missing
    /// directories are made with mode 0700; the bool says whether the last one was.
    fn walk(&self, path: &[&[u8]], create: bool) -> std::io::Result<(OwnedFd, bool)> {
        let mut current = self.root.try_clone()?;
        let mut created = false;
        for component in path {
            created = false;
            current = match Self::open_child(current.as_raw_fd(), component) {
                Ok(fd) => fd,
                Err(error) if create && error.raw_os_error() == Some(libc::ENOENT) => {
                    let name = c_name(component)
                        .map_err(|_| std::io::Error::from_raw_os_error(libc::EINVAL))?;
                    // SAFETY: `name` is NUL-terminated; `current` is open.
                    let made = unsafe { libc::mkdirat(current.as_raw_fd(), name.as_ptr(), 0o700) };
                    if made != 0 && last_error().raw_os_error() != Some(libc::EEXIST) {
                        return Err(last_error());
                    }
                    created = made == 0;
                    Self::open_child(current.as_raw_fd(), component)?
                }
                Err(error) => return Err(error),
            };
        }
        Ok((current, created))
    }

    fn parent(&self, parent: &[&[u8]]) -> Result<OwnedFd, Error> {
        self.walk(parent, false)
            .map(|(fd, _)| fd)
            .map_err(|error| walk_error(&error))
    }

    fn stat(parent: RawFd, leaf: &CStr) -> std::io::Result<Option<libc::stat>> {
        // SAFETY: an all-zero `stat` is a valid value for `fstatat` to overwrite.
        let mut stat: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: `leaf` is NUL-terminated, `stat` is writable and `parent` is open.
        let result =
            unsafe { libc::fstatat(parent, leaf.as_ptr(), &mut stat, libc::AT_SYMLINK_NOFOLLOW) };
        if result == 0 {
            Ok(Some(stat))
        } else if last_error().raw_os_error() == Some(libc::ENOENT) {
            Ok(None)
        } else {
            Err(last_error())
        }
    }

    /// Renames `from` to `to` in `parent` unless `to` exists. `Ok(false)` when it does.
    fn rename_exclusive(parent: RawFd, from: &CStr, to: &CStr) -> std::io::Result<bool> {
        #[cfg(target_vendor = "apple")]
        {
            // SAFETY: both names are NUL-terminated and `parent` is open.
            let result = unsafe {
                libc::renameatx_np(
                    parent,
                    from.as_ptr(),
                    parent,
                    to.as_ptr(),
                    libc::RENAME_EXCL,
                )
            };
            if result == 0 {
                return Ok(true);
            }
            let error = last_error();
            if error.raw_os_error() == Some(libc::EEXIST) {
                return Ok(false);
            }
            if !matches!(
                error.raw_os_error(),
                Some(libc::EINVAL | libc::ENOTSUP | libc::ENOSYS)
            ) {
                return Err(error);
            }
        }
        // A hard link never replaces what exists; the temporary name goes after.
        // SAFETY: both names are NUL-terminated and `parent` is open.
        let linked = unsafe { libc::linkat(parent, from.as_ptr(), parent, to.as_ptr(), 0) };
        if linked != 0 {
            let error = last_error();
            return if error.raw_os_error() == Some(libc::EEXIST) {
                Ok(false)
            } else {
                Err(error)
            };
        }
        // SAFETY: `from` is NUL-terminated and `parent` is open.
        unsafe { libc::unlinkat(parent, from.as_ptr(), 0) };
        Ok(true)
    }

    fn rename_over(parent: RawFd, from: &CStr, to: &CStr) -> Result<(), Error> {
        if let Some(stat) = Self::stat(parent, to).map_err(|error| io_error(&error))?
            && stat.st_mode & libc::S_IFMT == libc::S_IFDIR
        {
            return Err(Error::DestinationExists);
        }
        // SAFETY: both names are NUL-terminated and `parent` is open.
        if unsafe { libc::renameat(parent, from.as_ptr(), parent, to.as_ptr()) } == 0 {
            Ok(())
        } else {
            Err(io_error(&last_error()))
        }
    }
}

/// An ancestor that is a symlink or not a directory fails the walk.
fn walk_error(error: &std::io::Error) -> Error {
    match error.raw_os_error() {
        Some(libc::ELOOP) => Error::InvalidEntry,
        _ => io_error(error),
    }
}

impl TreeWriter for DirTree {
    fn node(&self, path: &[&[u8]]) -> Result<Option<Node>, Error> {
        let Some((leaf, parent)) = path.split_last() else {
            return Ok(Some(Node::Directory));
        };
        let parent = match self.walk(parent, false) {
            Ok((fd, _)) => fd,
            Err(error) if error.raw_os_error() == Some(libc::ENOENT) => return Ok(None),
            Err(error) => return Err(walk_error(&error)),
        };
        let leaf = c_name(leaf)?;
        let stat = Self::stat(parent.as_raw_fd(), &leaf).map_err(|error| io_error(&error))?;
        Ok(stat.map(|stat| match stat.st_mode & libc::S_IFMT {
            libc::S_IFREG => Node::File,
            libc::S_IFDIR => Node::Directory,
            libc::S_IFLNK => Node::Symlink,
            _ => Node::Other,
        }))
    }

    fn directory(&self, path: &[&[u8]]) -> Result<bool, Error> {
        self.walk(path, true)
            .map(|(_, created)| created)
            .map_err(|error| walk_error(&error))
    }

    fn temp(&self, parent: &[&[u8]], temp: &[u8], offset: u64) -> Result<File, Error> {
        let parent = self.parent(parent)?;
        let name = c_name(temp)?;
        // SAFETY: `name` is NUL-terminated and `parent` is open.
        let fd = retry(|| unsafe {
            libc::openat(
                parent.as_raw_fd(),
                name.as_ptr(),
                libc::O_RDWR | libc::O_CREAT | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                0o600 as libc::c_uint,
            )
        });
        if fd < 0 {
            return Err(walk_error(&last_error()));
        }
        // SAFETY: `openat` returned a new descriptor the file now owns.
        let file = File::from(unsafe { OwnedFd::from_raw_fd(fd) });
        let metadata = file.metadata().map_err(|error| io_error(&error))?;
        // A second name for the file means someone else could read it, or planted it to make
        // this write land in another file.
        if !metadata.is_file() || metadata.nlink() != 1 || metadata.len() < offset {
            return Err(Error::InvalidEntry);
        }
        file.set_len(offset).map_err(|error| io_error(&error))?;
        Ok(file)
    }

    fn temp_len(&self, parent: &[&[u8]], temp: &[u8]) -> Result<Option<u64>, Error> {
        let parent = match self.walk(parent, false) {
            Ok((fd, _)) => fd,
            Err(error) if error.raw_os_error() == Some(libc::ENOENT) => return Ok(None),
            Err(error) => return Err(walk_error(&error)),
        };
        let name = c_name(temp)?;
        let stat = Self::stat(parent.as_raw_fd(), &name).map_err(|error| io_error(&error))?;
        Ok(stat
            .filter(|stat| stat.st_mode & libc::S_IFMT == libc::S_IFREG)
            .map(|stat| stat.st_size as u64))
    }

    fn place(
        &self,
        parent: &[&[u8]],
        temp: &[u8],
        leaf: &[u8],
        if_exists: IfExists,
    ) -> Result<SinkPlaced, Error> {
        let parent = self.parent(parent)?;
        let (temp, leaf) = (c_name(temp)?, c_name(leaf)?);
        match if_exists {
            IfExists::Refuse => {
                if Self::rename_exclusive(parent.as_raw_fd(), &temp, &leaf)
                    .map_err(|error| io_error(&error))?
                {
                    Ok(SinkPlaced::Placed)
                } else {
                    // SAFETY: `temp` is NUL-terminated and `parent` is open.
                    unsafe { libc::unlinkat(parent.as_raw_fd(), temp.as_ptr(), 0) };
                    Ok(SinkPlaced::Existed)
                }
            }
            IfExists::Replace => {
                Self::rename_over(parent.as_raw_fd(), &temp, &leaf)?;
                Ok(SinkPlaced::Placed)
            }
        }
    }

    fn symlink(
        &self,
        parent: &[&[u8]],
        leaf: &[u8],
        target: &[u8],
        temp: &[u8],
        if_exists: IfExists,
    ) -> Result<SinkPlaced, Error> {
        let parent = self.parent(parent)?;
        let target = CString::new(target).map_err(|_| Error::InvalidEntry)?;
        let (temp, leaf) = (c_name(temp)?, c_name(leaf)?);
        let link = |name: &CStr| {
            // SAFETY: both strings are NUL-terminated and `parent` is open.
            unsafe { libc::symlinkat(target.as_ptr(), parent.as_raw_fd(), name.as_ptr()) }
        };
        match if_exists {
            IfExists::Refuse => {
                if link(&leaf) == 0 {
                    Ok(SinkPlaced::Placed)
                } else if last_error().raw_os_error() == Some(libc::EEXIST) {
                    Ok(SinkPlaced::Existed)
                } else {
                    Err(io_error(&last_error()))
                }
            }
            IfExists::Replace => {
                // SAFETY: `temp` is NUL-terminated and `parent` is open.
                unsafe { libc::unlinkat(parent.as_raw_fd(), temp.as_ptr(), 0) };
                if link(&temp) != 0 {
                    return Err(io_error(&last_error()));
                }
                Self::rename_over(parent.as_raw_fd(), &temp, &leaf).inspect_err(|_| {
                    // SAFETY: `temp` is NUL-terminated and `parent` is open.
                    unsafe { libc::unlinkat(parent.as_raw_fd(), temp.as_ptr(), 0) };
                })?;
                Ok(SinkPlaced::Placed)
            }
        }
    }

    fn discard(&self, parent: &[&[u8]], temp: &[u8]) {
        if let (Ok(parent), Ok(temp)) = (self.parent(parent), c_name(temp)) {
            // SAFETY: `temp` is NUL-terminated and `parent` is open.
            unsafe { libc::unlinkat(parent.as_raw_fd(), temp.as_ptr(), 0) };
        }
    }

    fn sweep(&self, parent: &[&[u8]], prefix: &[u8], suffix: &[u8]) {
        let Ok(parent) = self.parent(parent) else {
            return;
        };
        let Ok(listing) = parent.try_clone() else {
            return;
        };
        // SAFETY: `fdopendir` takes ownership of the duplicate descriptor on success.
        let directory = unsafe { libc::fdopendir(listing.as_raw_fd()) };
        if directory.is_null() {
            return;
        }
        std::mem::forget(listing);
        let mut stale = Vec::new();
        loop {
            // SAFETY: `directory` is an open stream.
            let entry = unsafe { libc::readdir(directory) };
            if entry.is_null() {
                break;
            }
            // SAFETY: `readdir` returned an entry whose name is NUL-terminated.
            let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) };
            let bytes = name.to_bytes();
            if bytes.starts_with(prefix) && bytes.ends_with(suffix) {
                stale.push(name.to_owned());
            }
        }
        // SAFETY: `directory` is open and closed once.
        unsafe { libc::closedir(directory) };
        for name in stale {
            if let Ok(Some(stat)) = Self::stat(parent.as_raw_fd(), &name)
                && stat.st_mode & libc::S_IFMT == libc::S_IFREG
            {
                // SAFETY: `name` is NUL-terminated and `parent` is open.
                unsafe { libc::unlinkat(parent.as_raw_fd(), name.as_ptr(), 0) };
            }
        }
    }

    fn finish_directory(
        &self,
        path: &[&[u8]],
        mode: u32,
        mtime: std::time::SystemTime,
    ) -> Result<(), Error> {
        let (fd, _) = self.walk(path, false).map_err(|error| walk_error(&error))?;
        let directory = File::from(fd);
        use std::os::unix::fs::PermissionsExt;
        directory
            .set_permissions(std::fs::Permissions::from_mode(mode & KEPT_MODE))
            .map_err(|error| io_error(&error))?;
        directory
            .set_times(std::fs::FileTimes::new().set_modified(mtime))
            .map_err(|error| io_error(&error))
    }
}
