//! `cp` over the selected route: SpaceTerm Core's Transfers and directory reads behind
//! [`CopyBackend`].
//!
//! The copy holds no journal and no writer lock: it opens the route's work link, and the
//! transfer engine opens what it needs beside it. Paths that SpaceTerm Core returns are only
//! reported. Local files are read and written through the client's filesystem adapters, below
//! the paths given on the command line.
use super::backend::{
    CopyBackend, Entry, Event, ItemOutcome, ItemStatus, Listing, Phase, Progress, Transfer,
    TransferRequest,
};
use super::operand::IfExists;
use super::plan::PathKind;
use crate::contract::{Code, CopyDirection, Failure, from_core_error};
use spaceterm_client::transfer::{
    self, Capabilities, Destination, EntryStatus, FsDownloadSink, FsUploadSource, ItemKind,
    MachinePath, ResumePolicy, TransferError, TransferEvent, TransferPhase, TransferSummary,
    Transfers, UploadRoot, tags,
};
use spaceterm_core::connection::link::CoreLink;
use spaceterm_core::pane::directories;
use spaceterm_core::protocol::{Operation, ReplyBody};
use std::collections::VecDeque;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The selected machine's transfers and folder reads. Reads end by `deadline`.
pub struct Machine {
    link: CoreLink,
    transfers: Transfers,
    deadline: Instant,
    capabilities: Option<Capabilities>,
}

impl Machine {
    /// Closes the route's link and gives its close a moment to leave, so SpaceTerm Core
    /// learns at once that this client is gone instead of waiting out a silent connection.
    /// Meant for the end of a command that left a transfer to resume.
    pub fn leave(self) {
        self.link.close();
        drop(self);
        std::thread::sleep(CLOSE);
    }

    /// `link` is the route's admitted work link, and `transfers` start on the same route.
    pub fn new(link: CoreLink, transfers: Transfers, deadline: Instant) -> Self {
        Self {
            link,
            transfers,
            deadline,
            capabilities: None,
        }
    }

    /// The transfers of `connection`, which reconnect for as long as the client's default
    /// allows after the route's link ends.
    pub fn transfers(connection: &spaceterm_core::MachineConnection) -> Transfers {
        connection.transfers(ResumePolicy::default())
    }

    fn read(&self, operation: directories::Operation) -> Result<DirectoryReply, Failure> {
        let request = self
            .link
            .request(Operation::DirectoryRead(operation))
            .map_err(|error| from_core_error(error.into()))?;
        match request.wait_for(self.deadline.saturating_duration_since(Instant::now())) {
            Some(Ok(ReplyBody::Directory(reply))) => Ok(reply),
            Some(Ok(_)) => Err(Failure::new(Code::ProtocolError)),
            Some(Err(error)) => Err(from_core_error(error.into())),
            None => {
                request.cancel();
                Err(Failure::new(Code::Timeout))
            }
        }
    }
}

type DirectoryReply = Result<directories::Value, directories::Error>;

/// A directory read's refusal that says nothing about what the path names.
fn read_failure(error: directories::Error) -> Failure {
    Failure::new(match error {
        directories::Error::Missing => Code::NotFound,
        directories::Error::NotDirectory => Code::NotADirectory,
        directories::Error::PermissionDenied => Code::NotPermitted,
        directories::Error::Capacity => Code::Capacity,
        directories::Error::Unavailable | directories::Error::Cancelled => {
            Code::DirectoryUnavailable
        }
    })
}

/// A typed transfer error as its `cp` code.
fn code(error: transfer::Error) -> Code {
    use transfer::Error as E;
    match error {
        E::InsufficientSpace => Code::InsufficientSpace,
        E::IntegrityFailed => Code::IntegrityFailed,
        E::UploadInProgress => Code::UploadInProgress,
        E::DestinationExists => Code::DestinationExists,
        E::ParentMissing => Code::ParentMissing,
        E::NotADirectory => Code::NotADirectory,
        E::NotPermitted => Code::NotPermitted,
        E::SourceChanged => Code::SourceChanged,
        E::Unsupported => Code::Unsupported,
        E::Cancelled => Code::Cancelled,
        E::NotFound => Code::NotFound,
        E::InvalidEntry => Code::InvalidEntry,
        E::Capacity => Code::Capacity,
        E::Unavailable => Code::OperationFailed,
    }
}

