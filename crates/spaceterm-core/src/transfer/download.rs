//! Downloads: the manifest of what the requested paths hold, and each file's bytes on a data
//! stream when its `Pull` arrives.
//!
//! - A path named as a source is followed when it is a symlink. Below it nothing is: a link
//!   inside a folder is listed as a link, and a file is opened again for its `Pull` without
//!   following one. Devices, FIFOs and sockets are left out.
//! - Each file carries a source token: a keyed hash of its size, times and identity. A `Pull`
//!   checks it before the first byte and after the last, so a file that changed during the
//!   copy fails as `source_changed`, and a client knows whether its partial copy still
//!   continues the same file.
use super::{Body, CHUNK, DataSink, Reply, SIDE_WAIT, Transfer, TransferHost, fs, layout, random};
use spaceterm_client::connection::data::write_item_header;
use spaceterm_protocol::protocol::Kind as FrameKind;
use spaceterm_protocol::protocol::limits::MAX_PATH_BYTES;
use spaceterm_protocol::transfer::{
    self as wire, EntryPath, Error, LinkTarget, SourceEntry, SourceKind, SourceToken, StreamHeader,
    StreamToken,
};
use std::ffi::CString;
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Instant;

/// Folders below a root that a download follows.
const MAX_DEPTH: usize = 128;
/// What one entry adds to a manifest's size besides its path and link target.
const ENTRY_OVERHEAD: u64 = 64;

pub(super) struct Download {
    /// The requested paths.
    roots: Vec<CString>,
    /// Each manifest entry that is a file.
    files: Vec<Option<File>>,
}

struct File {
    root: u32,
    path: Option<EntryPath>,
    size: u64,
    source: SourceToken,
    stream: StreamToken,
}

impl Download {
    pub(super) fn tokens(&self) -> Vec<StreamToken> {
        self.files
            .iter()
            .flatten()
            .map(|file| file.stream)
            .collect()
    }
}

/// The key of source tokens, kept beside Upload Staging so a token survives a restart of
/// SpaceTerm Core, and with it a client's partial download.
pub(super) fn key(root: BorrowedFd<'_>) -> io::Result<[u8; 32]> {
    let read = |file: OwnedFd| {
        let mut key = [0; 32];
        let mut file = std::fs::File::from(file);
        let whole = file.read_exact(&mut key).is_ok() && file.read(&mut [0]).ok() == Some(0);
        whole.then_some(key)
    };
    let existing = libc::O_RDONLY | libc::O_NOFOLLOW;
    if let Ok(file) = fs::open_at(root, layout::KEY, existing, 0)
        && let Some(key) = read(file)
    {
        return Ok(key);
    }
    let key = crate::protocol::random().map_err(|_| io::ErrorKind::Other)?;
    fs::remove_at(root, layout::KEY, false)?;
    let created = libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW;
    let mut file = std::fs::File::from(fs::open_at(root, layout::KEY, created, 0o600)?);
    file.write_all(&key)?;
    file.sync_all()?;
    fs::sync(root);
    Ok(key)
}

fn source_token(host: &TransferHost, facts: &fs::Facts) -> SourceToken {
    let mut hasher = blake3::Hasher::new_keyed(&host.key);
    hasher.update(&facts.size.to_le_bytes());
    hasher.update(&facts.mtime.seconds.to_le_bytes());
    hasher.update(&facts.mtime.nanos.to_le_bytes());
    hasher.update(&facts.changed.to_le_bytes());
    hasher.update(&facts.device.to_le_bytes());
    hasher.update(&facts.inode.to_le_bytes());
    let mut token = [0; 16];
    token.copy_from_slice(&hasher.finalize().as_bytes()[..16]);
    SourceToken(token)
}

/// What a filesystem error on a source means to the client.
fn source_error(error: &io::Error) -> Error {
    match fs::classify(error) {
        // A source is never a destination.
        Error::DestinationExists | Error::InsufficientSpace => Error::Unavailable,
        other => other,
    }
}

