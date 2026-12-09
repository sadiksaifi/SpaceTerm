//! Descriptor-relative filesystem calls for Upload Staging and download sources. Nothing here
//! follows a symlink below the directory it starts from.
use spaceterm_protocol::transfer::{Error, Mtime};
use std::ffi::{CStr, CString};
use std::fs::File;
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};

/// What `lstat` or `fstat` reported, reduced to what a Transfer reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Facts {
    pub kind: Kind,
    pub size: u64,
    pub mode: u32,
    pub mtime: Mtime,
    /// The change time in nanoseconds, which a rewrite that restores the modification time
    /// still moves.
    pub changed: i128,
    pub device: u64,
    pub inode: u64,
    pub links: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    File,
    Directory,
    Symlink,
    /// A device, FIFO or socket, which no Transfer copies.
    Other,
}

impl Facts {
    #[allow(
        clippy::useless_conversion,
        clippy::unnecessary_cast,
        reason = "the field types differ between systems"
    )]
    fn of(stat: &libc::stat) -> Self {
        let kind = match stat.st_mode & libc::S_IFMT {
            libc::S_IFREG => Kind::File,
            libc::S_IFDIR => Kind::Directory,
            libc::S_IFLNK => Kind::Symlink,
            _ => Kind::Other,
        };
        Self {
            kind,
            size: u64::try_from(stat.st_size).unwrap_or(0),
            mode: u32::from(stat.st_mode) & 0o7777,
            mtime: Mtime {
                seconds: stat.st_mtime,
                nanos: u32::try_from(stat.st_mtime_nsec).unwrap_or(0),
            },
            changed: i128::from(stat.st_ctime) * 1_000_000_000 + i128::from(stat.st_ctime_nsec),
            device: stat.st_dev as u64,
            inode: stat.st_ino,
            links: u64::from(stat.st_nlink),
        }
    }
}

fn last() -> io::Error {
    io::Error::last_os_error()
}

/// The typed failure of a filesystem error.
pub(super) fn classify(error: &io::Error) -> Error {
    match error.raw_os_error() {
        Some(libc::ENOENT) => Error::NotFound,
        Some(libc::ENOTDIR | libc::EISDIR) => Error::NotADirectory,
        Some(libc::EEXIST | libc::ENOTEMPTY) => Error::DestinationExists,
        Some(libc::EACCES | libc::EPERM | libc::EROFS) => Error::NotPermitted,
        Some(libc::ENOSPC | libc::EDQUOT) => Error::InsufficientSpace,
        Some(libc::ELOOP | libc::ENAMETOOLONG) => Error::InvalidEntry,
        _ => Error::Unavailable,
    }
}

pub(super) fn name(bytes: &[u8]) -> Result<CString, Error> {
    CString::new(bytes).map_err(|_| Error::InvalidEntry)
}

