//! Running one upload: hash, open with `Upload` and `Append`, send the planned bytes on at most
//! `parallel_streams` data streams, then `Commit`.
//!
//! Replies are authoritative and progress only feeds the display. A lost link reconnects within
//! [`super::ResumePolicy::reconnect_for`] and `Resume`s; `NotFound`, as after SpaceTerm Core
//! restarted, opens the upload again, and its partial files still resume by digest. A file whose
//! hash fails verification is sent again once.
use super::engine::{
    Backoff, CHUNK, Control, Halt, Msg, Run, WorkerEvent, core_error, retry_busy, summary,
};
use super::route::DataPaths;
use super::source::{LocalKind, SourceItem, UploadSource};
use super::{
    Capabilities, Committed, Destination, Entry, EntryKind, EntryPlan, EntryStatus, Error, Hash,
    ItemKind, MachinePath, Plan, Reply, Request, StreamHeader, TransferError, TransferEvent,
    TransferId, TransferPhase, TransferSummary, tags,
};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Room in one request for everything but its manifest entries.
const REQUEST_OVERHEAD: usize = 64 * 1024;
/// How often an upload opens again after SpaceTerm Core forgot it.
const MAX_REOPENS: u32 = 3;
/// How often a file is sent again after its hash failed verification.
const INTEGRITY_RESTARTS: u8 = 1;
/// How long a worker retries a data stream the route reports busy.
const STREAM_BUSY_FOR: Duration = Duration::from_secs(10);

type Source = Arc<Mutex<Box<dyn UploadSource>>>;

pub(super) fn run(
    run: &mut Run<MachinePath>,
    source: Box<dyn UploadSource>,
    destination: Destination,
) -> Result<TransferSummary, Halt> {
    let source: Source = Arc::new(Mutex::new(source));
    let control = Arc::clone(&run.control);
    let mut items = lock(&source)
        .entries(&|| control.stopped().is_some())
        .map_err(TransferError::Source)?;
    run.board.start(items.iter().map(|item| match &item.kind {
        LocalKind::File { size, .. } => (item.item, ItemKind::File, *size),
        LocalKind::Directory { .. } => (item.item, ItemKind::Directory, 0),
        LocalKind::Symlink { .. } => (item.item, ItemKind::Symlink, 0),
    }));
    run.report(true);
    let capabilities = match run.call(Request::Capabilities)? {
        Ok(Reply::Capabilities(capabilities)) => capabilities,
        Ok(_) => return Err(TransferError::Core(Error::Unavailable).into()),
        Err(error) => return Err(core_error(error).into()),
    };
    supports(&capabilities, &destination, &items)?;
    if items.len() > capabilities.max_entries as usize {
        return Err(TransferError::Core(Error::Capacity).into());
    }
    hash(run, &source, &mut items)?;
    let entries = items.iter().map(entry).collect::<Vec<_>>();
    let chunks = chunks(&entries, &capabilities)?;
    let mut upload = Upload {
        source,
        destination,
        entries,
        chunks,
        parallel: usize::from(capabilities.parallel_streams.max(1)),
        restarts: vec![0; items.len()],
        generation: 0,
        stop: Arc::new(AtomicBool::new(false)),
    };
    upload.run(run)
}

fn lock(source: &Source) -> std::sync::MutexGuard<'_, Box<dyn UploadSource>> {
    source.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether SpaceTerm Core takes this upload's direction, destination, hash and entry kinds.
fn supports(
    capabilities: &Capabilities,
    destination: &Destination,
    items: &[SourceItem],
) -> Result<(), TransferError> {
    let has = |tags: &[super::Tag], tag: &str| tags.iter().any(|known| known.0 == tag);
    let destination = match destination {
        Destination::Staging { .. } => tags::STAGING,
        Destination::Path { .. } => tags::PATH,
        Destination::Unknown(_) => return Err(TransferError::Unsupported),
    };
    let kinds = items.iter().all(|item| {
        has(
            &capabilities.entries,
            match item.kind {
                LocalKind::File { .. } => tags::FILE,
                LocalKind::Directory { .. } => tags::DIRECTORY,
                LocalKind::Symlink { .. } => tags::SYMLINK,
            },
        )
    });
    if has(&capabilities.directions, tags::TO_CORE)
        && has(&capabilities.destinations, destination)
        && has(&capabilities.hashes, tags::BLAKE3)
        && kinds
    {
        Ok(())
    } else {
        Err(TransferError::Unsupported)
    }
}