/// Opens a download: lists what the requested paths hold and answers with the manifest.
pub(super) fn open(
    host: &Arc<TransferHost>,
    caller: &super::Caller,
    request: wire::Download,
    reply: Reply,
) {
    let roots: Result<Vec<CString>, Error> = request
        .paths
        .iter()
        .map(|path| {
            if path.0.first() != Some(&b'/') {
                return Err(Error::InvalidEntry);
            }
            fs::name(&path.0)
        })
        .collect();
    let roots = match roots {
        Ok(roots) if roots.len() <= host.limits.max_entries as usize => roots,
        Ok(_) => return reply.send(Err(Error::Capacity)),
        Err(error) => return reply.send(Err(error)),
    };
    let body = Body::Download(Box::new(Download {
        roots,
        files: Vec::new(),
    }));
    let transfer = match host.admit(caller, body) {
        Ok(transfer) => transfer,
        Err(error) => return reply.send(Err(error)),
    };
    let recurse = request.recurse;
    host.submit(
        &transfer,
        Box::new(move |host, transfer| {
            let result = list(host, transfer, recurse);
            if result.is_err() {
                host.retire(transfer, false);
            }
            reply.send(result.map(|entries| wire::Reply::Manifest {
                transfer: transfer.holder.1,
                entries,
            }));
        }),
    );
}

/// Walks the roots and records every file for its `Pull`.
fn list(
    host: &TransferHost,
    transfer: &Arc<Transfer>,
    recurse: bool,
) -> Result<Vec<SourceEntry>, Error> {
    let roots = match &transfer.state().body {
        Body::Download(download) => download.roots.clone(),
        _ => return Err(Error::NotFound),
    };
    let mut walk = Walk {
        host,
        transfer,
        entries: Vec::new(),
        files: Vec::new(),
        bytes: 0,
    };
    for (index, root) in roots.iter().enumerate() {
        let index = index as u32;
        let opened = fs::open_path(root, false).map_err(|error| source_error(&error))?;
        let facts = fs::facts(opened.as_fd()).map_err(|error| source_error(&error))?;
        match facts.kind {
            fs::Kind::File => walk.file(index, None, &facts)?,
            fs::Kind::Directory => {
                walk.directory(index, None, &facts)?;
                if recurse {
                    walk.below(index, opened, Vec::new(), 0)?;
                }
            }
            // A link was followed, so this is a device, FIFO or socket.
            fs::Kind::Symlink | fs::Kind::Other => return Err(Error::Unsupported),
        }
    }
    let Walk {
        entries,
        files,
        bytes,
        ..
    } = walk;
    let mut registry = host.registry();
    let mut state = transfer.state();
    if registry.manifest_bytes.saturating_add(bytes) > super::MAX_ALL_MANIFEST_BYTES {
        return Err(Error::Capacity);
    }
    let Body::Download(download) = &mut state.body else {
        return Err(Error::NotFound);
    };
    for (entry, file) in files.iter().enumerate() {
        if let Some(file) = file {
            registry
                .tokens
                .insert(file.stream, (Arc::clone(transfer), entry as u32));
        }
    }
    download.files = files;
    state.manifest_bytes = bytes;
    registry.manifest_bytes += bytes;
    Ok(entries)
}

struct Walk<'a> {
    host: &'a TransferHost,
    transfer: &'a Transfer,
    entries: Vec<SourceEntry>,
    files: Vec<Option<File>>,
    bytes: u64,
}

