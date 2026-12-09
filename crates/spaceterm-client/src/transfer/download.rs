//! Running one download: `Download`, then the sink plans the manifest, then each file is pulled
//! from what the sink already holds on at most `parallel_streams` data streams, verified against
//! the hash SpaceTerm Core sends after its last byte, and placed.
//!
//! The hash covers the whole file, so a resumed file's prefix is read back and hashed first. A
//! file's worker does that and takes its data stream before the engine sends the `Pull`, so
//! SpaceTerm Core never waits for a client that is still reading. A mismatch starts that file
//! over once. A lost link reconnects within [`super::ResumePolicy::reconnect_for`] and pulls
//! again from the bytes written, and so does a data stream that ended early, a few times in a
//! row without a byte. A download SpaceTerm Core forgot, as after a restart, asks for its
//! manifest again and pulls on from the bytes written while every entry and its source token
//! stay the same; otherwise the file fails with `source_changed`. Placement stops at the first
//! failure. The finished download is released with `Cancel`.
use super::engine::{CHUNK, Halt, Msg, Run, WorkerEvent, core_error, retry_busy, summary};
use super::route::{Answer, DataPaths, LinkFailure};
use super::sink::{DownloadSink, SinkFile, SinkPlaced, SinkPlan};
use super::{
    EntryStatus, Error, Hash, ItemKind, MachinePath, Reply, Request, SourceEntry, SourceKind,
    StreamHeader, StreamToken, TransferError, TransferEvent, TransferId, TransferPhase,
    TransferSummary, tags,
};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

/// How long a worker waits for SpaceTerm Core's data stream after a `Pull`.
const RECEIVE_WAIT: Duration = Duration::from_secs(10);
/// How often in a row a pull may end without a byte before its file fails.
const MAX_STALLS: u8 = 5;
/// The pause after a pull that ended without a byte, times how many did in a row.
const STALL_PAUSE: Duration = Duration::from_millis(200);
/// How long a worker retries a data stream the route reports busy.
const STREAM_BUSY_FOR: Duration = Duration::from_secs(10);
/// How often a file starts over after its hash failed verification.
const INTEGRITY_RESTARTS: u8 = 1;
/// How long the engine waits before pulling again through a busy link.
const BUSY_PAUSE: Duration = Duration::from_millis(50);
/// How often a download asks for its manifest again after SpaceTerm Core forgot it.
const MAX_REOPENS: u8 = 3;

pub(super) fn run(
    run: &mut Run<PathBuf>,
    paths: Vec<MachinePath>,
    recurse: bool,
    sink: &mut dyn DownloadSink,
) -> Result<TransferSummary, Halt> {
    let outcome = download(run, paths, recurse, sink);
    if matches!(outcome, Ok(_) | Err(Halt::Failed(_))) {
        run.cancel_on_core();
    }
    outcome
}

/// One file read from a data stream into the sink.
pub(super) struct Pulled {
    /// Which pull of the entry this is.
    attempt: u64,
    entry: u32,
    /// Bytes written to the sink from the pull's offset.
    written: u64,
    file: Box<dyn SinkFile>,
    result: Result<[u8; 32], Failure>,
}

enum Failure {
    Lost,
    Sink(Error),
}

