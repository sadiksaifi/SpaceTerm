//! A scripted in-memory SpaceTerm Core behind the route traits: the network boundary of the
//! transfer engine. It plans from partial files kept by digest, verifies on commit, and injects
//! the faults a test asks for.
use super::super::route::{
    Answer, DataError, DataPaths, DownloadStream, LinkFailure, ProgressSink, ReplySink,
    TransferLink, TransferRoute, UploadStream,
};
use super::super::*;
use crate::CoreError;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

pub(super) fn capabilities() -> Capabilities {
    let tags = |names: &[&str]| names.iter().map(|name| Tag::new(name)).collect();
    Capabilities {
        directions: tags(&[tags::TO_CORE, tags::FROM_CORE]),
        destinations: tags(&[tags::STAGING, tags::PATH]),
        hashes: tags(&[tags::BLAKE3]),
        entries: tags(&[tags::FILE, tags::DIRECTORY, tags::SYMLINK]),
        parallel_streams: 2,
        max_transfers: 16,
        max_entries: 100_000,
        max_manifest_bytes: 8 * 1024 * 1024,
        staged_retention_seconds: 604_800,
        partial_retention_seconds: 86_400,
    }
}

pub(super) fn blake3_hash(bytes: &[u8]) -> Hash {
    Hash::from_blake3(blake3::hash(bytes).as_bytes())
}

/// Faults a test injects. Each `once` fault fires a single time.
#[derive(Default)]
pub(super) struct Faults {
    /// End the link once this many upload bytes arrived in total.
    pub(super) drop_link_after: Option<u64>,
    /// Ending the link also forgets every transfer, upload or download, like a Core restart.
    /// Partials stay.
    pub(super) restart_on_drop: bool,
    /// Commit once, then lose its reply with the link.
    pub(super) lose_commit_reply: bool,
    /// Apply one `Append`, then lose its reply with the link.
    pub(super) lose_append_reply: bool,
    /// Commit once, and hold its reply until [`Core::release_held_reply`].
    pub(super) hold_commit_reply: bool,
    /// Open one upload, and hold its reply until [`Core::release_held_reply`].
    pub(super) hold_upload_reply: bool,
    /// Lose the link once when a `Commit` arrives, before it applies, and refuse to connect
    /// from then on.
    pub(super) lose_commit_unapplied: bool,
    /// Refuse to connect while set.
    pub(super) refuse_connects: bool,
    /// Refuse to connect as revoked once a link ended.
    pub(super) revoke_on_drop: bool,
    /// Hold one `Commit` unapplied until [`Core::release_held_request`], which applies it on
    /// the link it came by.
    pub(super) hold_commit_request: bool,
    /// Lose the link once when a `Cancel` arrives, before it applies.
    pub(super) lose_cancel: bool,
    /// Forget every download once, right after answering a `Download`, like a Core restart
    /// before the first `Pull`.
    pub(super) forget_download_once: bool,
    /// Hold the replies of this many `Pull` requests until [`Core::release_held_pulls`].
    pub(super) hold_pull_replies: usize,
    /// The first upload of these entries arrives corrupted.
    pub(super) corrupt_once: HashSet<u32>,
    /// Every upload of these entries arrives corrupted.
    pub(super) corrupt_always: HashSet<u32>,
    /// Another writer holds every partial until then.
    pub(super) in_progress_until: Option<Instant>,
    /// Upload writes block once this many bytes arrived, until [`Core::release`].
    pub(super) gate_after: Option<u64>,
    /// The first download of these entries serves corrupted bytes.
    pub(super) serve_corrupt_once: HashSet<u32>,
    /// Pulls of these entries fail with `source_changed`.
    pub(super) source_changed: HashSet<u32>,
    /// End the link once this many download bytes were served in total.
    pub(super) drop_download_after: Option<u64>,
    /// Download reads block once this many bytes were served, until [`Core::release`].
    pub(super) download_gate_after: Option<u64>,
}

struct Serving {
    entries: Vec<(SourceEntry, Vec<u8>)>,
}

struct Open {
    destination: Destination,
    entries: Vec<Entry>,
    /// More of the manifest may follow in `Append` requests.
    more: bool,
    stopped: HashMap<u32, Error>,
    committed: Option<Committed>,
}