impl Walk<'_> {
    /// Adds one entry, within the host's limits.
    fn add(
        &mut self,
        root: u32,
        path: Option<EntryPath>,
        kind: SourceKind,
        file: Option<File>,
    ) -> Result<(), Error> {
        let limits = &self.host.limits;
        let link = match &kind {
            SourceKind::Symlink { target } => target.0.len(),
            _ => 0,
        };
        let path_bytes = path.as_ref().map_or(0, |path| path.0.len());
        self.bytes += ENTRY_OVERHEAD + (path_bytes + link) as u64;
        if self.entries.len() >= limits.max_entries as usize
            || self.bytes > limits.max_manifest_bytes
            || path_bytes > MAX_PATH_BYTES
        {
            return Err(Error::Capacity);
        }
        if self.transfer.cancelled() {
            return Err(Error::Cancelled);
        }
        self.entries.push(SourceEntry { root, path, kind });
        self.files.push(file);
        Ok(())
    }

    fn file(&mut self, root: u32, path: Option<EntryPath>, facts: &fs::Facts) -> Result<(), Error> {
        let source = source_token(self.host, facts);
        let stream = StreamToken(random()?);
        let kind = SourceKind::File {
            size: facts.size,
            mode: facts.mode,
            mtime: facts.mtime,
            source,
            stream,
        };
        let file = File {
            root,
            path: path.clone(),
            size: facts.size,
            source,
            stream,
        };
        self.add(root, path, kind, Some(file))
    }

    fn directory(
        &mut self,
        root: u32,
        path: Option<EntryPath>,
        facts: &fs::Facts,
    ) -> Result<(), Error> {
        let kind = SourceKind::Directory {
            mode: facts.mode,
            mtime: facts.mtime,
        };
        self.add(root, path, kind, None)
    }

    /// Lists what `directory` holds, in name order, and what its folders hold.
    fn below(
        &mut self,
        root: u32,
        directory: OwnedFd,
        prefix: Vec<u8>,
        depth: usize,
    ) -> Result<(), Error> {
        if depth >= MAX_DEPTH {
            return Err(Error::Capacity);
        }
        let room = (self.host.limits.max_entries as usize).saturating_sub(self.entries.len());
        let (mut names, more) =
            fs::names(directory.as_fd(), room).map_err(|error| source_error(&error))?;
        if more {
            return Err(Error::Capacity);
        }
        names.sort();
        for name in names {
            let Ok(name_c) = CString::new(name.as_slice()) else {
                continue;
            };
            let mut path = prefix.clone();
            if !path.is_empty() {
                path.push(b'/');
            }
            path.extend_from_slice(&name);
            let facts = match fs::facts_at(directory.as_fd(), &name_c) {
                Ok(facts) => facts,
                // Removed since the listing.
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(source_error(&error)),
            };
            let entry = Some(EntryPath(path.clone()));
            match facts.kind {
                fs::Kind::File => self.file(root, entry, &facts)?,
                fs::Kind::Directory => {
                    let opened = match fs::open_directory_at(directory.as_fd(), &name_c) {
                        Ok(opened) => opened,
                        // Replaced since its facts were read: leave it out.
                        Err(error)
                            if matches!(
                                error.raw_os_error(),
                                Some(libc::ENOENT | libc::ENOTDIR | libc::ELOOP)
                            ) =>
                        {
                            continue;
                        }
                        Err(error) => return Err(source_error(&error)),
                    };
                    self.directory(root, entry, &facts)?;
                    self.below(root, opened, path, depth + 1)?;
                }
                fs::Kind::Symlink => {
                    let target = fs::read_link_at(directory.as_fd(), &name_c, MAX_PATH_BYTES)
                        .map_err(|error| source_error(&error))?;
                    // A link that changed into something else, or a target no path can be.
                    let Some(target) = target.filter(|target| !target.is_empty()) else {
                        continue;
                    };
                    let kind = SourceKind::Symlink {
                        target: LinkTarget(target),
                    };
                    self.add(root, entry, kind, None)?;
                }
                fs::Kind::Other => {}
            }
        }
        Ok(())
    }
}

/// Opens the file of `file` again: its root as the person named it, and everything below
/// without following a link.
fn reopen(roots: &[CString], file: &File) -> io::Result<OwnedFd> {
    let root = roots
        .get(file.root as usize)
        .ok_or(io::ErrorKind::NotFound)?;
    let Some(path) = &file.path else {
        return fs::open_path(root, false);
    };
    let components = path.components().map_err(|_| io::ErrorKind::NotFound)?;
    let (leaf, above) = components.split_last().ok_or(io::ErrorKind::NotFound)?;
    let mut directory = fs::open_path(root, true)?;
    for component in above {
        let name = CString::new(*component).map_err(|_| io::ErrorKind::NotFound)?;
        directory = fs::open_directory_at(directory.as_fd(), &name)?;
    }
    let leaf = CString::new(*leaf).map_err(|_| io::ErrorKind::NotFound)?;
    // O_NONBLOCK, so a FIFO that took the file's place cannot hold the open.
    let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK;
    fs::open_at(directory.as_fd(), &leaf, flags, 0)
}

