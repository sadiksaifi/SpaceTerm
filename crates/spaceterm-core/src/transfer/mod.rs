//! SpaceTerm Core's side of Transfers, under ADR 0070: Upload Staging, partial files, placement
//! and download sources, behind [`TransferHost`].
//!
//! A connection hands each `Operation::Transfer` to [`TransferHost::request`] and each data
//! stream to [`TransferHost::serve_stream`]. Neither waits on the filesystem in the caller's
//! thread, except a data stream, which runs on a thread of its own:
//!
//! - `Capabilities` and `Cancel` answer at once.
//! - Every other request of one transfer runs in order on that transfer's own worker, so a
//!   slow disk or a large tree holds up only its own transfer.
//! - Each `Pull` and each data stream has a thread, bounded per connection and in all.
//!
//! Transfers live in memory. SpaceTerm Core limits them itself and advertises the limits in
//! `Capabilities`; a request past a limit is refused as `capacity`. A transfer whose connection
//! ended stays for [`ORPHAN_RETENTION`], so its client may come back and resume, and its partial
//! files outlive it for [`PARTIAL_RETENTION`].
//!
//! Lock order: the registry, then one transfer's state. Filesystem calls run under neither,
//! only under one partial's own lock or the placement lock.
mod attach;
mod download;
mod fs;
mod layout;
mod partial;
#[cfg(test)]
pub(crate) mod scenarios;
mod sweep;
#[cfg(feature = "test-support")]
pub mod testing;
#[cfg(test)]
mod tests;
mod upload;

use crate::CoreError;
#[cfg(test)]
pub(crate) use attach::MAX_TRANSFER_CONNECTIONS;
pub(crate) use attach::{ConnectionTransfers, TransferSlot, TransferSlots, serve_side};
use partial::{Holder, Partials};
use spaceterm_client::connection::data::read_item_header;
use spaceterm_protocol::protocol::Kind as FrameKind;
use spaceterm_protocol::transfer as wire;
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
#[cfg(feature = "client")]
pub(crate) use sweep::remove_upload_staging;
use wire::{Error, StreamToken, TransferId};

/// How long a Staged Upload stays.
pub(crate) const STAGED_RETENTION: Duration = Duration::from_secs(7 * 86_400);
/// How long a partial file stays after the last transfer that planned it.
pub(crate) const PARTIAL_RETENTION: Duration = Duration::from_secs(86_400);
/// A Staged Upload this close to its end is not handed out again: its path would stop working
/// under whoever received it.
const DEDUPE_MARGIN: Duration = Duration::from_secs(86_400);
/// How long a transfer stays after its connection ended.
pub(crate) const ORPHAN_RETENTION: Duration = Duration::from_secs(600);
/// Open transfers of all Client Identities together.
const MAX_OPEN: usize = 256;
/// Manifest bytes of all open transfers together.
const MAX_ALL_MANIFEST_BYTES: u64 = 64 * 1024 * 1024;
/// Commit outcomes remembered, so a repeated `Commit` gets the same answer.
const MAX_COMMITTED: usize = 64;
/// Data streams served at once across all connections.
const MAX_STREAMS: usize = 32;
/// How long a `Pull` and its account-local data connection wait for each other.
const SIDE_WAIT: Duration = Duration::from_secs(5);
/// The least time between two progress messages of one host.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(250);
/// Entries in one progress message, so it stays far below `MAX_TRANSFER_PROGRESS_BYTES`.
const PROGRESS_ENTRIES: usize = 1024;
/// How often the host sweeps Upload Staging.
const SWEEP_INTERVAL: Duration = Duration::from_secs(3600);
/// Bytes read or written in one step.
const CHUNK: usize = 256 * 1024;

/// Wall-clock time, which names Staged Uploads and ages them and partial files.
pub(crate) trait Clock: Send + Sync {
    fn now(&self) -> SystemTime;
}

pub(crate) struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> SystemTime {
        SystemTime::now()
    }
}

