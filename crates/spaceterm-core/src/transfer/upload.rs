//! Uploads: the manifest, plans, data streams and the commit that verifies and places.
//!
//! - **Open.** A manifest is checked when it arrives, chunk by chunk, and a wrong one ends the
//!   upload with a typed error before any byte travels. Each file with bytes then gets a plan:
//!   where its data stream continues its partial file, or that SpaceTerm Core holds it already.
//! - **Receive.** A data stream writes exactly the bytes its plan asked for into the partial
//!   file, and stops there. Bytes count as confirmed once they are synced.
//! - **Commit.** Every file's hash is checked first. Only when all match are the entries placed,
//!   in manifest order, through the tree-safe writer. A file never appears half-written: its
//!   partial is renamed into place, or copied to a temporary name beside the destination when
//!   it lies on another filesystem or another transfer still needs it.
use super::layout::{self, PartialKey, UploadId};
use super::partial::{Taken, WriteError};
use super::{Body, CHUNK, Reply, Transfer, TransferHost, fs, random, sweep};
use spaceterm_client::tree_writer::{
    Adopted, Attributes, Claims, Placed, Reuse, TempName, TreeWriter,
};
use spaceterm_protocol::transfer::{
    self as wire, EntryPath, EntryPlan, EntryStatus, Error, IfExists, LinkTarget, MachinePath,
    Mtime, Phase, Plan, StreamHeader, StreamToken,
};
use std::collections::HashMap;
use std::ffi::CString;
use std::io::{self, Read};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Bytes a data stream writes before it syncs them.
const SYNC_BYTES: u64 = 8 * 1024 * 1024;
/// How long written bytes wait for their sync at most.
const SYNC_INTERVAL: Duration = Duration::from_secs(1);
/// What one entry adds to a manifest's size besides its path, hash and link target.
const ENTRY_OVERHEAD: u64 = 48;

pub(super) struct Upload {
    target: Target,
    /// Whether `Append` requests may still add entries.
    open: bool,
    /// Set while a commit runs, which takes no further data stream.
    committing: bool,
    entries: Vec<Entry>,
    claims: Claims,
    /// The first entry of each partial file, which receives its bytes.
    first: HashMap<PartialKey, u32>,
    /// The filesystem of the partial files and of the destination.
    filesystems: Option<(u64, u64)>,
}

enum Target {
    /// The owner's folder in Upload Staging.
    Staging { owner: String },
    /// An existing parent directory.
    Path { root: PathBuf, if_exists: IfExists },
}

struct Entry {
    path: EntryPath,
    kind: Kind,
}

enum Kind {
    Directory(Attributes),
    Symlink(LinkTarget),
    File(File),
}

struct File {
    attributes: Attributes,
    key: PartialKey,
    source: Source,
    /// The token and offset of the plan a data stream may still use.
    plan: Option<(StreamToken, u64)>,
    /// Bytes of the partial file that are synced.
    confirmed: u64,
    /// The token of the data stream that writes this entry now. A fresh plan clears it, so
    /// the stream it superseded changes nothing more.
    writing: Option<StreamToken>,
    /// Whether the bytes a data stream hashed as it wrote them all matched the entry's hash,
    /// and the number of that stream's lease, which says whether they are still the bytes.
    hashed: Option<(bool, u64)>,
    /// Why SpaceTerm Core stopped the entry's last data stream, until its next plan says so.
    stopped: Option<Error>,
    phase: Phase,
}

enum Source {
    /// A data stream fills the entry's partial file.
    Partial,
    /// The partial file of an earlier entry with the same content.
    SameAs(u32),
    /// The same file already lies in the owner's Upload Staging.
    Staged(MachinePath),
    /// An empty file, which needs no bytes.
    Empty,
}

impl Upload {
    pub(super) fn tokens(&self) -> Vec<StreamToken> {
        self.files()
            .filter_map(|(_, file)| file.plan.map(|(token, _)| token))
            .collect()
    }

    /// The partial files this upload holds.
    pub(super) fn partials(&self) -> Vec<PartialKey> {
        self.files()
            .filter(|(_, file)| matches!(file.source, Source::Partial))
            .map(|(_, file)| file.key)
            .collect()
    }

    pub(super) fn progress(&self, entry: u32) -> Option<wire::EntryProgress> {
        let file = self.file(entry)?;
        Some(wire::EntryProgress {
            entry,
            confirmed: file.confirmed,
            phase: file.phase,
        })
    }

    fn files(&self) -> impl Iterator<Item = (u32, &File)> {
        self.entries
            .iter()
            .enumerate()
            .filter_map(|(index, entry)| match &entry.kind {
                Kind::File(file) => Some((index as u32, file)),
                _ => None,
            })
    }

    fn file(&self, entry: u32) -> Option<&File> {
        match &self.entries.get(entry as usize)?.kind {
            Kind::File(file) => Some(file),
            _ => None,
        }
    }

    fn file_mut(&mut self, entry: u32) -> Option<&mut File> {
        match &mut self.entries.get_mut(entry as usize)?.kind {
            Kind::File(file) => Some(file),
            _ => None,
        }
    }
}

fn upload(body: &mut Body) -> Result<&mut Upload, Error> {
    match body {
        Body::Upload(upload) => Ok(upload),
        // A download, or a transfer that was cancelled or committed meanwhile.
        _ => Err(Error::NotFound),
    }
}