fn download(
    run: &mut Run<PathBuf>,
    paths: Vec<MachinePath>,
    recurse: bool,
    sink: &mut dyn DownloadSink,
) -> Result<TransferSummary, Halt> {
    run.report(true);
    let capabilities = match run.call(Request::Capabilities)? {
        Ok(Reply::Capabilities(capabilities)) => capabilities,
        Ok(_) => return Err(TransferError::Core(Error::Unavailable).into()),
        Err(error) => return Err(core_error(error).into()),
    };
    if !capabilities
        .directions
        .iter()
        .any(|tag| tag.0 == tags::FROM_CORE)
    {
        return Err(TransferError::Unsupported.into());
    }
    let (transfer, manifest) = match run.call(Request::Download(super::Download {
        paths: paths.clone(),
        recurse,
    }))? {
        Ok(Reply::Manifest { transfer, entries }) => (transfer, entries),
        Ok(_) => return Err(TransferError::Core(Error::Unavailable).into()),
        Err(error) => return Err(core_error(error).into()),
    };
    run.transfer = Some(transfer);
    if manifest
        .iter()
        .any(|entry| entry.root as usize >= paths.len())
    {
        return Err(TransferError::Core(Error::InvalidEntry).into());
    }
    run.board
        .start(manifest.iter().map(|entry| match entry.kind {
            SourceKind::File { size, .. } => (entry.root, ItemKind::File, size),
            SourceKind::Directory { .. } => (entry.root, ItemKind::Directory, 0),
            SourceKind::Symlink { .. } | SourceKind::Unknown(_) => {
                (entry.root, ItemKind::Symlink, 0)
            }
        }));
    let plans = sink.prepare(&manifest).map_err(TransferError::Sink)?;
    let mut pulls = Pulls {
        transfer,
        paths: &paths,
        recurse,
        streams: streams(&manifest),
        reopens: 0,
        manifest: &manifest,
        statuses: vec![EntryStatus::NotPlaced; manifest.len()],
        queue: VecDeque::new(),
        pending: HashMap::new(),
        restarts: HashMap::new(),
        attempts: 0,
        parallel: usize::from(capabilities.parallel_streams.max(1)),
        stop: Arc::new(AtomicBool::new(false)),
        stalls: 0,
        failed: false,
    };
    for (index, (entry, plan)) in manifest.iter().zip(&plans).enumerate() {
        let entry_index = index as u32;
        match (plan, &entry.kind) {
            (SinkPlan::Keep, _) => pulls.statuses[index] = EntryStatus::Existed,
            (SinkPlan::Write { offset }, SourceKind::File { .. }) => {
                run.board.confirmed(entry_index, *offset, true);
                pulls.queue.push_back((entry_index, *offset));
            }
            (SinkPlan::Write { .. }, _) => match sink.create(entry_index) {
                Ok(placed) => pulls.statuses[index] = status(placed),
                Err(error) => {
                    pulls.statuses[index] = EntryStatus::Failed(error);
                    pulls.failed = true;
                    break;
                }
            },
        }
    }
    if !pulls.failed {
        run.phase(TransferPhase::Receiving);
        pulls.run(run, sink)?;
    }
    if !pulls.failed {
        run.phase(TransferPhase::Finishing);
        let roots = sink.finish().map_err(TransferError::Sink)?;
        for (index, entry) in manifest.iter().enumerate() {
            if entry.path.is_none()
                && pulls.statuses[index] == EntryStatus::Placed
                && let Some(path) = roots.get(entry.root as usize)
            {
                run.emit(TransferEvent::Placed {
                    item: entry.root,
                    path: path.clone(),
                });
            }
        }
    }
    Ok(summary(&run.board, &pulls.statuses))
}

/// The stream token of each file entry of `manifest`, by entry.
fn streams(manifest: &[SourceEntry]) -> Vec<StreamToken> {
    manifest
        .iter()
        .map(|entry| match entry.kind {
            SourceKind::File { stream, .. } => stream,
            _ => StreamToken([0; 16]),
        })
        .collect()
}

/// Whether `fresh` names the same entries as `manifest`, and each file the same source, so a
/// partial written for one continues for the other. Only stream tokens may differ.
fn same_sources(manifest: &[SourceEntry], fresh: &[SourceEntry]) -> bool {
    manifest.len() == fresh.len()
        && manifest.iter().zip(fresh).all(|(old, new)| {
            old.root == new.root
                && old.path == new.path
                && match (&old.kind, &new.kind) {
                    (
                        SourceKind::File {
                            size,
                            mode,
                            mtime,
                            source,
                            ..
                        },
                        SourceKind::File {
                            size: new_size,
                            mode: new_mode,
                            mtime: new_mtime,
                            source: new_source,
                            ..
                        },
                    ) => (size, mode, mtime, source) == (new_size, new_mode, new_mtime, new_source),
                    (old, new) => old == new,
                }
        })
}

fn status(placed: SinkPlaced) -> EntryStatus {
    match placed {
        SinkPlaced::Placed => EntryStatus::Placed,
        SinkPlaced::Existed => EntryStatus::Existed,
    }
}

/// The files still to pull, and the pulls under way.
struct Pulls<'a> {
    /// The download SpaceTerm Core knows now.
    transfer: TransferId,
    paths: &'a [MachinePath],
    recurse: bool,
    /// Each file's stream token in `transfer`, by entry.
    streams: Vec<StreamToken>,
    /// How often the manifest was asked for again.
    reopens: u8,
    manifest: &'a [SourceEntry],
    statuses: Vec<EntryStatus>,
    /// Files to pull and the offset each starts from.
    queue: VecDeque<(u32, u64)>,
    pending: HashMap<u32, Pending>,
    restarts: HashMap<u32, u8>,
    attempts: u64,
    parallel: usize,
    stop: Arc<AtomicBool>,
    /// Pulls in a row that ended without a byte.
    stalls: u8,
    /// Placement stopped at a failure.
    failed: bool,
}