/// The filesystem a directory lies on and its room.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Space {
    /// Identifies the filesystem. Two directories with the same value rename into each other.
    pub filesystem: u64,
    /// Bytes this account may still write.
    pub available: u64,
    pub total: u64,
}

pub(crate) trait FreeSpace: Send + Sync {
    fn space(&self, directory: BorrowedFd<'_>) -> io::Result<Space>;
}

pub(crate) struct SystemSpace;

impl FreeSpace for SystemSpace {
    fn space(&self, directory: BorrowedFd<'_>) -> io::Result<Space> {
        // SAFETY: an all-zero `statvfs` is valid, and fstatvfs writes one into the live local
        // for the open descriptor.
        let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
        // SAFETY: as above.
        if unsafe { libc::fstatvfs(directory.as_raw_fd(), &mut stat) } != 0 {
            return Err(io::Error::last_os_error());
        }
        #[allow(
            clippy::useless_conversion,
            reason = "the field types differ between systems"
        )]
        let (block, available, total) = (
            u64::from(stat.f_frsize),
            u64::from(stat.f_bavail),
            u64::from(stat.f_blocks),
        );
        Ok(Space {
            filesystem: fs::facts(directory)?.device,
            available: available.saturating_mul(block),
            total: total.saturating_mul(block),
        })
    }
}

/// The free bytes a transfer must leave on a filesystem of `total` bytes: one percent, at
/// least 64 MiB and at most 1 GiB.
fn margin(total: u64) -> u64 {
    (total / 100).clamp(64 * 1024 * 1024, 1024 * 1024 * 1024)
}

/// Receives a transfer's progress for its client. Called at most about four times a second.
pub(crate) trait ProgressSink: Send + Sync {
    fn progress(&self, progress: wire::Progress);
}

/// One data stream SpaceTerm Core writes a download on. Dropping it without
/// [`DataSink::finish`] abandons the stream, so its reader never takes a cut file for whole.
pub(crate) trait DataSink: io::Write + Send {
    /// Ends the stream after its last item.
    fn finish(self: Box<Self>) -> io::Result<()>;
}

/// Opens data streams to one client, on a carrier that has them.
pub(crate) trait StreamOpener: Send + Sync {
    /// `None` while the client allows no further stream.
    fn open(&self) -> Option<Box<dyn DataSink>>;
}

/// Who sent a request or opened a data stream.
#[derive(Clone)]
pub(crate) struct Caller {
    pub client: [u8; 32],
    /// The work connection, or a data connection of its own.
    pub connection: [u8; 32],
    pub progress: Option<Arc<dyn ProgressSink>>,
    /// `None` on a carrier whose clients open every data stream themselves.
    pub opener: Option<Arc<dyn StreamOpener>>,
}

/// Answers one request, once. A reply that is dropped unanswered, as when its worker could not
/// start, answers `unavailable`, so no request stays open.
pub(crate) struct Reply(Option<Answer>);

type Answer = Box<dyn FnOnce(Result<wire::Reply, Error>) + Send>;

impl Reply {
    pub(crate) fn new(send: impl FnOnce(Result<wire::Reply, Error>) + Send + 'static) -> Self {
        Self(Some(Box::new(send)))
    }

    fn send(mut self, result: Result<wire::Reply, Error>) {
        if let Some(send) = self.0.take() {
            send(result);
        }
    }
}

impl Drop for Reply {
    fn drop(&mut self) {
        if let Some(send) = self.0.take() {
            send(Err(Error::Unavailable));
        }
    }
}

/// SpaceTerm Core's Transfer policy. `Capabilities` advertises its limits.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Limits {
    /// Data streams one connection runs at once.
    pub parallel_streams: u16,
    /// Open transfers one Client Identity keeps.
    pub max_transfers: u16,
    /// Entries in one transfer.
    pub max_entries: u32,
    /// Manifest bytes in one transfer.
    pub max_manifest_bytes: u64,
    /// How long a `Commit` waits for bytes of its data streams without any arriving.
    pub commit_wait: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            // What a carrier with data streams of its own lets each end open.
            parallel_streams: spaceterm_client::connection::data::MAX_DATA_STREAMS as u16,
            max_transfers: 16,
            max_entries: 100_000,
            max_manifest_bytes: 8 * 1024 * 1024,
            commit_wait: Duration::from_secs(10),
        }
    }
}