/// Opens `name` below `directory` with `O_CLOEXEC`, again after an interruption.
pub(super) fn open_at(
    directory: BorrowedFd<'_>,
    name: &CStr,
    flags: libc::c_int,
    mode: libc::c_uint,
) -> io::Result<OwnedFd> {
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
        let error = last();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

/// Opens the directory `name` itself, never a link to one.
pub(super) fn open_directory_at(directory: BorrowedFd<'_>, name: &CStr) -> io::Result<OwnedFd> {
    open_at(
        directory,
        name,
        libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW,
        0,
    )
}

/// Opens the absolute path `path` to read, following links, as a person who names a path
/// means. `O_NONBLOCK` keeps a FIFO from holding the open.
pub(super) fn open_path(path: &CStr, directory: bool) -> io::Result<OwnedFd> {
    let kind = if directory { libc::O_DIRECTORY } else { 0 };
    loop {
        // SAFETY: `path` is a live NUL-terminated string. open returns a new descriptor or -1.
        let fd = unsafe {
            libc::open(
                path.as_ptr(),
                libc::O_RDONLY | libc::O_NONBLOCK | libc::O_CLOEXEC | kind,
            )
        };
        if fd >= 0 {
            // SAFETY: `fd` is a descriptor this call just opened and nothing else owns.
            return Ok(unsafe { OwnedFd::from_raw_fd(fd) });
        }
        let error = last();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

/// Creates the private directory `name`. `Ok(false)` when it exists.
pub(super) fn make_directory_at(directory: BorrowedFd<'_>, name: &CStr) -> io::Result<bool> {
    // SAFETY: `name` is a live NUL-terminated string and `directory` an open descriptor.
    if unsafe { libc::mkdirat(directory.as_raw_fd(), name.as_ptr(), 0o700) } == 0 {
        sync(directory);
        return Ok(true);
    }
    let error = last();
    if error.kind() == io::ErrorKind::AlreadyExists {
        Ok(false)
    } else {
        Err(error)
    }
}

/// Removes `name`. A name that is already gone is fine.
pub(super) fn remove_at(
    directory: BorrowedFd<'_>,
    name: &CStr,
    is_directory: bool,
) -> io::Result<()> {
    let flags = if is_directory { libc::AT_REMOVEDIR } else { 0 };
    // SAFETY: `name` is a live NUL-terminated string and `directory` an open descriptor.
    if unsafe { libc::unlinkat(directory.as_raw_fd(), name.as_ptr(), flags) } == 0 {
        return Ok(());
    }
    let error = last();
    if error.kind() == io::ErrorKind::NotFound {
        Ok(())
    } else {
        Err(error)
    }
}

/// The facts of `name` itself, never of a link's target.
pub(super) fn facts_at(directory: BorrowedFd<'_>, name: &CStr) -> io::Result<Facts> {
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
    if result == 0 {
        Ok(Facts::of(&stat))
    } else {
        Err(last())
    }
}

pub(super) fn facts(file: BorrowedFd<'_>) -> io::Result<Facts> {
    // SAFETY: an all-zero `stat` is valid, and fstat writes one into the live local.
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `file` is an open descriptor.
    if unsafe { libc::fstat(file.as_raw_fd(), &mut stat) } == 0 {
        Ok(Facts::of(&stat))
    } else {
        Err(last())
    }
}

/// The target of the symlink `name`, or `None` when it is longer than `limit` bytes.
pub(super) fn read_link_at(
    directory: BorrowedFd<'_>,
    name: &CStr,
    limit: usize,
) -> io::Result<Option<Vec<u8>>> {
    let mut target = vec![0_u8; limit + 1];
    // SAFETY: `target` is a live buffer of the length given, `name` a live NUL-terminated
    // string and `directory` an open descriptor.
    let length = unsafe {
        libc::readlinkat(
            directory.as_raw_fd(),
            name.as_ptr(),
            target.as_mut_ptr().cast(),
            target.len(),
        )
    };
    if length < 0 {
        return Err(last());
    }
    let length = length as usize;
    if length > limit {
        return Ok(None);
    }
    target.truncate(length);
    Ok(Some(target))
}

/// The first `limit` names in `directory`, without `.` and `..`, and whether it holds more.
pub(super) fn names(directory: BorrowedFd<'_>, limit: usize) -> io::Result<(Vec<Vec<u8>>, bool)> {
    // fdopendir takes over the descriptor it is given, so it gets a copy opened afresh: a
    // duplicate would share its read position with the caller's.
    let copy = open_directory_at(directory, c".")?;
    let raw = copy.as_raw_fd();
    // SAFETY: `raw` is an open directory descriptor. On success the stream owns it.
    let stream = unsafe { libc::fdopendir(raw) };
    if stream.is_null() {
        return Err(last());
    }
    std::mem::forget(copy);
    let mut names = Vec::new();
    let more = loop {
        // SAFETY: `stream` is a live directory stream that only this thread reads.
        let entry = unsafe { libc::readdir(stream) };
        if entry.is_null() {
            break false;
        }
        // SAFETY: readdir returned a live entry whose name is NUL-terminated.
        let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) }.to_bytes();
        if name == b"." || name == b".." {
            continue;
        }
        if names.len() == limit {
            break true;
        }
        names.push(name.to_vec());
    };
    // SAFETY: `stream` is live and closed exactly once, which closes its descriptor.
    unsafe {
        libc::closedir(stream);
    }
    Ok((names, more))
}

/// Syncs a directory, so a new or removed name survives a crash. Best effort.
pub(super) fn sync(directory: BorrowedFd<'_>) {
    // SAFETY: `directory` is an open descriptor.
    unsafe {
        libc::fsync(directory.as_raw_fd());
    }
}

/// Sets the modification time of `file` and leaves its access time.
pub(super) fn touch(file: BorrowedFd<'_>, mtime: Mtime) -> io::Result<()> {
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
        Err(last())
    }
}