/// Opens an upload and plans the first part of its manifest.
pub(super) fn open(
    host: &Arc<TransferHost>,
    caller: &super::Caller,
    request: wire::Upload,
    reply: Reply,
) {
    let target = match request.destination {
        wire::Destination::Staging { owner } => Target::Staging {
            owner: layout::owner(owner, &caller.client),
        },
        wire::Destination::Path { path, if_exists } => {
            if path.0.first() != Some(&b'/') || path.0.contains(&0) {
                return reply.send(Err(Error::InvalidEntry));
            }
            Target::Path {
                root: PathBuf::from(std::ffi::OsStr::from_bytes(&path.0)),
                if_exists,
            }
        }
        wire::Destination::Unknown(_) => return reply.send(Err(Error::Unsupported)),
    };
    let body = Body::Upload(Box::new(Upload {
        target,
        open: true,
        committing: false,
        entries: Vec::new(),
        claims: Claims::default(),
        first: HashMap::new(),
        filesystems: None,
    }));
    let transfer = match host.admit(caller, body) {
        Ok(transfer) => transfer,
        Err(error) => return reply.send(Err(error)),
    };
    host.submit(
        &transfer,
        Box::new(move |host, transfer| {
            append(host, transfer, request.entries, request.more, reply);
        }),
    );
}

/// Adds `entries` to the manifest and plans them. A wrong manifest ends the upload: nothing
/// it planned stays held.
pub(super) fn append(
    host: &Arc<TransferHost>,
    transfer: &Arc<Transfer>,
    entries: Vec<wire::Entry>,
    more: bool,
    reply: Reply,
) {
    let result = extend(host, transfer, entries, more);
    if result.is_err() {
        host.retire(transfer, false);
    }
    reply.send(result.map(|plans| wire::Reply::Planned {
        transfer: transfer.holder.1,
        plans,
    }));
}

fn extend(
    host: &TransferHost,
    transfer: &Arc<Transfer>,
    entries: Vec<wire::Entry>,
    more: bool,
) -> Result<Vec<EntryPlan>, Error> {
    locate(host, transfer)?;
    let bytes: u64 = entries.iter().map(manifest_bytes).sum();
    // The manifest rules, which need no filesystem.
    let added = {
        let mut registry = host.registry();
        let mut state = transfer.state();
        let total = state.manifest_bytes.saturating_add(bytes);
        let upload = upload(&mut state.body)?;
        if !upload.open || upload.committing {
            return Err(Error::InvalidEntry);
        }
        if upload.entries.len() + entries.len() > host.limits.max_entries as usize
            || total > host.limits.max_manifest_bytes
            || registry.manifest_bytes.saturating_add(bytes) > super::MAX_ALL_MANIFEST_BYTES
        {
            return Err(Error::Capacity);
        }
        let start = upload.entries.len();
        for entry in entries {
            let index = upload.entries.len() as u32;
            let kind = convert(upload, index, &entry)?;
            upload
                .claims
                .claim(&entry.path, matches!(kind, Kind::Directory(_)))?;
            upload.entries.push(Entry {
                path: entry.path,
                kind,
            });
        }
        upload.open = more;
        let range = start as u32..upload.entries.len() as u32;
        state.manifest_bytes = total;
        registry.manifest_bytes += bytes;
        range
    };
    plan(host, transfer, added.collect(), false)
}

fn manifest_bytes(entry: &wire::Entry) -> u64 {
    let kind = match &entry.kind {
        wire::EntryKind::File { hash, .. } => hash.0.len(),
        wire::EntryKind::Symlink { target } => target.0.len(),
        wire::EntryKind::Directory { .. } | wire::EntryKind::Unknown(_) => 0,
    };
    ENTRY_OVERHEAD + (entry.path.0.len() + kind) as u64
}

fn convert(upload: &mut Upload, index: u32, entry: &wire::Entry) -> Result<Kind, Error> {
    let timed = |mode: u32, mtime: Mtime| {
        if mtime.nanos < 1_000_000_000 {
            Ok(Attributes { mode, mtime })
        } else {
            Err(Error::InvalidEntry)
        }
    };
    Ok(match &entry.kind {
        wire::EntryKind::Directory { mode, mtime } => Kind::Directory(timed(*mode, *mtime)?),
        wire::EntryKind::Symlink { target } => {
            if target.0.is_empty() || target.0.contains(&0) {
                return Err(Error::InvalidEntry);
            }
            Kind::Symlink(target.clone())
        }
        wire::EntryKind::File {
            size,
            hash,
            mode,
            mtime,
        } => {
            let key = PartialKey {
                digest: hash.blake3()?,
                size: *size,
            };
            let source = if *size == 0 {
                Source::Empty
            } else if let Some(first) = upload.first.get(&key) {
                Source::SameAs(*first)
            } else {
                upload.first.insert(key, index);
                Source::Partial
            };
            Kind::File(File {
                attributes: timed(*mode, *mtime)?,
                key,
                source,
                plan: None,
                confirmed: 0,
                writing: None,
                hashed: None,
                stopped: None,
                phase: Phase::Receiving,
            })
        }
        wire::EntryKind::Unknown(_) => return Err(Error::Unsupported),
    })
}

/// Learns the filesystems of an upload once, and with that whether its destination is there.
fn locate(host: &TransferHost, transfer: &Transfer) -> Result<(), Error> {
    let root = {
        let mut state = transfer.state();
        let upload = upload(&mut state.body)?;
        if upload.filesystems.is_some() {
            return Ok(());
        }
        match &upload.target {
            Target::Staging { .. } => None,
            Target::Path { root, .. } => Some(root.clone()),
        }
    };
    let staging = host.filesystem(host.partials.directory())?;
    let target = match root {
        None => staging,
        Some(root) => host.filesystem(open_root(&root)?.as_fd())?,
    };
    upload(&mut transfer.state().body)?.filesystems = Some((staging, target));
    Ok(())
}