/// One host's Transfers. See the [module](self).
pub(crate) struct TransferHost {
    /// Upload Staging.
    root: OwnedFd,
    root_path: PathBuf,
    partials: Partials,
    /// Keys download source tokens, so they reveal no file identity.
    key: [u8; 32],
    clock: Arc<dyn Clock>,
    space: Arc<dyn FreeSpace>,
    limits: Limits,
    registry: Mutex<Registry>,
    /// A data connection offered itself for a download, or a `Pull` took one.
    met: Condvar,
    /// Serializes placement into Upload Staging with its sweeps.
    placement: Mutex<()>,
    background: Mutex<Background>,
    /// Wakes the progress and sweep threads.
    wake: Condvar,
    stopping: AtomicBool,
}

#[derive(Default)]
struct Registry {
    transfers: HashMap<Holder, Arc<Transfer>>,
    tokens: HashMap<StreamToken, (Arc<Transfer>, u32)>,
    committed: VecDeque<(Holder, wire::Committed)>,
    manifest_bytes: u64,
    /// Data streams served now, by connection.
    streams: HashMap<[u8; 32], usize>,
    staged: sweep::StagedIndex,
    /// Account-local data connections that wait for their `Pull`.
    sinks: HashMap<StreamToken, (u64, Box<dyn DataSink>)>,
}

#[derive(Default)]
struct Background {
    /// Progress changed since the progress thread last sent.
    progress: bool,
    threads: Vec<std::thread::JoinHandle<()>>,
}

/// One open transfer.
struct Transfer {
    holder: Holder,
    cancelled: AtomicBool,
    state: Mutex<State>,
    /// One of the transfer's data streams ended.
    quiet: Condvar,
    jobs: Mutex<Jobs>,
    /// Bytes this transfer still owes each filesystem, which other transfers leave free.
    owed: Mutex<HashMap<u64, u64>>,
}

struct State {
    /// The work connection that last asked about the transfer, until it ends.
    connection: Option<[u8; 32]>,
    /// When that connection ended.
    orphaned: Option<SystemTime>,
    progress: Option<Arc<dyn ProgressSink>>,
    opener: Option<Arc<dyn StreamOpener>>,
    /// Data streams of this transfer served now.
    streams: usize,
    /// Whether any byte arrived. An orphan without one is the first to make room.
    received: bool,
    manifest_bytes: u64,
    /// Entries whose progress changed since the last message.
    dirty: BTreeSet<u32>,
    body: Body,
}

enum Body {
    Upload(Box<upload::Upload>),
    Download(Box<download::Download>),
    /// Committed, cancelled or evicted.
    Closed,
}

#[derive(Default)]
struct Jobs {
    queue: VecDeque<Job>,
    running: bool,
}

type Job = Box<dyn FnOnce(&Arc<TransferHost>, &Arc<Transfer>) + Send>;

impl Transfer {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    fn owed(&self) -> MutexGuard<'_, HashMap<u64, u64>> {
        self.owed.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Takes `bytes` off what the transfer owes `filesystem`, as they were written.
    fn paid(&self, filesystem: u64, bytes: u64) {
        if let Some(owed) = self.owed().get_mut(&filesystem) {
            *owed = owed.saturating_sub(bytes);
        }
    }
}

/// A data stream that counts toward its connection's and the host's limits until it drops.
struct Stream<'a> {
    host: &'a TransferHost,
    transfer: Arc<Transfer>,
    connection: [u8; 32],
}

impl Drop for Stream<'_> {
    fn drop(&mut self) {
        let mut registry = self.host.registry();
        if let Some(count) = registry.streams.get_mut(&self.connection) {
            *count -= 1;
            if *count == 0 {
                registry.streams.remove(&self.connection);
            }
        }
        drop(registry);
        let mut state = self.transfer.state();
        state.streams = state.streams.saturating_sub(1);
        drop(state);
        self.transfer.quiet.notify_all();
    }
}

