//! Portable Local Filesystem Authority. Native mechanics expose only retained object identity.
use std::collections::VecDeque;
use std::fmt;
use std::fs;
use std::hash::{Hash, Hasher};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use thiserror::Error;

use crate::domain::ValidatedLocalDirectory;

#[derive(Clone, Copy, Debug, Eq, Error, PartialEq)]
pub enum LocalFilesystemError {
    #[error("the path is not absolute")]
    NotAbsolute,
    #[error("the path is malformed")]
    Malformed,
    #[error("permission denied")]
    PermissionDenied,
    #[error("the path is missing")]
    Missing,
    #[error("the path is not a directory")]
    NotDirectory,
    #[error("the path is not a regular file")]
    NotFile,
    #[error("the directory is not readable")]
    Unreadable,
    #[error("the path no longer identifies the selected object")]
    IdentityChanged,
    #[error("local filesystem capacity is temporarily exhausted")]
    Capacity,
    #[error("the filesystem operation failed")]
    Other,
}

pub(super) fn classify_io_error(error: io::Error) -> LocalFilesystemError {
    match error.kind() {
        io::ErrorKind::PermissionDenied => LocalFilesystemError::PermissionDenied,
        io::ErrorKind::NotFound => LocalFilesystemError::Missing,
        io::ErrorKind::NotADirectory => LocalFilesystemError::NotDirectory,
        io::ErrorKind::InvalidInput | io::ErrorKind::InvalidFilename => {
            LocalFilesystemError::Malformed
        }
        _ => LocalFilesystemError::Other,
    }
}

#[derive(Clone, Eq, Hash, PartialEq)]
enum IdentityValue {
    Retained(Arc<same_file::Handle>),
    Unavailable,
    #[cfg(test)]
    Fixture(u64),
    #[cfg(test)]
    FixturePath(PathBuf),
    /// Another identity, recording where its last copy is released.
    #[cfg(test)]
    Released(Box<IdentityValue>, Arc<tests::ReleaseRecorder>),
}

/// Equality retains the object, so removal cannot recycle its identity into a successor.
#[derive(Clone)]
pub struct LocalObjectIdentity(IdentityValue, Option<Arc<IdentityPermit>>);

impl PartialEq for LocalObjectIdentity {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}
impl Eq for LocalObjectIdentity {}

impl Hash for LocalObjectIdentity {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.hash(state);
    }
}

// Bound all open identity handles, including transient observations, across the application.
// File targets have a smaller allowance so output cannot consume directory validation capacity.
const MAX_IDENTITY_HANDLES: usize = 96;
const MAX_LOCAL_FILE_LEASES: usize = 64;

#[derive(Default)]
struct IdentityBudget(AtomicUsize);

impl IdentityBudget {
    fn reserve(self: &Arc<Self>, limit: usize) -> Result<IdentityPermit, LocalFilesystemError> {
        self.0
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |used| {
                (used < limit).then_some(used + 1)
            })
            .map(|_| IdentityPermit(Arc::clone(self)))
            .map_err(|_| LocalFilesystemError::Capacity)
    }
}

struct IdentityPermit(Arc<IdentityBudget>);

impl Drop for IdentityPermit {
    fn drop(&mut self) {
        self.0.0.fetch_sub(1, Ordering::AcqRel);
    }
}

impl fmt::Debug for LocalObjectIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("LocalObjectIdentity(<redacted>)")
    }
}