/// Opens a chosen parent directory, following links as the person who named it means.
fn open_root(root: &std::path::Path) -> Result<OwnedFd, Error> {
    let path = CString::new(root.as_os_str().as_bytes()).map_err(|_| Error::InvalidEntry)?;
    fs::open_path(&path, true).map_err(|error| match error.raw_os_error() {
        Some(libc::ENOENT) => Error::ParentMissing,
        _ => fs::classify(&error),
    })
}

/// Plans the file entries `entries`: where each one's data stream starts, or that it needs
/// none. `again` plans for a `Resume`, which also reports why data streams stopped.
fn plan(
    host: &TransferHost,
    transfer: &Arc<Transfer>,
    entries: Vec<u32>,
    again: bool,
) -> Result<Vec<EntryPlan>, Error> {
    struct Wanted {
        entry: u32,
        key: PartialKey,
        /// The name a Staged Upload of the owner may already have.
        staged: Option<sweep::StagedKey>,
    }
    let (wanted, filesystems, sized, copies) = {
        let mut state = transfer.state();
        let upload = upload(&mut state.body)?;
        let mut wanted = Vec::new();
        let mut sized = 0_u64;
        // Entries whose content an earlier entry already brings: placement copies them.
        let mut copies = 0_u64;
        for &entry in &entries {
            let top = !upload.entries[entry as usize].path.0.contains(&b'/');
            let name = upload.entries[entry as usize].path.0.clone();
            let staged = match &upload.target {
                Target::Staging { owner } if top => Some(owner.clone()),
                _ => None,
            };
            let Some(file) = upload.file(entry) else {
                continue;
            };
            if !matches!(file.source, Source::Empty | Source::Staged(_)) {
                sized = sized.saturating_add(file.key.size);
            }
            if matches!(file.source, Source::SameAs(_)) {
                copies = copies.saturating_add(file.key.size);
            }
            if matches!(file.source, Source::Partial) {
                wanted.push(Wanted {
                    entry,
                    key: file.key,
                    staged: staged.map(|owner| sweep::StagedKey {
                        owner,
                        key: file.key,
                        name,
                    }),
                });
            }
        }
        (
            wanted,
            upload.filesystems.ok_or(Error::Unavailable)?,
            sized,
            copies,
        )
    };

    // The filesystem work, under no lock of the transfer.
    enum Found {
        Staged(MachinePath),
        Durable(u64),
    }
    let now = host.file_time();
    let mut found = Vec::with_capacity(wanted.len());
    let mut owed = 0_u64;
    // The bytes each partial file still needs.
    let mut remaining = Vec::with_capacity(wanted.len());
    for wanted in &wanted {
        if transfer.cancelled() {
            return Err(Error::Cancelled);
        }
        let staged = match (&wanted.staged, again) {
            (Some(key), false) => sweep::staged(host, key),
            _ => None,
        };
        found.push(match staged {
            Some(path) => Found::Staged(path),
            None => {
                let durable = host
                    .partials
                    .hold(wanted.key, transfer.holder, now)
                    .map_err(|error| fs::classify(&error))?;
                let needs = wanted.key.size - durable.min(wanted.key.size);
                owed = owed.saturating_add(needs);
                remaining.push((wanted.key, needs));
                Found::Durable(durable)
            }
        });
    }
    // A destination on the staging filesystem also receives a copy of each file whose
    // content an earlier entry brings, since one partial moves only once.
    let cross = filesystems.0 != filesystems.1;
    let owed_here = if cross {
        owed
    } else {
        owed.saturating_add(copies)
    };
    if again {
        // What the upload still owes its partial files, now that their durable bytes are
        // known again: more than before after a hash mismatch discarded one.
        transfer.owed().insert(filesystems.0, owed_here);
    } else {
        relieve_waiting(host, transfer, &remaining);
        // Bytes the partial files still need, and for a destination on another filesystem
        // the whole files, which are copied there.
        host.reserve(transfer, host.partials.directory(), owed_here)?;
        if cross {
            let root = match &upload(&mut transfer.state().body)?.target {
                Target::Path { root, .. } => root.clone(),
                Target::Staging { .. } => return Err(Error::Unavailable),
            };
            host.reserve(transfer, open_root(&root)?.as_fd(), sized)?;
        }
    }

    let mut tokens = Vec::with_capacity(found.len());
    for _ in &found {
        tokens.push(StreamToken(random()?));
    }
    let mut found: HashMap<u32, (Found, StreamToken)> = wanted
        .iter()
        .map(|wanted| wanted.entry)
        .zip(found.into_iter().zip(tokens))
        .collect();
    let mut registry = host.registry();
    let mut state = transfer.state();
    let upload = upload(&mut state.body)?;
    let mut plans = Vec::new();
    for entry in entries {
        let Some(file) = upload.file_mut(entry) else {
            continue;
        };
        let plan = match (&file.source, found.remove(&entry)) {
            (Source::Empty, _) => continue,
            (Source::Partial, Some((Found::Staged(path), _))) => {
                file.source = Source::Staged(path);
                Plan::Have
            }
            (Source::Partial, Some((Found::Durable(durable), token))) => {
                if let Some((old, _)) = file.plan.take() {
                    registry.tokens.remove(&old);
                }
                file.writing = None;
                file.hashed = None;
                if durable >= file.key.size {
                    Plan::Have
                } else {
                    file.confirmed = durable;
                    file.plan = Some((token, durable));
                    registry.tokens.insert(token, (Arc::clone(transfer), entry));
                    Plan::Need {
                        offset: durable,
                        stream: token,
                    }
                }
            }
            // The content of an earlier entry or of a Staged Upload: no bytes of its own.
            _ => Plan::Have,
        };
        if plan == Plan::Have {
            file.confirmed = file.key.size;
        }
        file.phase = Phase::Receiving;
        plans.push(EntryPlan {
            entry,
            plan,
            stopped: file.stopped.take(),
        });
    }
    Ok(plans)
}