impl TransferHost {
    /// Opens Upload Staging at `uploads`, creating it, sweeps it once, and then again every
    /// hour until [`Self::stop`].
    pub(crate) fn open(
        uploads: &Path,
        clock: Arc<dyn Clock>,
        space: Arc<dyn FreeSpace>,
        limits: Limits,
    ) -> Result<Arc<Self>, CoreError> {
        let root = crate::Directory::open(uploads, true)?.into_descriptor();
        let unavailable = |_| CoreError::StorageUnavailable;
        fs::make_directory_at(root.as_fd(), layout::PARTIALS).map_err(unavailable)?;
        let partials =
            fs::open_directory_at(root.as_fd(), layout::PARTIALS).map_err(unavailable)?;
        let key = download::key(root.as_fd()).map_err(unavailable)?;
        let host = Arc::new(Self {
            root,
            root_path: uploads.to_path_buf(),
            partials: Partials::new(partials),
            key,
            clock,
            space,
            limits,
            registry: Mutex::default(),
            met: Condvar::new(),
            placement: Mutex::default(),
            background: Mutex::default(),
            wake: Condvar::new(),
            stopping: AtomicBool::new(false),
        });
        host.start(|host| host.run_sweeps())?;
        host.start(|host| host.run_progress())?;
        Ok(host)
    }

    fn start(self: &Arc<Self>, run: fn(&Self)) -> Result<(), CoreError> {
        let host = Arc::clone(self);
        let thread = std::thread::Builder::new()
            .name("spaceterm-transfers".into())
            .spawn(move || run(&host))
            .map_err(|_| CoreError::StartupFailed)?;
        self.background().threads.push(thread);
        Ok(())
    }

    fn registry(&self) -> MutexGuard<'_, Registry> {
        self.registry.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn background(&self) -> MutexGuard<'_, Background> {
        self.background.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn stopping(&self) -> bool {
        self.stopping.load(Ordering::Acquire)
    }

    fn now(&self) -> SystemTime {
        self.clock.now()
    }

    /// The clock's time as a file time.
    fn file_time(&self) -> wire::Mtime {
        let since = self.now().duration_since(UNIX_EPOCH).unwrap_or_default();
        wire::Mtime {
            seconds: i64::try_from(since.as_secs()).unwrap_or(i64::MAX),
            nanos: since.subsec_nanos(),
        }
    }

    pub(crate) fn capabilities(&self) -> wire::Capabilities {
        let tags = |names: &[&str]| names.iter().map(|name| wire::Tag::new(name)).collect();
        wire::Capabilities {
            directions: tags(&[wire::tags::TO_CORE, wire::tags::FROM_CORE]),
            destinations: tags(&[wire::tags::STAGING, wire::tags::PATH]),
            hashes: tags(&[wire::tags::BLAKE3]),
            entries: tags(&[wire::tags::FILE, wire::tags::DIRECTORY, wire::tags::SYMLINK]),
            parallel_streams: self.limits.parallel_streams,
            max_transfers: self.limits.max_transfers,
            max_entries: self.limits.max_entries,
            max_manifest_bytes: self.limits.max_manifest_bytes,
            staged_retention_seconds: STAGED_RETENTION.as_secs(),
            partial_retention_seconds: PARTIAL_RETENTION.as_secs(),
        }
    }