/// Answers a `Pull`: writes the file from `offset` on a data stream of its own thread and
/// replies with the whole file's hash after the last byte.
pub(super) fn pull(
    host: &Arc<TransferHost>,
    caller: &super::Caller,
    id: wire::TransferId,
    entry: u32,
    offset: u64,
    reply: Reply,
) {
    let Some(transfer) = host.adopt(caller, id) else {
        return reply.send(Err(Error::NotFound));
    };
    let (host, connection) = (Arc::clone(host), caller.connection);
    let spawned = std::thread::Builder::new()
        .name("spaceterm-transfer-pull".into())
        .spawn(move || {
            let result = send(&host, &transfer, connection, entry, offset);
            reply.send(result.map(|hash| wire::Reply::Pulled { hash }));
        });
    // A reply that never reached its thread answers as unavailable when it drops.
    drop(spawned);
}

fn send(
    host: &TransferHost,
    transfer: &Arc<Transfer>,
    connection: [u8; 32],
    entry: u32,
    offset: u64,
) -> Result<wire::Hash, Error> {
    let (roots, file, opener) = {
        let state = transfer.state();
        let Body::Download(download) = &state.body else {
            return Err(Error::NotFound);
        };
        let file = download
            .files
            .get(entry as usize)
            .and_then(Option::as_ref)
            .ok_or(Error::NotFound)?;
        let file = File {
            root: file.root,
            path: file.path.clone(),
            size: file.size,
            source: file.source,
            stream: file.stream,
        };
        (download.roots.clone(), file, state.opener.clone())
    };
    if offset > file.size {
        return Err(Error::InvalidEntry);
    }
    let _stream = host.stream(transfer, connection)?;
    // A source that is gone, or no longer the file that was listed, changed.
    let source = reopen(&roots, &file).map_err(|error| match source_error(&error) {
        Error::NotPermitted => Error::NotPermitted,
        _ => Error::SourceChanged,
    })?;
    let unchanged = |source: &OwnedFd| {
        fs::facts(source.as_fd()).is_ok_and(|facts| {
            facts.kind == fs::Kind::File && source_token(host, &facts) == file.source
        })
    };
    if !unchanged(&source) {
        return Err(Error::SourceChanged);
    }
    let source_file = std::fs::File::from(source);
    // The data stream opens and names its item before the prefix is read, so a client that
    // resumes a large file sees its stream at once, and a data connection of its own never
    // waits out a long read for its `Pull`.
    let mut sink = match opener {
        Some(opener) => opener.open().ok_or(Error::Capacity)?,
        None => take_sink(host, transfer, file.stream, offset)?,
    };
    let header = StreamHeader {
        stream: file.stream,
        offset,
    };
    write_item_header(FrameKind::DownloadStream, &header, &mut sink)
        .map_err(|_| Error::Unavailable)?;
    // The bytes the client already has, hashed so the reply covers the whole file.
    let mut hasher = hash_prefix(&source_file, offset, transfer)?;
    let mut buffer = vec![0; CHUNK];
    let mut at = offset;
    while at < file.size {
        if transfer.cancelled() {
            return Err(Error::Cancelled);
        }
        let wanted = usize::try_from(file.size - at)
            .unwrap_or(usize::MAX)
            .min(CHUNK);
        let count = fs::read_at(&source_file, at, &mut buffer[..wanted])
            .map_err(|_| Error::SourceChanged)?;
        if count == 0 {
            return Err(Error::SourceChanged);
        }
        hasher.update(&buffer[..count]);
        sink.write_all(&buffer[..count])
            .map_err(|_| Error::Unavailable)?;
        at += count as u64;
    }
    let source = OwnedFd::from(source_file);
    if !unchanged(&source) {
        return Err(Error::SourceChanged);
    }
    sink.finish().map_err(|_| Error::Unavailable)?;
    Ok(wire::Hash::from_blake3(hasher.finalize().as_bytes()))
}