struct Pending {
    attempt: u64,
    /// The download whose stream token the pull's worker waits on.
    transfer: TransferId,
    offset: u64,
    /// The `Pull`, once the worker was ready for it.
    seq: Option<u64>,
    answer: Option<Answer>,
    pulled: Option<Pulled>,
}

/// Whether pulling again can get past `error`: SpaceTerm Core serves as many data streams as it
/// allows, or the stream and its `Pull` missed each other.
fn passing(error: Error) -> bool {
    matches!(error, Error::Capacity | Error::Unavailable)
}

impl Pending {
    /// Whether the pull is over. One that may run again waits for its worker, which writes
    /// the same partial file.
    fn settled(&self) -> bool {
        match (&self.answer, &self.pulled) {
            // A forgotten download pulls again too.
            (Some(Ok(Err(error))), None) => !passing(*error) && *error != Error::NotFound,
            (Some(_), Some(_)) => true,
            (None, Some(_)) => self.seq.is_none(),
            _ => false,
        }
    }
}

impl Pulls<'_> {
    fn file(&self, entry: u32) -> (u64, StreamToken) {
        match self.manifest[entry as usize].kind {
            SourceKind::File { size, .. } => (size, self.streams[entry as usize]),
            _ => unreachable!("only files are pulled"),
        }
    }

    fn run(&mut self, run: &mut Run<PathBuf>, sink: &mut dyn DownloadSink) -> Result<(), Halt> {
        let outcome = self.pull_all(run, sink);
        self.stop.store(true, Ordering::Release);
        outcome
    }

    fn pull_all(
        &mut self,
        run: &mut Run<PathBuf>,
        sink: &mut dyn DownloadSink,
    ) -> Result<(), Halt> {
        loop {
            while !self.failed && self.pending.len() < self.parallel {
                let Some((entry, offset)) = self.queue.pop_front() else {
                    break;
                };
                self.start(run, sink, entry, offset)?;
            }
            if self.failed || self.pending.is_empty() {
                return Ok(());
            }
            match run.next(None)? {
                Some(Msg::Reply { seq, answer }) => {
                    if let Some(pending) = self.pending.values_mut().find(|p| p.seq == Some(seq)) {
                        if answer.is_ok() {
                            run.alive();
                        }
                        pending.answer = Some(answer);
                    }
                }
                Some(Msg::Worker {
                    generation,
                    event: WorkerEvent::Ready { entry },
                }) => {
                    if let Some((transfer, offset)) = self
                        .pending
                        .get(&entry)
                        .filter(|p| p.attempt == generation && p.seq.is_none())
                        .map(|p| (p.transfer, p.offset))
                    {
                        let seq = run.send(Request::Pull {
                            transfer,
                            entry,
                            offset,
                        })?;
                        if let Some(pending) = self.pending.get_mut(&entry) {
                            pending.seq = Some(seq);
                        }
                    }
                }
                Some(Msg::Worker {
                    generation,
                    event: WorkerEvent::Moved { entry, position },
                }) => {
                    if self
                        .pending
                        .get(&entry)
                        .is_some_and(|p| p.attempt == generation)
                    {
                        self.stalls = 0;
                        run.board.confirmed(entry, position, false);
                        run.report(false);
                    }
                }
                Some(Msg::Worker {
                    event: WorkerEvent::Pulled(pulled),
                    ..
                }) => {
                    if let Some(pending) = self.pending.get_mut(&pulled.entry)
                        && pending.attempt == pulled.attempt
                    {
                        pending.pulled = Some(*pulled);
                    }
                }
                _ => {}
            }
            let ready = self
                .pending
                .iter()
                .filter(|(_, pending)| pending.settled())
                .map(|(entry, _)| *entry)
                .collect::<Vec<_>>();
            for entry in ready {
                let pending = self
                    .pending
                    .remove(&entry)
                    .expect("ready entries are pending");
                self.settle(run, sink, entry, pending)?;
            }
        }
    }

    fn start(
        &mut self,
        run: &mut Run<PathBuf>,
        sink: &mut dyn DownloadSink,
        entry: u32,
        offset: u64,
    ) -> Result<(), Halt> {
        let file = match sink.open(entry, offset) {
            Ok(file) => file,
            Err(error) => {
                self.fail(entry, error);
                return Ok(());
            }
        };
        let (size, stream) = self.file(entry);
        let data = run.link()?.data();
        self.attempts += 1;
        let reader = Reader {
            attempt: self.attempts,
            entry,
            offset,
            size,
            header: StreamHeader { stream, offset },
            data,
            inbox: run.sender(),
            stop: Arc::clone(&self.stop),
        };
        if std::thread::Builder::new()
            .name("spaceterm-download".into())
            .spawn(move || reader.run(file))
            .is_err()
        {
            return Err(TransferError::Core(Error::Capacity).into());
        }
        self.pending.insert(
            entry,
            Pending {
                attempt: self.attempts,
                transfer: self.transfer,
                offset,
                seq: None,
                answer: None,
                pulled: None,
            },
        );
        Ok(())
    }

    fn fail(&mut self, entry: u32, error: Error) {
        self.statuses[entry as usize] = EntryStatus::Failed(error);
        self.failed = true;
    }

    fn settle(
        &mut self,
        run: &mut Run<PathBuf>,
        sink: &mut dyn DownloadSink,
        entry: u32,
        pending: Pending,
    ) -> Result<(), Halt> {
        let written = pending.pulled.as_ref().map_or(0, |pulled| pulled.written);
        let resume_at = pending.offset + written;
        match (pending.answer, pending.pulled) {
            (Some(Ok(Err(Error::NotFound))), _) => {
                self.forgotten(run, entry, resume_at, pending.transfer)?;
            }
            (Some(Ok(Err(error))), _) if !passing(error) => self.fail(entry, error),
            (Some(Err(LinkFailure::Unsupported)), _) => {
                return Err(TransferError::Unsupported.into());
            }
            (Some(Err(LinkFailure::Busy)), _) => {
                run.pause(BUSY_PAUSE)?;
                self.queue.push_front((entry, resume_at));
            }
            (Some(Err(LinkFailure::Lost)), _) => {
                run.lost()?;
                self.queue.push_front((entry, resume_at));
            }
            (
                _,
                Some(Pulled {
                    result: Err(Failure::Sink(error)),
                    ..
                }),
            ) => self.fail(entry, error),
            (
                Some(Ok(Ok(Reply::Pulled { hash }))),
                Some(Pulled {
                    result: Ok(digest),
                    file,
                    ..
                }),
            ) => self.verified(run, sink, entry, &hash, digest, file),
            // The data stream ended early, or it and the `Pull` missed each other.
            (Some(Ok(Err(error))), _) => self.again(run, entry, resume_at, written, error)?,
            (
                None | Some(Ok(Ok(Reply::Pulled { .. }))),
                Some(Pulled {
                    result: Err(Failure::Lost),
                    ..
                }),
            ) => self.again(run, entry, resume_at, written, Error::Unavailable)?,
            (Some(Ok(Ok(_))), _) | (None, _) => self.fail(entry, Error::Unavailable),
        }
        Ok(())
    }

    /// SpaceTerm Core forgot the download `transfer` that `entry` was pulled from, as after a
    /// restart. Asks for the manifest again, once for every entry that finds it forgotten, and
    /// queues `entry` to pull again from `resume_at` when every source stayed the same.
    fn forgotten(
        &mut self,
        run: &mut Run<PathBuf>,
        entry: u32,
        resume_at: u64,
        transfer: TransferId,
    ) -> Result<(), Halt> {
        if transfer == self.transfer {
            self.reopens += 1;
            if self.reopens > MAX_REOPENS {
                self.fail(entry, Error::NotFound);
                return Ok(());
            }
            let download = Request::Download(super::Download {
                paths: self.paths.to_vec(),
                recurse: self.recurse,
            });
            match run.call(download)? {
                Ok(Reply::Manifest { transfer, entries })
                    if same_sources(self.manifest, &entries) =>
                {
                    self.transfer = transfer;
                    self.streams = streams(&entries);
                    run.transfer = Some(transfer);
                }
                Ok(Reply::Manifest { transfer, .. }) => {
                    // The download that changed holds nothing worth keeping on SpaceTerm Core.
                    run.transfer = Some(transfer);
                    self.fail(entry, Error::SourceChanged);
                    return Ok(());
                }
                Ok(_) => {
                    self.fail(entry, Error::Unavailable);
                    return Ok(());
                }
                Err(error) => {
                    self.fail(entry, error);
                    return Ok(());
                }
            }
        }
        self.queue.push_front((entry, resume_at));
        Ok(())
    }

    /// Queues `entry` to pull again from `resume_at`, or fails it with `error` once too many
    /// pulls in a row ended without a byte.
    fn again(
        &mut self,
        run: &mut Run<PathBuf>,
        entry: u32,
        resume_at: u64,
        written: u64,
        error: Error,
    ) -> Result<(), Halt> {
        // The stream may have ended with its link: the route says, and reconnects if so.
        run.lost()?;
        if written > 0 {
            self.stalls = 0;
        } else {
            self.stalls += 1;
        }
        if self.stalls > MAX_STALLS {
            self.fail(entry, error);
            return Ok(());
        }
        if self.stalls > 0 {
            run.pause(STALL_PAUSE * u32::from(self.stalls))?;
        }
        self.queue.push_front((entry, resume_at));
        Ok(())
    }

    fn verified(
        &mut self,
        run: &mut Run<PathBuf>,
        sink: &mut dyn DownloadSink,
        entry: u32,
        hash: &Hash,
        digest: [u8; 32],
        file: Box<dyn SinkFile>,
    ) {
        if Hash::from_blake3(&digest) != *hash {
            drop(file);
            let restarts = self.restarts.entry(entry).or_default();
            if *restarts < INTEGRITY_RESTARTS {
                *restarts += 1;
                run.board.confirmed(entry, 0, true);
                self.queue.push_front((entry, 0));
            } else {
                self.fail(entry, Error::IntegrityFailed);
            }
            return;
        }
        match sink.place(entry, file) {
            Ok(placed) => {
                self.statuses[entry as usize] = status(placed);
                let (size, _) = self.file(entry);
                run.board.confirmed(entry, size, false);
                run.report(false);
            }
            Err(error) => self.fail(entry, error),
        }
    }
}