    /// Answers `request` through `reply`, now or later, without blocking the caller on the
    /// filesystem.
    pub(crate) fn request(self: &Arc<Self>, caller: &Caller, request: wire::Request, reply: Reply) {
        if self.stopping() {
            return reply.send(Err(Error::Unavailable));
        }
        match request {
            wire::Request::Capabilities => {
                reply.send(Ok(wire::Reply::Capabilities(self.capabilities())));
            }
            wire::Request::Upload(upload) => upload::open(self, caller, upload, reply),
            wire::Request::Download(download) => download::open(self, caller, download, reply),
            wire::Request::Append {
                transfer,
                entries,
                more,
            } => self.queue(caller, transfer, reply, move |host, transfer, reply| {
                upload::append(host, transfer, entries, more, reply);
            }),
            wire::Request::Resume { transfer } => {
                self.queue(caller, transfer, reply, upload::resume);
            }
            wire::Request::Commit { transfer } => {
                let holder = (caller.client, transfer);
                match self.adopt(caller, transfer) {
                    Some(found) => self.submit(
                        &found,
                        Box::new(move |host, transfer| upload::commit(host, transfer, reply)),
                    ),
                    None => reply.send(self.committed(holder)),
                }
            }
            wire::Request::Pull {
                transfer,
                entry,
                offset,
            } => download::pull(self, caller, transfer, entry, offset, reply),
            wire::Request::Cancel { transfer } => {
                self.cancel((caller.client, transfer));
                reply.send(Ok(wire::Reply::Cancelled));
            }
        }
    }

    /// The remembered outcome of a commit, for a `Commit` that repeats.
    fn committed(&self, holder: Holder) -> Result<wire::Reply, Error> {
        self.registry()
            .committed
            .iter()
            .find(|(committed, _)| *committed == holder)
            .map(|(_, outcome)| wire::Reply::Committed(outcome.clone()))
            .ok_or(Error::NotFound)
    }

    /// Runs `job` on the worker of the caller's transfer `id`.
    fn queue(
        self: &Arc<Self>,
        caller: &Caller,
        id: TransferId,
        reply: Reply,
        job: impl FnOnce(&Arc<Self>, &Arc<Transfer>, Reply) + Send + 'static,
    ) {
        match self.adopt(caller, id) {
            Some(transfer) => self.submit(
                &transfer,
                Box::new(move |host, transfer| job(host, transfer, reply)),
            ),
            None => reply.send(Err(Error::NotFound)),
        }
    }

    /// The caller's open transfer `id`, which from now on belongs to the caller's connection.
    fn adopt(&self, caller: &Caller, id: TransferId) -> Option<Arc<Transfer>> {
        let transfer = Arc::clone(self.registry().transfers.get(&(caller.client, id))?);
        let mut state = transfer.state();
        state.connection = Some(caller.connection);
        state.orphaned = None;
        state.progress.clone_from(&caller.progress);
        state.opener.clone_from(&caller.opener);
        drop(state);
        Some(transfer)
    }

    /// Queues `job` behind the transfer's earlier jobs, on a thread that lives while the
    /// transfer has any.
    fn submit(self: &Arc<Self>, transfer: &Arc<Transfer>, job: Job) {
        let mut jobs = transfer.jobs.lock().unwrap_or_else(|e| e.into_inner());
        jobs.queue.push_back(job);
        if jobs.running {
            return;
        }
        jobs.running = true;
        drop(jobs);
        let (host, worker) = (Arc::clone(self), Arc::clone(transfer));
        let spawned = std::thread::Builder::new()
            .name("spaceterm-transfer".into())
            .spawn(move || {
                loop {
                    let job = {
                        let mut jobs = worker.jobs.lock().unwrap_or_else(|e| e.into_inner());
                        match jobs.queue.pop_front() {
                            Some(job) => job,
                            None => {
                                jobs.running = false;
                                return;
                            }
                        }
                    };
                    job(&host, &worker);
                }
            });
        if spawned.is_err() {
            // Dropping the jobs answers their requests as unavailable.
            let mut jobs = transfer.jobs.lock().unwrap_or_else(|e| e.into_inner());
            jobs.running = false;
            jobs.queue.clear();
        }
    }