/// Lets the transfers whose connections ended stop owing room for the partial files that
/// `transfer` now holds too, so the bytes one partial still needs count once, as for a rerun
/// after a lost connection. Such a transfer only waits for its client, and plans afresh,
/// owing again, when its client comes back.
fn relieve_waiting(host: &TransferHost, transfer: &Transfer, remaining: &[(PartialKey, u64)]) {
    if remaining.is_empty() {
        return;
    }
    let others: Vec<Arc<Transfer>> = host
        .registry()
        .transfers
        .values()
        .filter(|other| other.holder != transfer.holder)
        .cloned()
        .collect();
    for other in others {
        let (held, filesystems) = {
            let mut state = other.state();
            if state.orphaned.is_none() {
                continue;
            }
            let Ok(upload) = upload(&mut state.body) else {
                continue;
            };
            let Some(filesystems) = upload.filesystems else {
                continue;
            };
            (upload.partials(), filesystems)
        };
        for (key, needs) in remaining {
            if held.contains(key) {
                other.paid(filesystems.0, *needs);
                // And the copy of the whole file for a destination on another filesystem.
                if filesystems.0 != filesystems.1 {
                    other.paid(filesystems.1, key.size);
                }
            }
        }
    }
}

/// Fresh plans for every file entry with bytes, after a reconnect, a lost data stream or a
/// hash mismatch. The transfer's earlier data streams write nothing more.
pub(super) fn resume(host: &Arc<TransferHost>, transfer: &Arc<Transfer>, reply: Reply) {
    let entries = {
        let mut state = transfer.state();
        match upload(&mut state.body) {
            Ok(upload) if upload.committing => Err(Error::InvalidEntry),
            Ok(upload) => Ok(upload.files().map(|(index, _)| index).collect()),
            Err(error) => Err(error),
        }
    };
    let result = entries.and_then(|entries| plan(host, transfer, entries, true));
    reply.send(result.map(|plans| wire::Reply::Planned {
        transfer: transfer.holder.1,
        plans,
    }));
}

/// Receives one item of a data stream into its partial file. Returns whether the stream may
/// carry a further item: every planned byte arrived, and nothing after it was read.
pub(super) fn receive(
    host: &TransferHost,
    caller: &super::Caller,
    transfer: &Arc<Transfer>,
    entry: u32,
    header: StreamHeader,
    data: &mut dyn Read,
) -> bool {
    // This stream's own entry, unless a fresh plan superseded the stream meanwhile.
    let own = |state: &mut super::State, change: &mut dyn FnMut(&mut File)| {
        if let Ok(upload) = upload(&mut state.body)
            && let Some(file) = upload.file_mut(entry)
            && file.writing == Some(header.stream)
        {
            change(file);
        }
    };
    let stop = |error: Option<Error>| {
        own(&mut transfer.state(), &mut |file| {
            file.writing = None;
            file.stopped = file.stopped.or(error);
        });
        false
    };
    // The plan, which only its own token and offset may use, and only once.
    let (key, staging) = {
        let mut state = transfer.state();
        let Ok(upload) = upload(&mut state.body) else {
            return false;
        };
        let (committing, staging) = (upload.committing, upload.filesystems.map(|both| both.0));
        let Some(file) = upload.file_mut(entry) else {
            return false;
        };
        if file.plan.map(|(token, _)| token) != Some(header.stream) || file.writing.is_some() {
            return false;
        }
        if committing || file.plan != Some((header.stream, header.offset)) {
            file.stopped = Some(Error::InvalidEntry);
            return false;
        }
        file.writing = Some(header.stream);
        (file.key, staging)
    };
    let _stream = match host.stream(transfer, caller.connection) {
        Ok(stream) => stream,
        Err(error) => return stop(Some(error)),
    };
    let lease = match host.partials.lease(key, transfer.holder) {
        Ok(lease) => lease,
        Err(error) => return stop(Some(error)),
    };
    // Hashing along saves the commit a second read, for a file that arrives in one stream.
    let mut hasher = (header.offset == 0).then(blake3::Hasher::new);
    let mut buffer = vec![0; CHUNK];
    let mut written = header.offset;
    let mut synced = header.offset;
    let mut last_sync = Instant::now();
    let confirm = |synced: &mut u64, written: u64| -> io::Result<()> {
        lease.sync()?;
        if let Some(filesystem) = staging {
            transfer.paid(filesystem, written - *synced);
        }
        *synced = written;
        let mut state = transfer.state();
        state.received = true;
        own(&mut state, &mut |file| file.confirmed = written);
        drop(state);
        // A commit that waits for these bytes sees them arrive.
        transfer.quiet.notify_all();
        host.progressed(transfer, entry);
        Ok(())
    };
    let outcome = loop {
        // Exactly the declared size, and never a byte past it.
        let wanted = usize::try_from(key.size - written)
            .unwrap_or(usize::MAX)
            .min(buffer.len());
        if wanted == 0 {
            break Ok(true);
        }
        if transfer.cancelled() {
            break Ok(false);
        }
        let count = match data.read(&mut buffer[..wanted]) {
            // The stream ended early or its connection is gone: what arrived stays.
            Ok(0) => break Ok(false),
            Ok(count) => count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break Ok(false),
        };
        match lease.write(written, &buffer[..count]) {
            Ok(()) => {}
            Err(WriteError::Superseded) => break Ok(false),
            Err(WriteError::Io(error)) => break Err(error),
        }
        if let Some(hasher) = &mut hasher {
            hasher.update(&buffer[..count]);
        }
        written += count as u64;
        if written - synced >= SYNC_BYTES || last_sync.elapsed() >= SYNC_INTERVAL {
            if let Err(error) = confirm(&mut synced, written) {
                break Err(error);
            }
            last_sync = Instant::now();
        }
    };
    let outcome = match outcome {
        Ok(whole) if written > synced => confirm(&mut synced, written).map(|()| whole),
        other => other,
    };
    let number = lease.number();
    drop(lease);
    match outcome {
        Ok(true) => {
            let hashed = hasher.map(|hasher| (*hasher.finalize().as_bytes() == key.digest, number));
            own(&mut transfer.state(), &mut |file| {
                file.writing = None;
                file.plan = None;
                file.hashed = hashed;
            });
            host.registry().tokens.remove(&header.stream);
            true
        }
        Ok(false) => stop(None),
        Err(error) => stop(Some(match fs::classify(&error) {
            Error::InsufficientSpace => Error::InsufficientSpace,
            _ => Error::Unavailable,
        })),
    }
}

