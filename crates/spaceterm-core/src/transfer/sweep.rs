//! What Upload Staging forgets, and what it remembers to avoid a second copy.
//!
//! - **Sweeps.** A Staged Upload goes [`STAGED_RETENTION`] after its creation, which its
//!   folder's name carries. A partial file goes [`PARTIAL_RETENTION`] after the last transfer
//!   that planned it, unless an open transfer holds it. A sweep only ever removes names this
//!   build writes, below Upload Staging, and never runs during a placement.
//! - **The same file again.** SpaceTerm Core remembers the top-level files it staged, in
//!   memory. Sending one again to the same owner under the same name returns the existing
//!   Staged Upload, unless that one is within [`DEDUPE_MARGIN`] of its end. After a restart
//!   the same file is simply staged again.
use super::layout::{self, PartialKey, UploadId};
use super::{
    DEDUPE_MARGIN, ORPHAN_RETENTION, PARTIAL_RETENTION, STAGED_RETENTION, TransferHost, fs,
};
use spaceterm_protocol::transfer::{MachinePath, Mtime};
use std::collections::{HashMap, VecDeque};
use std::ffi::CString;
use std::os::fd::AsFd;
use std::os::unix::ffi::OsStrExt;
use std::time::{Duration, UNIX_EPOCH};

/// Staged files the host remembers.
const MAX_REMEMBERED: usize = 4096;

/// One top-level file in an owner's Upload Staging: its content and its name.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct StagedKey {
    pub owner: String,
    pub key: PartialKey,
    pub name: Vec<u8>,
}

/// What a staged file was right after its placement. An edit since then moves its change
/// time, even one that keeps its size and restores its modification time.
#[derive(Clone, Copy)]
struct StagedFile {
    upload: UploadId,
    device: u64,
    inode: u64,
    mtime: Mtime,
    changed: i128,
}

#[derive(Default)]
pub(super) struct StagedIndex {
    files: HashMap<StagedKey, StagedFile>,
    /// Oldest first, to forget at [`MAX_REMEMBERED`].
    order: VecDeque<StagedKey>,
}

/// The relative name of a staged file below Upload Staging: `<owner>/<upload>/<name>`.
fn relative(owner: &str, upload: UploadId, name: &[u8]) -> Option<(CString, CString, CString)> {
    Some((
        CString::new(owner).ok()?,
        CString::new(upload.name()).ok()?,
        CString::new(name).ok()?,
    ))
}

fn staged_facts(host: &TransferHost, key: &StagedKey, upload: UploadId) -> Option<fs::Facts> {
    let (owner, upload, name) = relative(&key.owner, upload, &key.name)?;
    let owner = fs::open_directory_at(host.root.as_fd(), &owner).ok()?;
    let upload = fs::open_directory_at(owner.as_fd(), &upload).ok()?;
    fs::facts_at(upload.as_fd(), &name).ok()
}

/// The path of the Staged Upload that already holds the file of `key`, when it is still the
/// file that was staged and does not end soon.
pub(super) fn staged(host: &TransferHost, key: &StagedKey) -> Option<MachinePath> {
    let remembered = *host.registry().staged.files.get(key)?;
    let ends = remembered.upload.created() + STAGED_RETENTION;
    if ends <= host.now() + DEDUPE_MARGIN {
        return None;
    }
    let facts = staged_facts(host, key, remembered.upload)?;
    let unchanged = facts.kind == fs::Kind::File
        && facts.size == key.key.size
        && facts.device == remembered.device
        && facts.inode == remembered.inode
        && facts.mtime == remembered.mtime
        && facts.changed == remembered.changed;
    if !unchanged {
        return None;
    }
    let mut path = host
        .root_path
        .join(&key.owner)
        .join(remembered.upload.name())
        .into_os_string()
        .as_bytes()
        .to_vec();
    path.push(b'/');
    path.extend_from_slice(&key.name);
    Some(MachinePath(path))
}