    /// Opens a transfer for `caller`, or refuses it as [`Error::Capacity`]. A transfer whose
    /// connection ended makes room first: one past [`ORPHAN_RETENTION`], and at a limit also
    /// one that never received a byte.
    fn admit(&self, caller: &Caller, body: Body) -> Result<Arc<Transfer>, Error> {
        let now = self.now();
        let id = TransferId(random()?);
        let transfer = Arc::new(Transfer {
            holder: (caller.client, id),
            cancelled: AtomicBool::new(false),
            state: Mutex::new(State {
                connection: Some(caller.connection),
                orphaned: None,
                progress: caller.progress.clone(),
                opener: caller.opener.clone(),
                streams: 0,
                received: false,
                manifest_bytes: 0,
                dirty: BTreeSet::new(),
                body,
            }),
            quiet: Condvar::new(),
            jobs: Mutex::default(),
            owed: Mutex::default(),
        });
        let mut evicted = Vec::new();
        let result = {
            let mut registry = self.registry();
            evicted.extend(self.evict(&mut registry, |state| {
                state
                    .orphaned
                    .is_some_and(|since| since + ORPHAN_RETENTION <= now)
            }));
            let own = |registry: &Registry| {
                registry
                    .transfers
                    .keys()
                    .filter(|(client, _)| *client == caller.client)
                    .count()
            };
            let full = |registry: &Registry| {
                own(registry) >= usize::from(self.limits.max_transfers)
                    || registry.transfers.len() >= MAX_OPEN
            };
            if full(&registry) {
                evicted.extend(self.evict(&mut registry, |state| {
                    state.orphaned.is_some() && !state.received
                }));
            }
            if full(&registry) {
                Err(Error::Capacity)
            } else {
                registry
                    .transfers
                    .insert(transfer.holder, Arc::clone(&transfer));
                Ok(transfer)
            }
        };
        for (holder, body) in evicted {
            self.release(holder, body, false);
        }
        result
    }

    /// Closes every transfer that `which` picks and returns what each held.
    fn evict(
        &self,
        registry: &mut Registry,
        which: impl Fn(&State) -> bool,
    ) -> Vec<(Holder, Body)> {
        let picked: Vec<Arc<Transfer>> = registry
            .transfers
            .values()
            .filter(|transfer| which(&transfer.state()))
            .cloned()
            .collect();
        picked
            .iter()
            .map(|transfer| {
                transfer.cancelled.store(true, Ordering::Release);
                (transfer.holder, self.close(registry, transfer))
            })
            .collect()
    }

    /// Takes `transfer` out of the registry with its stream tokens, and returns what it held.
    fn close(&self, registry: &mut Registry, transfer: &Arc<Transfer>) -> Body {
        let mut state = transfer.state();
        let body = std::mem::replace(&mut state.body, Body::Closed);
        registry.manifest_bytes = registry.manifest_bytes.saturating_sub(state.manifest_bytes);
        state.manifest_bytes = 0;
        state.dirty.clear();
        drop(state);
        match &body {
            Body::Upload(upload) => {
                for token in upload.tokens() {
                    registry.tokens.remove(&token);
                }
            }
            Body::Download(download) => {
                for token in download.tokens() {
                    registry.tokens.remove(&token);
                    registry.sinks.remove(&token);
                }
            }
            Body::Closed => {}
        }
        if registry
            .transfers
            .get(&transfer.holder)
            .is_some_and(|open| Arc::ptr_eq(open, transfer))
        {
            registry.transfers.remove(&transfer.holder);
        }
        transfer.owed().clear();
        body
    }

    /// Lets go of what a closed transfer held on disk. `discard` removes its partial files
    /// that no other transfer holds.
    fn release(&self, holder: Holder, body: Body, discard: bool) {
        if let Body::Upload(upload) = body {
            for key in upload.partials() {
                self.partials.release(key, holder, discard);
            }
        }
    }

    /// Closes `transfer` and lets go of what it held.
    fn retire(&self, transfer: &Arc<Transfer>, discard: bool) {
        let body = self.close(&mut self.registry(), transfer);
        self.release(transfer.holder, body, discard);
        transfer.quiet.notify_all();
        self.met.notify_all();
    }