/// Removes everything below the directory `name` and then the directory, without following
/// a link. A directory an upload placed without write permission is made writable by its
/// owner first.
///
/// It walks the tree without recursion and holds one directory open at a time, so a tree of
/// any depth goes in bounded stack and descriptors. It climbs back through `..`, and stops
/// with an error when that is no longer the directory it came from.
pub(super) fn remove_tree_at(directory: BorrowedFd<'_>, name: &CStr) -> io::Result<()> {
    let top = match facts_at(directory, name) {
        Ok(top) => top,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    if top.kind != Kind::Directory {
        return remove_at(directory, name, false);
    }
    let mut current = open_writable(directory, name, &top)?;
    // The directories from `name` down to `current`, each with its device and inode.
    let mut path: Vec<(CString, (u64, u64))> = vec![(name.to_owned(), (top.device, top.inode))];
    loop {
        // In rounds, so a directory of any size needs only bounded memory.
        let (batch, _) = names(current.as_fd(), 4096)?;
        if batch.is_empty() {
            let Some((emptied, _)) = path.pop() else {
                return Ok(());
            };
            let Some((_, above)) = path.last() else {
                return remove_at(directory, &emptied, true);
            };
            let parent = open_directory_at(current.as_fd(), c"..")?;
            let climbed = facts(parent.as_fd())?;
            if (climbed.device, climbed.inode) != *above {
                return Err(io::ErrorKind::Other.into());
            }
            remove_at(parent.as_fd(), &emptied, true)?;
            current = parent;
            continue;
        }
        for child in batch {
            let Ok(child) = CString::new(child) else {
                continue;
            };
            let found = match facts_at(current.as_fd(), &child) {
                Ok(found) => found,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            };
            if found.kind != Kind::Directory {
                remove_at(current.as_fd(), &child, false)?;
                continue;
            }
            current = open_writable(current.as_fd(), &child, &found)?;
            path.push((child, (found.device, found.inode)));
            break;
        }
    }
}

/// Opens the directory `name`, whose facts are `facts`, and makes it writable and searchable
/// by its owner.
fn open_writable(directory: BorrowedFd<'_>, name: &CStr, facts: &Facts) -> io::Result<OwnedFd> {
    let opened = open_directory_at(directory, name)?;
    if facts.mode & 0o700 != 0o700 {
        // SAFETY: `opened` is an open descriptor.
        if unsafe { libc::fchmod(opened.as_raw_fd(), (facts.mode | 0o700) as libc::mode_t) } != 0 {
            return Err(last());
        }
    }
    Ok(opened)
}

/// Reads `file` from `offset` into `into` until it is full or the file ends.
pub(super) fn read_at(file: &File, mut offset: u64, mut into: &mut [u8]) -> io::Result<usize> {
    use std::os::unix::fs::FileExt;
    let mut read = 0;
    while !into.is_empty() {
        match file.read_at(into, offset) {
            Ok(0) => break,
            Ok(count) => {
                read += count;
                offset += count as u64;
                into = &mut into[count..];
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(read)
}