/// The hash state after exactly the first `offset` bytes of `file`.
fn hash_prefix(
    file: &std::fs::File,
    offset: u64,
    transfer: &Transfer,
) -> Result<blake3::Hasher, Error> {
    let mut hasher = blake3::Hasher::new();
    let mut buffer = vec![0; CHUNK];
    let mut at = 0;
    while at < offset {
        if transfer.cancelled() {
            return Err(Error::Cancelled);
        }
        let wanted = usize::try_from(offset - at)
            .unwrap_or(usize::MAX)
            .min(CHUNK);
        let count =
            fs::read_at(file, at, &mut buffer[..wanted]).map_err(|_| Error::SourceChanged)?;
        if count == 0 {
            return Err(Error::SourceChanged);
        }
        hasher.update(&buffer[..count]);
        at += count as u64;
    }
    Ok(hasher)
}

/// A data connection's sink that reports how its item ended to the thread serving the
/// connection.
struct Offered {
    sink: Option<Box<dyn DataSink>>,
    done: Arc<(Mutex<Option<bool>>, Condvar)>,
}

impl Offered {
    fn report(&self, whole: bool) {
        let mut done = self.done.0.lock().unwrap_or_else(|e| e.into_inner());
        done.get_or_insert(whole);
        self.done.1.notify_all();
    }
}

impl Write for Offered {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        match &mut self.sink {
            Some(sink) => sink.write(bytes),
            None => Err(io::ErrorKind::BrokenPipe.into()),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match &mut self.sink {
            Some(sink) => sink.flush(),
            None => Ok(()),
        }
    }
}

impl DataSink for Offered {
    fn finish(mut self: Box<Self>) -> io::Result<()> {
        let result = match self.sink.take() {
            Some(sink) => sink.finish(),
            None => Ok(()),
        };
        self.report(result.is_ok());
        result
    }
}

impl Drop for Offered {
    fn drop(&mut self) {
        self.report(false);
    }
}

/// A data connection of its own names the download file of `header` and offers `sink` for it.
/// Waits for the file's `Pull` to take the sink and to end. Returns whether the item ended
/// whole, so the connection may carry another.
pub(super) fn offer(
    host: &TransferHost,
    transfer: &Transfer,
    header: StreamHeader,
    sink: Box<dyn DataSink>,
) -> bool {
    let done = Arc::new((Mutex::new(None), Condvar::new()));
    let offered = Offered {
        sink: Some(sink),
        done: Arc::clone(&done),
    };
    let deadline = Instant::now() + SIDE_WAIT;
    let mut registry = host.registry();
    registry
        .sinks
        .insert(header.stream, (header.offset, Box::new(offered)));
    host.met.notify_all();
    while registry.sinks.contains_key(&header.stream) {
        let left = deadline.checked_duration_since(Instant::now());
        let Some(left) = left.filter(|_| !transfer.cancelled() && !host.stopping()) else {
            // No `Pull` came for it.
            let unused = registry.sinks.remove(&header.stream);
            drop(registry);
            drop(unused);
            return false;
        };
        registry = host
            .met
            .wait_timeout(registry, left)
            .unwrap_or_else(|e| e.into_inner())
            .0;
    }
    drop(registry);
    let mut finished = done.0.lock().unwrap_or_else(|e| e.into_inner());
    while finished.is_none() {
        finished = done.1.wait(finished).unwrap_or_else(|e| e.into_inner());
    }
    *finished == Some(true)
}

/// Takes the sink a data connection offered for `stream`, waiting [`SIDE_WAIT`] for it.
fn take_sink(
    host: &TransferHost,
    transfer: &Transfer,
    stream: StreamToken,
    offset: u64,
) -> Result<Box<dyn DataSink>, Error> {
    let deadline = Instant::now() + SIDE_WAIT;
    let mut registry = host.registry();
    loop {
        if let Some((offered, sink)) = registry.sinks.remove(&stream) {
            host.met.notify_all();
            drop(registry);
            // The connection and the `Pull` must mean the same bytes.
            return if offered == offset {
                Ok(sink)
            } else {
                Err(Error::InvalidEntry)
            };
        }
        if transfer.cancelled() || host.stopping() {
            return Err(Error::Cancelled);
        }
        let Some(left) = deadline.checked_duration_since(Instant::now()) else {
            return Err(Error::Unavailable);
        };
        registry = host
            .met
            .wait_timeout(registry, left)
            .unwrap_or_else(|e| e.into_inner())
            .0;
    }
}
