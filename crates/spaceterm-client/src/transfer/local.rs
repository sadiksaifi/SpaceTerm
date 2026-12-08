//! What local file adapters share.
use super::Error;
use std::io;

/// A local I/O failure as a typed transfer error. The native error, and any path in it, stays
/// behind.
pub(super) fn io_error(error: &io::Error) -> Error {
    match error.raw_os_error() {
        Some(libc::ENOENT) => Error::NotFound,
        Some(libc::EACCES | libc::EPERM | libc::EROFS) => Error::NotPermitted,
        Some(libc::ENOTDIR) => Error::NotADirectory,
        Some(libc::EEXIST | libc::ENOTEMPTY | libc::EISDIR) => Error::DestinationExists,
        Some(libc::ENOSPC | libc::EDQUOT) => Error::InsufficientSpace,
        // A symlink where a link must not be followed.
        Some(libc::ELOOP) => Error::InvalidEntry,
        _ => match error.kind() {
            io::ErrorKind::NotFound => Error::NotFound,
            io::ErrorKind::PermissionDenied => Error::NotPermitted,
            _ => Error::Unavailable,
        },
    }
}

/// Whether `name` is one plain path component: not empty, `.` or `..`, and without `/` or NUL.
pub(super) fn plain_name(name: &[u8]) -> bool {
    !name.is_empty() && name != b"." && name != b".." && !name.contains(&b'/') && !name.contains(&0)
}