    /// Cancels the transfer `holder`: its data streams and worker stop at their next step, the
    /// space it reserved is free at once, and its partial files are discarded once its worker
    /// is free. Never waits on the filesystem.
    fn cancel(self: &Arc<Self>, holder: Holder) {
        let Some(transfer) = self.registry().transfers.get(&holder).cloned() else {
            return;
        };
        transfer.cancelled.store(true, Ordering::Release);
        transfer.quiet.notify_all();
        self.submit(
            &transfer,
            Box::new(|host, transfer| host.retire(transfer, true)),
        );
    }

    /// The connection `connection` ended: its transfers keep their partial files and wait for
    /// their client to come back.
    pub(crate) fn disconnected(&self, connection: [u8; 32]) {
        let now = self.now();
        let transfers: Vec<Arc<Transfer>> = self.registry().transfers.values().cloned().collect();
        for transfer in transfers {
            let mut state = transfer.state();
            if state.connection == Some(connection) {
                state.connection = None;
                state.orphaned = Some(now);
                state.progress = None;
                state.opener = None;
            }
        }
    }

    /// The transfers whose connections ended, which wait for their clients.
    fn waiting(&self) -> Vec<Holder> {
        let transfers: Vec<Arc<Transfer>> = self.registry().transfers.values().cloned().collect();
        transfers
            .iter()
            .filter(|transfer| transfer.state().orphaned.is_some())
            .map(|transfer| transfer.holder)
            .collect()
    }

    /// Whether a transfer of a live connection is open, which counts as activity of this Core.
    pub(crate) fn active(&self) -> bool {
        let transfers: Vec<Arc<Transfer>> = self.registry().transfers.values().cloned().collect();
        transfers
            .iter()
            .any(|transfer| transfer.state().connection.is_some())
    }