/// Verifies every entry of the upload, then places them, and answers with each entry's status.
pub(super) fn commit(host: &Arc<TransferHost>, transfer: &Arc<Transfer>, reply: Reply) {
    let result = match verify(host, transfer) {
        Ok(Ok(verified)) => place(host, transfer, &verified),
        Ok(Err(statuses)) => Ok(wire::Committed {
            roots: Vec::new(),
            statuses,
        }),
        // A commit that repeats one that already ran.
        Err(Error::NotFound) => {
            return reply.send(host.committed(transfer.holder));
        }
        Err(error) => Err(error),
    };
    reply.send(result.map(wire::Reply::Committed));
}

/// What a commit checks of one file that a data stream filled.
struct Unverified {
    entry: u32,
    key: PartialKey,
    writing: bool,
    hashed: Option<(bool, u64)>,
    stopped: Option<Error>,
}

/// The device and inode of each partial file a commit verified, by its key.
type Verified = HashMap<PartialKey, (u64, u64)>;

/// Checks that every file has all its bytes and that they match its hash, and returns the
/// files it checked. `Err` holds the statuses of a commit that places nothing because an entry
/// failed; the upload then stays open for fresh plans.
fn verify(
    host: &TransferHost,
    transfer: &Arc<Transfer>,
) -> Result<Result<Verified, Vec<EntryStatus>>, Error> {
    // A commit may overtake the last bytes of its own data streams, which send behind every
    // work frame. It waits for them while bytes still arrive, and gives up on an entry after
    // a whole wait without one. From then on new data streams are refused.
    let files = {
        let mut state = transfer.state();
        if upload(&mut state.body)?.open {
            return Err(Error::InvalidEntry);
        }
        loop {
            // Whether a data stream still owes bytes, and how much arrived so far.
            let mark = |state: &mut super::State| -> Result<(bool, usize, u64), Error> {
                let streams = state.streams;
                let upload = upload(&mut state.body)?;
                let owed = upload.files().any(|(_, file)| {
                    matches!(file.source, Source::Partial)
                        && (file.writing.is_some()
                            || (file.confirmed < file.key.size && file.stopped.is_none()))
                });
                let arrived = upload.files().map(|(_, file)| file.confirmed).sum();
                Ok((owed, streams, arrived))
            };
            let before = mark(&mut state)?;
            if !before.0 || transfer.cancelled() {
                break;
            }
            let (next, waited) = transfer
                .quiet
                .wait_timeout(state, host.limits.commit_wait)
                .unwrap_or_else(|e| e.into_inner());
            state = next;
            if waited.timed_out() && mark(&mut state)? == before {
                break;
            }
        }
        upload(&mut state.body)?.committing = true;
        let upload = upload(&mut state.body)?;
        let files: Vec<Unverified> = upload
            .files()
            .filter(|(_, file)| matches!(file.source, Source::Partial))
            .map(|(entry, file)| Unverified {
                entry,
                key: file.key,
                writing: file.writing.is_some(),
                hashed: file.hashed,
                stopped: file.stopped,
            })
            .collect();
        files
    };
    let mut failures: HashMap<u32, Error> = HashMap::new();
    let mut verified = Verified::new();
    for Unverified {
        entry,
        key,
        writing,
        hashed,
        stopped,
    } in files
    {
        if transfer.cancelled() {
            return Err(reopen(transfer, Error::Cancelled));
        }
        set_phase(host, transfer, entry, Phase::Verifying);
        let checked = if writing {
            // Its data stream outlived the wait, so its bytes are still arriving.
            Err(stopped.unwrap_or(Error::Unavailable))
        } else {
            check(host, transfer, key, hashed).map_err(|error| match error {
                Error::Unavailable => stopped.unwrap_or(Error::Unavailable),
                other => other,
            })
        };
        match checked {
            Ok(identity) => {
                verified.insert(key, identity);
            }
            Err(error) => {
                failures.insert(entry, error);
            }
        }
    }
    if failures.is_empty() {
        return Ok(Ok(verified));
    }
    let mut state = transfer.state();
    let upload = upload(&mut state.body)?;
    upload.committing = false;
    let mut statuses = vec![EntryStatus::NotPlaced; upload.entries.len()];
    // Nothing is placed, so every entry is back to receiving.
    for entry in &mut upload.entries {
        if let Kind::File(file) = &mut entry.kind {
            file.phase = Phase::Receiving;
        }
    }
    for (entry, error) in &failures {
        statuses[*entry as usize] = EntryStatus::Failed(*error);
        if *error == Error::IntegrityFailed
            && let Some(file) = upload.file_mut(*entry)
        {
            file.confirmed = 0;
            file.hashed = None;
        }
    }
    // An entry with the content of a failed one fails with it.
    let same: Vec<(u32, u32)> = upload
        .files()
        .filter_map(|(index, file)| match file.source {
            Source::SameAs(first) => Some((index, first)),
            _ => None,
        })
        .collect();
    for (entry, first) in same {
        if let Some(error) = failures.get(&first) {
            statuses[entry as usize] = EntryStatus::Failed(*error);
        }
    }
    Ok(Err(statuses))
}