/// Reads every file whose hash the source did not supply, reporting [`TransferPhase::Preparing`].
fn hash(run: &mut Run<MachinePath>, source: &Source, items: &mut [SourceItem]) -> Result<(), Halt> {
    let mut buffer = vec![0; CHUNK];
    for (index, item) in items.iter_mut().enumerate() {
        let LocalKind::File { size, hash, .. } = &mut item.kind else {
            continue;
        };
        if hash.is_some() {
            continue;
        }
        let entry = index as u32;
        let mut file = lock(source).open(entry).map_err(TransferError::Source)?;
        file.check().map_err(TransferError::Source)?;
        let mut hasher = blake3::Hasher::new();
        let mut position = 0;
        while position < *size {
            if let Some(stop) = run.control.stopped() {
                return Err(Halt::Stopped(stop));
            }
            let wanted = CHUNK.min((*size - position) as usize);
            let read = file
                .read_at(position, &mut buffer[..wanted])
                .map_err(TransferError::Source)?;
            if read == 0 {
                return Err(TransferError::Source(Error::SourceChanged).into());
            }
            hasher.update(&buffer[..read]);
            position += read as u64;
            run.board.hashed(entry, read as u64);
            run.report(false);
        }
        file.check().map_err(TransferError::Source)?;
        *hash = Some(Hash::from_blake3(hasher.finalize().as_bytes()));
    }
    Ok(())
}

fn entry(item: &SourceItem) -> Entry {
    Entry {
        path: item.path.clone(),
        kind: match &item.kind {
            LocalKind::File {
                size,
                mode,
                mtime,
                hash,
            } => EntryKind::File {
                size: *size,
                hash: hash.clone().expect("every file was hashed"),
                mode: *mode,
                mtime: *mtime,
            },
            LocalKind::Directory { mode, mtime } => EntryKind::Directory {
                mode: *mode,
                mtime: *mtime,
            },
            LocalKind::Symlink { target } => EntryKind::Symlink {
                target: target.clone(),
            },
        },
    }
}

/// Splits the manifest into requests: each fits one request, and all of them fit SpaceTerm
/// Core's manifest limit.
fn chunks(entries: &[Entry], capabilities: &Capabilities) -> Result<Vec<usize>, TransferError> {
    let limit = crate::protocol::limits::MAX_REQUEST_BYTES - REQUEST_OVERHEAD;
    let mut ends = Vec::new();
    let mut total = 0u64;
    let mut chunk = 0;
    for (index, entry) in entries.iter().enumerate() {
        let bytes = postcard::to_allocvec(entry)
            .map_err(|_| TransferError::Core(Error::InvalidEntry))?
            .len();
        total += bytes as u64;
        if total > capabilities.max_manifest_bytes || bytes > limit {
            return Err(TransferError::Core(Error::Capacity));
        }
        if chunk + bytes > limit {
            ends.push(index);
            chunk = 0;
        }
        chunk += bytes;
    }
    ends.push(entries.len());
    Ok(ends)
}

struct Upload {
    source: Source,
    destination: Destination,
    entries: Vec<Entry>,
    /// The end of each request's entries.
    chunks: Vec<usize>,
    parallel: usize,
    restarts: Vec<u8>,
    /// Bumped whenever streams are abandoned, so their late reports are ignored.
    generation: u64,
    stop: Arc<AtomicBool>,
}

/// One file to send on a data stream.
struct Job {
    entry: u32,
    header: StreamHeader,
    size: u64,
}

/// How a round of data streams ended.
enum Sent {
    All,
    Lost,
}