fn failure(error: TransferError) -> Failure {
    match error {
        TransferError::Core(error) | TransferError::Source(error) | TransferError::Sink(error) => {
            Failure::new(code(error))
        }
        TransferError::Unsupported => Failure::new(Code::Unsupported),
        TransferError::Disconnected => Failure::new(Code::Unreachable),
        TransferError::Route(error) => from_core_error(error),
        TransferError::Cancelled => Failure::new(Code::Cancelled),
    }
}

fn machine_path(path: &Path) -> MachinePath {
    MachinePath(path.as_os_str().as_bytes().to_vec())
}

impl CopyBackend for Machine {
    fn available(&mut self, direction: CopyDirection) -> Result<(), Failure> {
        let capabilities = match &self.capabilities {
            Some(capabilities) => capabilities,
            None => {
                let capabilities = self
                    .transfers
                    .capabilities(self.deadline)
                    .map_err(|error| match error {
                        // No link or no reply by the deadline is the deadline's, as for reads.
                        TransferError::Disconnected | TransferError::Route(_)
                            if Instant::now() >= self.deadline =>
                        {
                            Failure::new(Code::Timeout)
                        }
                        error => failure(error),
                    })?;
                self.capabilities.insert(capabilities)
            }
        };
        let wanted = match direction {
            CopyDirection::Upload => tags::TO_CORE,
            CopyDirection::Download => tags::FROM_CORE,
        };
        if capabilities.directions.iter().any(|tag| tag.0 == wanted) {
            Ok(())
        } else {
            Err(Failure::new(Code::Unsupported))
        }
    }

    fn home(&mut self) -> Result<PathBuf, Failure> {
        match self.read(directories::Operation::Home)? {
            Ok(directories::Value::Directory(path)) => Ok(path),
            Ok(_) => Err(Failure::new(Code::ProtocolError)),
            Err(_) => Err(Failure::new(Code::DirectoryUnavailable)),
        }
    }

    fn classify(&mut self, path: &Path) -> Result<PathKind, Failure> {
        let path = path.to_path_buf();
        match self.read(directories::Operation::Validate { path })? {
            Ok(directories::Value::Directory(_)) => Ok(PathKind::Directory),
            Ok(_) => Err(Failure::new(Code::ProtocolError)),
            Err(directories::Error::NotDirectory) => Ok(PathKind::NotDirectory),
            Err(directories::Error::Missing) => Ok(PathKind::Missing),
            Err(error) => Err(read_failure(error)),
        }
    }

    fn entries(&mut self, folder: &Path) -> Result<Listing, Failure> {
        let path = machine_path(folder);
        match self.read(directories::Operation::Entries { path })? {
            Ok(directories::Value::Entries { entries, truncated }) => Ok(Listing {
                entries: entries
                    .into_iter()
                    // A pattern is text, so it never matches a name that isn't.
                    .filter_map(|entry| {
                        Some(Entry {
                            name: String::from_utf8(entry.name).ok()?,
                            directory: matches!(
                                entry.kind,
                                directories::EntryType::Directory
                                    | directories::EntryType::Symlink { directory: true }
                            ),
                        })
                    })
                    .collect(),
                truncated,
            }),
            Ok(_) => Err(Failure::new(Code::ProtocolError)),
            Err(error) => Err(read_failure(error)),
        }
    }

    fn start(&mut self, request: TransferRequest) -> Result<Box<dyn Transfer>, Failure> {
        let if_exists = match request.if_exists {
            IfExists::Replace => transfer::IfExists::Replace,
            IfExists::Refuse => transfer::IfExists::Refuse,
        };
        let items = request.items.len();
        Ok(match request.direction {
            CopyDirection::Upload => {
                let roots = request
                    .items
                    .into_iter()
                    .map(|item| UploadRoot {
                        path: item.source,
                        name: item.name,
                    })
                    .collect();
                let transfer = self.transfers.upload(
                    Box::new(FsUploadSource::new(roots, request.recursive)),
                    Destination::Path {
                        path: machine_path(&request.parent),
                        if_exists,
                    },
                );
                Box::new(Running::new(transfer, items))
            }
            CopyDirection::Download => {
                let (paths, names) = request
                    .items
                    .into_iter()
                    .map(|item| (machine_path(&item.source), item.name))
                    .unzip();
                let sink = FsDownloadSink::new(request.parent, names, if_exists);
                let transfer = self
                    .transfers
                    .download(paths, request.recursive, Box::new(sink));
                Box::new(Running::new(transfer, items))
            }
        })
    }
}

/// One running transfer as `cp` follows it.
struct Running<P> {
    transfer: Option<transfer::Transfer<P>>,
    /// Each item's confirmed bytes and size, as last reported.
    items: Vec<(u64, u64)>,
    /// Events already derived and not yet handed out.
    ready: VecDeque<Event>,
}