/// Lets an upload whose commit stopped before placing take data streams again.
fn reopen(transfer: &Transfer, error: Error) -> Error {
    if let Ok(upload) = upload(&mut transfer.state().body) {
        upload.committing = false;
    }
    error
}

fn set_phase(host: &TransferHost, transfer: &Transfer, entry: u32, phase: Phase) {
    if let Ok(upload) = upload(&mut transfer.state().body)
        && let Some(file) = upload.file_mut(entry)
    {
        file.phase = phase;
    }
    host.progressed(transfer, entry);
}

/// Whether the partial file of `key` is whole and has the hash its name promises, and the
/// device and inode of the file it checked. [`Error::Unavailable`] when bytes are missing, and
/// [`Error::IntegrityFailed`], after discarding the file, when they are wrong.
fn check(
    host: &TransferHost,
    transfer: &Transfer,
    key: PartialKey,
    hashed: Option<(bool, u64)>,
) -> Result<(u64, u64), Error> {
    let file = host.partials.read(key).map_err(|_| Error::Unavailable)?;
    let facts = fs::facts(file.as_fd()).map_err(|_| Error::Unavailable)?;
    let length = facts.size;
    if length < key.size {
        return Err(Error::Unavailable);
    }
    let matches = match hashed {
        // No stream wrote the file since the one that hashed it.
        Some((true, lease)) if length == key.size && host.partials.unchanged_since(key, lease) => {
            true
        }
        _ => length == key.size && hash(&file, key.size, transfer)? == key.digest,
    };
    if matches {
        Ok((facts.device, facts.inode))
    } else {
        host.partials.discard_corrupt(key);
        Err(Error::IntegrityFailed)
    }
}

/// The BLAKE3 digest of the first `size` bytes of `file`.
pub(super) fn hash(
    file: &std::fs::File,
    size: u64,
    transfer: &Transfer,
) -> Result<[u8; 32], Error> {
    let mut hasher = blake3::Hasher::new();
    let mut buffer = vec![0; CHUNK];
    let mut offset = 0;
    while offset < size {
        if transfer.cancelled() {
            return Err(Error::Cancelled);
        }
        let wanted = usize::try_from(size - offset)
            .unwrap_or(usize::MAX)
            .min(buffer.len());
        let read =
            fs::read_at(file, offset, &mut buffer[..wanted]).map_err(|_| Error::Unavailable)?;
        if read == 0 {
            return Err(Error::Unavailable);
        }
        hasher.update(&buffer[..read]);
        offset += read as u64;
    }
    Ok(*hasher.finalize().as_bytes())
}

/// What placement needs of one entry, taken out of the transfer's state.
struct Placing {
    path: EntryPath,
    kind: PlacingKind,
}

enum PlacingKind {
    Directory(Attributes),
    Symlink(LinkTarget),
    Empty(Attributes),
    Staged(MachinePath),
    /// The partial file, and whether this is the last entry that needs it.
    Partial(Attributes, PartialKey, bool),
    /// A second copy of a file that already lies in Upload Staging.
    Copied(Attributes, PartialKey, MachinePath),
}