impl LocalObjectIdentity {
    pub(super) fn from_file(file: fs::File) -> Result<Self, LocalFilesystemError> {
        same_file::Handle::from_file(file)
            .map(|handle| Self(IdentityValue::Retained(Arc::new(handle)), None))
            .map_err(classify_io_error)
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct LocalDirectoryIdentity(LocalObjectIdentity);

impl LocalDirectoryIdentity {
    /// An unavailable startup directory carries no filesystem authority.
    pub fn unavailable() -> Self {
        Self(LocalObjectIdentity(IdentityValue::Unavailable, None))
    }

    #[cfg(test)]
    pub fn for_test(label: u64) -> Self {
        Self(LocalObjectIdentity(IdentityValue::Fixture(label), None))
    }

    #[cfg(test)]
    pub fn is_synthetic(&self) -> bool {
        matches!(self.0.0, IdentityValue::Fixture(0))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LocalObjectKind {
    Directory,
    File,
    Other,
}

pub struct LocalIdentityObservation {
    pub identity: LocalObjectIdentity,
    pub kind: LocalObjectKind,
}

/// The sole irreducible operation: capture the identity and type of one retained object.
/// Implementations must not read file contents or block opening a special file.
pub trait LocalIdentitySource: Send + Sync {
    fn identify(&self, path: &Path) -> Result<LocalIdentityObservation, LocalFilesystemError>;
}

/// Whether a path can take a new directory.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NewDirectoryTarget {
    /// Nothing is at the path, or an empty directory is.
    Free,
    /// A file, a link, or a directory with entries is at the path.
    Occupied,
}

#[derive(Clone)]
pub struct LocalFilesystemAuthority {
    paths: crate::local_path::LocalPathSemantics,
    identity: Arc<dyn LocalIdentitySource>,
    handles: Arc<IdentityBudget>,
    files: Arc<IdentityBudget>,
}

impl LocalFilesystemAuthority {
    pub fn new(
        paths: crate::local_path::LocalPathSemantics,
        identity: Arc<dyn LocalIdentitySource>,
    ) -> Self {
        Self {
            paths,
            identity,
            handles: Arc::default(),
            files: Arc::default(),
        }
    }

    pub fn path_semantics(&self) -> crate::local_path::LocalPathSemantics {
        self.paths
    }

    pub fn validate_directory(
        &self,
        path: &Path,
    ) -> Result<ValidatedLocalDirectory, LocalFilesystemError> {
        validate_absolute_path(self.paths, path)?;
        let first = self.identify_kind(path, LocalObjectKind::Directory)?;
        fs::read_dir(path).map_err(|error| match classify_io_error(error) {
            LocalFilesystemError::Other => LocalFilesystemError::Unreadable,
            error => error,
        })?;
        let current = self.identify_kind(path, LocalObjectKind::Directory)?;
        if first != current {
            return Err(LocalFilesystemError::IdentityChanged);
        }
        Ok(ValidatedLocalDirectory::new(
            path.to_owned(),
            LocalDirectoryIdentity(first),
        ))
    }

    pub fn revalidate_directory(
        &self,
        directory: &ValidatedLocalDirectory,
    ) -> Result<ValidatedLocalDirectory, LocalFilesystemError> {
        let current = self.validate_directory(directory.path())?;
        if current.identity() != directory.identity() {
            return Err(LocalFilesystemError::IdentityChanged);
        }
        Ok(current)
    }

    /// Whether anything, of any kind, is at `path`. A symbolic link counts without being followed.
    pub fn has_entry(&self, path: &Path) -> bool {
        validate_absolute_path(self.paths, path).is_ok() && fs::symlink_metadata(path).is_ok()
    }

    /// Whether `path` lies inside `root` on disk, following symbolic links in either, so a
    /// directory chosen through a link still belongs to the directory it resolves into.
    pub fn physically_contains(&self, root: &Path, path: &Path) -> bool {
        if validate_absolute_path(self.paths, root).is_err()
            || validate_absolute_path(self.paths, path).is_err()
        {
            return false;
        }
        match (fs::canonicalize(root), fs::canonicalize(path)) {
            (Ok(root), Ok(path)) => path.starts_with(root),
            _ => false,
        }
    }

    /// Lists the names of `directory`'s child directories, following symbolic links, and stops
    /// after `limit` names. Names that are not valid UTF-8 are omitted.
    pub fn list_child_directories(
        &self,
        directory: &Path,
        limit: usize,
    ) -> Result<LocalChildDirectories, LocalFilesystemError> {
        self.list_child_directories_cancellable(directory, limit, usize::MAX, || Ok(()))
    }

    /// Bounds visited entries and returned bytes, and checks cancellation between filesystem reads.
    pub fn list_child_directories_cancellable(
        &self,
        directory: &Path,
        limit: usize,
        byte_limit: usize,
        checkpoint: impl Fn() -> Result<(), LocalFilesystemError>,
    ) -> Result<LocalChildDirectories, LocalFilesystemError> {
        checkpoint()?;
        validate_absolute_path(self.paths, directory)?;
        let mut names = Vec::new();
        let mut bytes = 0usize;
        for (visited, entry) in fs::read_dir(directory)
            .map_err(classify_io_error)?
            .enumerate()
        {
            checkpoint()?;
            if visited >= 16384 {
                return Ok(LocalChildDirectories {
                    names,
                    truncated: true,
                });
            }
            let Ok(entry) = entry else {
                continue;
            };
            let is_directory = match entry.file_type() {
                Ok(kind) if kind.is_symlink() => {
                    fs::metadata(entry.path()).is_ok_and(|metadata| metadata.is_dir())
                }
                Ok(kind) => kind.is_dir(),
                Err(_) => false,
            };
            let Some(name) = is_directory
                .then(|| entry.file_name().into_string().ok())
                .flatten()
            else {
                continue;
            };
            if names.len() == limit || bytes.saturating_add(name.len()) > byte_limit {
                return Ok(LocalChildDirectories {
                    names,
                    truncated: true,
                });
            }
            bytes += name.len();
            names.push(name);
        }
        Ok(LocalChildDirectories {
            names,
            truncated: false,
        })
    }

    /// Lists every entry of `directory` with its kind, read without following a symlink, and
    /// whether a symlink's target is a directory. Names stay bytes. It stops after `limit`
    /// entries or `byte_limit` bytes of names, and checks cancellation between filesystem reads.
    pub fn list_entries_cancellable(
        &self,
        directory: &Path,
        limit: usize,
        byte_limit: usize,
        checkpoint: impl Fn() -> Result<(), LocalFilesystemError>,
    ) -> Result<LocalDirectoryEntries, LocalFilesystemError> {
        checkpoint()?;
        validate_absolute_path(self.paths, directory)?;
        let mut entries = Vec::new();
        let mut bytes = 0usize;
        for entry in fs::read_dir(directory).map_err(classify_io_error)? {
            checkpoint()?;
            // An entry that went away, or whose kind can't be read, is skipped.
            let Ok(entry) = entry else {
                continue;
            };
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let kind = if kind.is_symlink() {
                LocalEntryKind::Symlink {
                    directory: fs::metadata(entry.path()).is_ok_and(|target| target.is_dir()),
                }
            } else if kind.is_dir() {
                LocalEntryKind::Directory
            } else if kind.is_file() {
                LocalEntryKind::File
            } else {
                LocalEntryKind::Other
            };
            let name = entry.file_name().into_encoded_bytes();
            if entries.len() == limit || bytes.saturating_add(name.len()) > byte_limit {
                return Ok(LocalDirectoryEntries {
                    entries,
                    truncated: true,
                });
            }
            bytes += name.len();
            entries.push(LocalDirectoryEntry { name, kind });
        }
        Ok(LocalDirectoryEntries {
            entries,
            truncated: false,
        })
    }

    /// Succeeds when `path` names a readable directory and otherwise classifies why not.
    pub fn probe_directory(&self, path: &Path) -> Result<(), LocalFilesystemError> {
        validate_absolute_path(self.paths, path)?;
        if !fs::metadata(path).map_err(classify_io_error)?.is_dir() {
            return Err(LocalFilesystemError::NotDirectory);
        }
        fs::read_dir(path).map(drop).map_err(classify_io_error)
    }

    /// Whether a new directory may go at `path`: nothing is there, or an empty directory is.
    pub fn probe_new_directory(
        &self,
        path: &Path,
    ) -> Result<NewDirectoryTarget, LocalFilesystemError> {
        validate_absolute_path(self.paths, path)?;
        let metadata = match fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(error) => {
                return match classify_io_error(error) {
                    LocalFilesystemError::Missing => Ok(NewDirectoryTarget::Free),
                    error => Err(error),
                };
            }
        };
        if !metadata.is_dir() {
            return Ok(NewDirectoryTarget::Occupied);
        }
        let mut entries = fs::read_dir(path).map_err(classify_io_error)?;
        Ok(match entries.next() {
            None => NewDirectoryTarget::Free,
            Some(_) => NewDirectoryTarget::Occupied,
        })
    }

    pub fn create_directory_all(&self, path: &Path) -> Result<(), LocalFilesystemError> {
        validate_absolute_path(self.paths, path)?;
        fs::create_dir_all(path).map_err(|error| {
            if error.kind() == io::ErrorKind::AlreadyExists {
                LocalFilesystemError::NotDirectory
            } else {
                classify_io_error(error)
            }
        })
    }

    fn identify_kind(
        &self,
        path: &Path,
        kind: LocalObjectKind,
    ) -> Result<LocalObjectIdentity, LocalFilesystemError> {
        let permit = self.handles.reserve(MAX_IDENTITY_HANDLES)?;
        let mut observation = self.identity.identify(path)?;
        if observation.kind != kind {
            return Err(match kind {
                LocalObjectKind::Directory => LocalFilesystemError::NotDirectory,
                LocalObjectKind::File | LocalObjectKind::Other => LocalFilesystemError::NotFile,
            });
        }
        observation.identity.1 = Some(Arc::new(permit));
        Ok(observation.identity)
    }

    pub fn local_file(&self, value: &str, directory: &Path) -> Option<ValidatedLocalFile> {
        valid_file_text(value).then_some(())?;
        let path = Path::new(value);
        let selected = if self.paths.is_absolute(path) {
            path.to_owned()
        } else {
            validate_absolute_path(self.paths, directory).ok()?;
            directory.join(path)
        };
        validate_absolute_path(self.paths, &selected).ok()?;
        let permit = self.files.reserve(MAX_LOCAL_FILE_LEASES).ok()?;
        let identity = self.identify_kind(&selected, LocalObjectKind::File).ok()?;
        let canonical = fs::canonicalize(&selected).ok()?;
        valid_file_text(canonical.to_str()?).then_some(())?;
        let file = ValidatedLocalFile(Arc::new(LocalFileState {
            selected,
            canonical,
            identity,
            authority: self.clone(),
            _permit: permit,
        }));
        file.revalidated_path()?;
        Some(file)
    }
}

/// One bounded level of a local directory's child directory names.
pub struct LocalChildDirectories {
    pub names: Vec<String>,
    /// Whether more child directories exist than were listed.
    pub truncated: bool,
}

/// One bounded listing of a local directory's entries.
pub struct LocalDirectoryEntries {
    pub entries: Vec<LocalDirectoryEntry>,
    /// Whether more entries exist than were listed.
    pub truncated: bool,
}

impl fmt::Debug for LocalDirectoryEntries {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("LocalDirectoryEntries(<redacted>)")
    }
}

pub struct LocalDirectoryEntry {
    pub name: Vec<u8>,
    pub kind: LocalEntryKind,
}

/// What a directory entry is, read without following a symlink.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalEntryKind {
    File,
    Directory,
    Symlink { directory: bool },
    Other,
}