    /// Counts a data stream of `transfer` on `connection`, or refuses it as
    /// [`Error::Capacity`] at the connection's or the host's limit.
    fn stream<'a>(
        &'a self,
        transfer: &Arc<Transfer>,
        connection: [u8; 32],
    ) -> Result<Stream<'a>, Error> {
        let mut registry = self.registry();
        let all: usize = registry.streams.values().sum();
        let own = registry.streams.get(&connection).copied().unwrap_or(0);
        if all >= MAX_STREAMS || own >= usize::from(self.limits.parallel_streams) {
            return Err(Error::Capacity);
        }
        *registry.streams.entry(connection).or_default() += 1;
        transfer.state().streams += 1;
        Ok(Stream {
            host: self,
            transfer: Arc::clone(transfer),
            connection,
        })
    }

    /// The filesystem `directory` lies on.
    fn filesystem(&self, directory: BorrowedFd<'_>) -> Result<u64, Error> {
        self.space
            .space(directory)
            .map(|space| space.filesystem)
            .map_err(|error| fs::classify(&error))
    }

    /// Makes `transfer` owe `bytes` more to the filesystem of `directory`, or refuses with
    /// [`Error::InsufficientSpace`] when that would leave less than the margin free after
    /// what every open transfer still owes it.
    fn reserve(
        &self,
        transfer: &Transfer,
        directory: BorrowedFd<'_>,
        bytes: u64,
    ) -> Result<(), Error> {
        if bytes == 0 {
            return Ok(());
        }
        let space = self
            .space
            .space(directory)
            .map_err(|error| fs::classify(&error))?;
        let registry = self.registry();
        // A cancelled transfer owes nothing from its `Cancelled` reply on, also while its
        // worker has yet to close it.
        let owed: u64 = registry
            .transfers
            .values()
            .filter(|open| !open.cancelled())
            .filter_map(|open| open.owed().get(&space.filesystem).copied())
            .sum();
        let needed = owed
            .saturating_add(bytes)
            .saturating_add(margin(space.total));
        if space.available < needed {
            return Err(Error::InsufficientSpace);
        }
        *transfer.owed().entry(space.filesystem).or_default() += bytes;
        Ok(())
    }

    /// Marks `entry` of `transfer` for the next progress message.
    fn progressed(&self, transfer: &Transfer, entry: u32) {
        transfer.state().dirty.insert(entry);
        let mut background = self.background();
        if !background.progress {
            background.progress = true;
            self.wake.notify_all();
        }
    }

    /// Sends progress at most every [`PROGRESS_INTERVAL`], and waits while nothing changes.
    fn run_progress(&self) {
        loop {
            let mut background = self.background();
            while !background.progress && !self.stopping() {
                background = self
                    .wake
                    .wait(background)
                    .unwrap_or_else(|e| e.into_inner());
            }
            if self.stopping() {
                return;
            }
            background.progress = false;
            drop(background);
            let transfers: Vec<Arc<Transfer>> =
                self.registry().transfers.values().cloned().collect();
            for transfer in transfers {
                loop {
                    let mut state = transfer.state();
                    let Some(sink) = state.progress.clone() else {
                        state.dirty.clear();
                        break;
                    };
                    let entries: Vec<u32> =
                        state.dirty.iter().take(PROGRESS_ENTRIES).copied().collect();
                    let entries: Vec<wire::EntryProgress> = entries
                        .into_iter()
                        .filter_map(|entry| {
                            state.dirty.remove(&entry);
                            match &state.body {
                                Body::Upload(upload) => upload.progress(entry),
                                _ => None,
                            }
                        })
                        .collect();
                    drop(state);
                    if entries.is_empty() {
                        break;
                    }
                    sink.progress(wire::Progress {
                        transfer: transfer.holder.1,
                        entries,
                    });
                }
            }
            // The pause between two rounds. A stop ends it early.
            let background = self.background();
            let _ = self
                .wake
                .wait_timeout_while(background, PROGRESS_INTERVAL, |_| !self.stopping());
        }
    }

    fn run_sweeps(&self) {
        loop {
            self.sweep();
            let background = self.background();
            let _ = self
                .wake
                .wait_timeout_while(background, SWEEP_INTERVAL, |_| !self.stopping());
            if self.stopping() {
                return;
            }
        }
    }

    /// Stops the host: open transfers stop at their next step and keep their partial files,
    /// and later requests are refused.
    pub(crate) fn stop(&self) {
        self.stopping.store(true, Ordering::Release);
        let transfers: Vec<Arc<Transfer>> = self.registry().transfers.values().cloned().collect();
        for transfer in transfers {
            transfer.cancelled.store(true, Ordering::Release);
            transfer.quiet.notify_all();
        }
        self.met.notify_all();
        let threads = {
            let mut background = self.background();
            self.wake.notify_all();
            std::mem::take(&mut background.threads)
        };
        for thread in threads {
            let _ = thread.join();
        }
    }

    /// Serves one data stream a client opened, until it ends. Each item starts with a header
    /// frame that names an upload plan, and exactly the planned bytes follow it. On a
    /// connection of its own, `output` writes back to the client: a header there may also name
    /// a download file, which the stream then carries once its `Pull` arrives.
    pub(crate) fn serve_stream(
        &self,
        caller: &Caller,
        input: &mut dyn io::Read,
        mut output: Option<&mut dyn FnMut() -> Option<Box<dyn DataSink>>>,
    ) {
        while let Ok(Some(header)) = read_item_header(FrameKind::UploadStream, input) {
            let Some((transfer, entry)) = self.registry().tokens.get(&header.stream).cloned()
            else {
                return;
            };
            // Another Client Identity's token names nothing here.
            if transfer.holder.0 != caller.client {
                return;
            }
            let upload = matches!(transfer.state().body, Body::Upload(_));
            let proceed = if upload {
                upload::receive(self, caller, &transfer, entry, header, input)
            } else if let Some(sink) = output.as_mut().and_then(|open| open()) {
                download::offer(self, &transfer, header, sink)
            } else {
                false
            };
            if !proceed {
                return;
            }
        }
    }
}

/// Sixteen random bytes, for a transfer ID or a stream token.
fn random() -> Result<[u8; 16], Error> {
    let bytes = crate::protocol::random().map_err(|_| Error::Unavailable)?;
    let mut id = [0; 16];
    id.copy_from_slice(&bytes[..16]);
    Ok(id)
}