/// Places every entry in manifest order, closes the upload and remembers its outcome. A file
/// comes only from the partial file `verified` names.
fn place(
    host: &Arc<TransferHost>,
    transfer: &Arc<Transfer>,
    verified: &Verified,
) -> Result<wire::Committed, Error> {
    let (entries, target, filesystems) = {
        let mut state = transfer.state();
        let upload = upload(&mut state.body)?;
        // The entries whose content already lies in Upload Staging, by the entry that found it.
        let already: HashMap<u32, MachinePath> = upload
            .files()
            .filter_map(|(index, file)| match &file.source {
                Source::Staged(path) => Some((index, path.clone())),
                _ => None,
            })
            .collect();
        let mut last: HashMap<PartialKey, usize> = HashMap::new();
        for (index, file) in upload.files() {
            let partial = match file.source {
                Source::Partial => true,
                Source::SameAs(first) => !already.contains_key(&first),
                Source::Staged(_) | Source::Empty => false,
            };
            if partial {
                last.insert(file.key, index as usize);
            }
        }
        let entries: Vec<Placing> = upload
            .entries
            .iter()
            .enumerate()
            .map(|(index, entry)| Placing {
                path: entry.path.clone(),
                kind: match &entry.kind {
                    Kind::Directory(attributes) => PlacingKind::Directory(*attributes),
                    Kind::Symlink(target) => PlacingKind::Symlink(target.clone()),
                    Kind::File(file) => match &file.source {
                        Source::Empty => PlacingKind::Empty(file.attributes),
                        Source::Staged(path) => PlacingKind::Staged(path.clone()),
                        Source::SameAs(first) if already.contains_key(first) => {
                            PlacingKind::Copied(file.attributes, file.key, already[first].clone())
                        }
                        Source::Partial | Source::SameAs(_) => PlacingKind::Partial(
                            file.attributes,
                            file.key,
                            last.get(&file.key) == Some(&index),
                        ),
                    },
                },
            })
            .collect();
        let target = match &upload.target {
            Target::Staging { owner } => Target::Staging {
                owner: owner.clone(),
            },
            Target::Path { root, if_exists } => Target::Path {
                root: root.clone(),
                if_exists: *if_exists,
            },
        };
        let filesystems = upload.filesystems.ok_or(Error::Unavailable)?;
        (entries, target, filesystems)
    };

    // One placement at a time, and never during a sweep of Upload Staging.
    let _placing = host.placement.lock().unwrap_or_else(|e| e.into_inner());
    let mut statuses = vec![EntryStatus::NotPlaced; entries.len()];
    let mut roots = Vec::new();
    let cross = filesystems.0 != filesystems.1;
    let mut staged: Vec<sweep::StagedKey> = Vec::new();
    let (if_exists, mut destination) = match &target {
        Target::Staging { .. } => (IfExists::Refuse, None),
        Target::Path { root, if_exists } => match TreeWriter::open(root) {
            Ok(writer) => (*if_exists, Some((writer, root.clone(), None))),
            Err(error) => {
                if let Some(first) = statuses.first_mut() {
                    *first = EntryStatus::Failed(error);
                }
                return Ok(finish(host, transfer, roots, statuses));
            }
        },
    };
    for (index, entry) in entries.iter().enumerate() {
        let entry_index = index as u32;
        if transfer.cancelled() {
            statuses[index] = EntryStatus::Failed(Error::Cancelled);
            break;
        }
        let top = !entry.path.0.contains(&b'/');
        if let PlacingKind::Staged(path) = &entry.kind {
            statuses[index] = EntryStatus::Placed;
            roots.push(wire::Root {
                entry: entry_index,
                path: path.clone(),
            });
            continue;
        }
        // A Staged Upload's folder appears with its first entry, so an upload that only
        // found files already staged leaves no empty folder.
        if destination.is_none()
            && let Target::Staging { owner } = &target
        {
            match stage_folder(host, owner) {
                Ok((writer, path, id)) => destination = Some((writer, path, id)),
                Err(error) => {
                    statuses[index] = EntryStatus::Failed(error);
                    break;
                }
            }
        }
        let Some((writer, root, _)) = destination.as_mut() else {
            break;
        };
        set_phase(host, transfer, entry_index, Phase::Finishing);
        let placed = match &entry.kind {
            PlacingKind::Directory(attributes) => {
                writer.directory(&entry.path, *attributes, if_exists)
            }
            PlacingKind::Symlink(link) => writer.symlink(&entry.path, link, if_exists),
            PlacingKind::Empty(attributes) => TempName::random()
                .and_then(|name| writer.stage(&entry.path, name, Reuse::Fresh))
                .and_then(|staged| writer.place(staged, *attributes, if_exists)),
            PlacingKind::Partial(attributes, key, last) => match verified.get(key) {
                Some(identity) => place_file(
                    host,
                    transfer,
                    writer,
                    &entry.path,
                    *attributes,
                    (*key, *identity),
                    *last,
                    cross,
                    if_exists,
                ),
                None => Err(Error::Unavailable),
            },
            PlacingKind::Copied(attributes, key, path) => sweep::open_staged(host, path)
                .map_err(|_| Error::Unavailable)
                .and_then(|source| {
                    copy(
                        host,
                        transfer,
                        writer,
                        &entry.path,
                        *attributes,
                        *key,
                        &source,
                        if_exists,
                    )
                }),
            PlacingKind::Staged(_) => Ok(Placed::Placed),
        };
        match placed {
            Ok(Placed::Placed) => {
                statuses[index] = EntryStatus::Placed;
                if top {
                    let mut path = root.as_os_str().as_bytes().to_vec();
                    if path.last() != Some(&b'/') {
                        path.push(b'/');
                    }
                    path.extend_from_slice(&entry.path.0);
                    roots.push(wire::Root {
                        entry: entry_index,
                        path: MachinePath(path),
                    });
                }
                if let PlacingKind::Partial(_, key, _) = &entry.kind {
                    // The destination has the bytes now, so nothing is owed for them.
                    if cross {
                        transfer.paid(filesystems.1, key.size);
                    }
                    if top && let Target::Staging { owner } = &target {
                        staged.push(sweep::StagedKey {
                            owner: owner.clone(),
                            key: *key,
                            name: entry.path.0.clone(),
                        });
                    }
                }
            }
            Ok(Placed::Existed) => statuses[index] = EntryStatus::Existed,
            Err(error) => {
                statuses[index] = EntryStatus::Failed(error);
                break;
            }
        }
    }
    let upload_id: Option<UploadId> = destination.as_ref().and_then(|(_, _, id)| *id);
    // Directory modes and times are the last thing set, and only on directories this upload
    // created. One that cannot take them fails as its own entry, and the others still do.
    if let Some((writer, _, _)) = destination
        && let Err(failed) = writer.finish()
    {
        for (path, error) in failed {
            if let Some(index) = entries.iter().position(|entry| entry.path == path)
                && statuses[index] == EntryStatus::Placed
            {
                statuses[index] = EntryStatus::Failed(error);
            }
        }
        roots.retain(|root| statuses[root.entry as usize] == EntryStatus::Placed);
    }
    if let Some(id) = upload_id {
        sweep::remember(host, id, staged);
    }
    Ok(finish(host, transfer, roots, statuses))
}