impl Upload {
    fn run(&mut self, run: &mut Run<MachinePath>) -> Result<TransferSummary, Halt> {
        let mut reopens = 0;
        'open: loop {
            let Some(mut plans) = self.open(run)? else {
                reopens += 1;
                if reopens > MAX_REOPENS {
                    return Err(TransferError::Core(Error::NotFound).into());
                }
                continue 'open;
            };
            let mut busy = Backoff::new(run.policy.in_progress_for);
            loop {
                let (jobs, waiting) = self.apply(run, &plans)?;
                let sent = self.send(run, jobs)?;
                if matches!(sent, Sent::All) && !waiting {
                    busy = Backoff::new(run.policy.in_progress_for);
                    match self.commit(run)? {
                        Some(Ok(summary)) => return Ok(summary),
                        Some(Err(restart)) => {
                            for entry in restart {
                                self.restarts[entry as usize] += 1;
                                run.board.confirmed(entry, 0, true);
                            }
                        }
                        None => continue 'open,
                    }
                } else if waiting {
                    let pause = busy
                        .next()
                        .ok_or(TransferError::Core(Error::UploadInProgress))?;
                    run.pause(pause)?;
                }
                match self.resume(run)? {
                    Some(fresh) => plans = fresh,
                    None => continue 'open,
                }
            }
        }
    }

    /// Opens the upload with its whole manifest. `None` when SpaceTerm Core forgot the
    /// transfer between requests.
    fn open(&mut self, run: &mut Run<MachinePath>) -> Result<Option<Vec<EntryPlan>>, Halt> {
        run.phase(TransferPhase::Preparing);
        let mut plans = Vec::new();
        let mut start = 0;
        let mut transfer = None;
        for (index, &end) in self.chunks.iter().enumerate() {
            let entries = self.entries[start..end].to_vec();
            let more = index + 1 < self.chunks.len();
            let request = match transfer {
                None => Request::Upload(super::Upload {
                    destination: self.destination.clone(),
                    entries,
                    more,
                }),
                Some(transfer) => Request::Append {
                    transfer,
                    entries,
                    more,
                },
            };
            match run.call(request)? {
                Ok(Reply::Planned {
                    transfer: opened,
                    plans: chunk,
                }) => {
                    if transfer.is_none() {
                        run.opened(opened);
                        transfer = Some(opened);
                    }
                    plans.extend(chunk);
                }
                Ok(_) => return Err(TransferError::Core(Error::Unavailable).into()),
                Err(Error::NotFound) if transfer.is_some() => return Ok(None),
                Err(error) => return Err(core_error(error).into()),
            }
            start = end;
        }
        Ok(Some(plans))
    }

    fn transfer(run: &Run<MachinePath>) -> TransferId {
        run.transfer.expect("the upload is open")
    }

    /// Fresh plans for every file. `None` when SpaceTerm Core forgot the transfer.
    fn resume(&mut self, run: &mut Run<MachinePath>) -> Result<Option<Vec<EntryPlan>>, Halt> {
        let transfer = Self::transfer(run);
        match run.call(Request::Resume { transfer })? {
            Ok(Reply::Planned { plans, .. }) => Ok(Some(plans)),
            Ok(_) => Err(TransferError::Core(Error::Unavailable).into()),
            Err(Error::NotFound) => Ok(None),
            Err(error) => Err(core_error(error).into()),
        }
    }

    /// The files to send for `plans`, and whether some wait for another writer to let go.
    fn apply(
        &self,
        run: &mut Run<MachinePath>,
        plans: &[EntryPlan],
    ) -> Result<(Vec<Job>, bool), Halt> {
        let mut jobs = Vec::new();
        let mut waiting = false;
        for plan in plans {
            let entry = plan.entry;
            let Some(Entry {
                kind: EntryKind::File { size, .. },
                ..
            }) = self.entries.get(entry as usize)
            else {
                return Err(TransferError::Core(Error::InvalidEntry).into());
            };
            match plan.stopped {
                Some(Error::UploadInProgress) => {
                    waiting = true;
                    continue;
                }
                // Verification failures come back from Commit, which restarts the file.
                None | Some(Error::IntegrityFailed) => {}
                Some(error) => return Err(core_error(error).into()),
            }
            match plan.plan {
                Plan::Have => run.board.confirmed(entry, *size, true),
                Plan::Need { offset, stream } => {
                    run.board.confirmed(entry, offset, true);
                    if offset < *size {
                        jobs.push(Job {
                            entry,
                            header: StreamHeader { stream, offset },
                            size: *size,
                        });
                    }
                }
            }
        }
        run.report(true);
        Ok((jobs, waiting))
    }

    /// Sends `jobs` on at most `parallel` data streams.
    fn send(&mut self, run: &mut Run<MachinePath>, jobs: Vec<Job>) -> Result<Sent, Halt> {
        if jobs.is_empty() {
            return Ok(Sent::All);
        }
        run.phase(TransferPhase::Receiving);
        self.stop.store(true, Ordering::Release);
        self.stop = Arc::new(AtomicBool::new(false));
        self.generation += 1;
        let generation = self.generation;
        let workers = self.parallel.min(jobs.len());
        let queue = Arc::new(Mutex::new(VecDeque::from(jobs)));
        let data = run.link()?.data();
        for _ in 0..workers {
            let worker = Worker {
                generation,
                data: Arc::clone(&data),
                queue: Arc::clone(&queue),
                source: Arc::clone(&self.source),
                inbox: run.sender(),
                stop: Arc::clone(&self.stop),
                control: Arc::clone(&run.control),
            };
            let spawned = std::thread::Builder::new()
                .name("spaceterm-upload".into())
                .spawn(move || worker.run());
            if spawned.is_err() {
                self.stop.store(true, Ordering::Release);
                return Err(TransferError::Core(Error::Capacity).into());
            }
        }
        let mut running = workers;
        while running > 0 {
            let Some(Msg::Worker {
                generation: from,
                event,
            }) = run.next(None)?
            else {
                continue;
            };
            if from != generation {
                continue;
            }
            match event {
                WorkerEvent::Moved { entry, position } => {
                    run.board.sent(entry, position);
                    run.report(false);
                }
                WorkerEvent::Done => running -= 1,
                WorkerEvent::Lost => {
                    self.stop.store(true, Ordering::Release);
                    run.lost()?;
                    return Ok(Sent::Lost);
                }
                WorkerEvent::Local(error) => {
                    self.stop.store(true, Ordering::Release);
                    return Err(TransferError::Source(error).into());
                }
                WorkerEvent::Pulled(_) => {}
            }
        }
        Ok(Sent::All)
    }

    /// Commits, repeating the request across a lost reply. `None` when SpaceTerm Core forgot
    /// the transfer; `Some(Err(entries))` when those entries failed verification and get their
    /// one restart.
    fn commit(
        &mut self,
        run: &mut Run<MachinePath>,
    ) -> Result<Option<Result<TransferSummary, Vec<u32>>>, Halt> {
        run.phase(TransferPhase::Verifying);
        let transfer = Self::transfer(run);
        let Committed { roots, statuses } = match run.call(Request::Commit { transfer })? {
            Ok(Reply::Committed(committed)) => committed,
            Ok(_) => return Err(TransferError::Core(Error::Unavailable).into()),
            Err(Error::NotFound) => return Ok(None),
            Err(error) => return Err(core_error(error).into()),
        };
        let restart = statuses
            .iter()
            .enumerate()
            .filter(|(entry, status)| {
                **status == EntryStatus::Failed(Error::IntegrityFailed)
                    && self.restarts.get(*entry) < Some(&INTEGRITY_RESTARTS)
            })
            .map(|(entry, _)| entry as u32)
            .collect::<Vec<_>>();
        if !restart.is_empty() {
            return Ok(Some(Err(restart)));
        }
        run.board.complete();
        run.phase(TransferPhase::Finishing);
        for root in roots {
            if (root.entry as usize) < run.board.len() {
                let item = run.board.item(root.entry);
                run.emit(TransferEvent::Placed {
                    item,
                    path: root.path,
                });
            }
        }
        Ok(Some(Ok(summary(&run.board, &statuses))))
    }
}