impl fmt::Debug for LocalChildDirectories {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("LocalChildDirectories(<redacted>)")
    }
}

fn validate_absolute_path(
    semantics: crate::local_path::LocalPathSemantics,
    path: &Path,
) -> Result<(), LocalFilesystemError> {
    if !semantics.is_absolute(path) {
        return Err(LocalFilesystemError::NotAbsolute);
    }
    if path.as_os_str().as_encoded_bytes().contains(&0) {
        return Err(LocalFilesystemError::Malformed);
    }
    Ok(())
}

const MAX_LOCAL_FILE_PATH_BYTES: usize = 4096;

fn valid_file_text(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_LOCAL_FILE_PATH_BYTES
        && !value.chars().any(char::is_control)
}

struct LocalFileState {
    selected: PathBuf,
    canonical: PathBuf,
    identity: LocalObjectIdentity,
    authority: LocalFilesystemAuthority,
    _permit: IdentityPermit,
}

#[derive(Clone)]
pub struct ValidatedLocalFile(Arc<LocalFileState>);

impl fmt::Debug for ValidatedLocalFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ValidatedLocalFile(<redacted>)")
    }
}

impl PartialEq for ValidatedLocalFile {
    fn eq(&self, other: &Self) -> bool {
        self.0.selected == other.0.selected
            && self.0.canonical == other.0.canonical
            && self.0.identity == other.0.identity
    }
}
impl Eq for ValidatedLocalFile {}