/// Closes the upload after placement and remembers the outcome for a `Commit` that repeats.
fn finish(
    host: &TransferHost,
    transfer: &Arc<Transfer>,
    roots: Vec<wire::Root>,
    statuses: Vec<EntryStatus>,
) -> wire::Committed {
    let outcome = wire::Committed { roots, statuses };
    let body = {
        let mut registry = host.registry();
        registry
            .committed
            .push_back((transfer.holder, outcome.clone()));
        while registry.committed.len() > super::MAX_COMMITTED {
            registry.committed.pop_front();
        }
        host.close(&mut registry, transfer)
    };
    // Partial files that were not placed stay for a retry, until their sweep. A cancel that
    // came during the placement discards them.
    host.release(transfer.holder, body, transfer.cancelled());
    outcome
}

/// Creates the folder of a new Staged Upload below the owner's folder.
fn stage_folder(
    host: &TransferHost,
    owner: &str,
) -> Result<(TreeWriter, PathBuf, Option<UploadId>), Error> {
    let classify = |error: io::Error| match fs::classify(&error) {
        Error::NotFound => Error::Unavailable,
        other => other,
    };
    let owner_name = CString::new(owner).map_err(|_| Error::Unavailable)?;
    fs::make_directory_at(host.root.as_fd(), &owner_name).map_err(classify)?;
    let folder = fs::open_directory_at(host.root.as_fd(), &owner_name).map_err(classify)?;
    for _ in 0..8 {
        let random = random()?;
        let id = UploadId::new(host.now(), [random[0], random[1]]);
        let name = CString::new(id.name()).map_err(|_| Error::Unavailable)?;
        if fs::make_directory_at(folder.as_fd(), &name).map_err(classify)? {
            let upload = fs::open_directory_at(folder.as_fd(), &name).map_err(classify)?;
            let path = host.root_path.join(owner).join(id.name());
            return Ok((TreeWriter::new(upload), path, Some(id)));
        }
    }
    Err(Error::Unavailable)
}

/// Places one file from its partial, the file of the device and inode `identity` that the
/// commit verified: moved when this is the partial's last use and it may leave, copied
/// otherwise.
#[allow(clippy::too_many_arguments, reason = "one file's whole placement")]
fn place_file(
    host: &TransferHost,
    transfer: &Transfer,
    writer: &mut TreeWriter,
    path: &EntryPath,
    attributes: Attributes,
    (key, identity): (PartialKey, (u64, u64)),
    last: bool,
    cross: bool,
    if_exists: IfExists,
) -> Result<Placed, Error> {
    let waiting = host.waiting();
    host.partials
        .take(
            key,
            identity,
            transfer.holder,
            &waiting,
            |directory, name, file, sole| {
                if last && sole && !cross {
                    match writer.adopt(directory, name, file, path, attributes, if_exists) {
                        Ok(Adopted::Placed) => return (Ok(Placed::Placed), Taken::Moved),
                        // The file it would have become stays elsewhere, so its bytes are done.
                        Ok(Adopted::Existed) => return (Ok(Placed::Existed), Taken::Released),
                        Ok(Adopted::CrossDevice) => {}
                        Err(error) => return (Err(error), Taken::Kept),
                    }
                }
                let copied = copy(
                    host, transfer, writer, path, attributes, key, file, if_exists,
                );
                let taken = match (&copied, last) {
                    (Ok(_), true) => Taken::Released,
                    _ => Taken::Kept,
                };
                (copied, taken)
            },
        )
        .unwrap_or_else(|error| Err(fs::classify(&error)))
}

/// Copies a partial file or a staged one to a temporary name beside its destination and
/// renames that into place, so the file appears whole also on another filesystem. The bytes are
/// hashed as they are copied, and a copy whose hash is not `key`'s fails with
/// [`Error::IntegrityFailed`] instead of appearing: a staged file may have been edited since.
#[allow(clippy::too_many_arguments, reason = "one file's whole placement")]
fn copy(
    host: &TransferHost,
    transfer: &Transfer,
    writer: &mut TreeWriter,
    path: &EntryPath,
    attributes: Attributes,
    key: PartialKey,
    source: &std::fs::File,
    if_exists: IfExists,
) -> Result<Placed, Error> {
    use std::io::Write;
    let mut staged = writer.stage(path, TempName::random()?, Reuse::Fresh)?;
    let result = (|| {
        // The destination must still have room, now that the bytes are about to land.
        let space = host
            .space
            .space(staged.file().as_fd())
            .map_err(|error| fs::classify(&error))?;
        if space.available < key.size {
            return Err(Error::InsufficientSpace);
        }
        let mut buffer = vec![0; CHUNK];
        let mut hasher = blake3::Hasher::new();
        let mut offset = 0;
        while offset < key.size {
            if transfer.cancelled() {
                return Err(Error::Cancelled);
            }
            let wanted = usize::try_from(key.size - offset)
                .unwrap_or(usize::MAX)
                .min(buffer.len());
            let read = fs::read_at(source, offset, &mut buffer[..wanted])
                .map_err(|_| Error::Unavailable)?;
            if read == 0 {
                return Err(Error::Unavailable);
            }
            hasher.update(&buffer[..read]);
            staged.file().write_all(&buffer[..read]).map_err(|error| {
                match fs::classify(&error) {
                    Error::InsufficientSpace => Error::InsufficientSpace,
                    Error::NotPermitted => Error::NotPermitted,
                    _ => Error::Unavailable,
                }
            })?;
            offset += read as u64;
        }
        if *hasher.finalize().as_bytes() != key.digest {
            return Err(Error::IntegrityFailed);
        }
        Ok(())
    })();
    match result {
        Ok(()) => writer.place(staged, attributes, if_exists),
        Err(error) => {
            staged.discard();
            Err(error)
        }
    }
}