/// Sends queued files on one data stream, back to back.
struct Worker {
    generation: u64,
    data: Arc<dyn DataPaths>,
    queue: Arc<Mutex<VecDeque<Job>>>,
    source: Source,
    inbox: Sender<Msg>,
    stop: Arc<AtomicBool>,
    control: Arc<Control>,
}

impl Worker {
    fn run(self) {
        let event = match self.send() {
            Ok(()) => WorkerEvent::Done,
            Err(event) => event,
        };
        self.report(event);
    }

    fn report(&self, event: WorkerEvent) {
        let _ = self.inbox.send(Msg::Worker {
            generation: self.generation,
            event,
        });
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Acquire) || self.control.stopped().is_some()
    }

    fn send(&self) -> Result<(), WorkerEvent> {
        let mut stream = None;
        let mut buffer = vec![0; CHUNK];
        loop {
            if self.stopped() {
                return Ok(());
            }
            let Some(job) = self
                .queue
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .pop_front()
            else {
                break;
            };
            let mut file = lock(&self.source)
                .open(job.entry)
                .map_err(WorkerEvent::Local)?;
            file.check().map_err(WorkerEvent::Local)?;
            let stream = match &mut stream {
                Some(stream) => stream,
                None => stream.insert(
                    retry_busy(
                        || self.data.open_upload(),
                        STREAM_BUSY_FOR,
                        || self.stopped(),
                    )
                    .map_err(|_| WorkerEvent::Lost)?,
                ),
            };
            stream.begin(job.header).map_err(|_| WorkerEvent::Lost)?;
            let mut position = job.header.offset;
            while position < job.size {
                if self.stopped() {
                    return Ok(());
                }
                let wanted = CHUNK.min((job.size - position) as usize);
                let read = file
                    .read_at(position, &mut buffer[..wanted])
                    .map_err(WorkerEvent::Local)?;
                if read == 0 {
                    return Err(WorkerEvent::Local(Error::SourceChanged));
                }
                stream
                    .write(&buffer[..read])
                    .map_err(|_| WorkerEvent::Lost)?;
                position += read as u64;
                self.report(WorkerEvent::Moved {
                    entry: job.entry,
                    position,
                });
            }
            file.check().map_err(WorkerEvent::Local)?;
        }
        if let Some(stream) = stream {
            stream.finish().map_err(|_| WorkerEvent::Lost)?;
        }
        Ok(())
    }
}