/// Reads one pulled file into the sink on its own thread.
struct Reader {
    attempt: u64,
    entry: u32,
    offset: u64,
    size: u64,
    header: StreamHeader,
    data: Arc<dyn DataPaths>,
    inbox: Sender<Msg>,
    stop: Arc<AtomicBool>,
}

impl Reader {
    fn run(self, mut file: Box<dyn SinkFile>) {
        let mut written = 0;
        let result = self.read(file.as_mut(), &mut written);
        let _ = self.inbox.send(Msg::Worker {
            generation: self.attempt,
            event: WorkerEvent::Pulled(Box::new(Pulled {
                attempt: self.attempt,
                entry: self.entry,
                written,
                file,
                result,
            })),
        });
    }

    fn read(&self, file: &mut dyn SinkFile, written: &mut u64) -> Result<[u8; 32], Failure> {
        let mut hasher = blake3::Hasher::new();
        let mut buffer = vec![0; CHUNK];
        let mut position = 0;
        while position < self.offset {
            let wanted = CHUNK.min((self.offset - position) as usize);
            let read = file
                .read_at(position, &mut buffer[..wanted])
                .map_err(Failure::Sink)?;
            if read == 0 {
                return Err(Failure::Sink(Error::Unavailable));
            }
            hasher.update(&buffer[..read]);
            position += read as u64;
        }
        let stopped = || self.stop.load(Ordering::Acquire);
        let mut stream = retry_busy(
            || {
                self.data
                    .receive(self.header, Instant::now() + RECEIVE_WAIT)
            },
            STREAM_BUSY_FOR,
            stopped,
        )
        .map_err(|_| Failure::Lost)?;
        // The prefix is hashed and the stream awaited: now the `Pull` may go out.
        let _ = self.inbox.send(Msg::Worker {
            generation: self.attempt,
            event: WorkerEvent::Ready { entry: self.entry },
        });
        let remaining = self.size - self.offset;
        while *written < remaining {
            if stopped() {
                return Err(Failure::Lost);
            }
            let wanted = CHUNK.min((remaining - *written) as usize);
            let read = stream
                .read(&mut buffer[..wanted])
                .map_err(|_| Failure::Lost)?;
            if read == 0 {
                return Err(Failure::Lost);
            }
            file.write(&buffer[..read]).map_err(Failure::Sink)?;
            hasher.update(&buffer[..read]);
            *written += read as u64;
            let _ = self.inbox.send(Msg::Worker {
                generation: self.attempt,
                event: WorkerEvent::Moved {
                    entry: self.entry,
                    position: self.offset + *written,
                },
            });
        }
        stream.done();
        Ok(*hasher.finalize().as_bytes())
    }
}