impl ValidatedLocalFile {
    pub fn path_semantics(&self) -> crate::local_path::LocalPathSemantics {
        self.0.authority.paths
    }
    pub fn canonical_path(&self) -> &Path {
        &self.0.canonical
    }

    pub fn revalidated_path(&self) -> Option<PathBuf> {
        let state = &self.0;
        let selected = state
            .authority
            .identify_kind(&state.selected, LocalObjectKind::File)
            .ok()?;
        let canonical = fs::canonicalize(&state.selected).ok()?;
        if selected != state.identity || canonical != state.canonical {
            return None;
        }
        let current = state
            .authority
            .identify_kind(&canonical, LocalObjectKind::File)
            .ok()?;
        (current == state.identity).then_some(canonical)
    }
}

const EMISSION_PREFIX: &[u8; 8] = b"STLF\0\0\0\x02";
const MAX_EMITTED_LOCAL_FILES: usize = 32;

/// One Terminal Emulator owns this bounded lease table. Bytes reveal no paths or native identity.
/// Eviction revokes old metadata; tokens are never reused, even after a file is replaced.
#[derive(Default)]
pub(crate) struct LocalFileEmissionRegistry {
    files: VecDeque<([u8; 24], ValidatedLocalFile)>,
}

impl LocalFileEmissionRegistry {
    /// Release the oldest registry lease before resolution opens another identity handle.
    /// A snapshot may still retain it; the shared budget counts that lifetime independently.
    pub(crate) fn prepare_resolution(&mut self) {
        if self.files.len() == MAX_EMITTED_LOCAL_FILES {
            self.files.pop_front();
        }
    }