#[derive(Default)]
pub(super) struct State {
    pub(super) capabilities: Option<Capabilities>,
    epoch: u64,
    next_id: u8,
    transfers: HashMap<TransferId, Open>,
    downloads: HashMap<TransferId, Serving>,
    tokens: HashMap<StreamToken, (TransferId, u32)>,
    /// Partial files by digest and size; they survive a restart.
    pub(super) partials: HashMap<Hash, Vec<u8>>,
    /// Placed files by their full path.
    pub(super) placed: HashMap<Vec<u8>, Vec<u8>>,
    pub(super) requests: Vec<Request>,
    /// Upload bytes received per entry index.
    pub(super) received: HashMap<u32, u64>,
    received_total: u64,
    pub(super) served_total: u64,
    pub(super) faults: Faults,
    gate_reached: bool,
    gate_open: bool,
    /// Download trees by requested path.
    pub(super) trees: HashMap<Vec<u8>, Vec<(Option<&'static str>, FakeKind)>>,
    followers: HashMap<TransferId, Arc<ProgressSink>>,
    /// A reply that waits, and its answer.
    pub(super) held_reply: Option<(ReplySink, Answer)>,
    /// `Pull` replies that wait, and their answers.
    pub(super) held_pulls: Vec<(ReplySink, Answer)>,
    /// Connections refused while [`Faults::refuse_connects`] was set.
    pub(super) refused_connects: usize,
    /// A request that waits unapplied, its reply, and the epoch of its link.
    pub(super) held_request: Option<(Request, ReplySink, u64)>,
    /// `Cancel` requests lost with their link by [`Faults::lose_cancel`].
    pub(super) lost_cancels: usize,
}

/// A download entry the fake serves.
#[derive(Clone)]
pub(super) enum FakeKind {
    File(Vec<u8>),
    Directory,
    Symlink(&'static [u8]),
}

#[derive(Default)]
pub(super) struct Core {
    state: Mutex<State>,
    changed: Condvar,
}

impl Core {
    pub(super) fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub(super) fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(super) fn route(self: &Arc<Self>) -> Arc<dyn TransferRoute> {
        Arc::new(Route(Arc::clone(self)))
    }

    /// Waits until an upload write blocks at the gate.
    pub(super) fn wait_for_gate(&self) {
        let mut state = self.state();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !state.gate_reached {
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(!remaining.is_zero(), "no write reached the gate");
            state = self.changed.wait_timeout(state, remaining).unwrap().0;
        }
    }

    pub(super) fn release(&self) {
        let mut state = self.state();
        state.gate_open = true;
        state.epoch += 1;
        self.changed.notify_all();
    }

    /// Sends the reply that waits.
    pub(super) fn release_held_reply(&self) {
        let held = self.state().held_reply.take();
        if let Some((reply, answer)) = held {
            reply(answer);
        }
    }

    /// Applies the request that waits, on the link it came by, and sends its reply.
    pub(super) fn release_held_request(&self) {
        let held = self.state().held_request.take();
        if let Some((request, reply, epoch)) = held {
            reply(self.answer(epoch, request));
        }
    }

    /// Sends the `Pull` replies that wait, in the order their requests came.
    pub(super) fn release_held_pulls(&self) {
        let held = std::mem::take(&mut self.state().held_pulls);
        for (reply, answer) in held {
            reply(answer);
        }
    }