/// Opens the staged file at `path`, a path [`staged`] returned, without following a link.
pub(super) fn open_staged(
    host: &TransferHost,
    path: &MachinePath,
) -> std::io::Result<std::fs::File> {
    let missing = || std::io::Error::from(std::io::ErrorKind::NotFound);
    let relative = path
        .0
        .strip_prefix(host.root_path.as_os_str().as_bytes())
        .and_then(|rest| rest.strip_prefix(b"/"))
        .ok_or_else(missing)?;
    let mut components = relative.split(|byte| *byte == b'/');
    let mut next = || {
        components
            .next()
            .and_then(|component| CString::new(component).ok())
            .ok_or_else(missing)
    };
    let owner = fs::open_directory_at(host.root.as_fd(), &next()?)?;
    let upload = fs::open_directory_at(owner.as_fd(), &next()?)?;
    let file = fs::open_at(
        upload.as_fd(),
        &next()?,
        libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK,
        0,
    )?;
    Ok(std::fs::File::from(file))
}

/// Remembers the top-level files a placement just staged in `upload`.
pub(super) fn remember(host: &TransferHost, upload: UploadId, keys: Vec<StagedKey>) {
    let found: Vec<(StagedKey, StagedFile)> = keys
        .into_iter()
        .filter_map(|key| {
            let facts = staged_facts(host, &key, upload)?;
            let file = StagedFile {
                upload,
                device: facts.device,
                inode: facts.inode,
                mtime: facts.mtime,
                changed: facts.changed,
            };
            Some((key, file))
        })
        .collect();
    let mut registry = host.registry();
    let index = &mut registry.staged;
    for (key, file) in found {
        if index.files.insert(key.clone(), file).is_none() {
            index.order.push_back(key);
        }
        while index.order.len() > MAX_REMEMBERED {
            if let Some(oldest) = index.order.pop_front() {
                index.files.remove(&oldest);
            }
        }
    }
}

/// Deletes Upload Staging, the folder `uploads` of the state root `state`, with everything in
/// it, also the staged folders that keep a mode without write permission. Uninstall runs it
/// before it deletes the state root.
#[cfg(feature = "client")]
pub(crate) fn remove_upload_staging(state: &std::path::Path) -> std::io::Result<()> {
    let state = CString::new(state.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
    let directory = match fs::open_path(&state, true) {
        Ok(directory) => directory,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    fs::remove_tree_at(directory.as_fd(), c"uploads")
}

impl TransferHost {
    /// Removes Staged Uploads and partial files past their retention, and transfers whose
    /// connection ended [`ORPHAN_RETENTION`] ago.
    pub(crate) fn sweep(&self) {
        let now = self.now();
        let expired: Vec<_> = {
            let mut registry = self.registry();
            self.evict(&mut registry, |state| {
                state
                    .orphaned
                    .is_some_and(|since| since + ORPHAN_RETENTION <= now)
            })
        };
        for (holder, body) in expired {
            self.release(holder, body, false);
        }

        let _placing = self.placement.lock().unwrap_or_else(|e| e.into_inner());
        // An owner has few Staged Uploads, and Upload Staging few owners: one per Pane and
        // client that uploaded within the retention.
        let (owners, _) = fs::names(self.root.as_fd(), 65_536).unwrap_or_default();
        for owner in owners.iter().filter(|name| layout::is_owner(name)) {
            let Ok(owner) = CString::new(owner.as_slice()) else {
                continue;
            };
            let Ok(folder) = fs::open_directory_at(self.root.as_fd(), &owner) else {
                continue;
            };
            let (uploads, _) = fs::names(folder.as_fd(), 65_536).unwrap_or_default();
            for upload in &uploads {
                let old = UploadId::parse(upload)
                    .is_some_and(|id| id.created() + STAGED_RETENTION <= now);
                if old && let Ok(name) = CString::new(upload.as_slice()) {
                    let _ = fs::remove_tree_at(folder.as_fd(), &name);
                }
            }
            fs::sync(folder.as_fd());
            // Only an empty folder goes.
            let _ = fs::remove_at(self.root.as_fd(), &owner, true);
        }
        fs::sync(self.root.as_fd());
        {
            let mut registry = self.registry();
            let index = &mut registry.staged;
            index
                .files
                .retain(|_, file| file.upload.created() + STAGED_RETENTION > now);
            let files = &index.files;
            index.order.retain(|key| files.contains_key(key));
        }

        let cutoff = now
            .checked_sub(PARTIAL_RETENTION)
            .and_then(|cutoff| cutoff.duration_since(UNIX_EPOCH).ok())
            .unwrap_or(Duration::ZERO);
        self.partials.sweep(|mtime| {
            let modified = Duration::new(u64::try_from(mtime.seconds).unwrap_or(0), mtime.nanos);
            modified <= cutoff
        });
    }
}