    pub(crate) fn emit(&mut self, file: &ValidatedLocalFile) -> Option<Vec<u8>> {
        if let Some((token, _)) = self.files.iter().find(|(_, retained)| retained == file) {
            return Some(token.to_vec());
        }
        let mut token = [0; 24];
        token[..8].copy_from_slice(EMISSION_PREFIX);
        getrandom::fill(&mut token[8..]).ok()?;
        if self.files.len() == MAX_EMITTED_LOCAL_FILES {
            self.files.pop_front();
        }
        self.files.push_back((token, file.clone()));
        Some(token.to_vec())
    }

    pub(crate) fn restore(&self, metadata: &[u8]) -> Option<ValidatedLocalFile> {
        if metadata.len() != 24 || !metadata.starts_with(EMISSION_PREFIX) {
            return None;
        }
        self.files
            .iter()
            .find(|(token, _)| token == metadata)
            .map(|(_, file)| file.clone())
    }
}

#[cfg(test)]
#[cfg_attr(
    not(feature = "desktop"),
    allow(dead_code, reason = "desktop adapter tests reuse filesystem fixtures")
)]
mod tests;

#[cfg(all(
    test,
    any(target_os = "macos", target_os = "linux"),
    feature = "native-tests"
))]
#[path = "unix_adapter_tests/local_filesystem.rs"]
mod unix_adapter_tests;