    /// Waits until `done` holds of the state.
    pub(super) fn wait_until(&self, what: &str, done: impl Fn(&State) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done(&self.state()) {
            assert!(Instant::now() < deadline, "never happened: {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    pub(super) fn requests(&self, matches: impl Fn(&Request) -> bool) -> usize {
        self.state().requests.iter().filter(|r| matches(r)).count()
    }

    fn token(state: &mut State, transfer: TransferId, entry: u32) -> StreamToken {
        state.next_id = state.next_id.wrapping_add(1);
        let mut token = [state.next_id; 16];
        token[0] = entry as u8;
        token[1] = (entry >> 8) as u8;
        let token = StreamToken(token);
        state.tokens.insert(token, (transfer, entry));
        token
    }

    fn plans(
        state: &mut State,
        transfer: TransferId,
        range: std::ops::Range<usize>,
    ) -> Vec<EntryPlan> {
        let open = &state.transfers[&transfer];
        let mut files = Vec::new();
        for index in range {
            if let EntryKind::File { size, hash, .. } = &open.entries[index].kind
                && *size > 0
            {
                files.push((index as u32, *size, hash.clone()));
            }
        }
        let mut plans = Vec::new();
        for (entry, size, hash) in files {
            let held = state
                .partials
                .get(&hash)
                .map_or(0, |bytes| bytes.len() as u64);
            let stopped = state
                .transfers
                .get_mut(&transfer)
                .unwrap()
                .stopped
                .remove(&entry);
            let plan = if held == size {
                Plan::Have
            } else {
                Plan::Need {
                    offset: held,
                    stream: Self::token(state, transfer, entry),
                }
            };
            plans.push(EntryPlan {
                entry,
                plan,
                stopped,
            });
        }
        plans
    }

    fn answer(&self, epoch: u64, request: Request) -> Answer {
        let mut state = self.state();
        if epoch != state.epoch {
            return Err(LinkFailure::Lost);
        }
        if matches!(request, Request::Cancel { .. })
            && std::mem::take(&mut state.faults.lose_cancel)
        {
            state.epoch += 1;
            state.lost_cancels += 1;
            return Err(LinkFailure::Lost);
        }
        state.requests.push(request.clone());
        Ok(match request {
            Request::Capabilities => Ok(Reply::Capabilities(
                state.capabilities.clone().unwrap_or_else(capabilities),
            )),
            Request::Upload(upload) => {
                state.next_id = state.next_id.wrapping_add(1);
                let transfer = TransferId([state.next_id; 16]);
                let count = upload.entries.len();
                state.transfers.insert(
                    transfer,
                    Open {
                        destination: upload.destination,
                        entries: upload.entries,
                        more: upload.more,
                        stopped: HashMap::new(),
                        committed: None,
                    },
                );
                let plans = Self::plans(&mut state, transfer, 0..count);
                Ok(Reply::Planned { transfer, plans })
            }
            Request::Append {
                transfer,
                entries,
                more,
            } => match state.transfers.get_mut(&transfer) {
                // Like SpaceTerm Core, a closed manifest or a repeated path is no manifest.
                Some(open)
                    if !open.more
                        || entries
                            .iter()
                            .any(|entry| open.entries.iter().any(|had| had.path == entry.path)) =>
                {
                    Err(Error::InvalidEntry)
                }
                Some(open) => {
                    let start = open.entries.len();
                    open.entries.extend(entries);
                    open.more = more;
                    let end = open.entries.len();
                    let plans = Self::plans(&mut state, transfer, start..end);
                    if std::mem::take(&mut state.faults.lose_append_reply) {
                        state.epoch += 1;
                        return Err(LinkFailure::Lost);
                    }
                    Ok(Reply::Planned { transfer, plans })
                }
                None => Err(Error::NotFound),
            },
            Request::Resume { transfer } => match state.transfers.get(&transfer) {
                Some(open) => {
                    let count = open.entries.len();
                    state.tokens.retain(|_, (owner, _)| *owner != transfer);
                    let plans = Self::plans(&mut state, transfer, 0..count);
                    Ok(Reply::Planned { transfer, plans })
                }
                None => Err(Error::NotFound),
            },
            Request::Commit { transfer } => {
                if std::mem::take(&mut state.faults.lose_commit_unapplied) {
                    state.faults.refuse_connects = true;
                    state.epoch += 1;
                    return Err(LinkFailure::Lost);
                }
                let committed = match Self::commit(&mut state, transfer) {
                    Ok(committed) => committed,
                    Err(error) => return Ok(Err(error)),
                };
                if std::mem::take(&mut state.faults.lose_commit_reply) {
                    state.epoch += 1;
                    return Err(LinkFailure::Lost);
                }
                Ok(Reply::Committed(committed))
            }
            Request::Cancel { transfer } => {
                if let Some(open) = state.transfers.remove(&transfer) {
                    for entry in open.entries {
                        if let EntryKind::File { hash, .. } = entry.kind {
                            state.partials.remove(&hash);
                        }
                    }
                }
                state.downloads.remove(&transfer);
                Ok(Reply::Cancelled)
            }
            Request::Download(download) => {
                let manifest = Self::download(&mut state, download);
                if std::mem::take(&mut state.faults.forget_download_once) {
                    state.downloads.clear();
                    state.tokens.clear();
                }
                manifest
            }
            Request::Pull {
                transfer,
                entry,
                offset: _,
            } => match state.downloads.get(&transfer) {
                Some(serving) => match serving.entries.get(entry as usize) {
                    Some(_) if state.faults.source_changed.contains(&entry) => {
                        Err(Error::SourceChanged)
                    }
                    Some((_, bytes)) => Ok(Reply::Pulled {
                        hash: blake3_hash(bytes),
                    }),
                    None => Err(Error::NotFound),
                },
                None => Err(Error::NotFound),
            },
        })
    }

    fn commit(state: &mut State, transfer: TransferId) -> Result<Committed, Error> {
        let open = state.transfers.get(&transfer).ok_or(Error::NotFound)?;
        if let Some(committed) = &open.committed {
            return Ok(committed.clone());
        }
        let mut statuses = vec![EntryStatus::NotPlaced; open.entries.len()];
        let mut failed = false;
        for (index, entry) in open.entries.iter().enumerate() {
            if let EntryKind::File { size, hash, .. } = &entry.kind {
                let bytes = if *size == 0 {
                    Vec::new()
                } else {
                    state.partials.get(hash).cloned().unwrap_or_default()
                };
                if blake3_hash(&bytes) != *hash {
                    statuses[index] = EntryStatus::Failed(Error::IntegrityFailed);
                    failed = true;
                }
            }
        }
        let open = state.transfers.get(&transfer).unwrap();
        if failed {
            for (index, entry) in open.entries.iter().enumerate() {
                if statuses[index] != EntryStatus::NotPlaced
                    && let EntryKind::File { hash, .. } = &entry.kind
                {
                    state.partials.remove(hash);
                }
            }
            return Ok(Committed {
                roots: Vec::new(),
                statuses,
            });
        }
        let parent = match &open.destination {
            Destination::Staging { .. } => b"/staging".to_vec(),
            Destination::Path { path, .. } => path.0.clone(),
            Destination::Unknown(_) => return Err(Error::Unsupported),
        };
        let mut roots = Vec::new();
        let mut placed = Vec::new();
        for (index, entry) in open.entries.iter().enumerate() {
            let mut path = parent.clone();
            path.push(b'/');
            path.extend_from_slice(&entry.path.0);
            if !entry.path.0.contains(&b'/') {
                roots.push(Root {
                    entry: index as u32,
                    path: MachinePath(path.clone()),
                });
            }
            if let EntryKind::File { size, hash, .. } = &entry.kind {
                let bytes = if *size == 0 {
                    Vec::new()
                } else {
                    state.partials.get(hash).cloned().unwrap_or_default()
                };
                placed.push((path, bytes, hash.clone()));
            }
            statuses[index] = EntryStatus::Placed;
        }
        for (path, bytes, hash) in placed {
            state.partials.remove(&hash);
            state.placed.insert(path, bytes);
        }
        let committed = Committed { roots, statuses };
        state.transfers.get_mut(&transfer).unwrap().committed = Some(committed.clone());
        Ok(committed)
    }

    fn download(state: &mut State, download: Download) -> Result<Reply, Error> {
        state.next_id = state.next_id.wrapping_add(1);
        let transfer = TransferId([state.next_id; 16]);
        let mut entries = Vec::new();
        for (root, path) in download.paths.iter().enumerate() {
            let tree = state.trees.get(&path.0).cloned().ok_or(Error::NotFound)?;
            for (below, kind) in tree {
                let index = entries.len() as u32;
                let path = below.map(|below| EntryPath(below.as_bytes().to_vec()));
                let mtime = Mtime {
                    seconds: 1_700_000_000,
                    nanos: 0,
                };
                let (kind, bytes) = match kind {
                    FakeKind::File(bytes) => (
                        SourceKind::File {
                            size: bytes.len() as u64,
                            mode: 0o640,
                            mtime,
                            source: SourceToken([index as u8; 16]),
                            stream: Self::token(state, transfer, index),
                        },
                        bytes,
                    ),
                    FakeKind::Directory => {
                        (SourceKind::Directory { mode: 0o750, mtime }, Vec::new())
                    }
                    FakeKind::Symlink(target) => (
                        SourceKind::Symlink {
                            target: LinkTarget(target.to_vec()),
                        },
                        Vec::new(),
                    ),
                };
                entries.push((
                    SourceEntry {
                        root: root as u32,
                        path,
                        kind,
                    },
                    bytes,
                ));
            }
        }
        let manifest = entries.iter().map(|(entry, _)| entry.clone()).collect();
        state.downloads.insert(transfer, Serving { entries });
        Ok(Reply::Manifest {
            transfer,
            entries: manifest,
        })
    }

    fn push_progress(&self, state: &State, transfer: TransferId, entry: u32, confirmed: u64) {
        if let Some(sink) = state.followers.get(&transfer) {
            sink(Progress {
                transfer,
                entries: vec![EntryProgress {
                    entry,
                    confirmed,
                    phase: Phase::Receiving,
                }],
            });
        }
    }
}

struct Route(Arc<Core>);

impl TransferRoute for Route {
    fn connect(&self, _deadline: Instant) -> Result<Arc<dyn TransferLink>, CoreError> {
        let mut state = self.0.state();
        if state.faults.refuse_connects {
            state.refused_connects += 1;
            return Err(CoreError::ServiceUnavailable);
        }
        if state.faults.revoke_on_drop && state.epoch > 0 {
            state.refused_connects += 1;
            return Err(CoreError::Direct(crate::direct::DirectError::Revoked));
        }
        let epoch = state.epoch;
        drop(state);
        Ok(Arc::new(Link {
            core: Arc::clone(&self.0),
            epoch,
        }))
    }
}

struct Link {
    core: Arc<Core>,
    epoch: u64,
}

impl TransferLink for Link {
    fn request(&self, request: Request, reply: ReplySink) {
        let commit = matches!(request, Request::Commit { .. });
        let upload = matches!(request, Request::Upload(_));
        let pull = matches!(request, Request::Pull { .. });
        {
            let mut state = self.core.state();
            if commit && std::mem::take(&mut state.faults.hold_commit_request) {
                state.held_request = Some((request, reply, self.epoch));
                return;
            }
        }
        let answer = self.core.answer(self.epoch, request);
        let mut state = self.core.state();
        if (commit && std::mem::take(&mut state.faults.hold_commit_reply))
            || (upload && std::mem::take(&mut state.faults.hold_upload_reply))
        {
            state.held_reply = Some((reply, answer));
            return;
        }
        if pull && state.faults.hold_pull_replies > 0 {
            state.faults.hold_pull_replies -= 1;
            state.held_pulls.push((reply, answer));
            return;
        }
        drop(state);
        reply(answer);
    }

    fn follow(&self, transfer: TransferId, progress: ProgressSink) {
        self.core
            .state()
            .followers
            .insert(transfer, Arc::new(progress));
    }

    fn unfollow(&self, transfer: TransferId) {
        self.core.state().followers.remove(&transfer);
    }

    fn data(&self) -> Arc<dyn DataPaths> {
        Arc::new(Data {
            core: Arc::clone(&self.core),
            epoch: self.epoch,
        })
    }
}

struct Data {
    core: Arc<Core>,
    epoch: u64,
}

impl DataPaths for Data {
    fn open_upload(&self) -> Result<Box<dyn UploadStream>, DataError> {
        Ok(Box::new(Upload {
            core: Arc::clone(&self.core),
            epoch: self.epoch,
            current: None,
        }))
    }

    fn receive(
        &self,
        header: StreamHeader,
        _deadline: Instant,
    ) -> Result<Box<dyn DownloadStream>, DataError> {
        let mut state = self.core.state();
        if state.epoch != self.epoch {
            return Err(DataError::Lost);
        }
        // Like SpaceTerm Core, a stream for a token it does not know waits for a `Pull` that
        // never serves it, and then ends without a byte.
        let Some(&(transfer, entry)) = state.tokens.get(&header.stream) else {
            return Ok(Box::new(Served {
                core: Arc::clone(&self.core),
                epoch: self.epoch,
                rest: Vec::new(),
                position: 0,
            }));
        };
        let mut bytes = state.downloads[&transfer].entries[entry as usize].1.clone();
        if state.faults.serve_corrupt_once.remove(&entry) && !bytes.is_empty() {
            let last = bytes.len() - 1;
            bytes[last] ^= 0xff;
        }
        let rest = bytes.split_off(header.offset as usize);
        Ok(Box::new(Served {
            core: Arc::clone(&self.core),
            epoch: self.epoch,
            rest,
            position: 0,
        }))
    }
}

struct Upload {
    core: Arc<Core>,
    epoch: u64,
    /// The item being written: its transfer, entry and partial's hash.
    current: Option<(TransferId, u32, Hash)>,
}

impl UploadStream for Upload {
    fn begin(&mut self, header: StreamHeader) -> Result<(), DataError> {
        let mut state = self.core.state();
        if state.epoch != self.epoch {
            return Err(DataError::Lost);
        }
        let &(transfer, entry) = state.tokens.get(&header.stream).ok_or(DataError::Lost)?;
        if state
            .faults
            .in_progress_until
            .is_some_and(|until| Instant::now() < until)
        {
            if let Some(open) = state.transfers.get_mut(&transfer) {
                open.stopped.insert(entry, Error::UploadInProgress);
            }
            return Err(DataError::Lost);
        }
        let EntryKind::File { hash, .. } = &state.transfers[&transfer].entries[entry as usize].kind
        else {
            return Err(DataError::Lost);
        };
        let hash = hash.clone();
        let held = state
            .partials
            .get(&hash)
            .map_or(0, |bytes| bytes.len() as u64);
        assert_eq!(held, header.offset, "a stream starts at the planned offset");
        self.current = Some((transfer, entry, hash));
        Ok(())
    }

    fn write(&mut self, bytes: &[u8]) -> Result<(), DataError> {
        let mut state = self.core.state();
        if let Some(after) = state.faults.gate_after
            && state.received_total >= after
        {
            state.gate_reached = true;
            self.core.changed.notify_all();
            while !state.gate_open {
                state = self.core.changed.wait(state).unwrap();
            }
        }
        if state.epoch != self.epoch {
            return Err(DataError::Lost);
        }
        let (transfer, entry, hash) = self.current.clone().expect("begin came first");
        let mut bytes = bytes.to_vec();
        let partial = state.partials.entry(hash.clone()).or_default();
        let first = partial.is_empty();
        if first
            && (state.faults.corrupt_once.remove(&entry)
                || state.faults.corrupt_always.contains(&entry))
        {
            bytes[0] ^= 0xff;
        }
        let partial = state.partials.entry(hash).or_default();
        partial.extend_from_slice(&bytes);
        let confirmed = partial.len() as u64;
        *state.received.entry(entry).or_default() += bytes.len() as u64;
        state.received_total += bytes.len() as u64;
        self.core.push_progress(&state, transfer, entry, confirmed);
        if state
            .faults
            .drop_link_after
            .is_some_and(|after| state.received_total >= after)
        {
            state.faults.drop_link_after = None;
            state.epoch += 1;
            if state.faults.restart_on_drop {
                state.transfers.clear();
                state.tokens.clear();
            }
            return Err(DataError::Lost);
        }
        Ok(())
    }

    fn finish(self: Box<Self>) -> Result<(), DataError> {
        if self.core.state().epoch == self.epoch {
            Ok(())
        } else {
            Err(DataError::Lost)
        }
    }
}

struct Served {
    core: Arc<Core>,
    epoch: u64,
    rest: Vec<u8>,
    position: usize,
}

impl DownloadStream for Served {
    fn read(&mut self, into: &mut [u8]) -> Result<usize, DataError> {
        let mut state = self.core.state();
        if let Some(after) = state.faults.download_gate_after
            && state.served_total >= after
        {
            state.gate_reached = true;
            self.core.changed.notify_all();
            while !state.gate_open {
                state = self.core.changed.wait(state).unwrap();
            }
        }
        if state.epoch != self.epoch {
            return Err(DataError::Lost);
        }
        let count = into
            .len()
            .min(self.rest.len() - self.position)
            .min(64 * 1024);
        into[..count].copy_from_slice(&self.rest[self.position..self.position + count]);
        self.position += count;
        state.served_total += count as u64;
        if state
            .faults
            .drop_download_after
            .is_some_and(|after| state.served_total >= after)
        {
            state.faults.drop_download_after = None;
            state.epoch += 1;
            if state.faults.restart_on_drop {
                state.downloads.clear();
                state.tokens.clear();
            }
        }
        Ok(count)
    }

    fn done(self: Box<Self>) {}
}