impl<P> Running<P> {
    fn new(transfer: transfer::Transfer<P>, items: usize) -> Self {
        Self {
            transfer: Some(transfer),
            items: vec![(0, 0); items],
            ready: VecDeque::new(),
        }
    }

    fn progress(&mut self, progress: &transfer::TransferProgress) -> Event {
        let phase = match progress.phase {
            TransferPhase::Preparing => Phase::Preparing,
            TransferPhase::Receiving => Phase::Transferring,
            TransferPhase::Verifying => Phase::Verifying,
            TransferPhase::Finishing => Phase::Finishing,
        };
        if let Some(item) = self.items.get_mut(progress.item as usize) {
            *item = match phase {
                Phase::Preparing => (0, progress.item_total),
                _ => (progress.confirmed, progress.item_total),
            };
        }
        let done = match phase {
            Phase::Preparing => 0,
            _ => self
                .items
                .iter()
                .filter(|(confirmed, total)| confirmed >= total)
                .count(),
        };
        Event::Progress(Progress {
            done_items: done as u64,
            total_items: self.items.len() as u64,
            bytes: progress.transfer_done,
            total_bytes: progress.transfer_total,
            rate: progress.rate,
            phase,
        })
    }

    /// Each item's outcome, from the outcomes of the entries it holds.
    fn settle(&mut self, summary: &TransferSummary) {
        for index in 0..self.items.len() {
            let entries = || {
                summary
                    .entries
                    .iter()
                    .filter(move |entry| entry.item as usize == index)
            };
            let failed = entries().find_map(|entry| match entry.status {
                EntryStatus::Failed(error) => Some(code(error)),
                _ => None,
            });
            let placed = || entries().filter(|entry| entry.status == EntryStatus::Placed);
            let status = if let Some(code) = failed {
                ItemStatus::Failed(code)
            } else if placed().next().is_some() {
                ItemStatus::Placed
            } else if entries().any(|entry| entry.status == EntryStatus::Existed) {
                ItemStatus::Skipped
            } else {
                // Placement stopped before this item.
                continue;
            };
            let files = placed().filter(|entry| entry.kind == ItemKind::File);
            self.ready.push_back(Event::Item {
                index,
                outcome: ItemOutcome {
                    status,
                    files: files.clone().count() as u64,
                    bytes: files.map(|entry| entry.bytes).sum(),
                },
            });
        }
        self.ready.push_back(Event::Finished);
    }
}

impl<P> Transfer for Running<P> {
    fn next(&mut self, wait: Duration) -> Option<Event> {
        if let Some(event) = self.ready.pop_front() {
            return Some(event);
        }
        let events = self.transfer.as_ref()?.events().clone();
        let deadline = Instant::now() + wait;
        loop {
            match events.try_recv() {
                Ok(TransferEvent::Progress(progress)) => return Some(self.progress(&progress)),
                // `cp` planned every destination itself.
                Ok(TransferEvent::Placed { .. }) => {}
                Ok(TransferEvent::Finished(summary)) => {
                    self.settle(&summary);
                    return self.ready.pop_front();
                }
                Ok(TransferEvent::Failed(error)) => return Some(Event::Failed(failure(error))),
                Err(error) if error.is_closed() => {
                    // The engine ended without an outcome, which only a detach does.
                    self.transfer = None;
                    return Some(Event::Failed(Failure::new(Code::OperationFailed)));
                }
                Err(_) => {
                    let left = deadline.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        return None;
                    }
                    std::thread::sleep(left.min(POLL));
                }
            }
        }
    }

    fn cancel(&mut self) {
        if let Some(transfer) = &self.transfer {
            transfer.cancel();
        }
    }

    fn detach(mut self: Box<Self>) {
        if let Some(transfer) = self.transfer.take() {
            transfer.detach();
            // The transfer lets go of its connection as it ends. The command exits next, so
            // it waits a moment for that: a rerun then finds no writer left on its files.
            let deadline = Instant::now() + LEAVE;
            while !transfer.events().is_closed() && Instant::now() < deadline {
                std::thread::sleep(POLL);
            }
        }
    }
}

/// How often a waiting `cp` looks for the transfer's next event.
const POLL: Duration = Duration::from_millis(10);
/// How long a `cp` that leaves its transfer waits for it to end.
const LEAVE: Duration = Duration::from_secs(1);
/// How long a closed link gets to send its close before the command exits.
const CLOSE: Duration = Duration::from_millis(100);
