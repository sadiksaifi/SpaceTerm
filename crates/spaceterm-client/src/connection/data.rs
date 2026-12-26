//! Transfer data streams: the file bytes of a Transfer (ADR 0070), which never travel in work
//! frames.
//!
//! A data stream carries one or more items back to back. Each item is a header frame, a
//! [`StreamHeader`] as [`Kind::UploadStream`] from a client or [`Kind::DownloadStream`] from
//! SpaceTerm Core, then exactly as many raw bytes as the file's size less the header's offset.
//! The next header or the stream's end follows. [`read_item_header`] and [`write_item_header`]
//! are the framing for every carrier.
//!
//! How a carrier moves data streams:
//!
//! - **Paired QUIC.** Each data stream is a one-way QUIC stream of its own, so file bytes
//!   never hold up a work frame. A client opens upload streams, and SpaceTerm Core opens a
//!   download stream for each `Pull`. The carrier implements [`DataStreams`], and a
//!   [`DataTable`] moves bytes between it and the threads that read and write files.
//! - **Account-local IPC.** Each data stream is a second connection on the same socket,
//!   admitted on the Transfer lane. Its two ends read and write the socket directly, with
//!   this module's framing. The client names a download file on it with an upload header, and
//!   SpaceTerm Core answers with the download header and the bytes once the `Pull` arrives.
//!
//! The connection's I/O thread never blocks: it calls [`DataTable::pump`] each turn, which
//! moves what the carrier and the bounded pipes allow. A [`DataReader`] and a [`DataWriter`]
//! block, so only worker threads use them.
use super::Wake;
use crate::protocol::frame::{self, Kind};
use crate::protocol::limits;
use crate::transfer::StreamHeader;
use std::collections::VecDeque;
use std::io;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Instant;

/// Data streams each end of a connection may have open at once. SpaceTerm Core advertises it as
/// `Capabilities::parallel_streams`, and a client allows SpaceTerm Core as many.
pub const MAX_DATA_STREAMS: usize = 4;
/// Bytes one data stream holds between the I/O thread and its worker.
const PIPE_BYTES: usize = 1024 * 1024;
/// Bytes the I/O thread moves at once.
const CHUNK: usize = 64 * 1024;
/// Bytes one stream moves in one [`DataTable::pump`], so a fast stream never keeps the I/O
/// thread from its frames.
const TURN_BYTES: usize = 1024 * 1024;

/// Names one data stream of a carrier.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DataStream(pub u64);

/// What a carrier with data streams of its own offers the connection's I/O thread. No call
/// blocks. A carrier refuses the peer's data streams as a protocol violation until
/// [`DataStreams::enable`].
pub trait DataStreams {
    /// Lets the peer open `limit` data streams at once and gives the connection the credit to
    /// hold them without ever taking credit from its work frames. Call it once, after an
    /// admission on the Work lane.
    fn enable(&mut self, limit: usize);
    /// The next data stream the peer opened.
    fn accept(&mut self) -> Option<DataStream>;
    /// Appends at most `max` bytes of `stream` to `into`.
    fn read(&mut self, stream: DataStream, into: &mut Vec<u8>, max: usize) -> DataRead;
    /// Opens a data stream to the peer. `None` while the peer allows no further stream.
    fn open(&mut self) -> Option<DataStream>;
    /// Writes a prefix of `bytes` to `stream`.
    fn write(&mut self, stream: DataStream, bytes: &[u8]) -> DataWrite;
    /// Ends a stream this end opened, after its last byte.
    fn finish(&mut self, stream: DataStream);
    /// Abandons a stream: the peer learns that this end reads or writes it no further.
    fn abandon(&mut self, stream: DataStream);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DataRead {
    /// At least one byte was appended.
    Bytes,
    /// Nothing arrived yet.
    Blocked,
    /// The peer ended the stream after its last byte.
    Ended,
    /// The peer abandoned the stream.
    Abandoned,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DataWrite {
    Wrote(usize),
    /// The peer's credit or the network allows no byte now.
    Blocked,
    /// The peer abandoned the stream.
    Abandoned,
}

/// Reads the header frame before a data stream's next item. `None` at the stream's end. A
/// frame of another kind, or one that is no header, is `InvalidData`.
pub fn read_item_header(kind: Kind, input: &mut dyn io::Read) -> io::Result<Option<StreamHeader>> {
    let mut bytes = vec![0; limits::HEADER_BYTES];
    let mut filled = 0;
    while filled < bytes.len() {
        match input.read(&mut bytes[filled..]) {
            Ok(0) if filled == 0 => return Ok(None),
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(count) => filled += count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    let length = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
    if length == 0 || length - 1 > kind.max_message() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    bytes.resize(4 + length, 0);
    input.read_exact(&mut bytes[limits::HEADER_BYTES..])?;
    match frame::decode_stream_header(kind, &bytes) {
        Ok(Some((header, _))) => Ok(Some(header)),
        _ => Err(io::ErrorKind::InvalidData.into()),
    }
}

/// Writes the header frame before an item. Exactly the item's bytes must follow it.
pub fn write_item_header(
    kind: Kind,
    header: &StreamHeader,
    output: &mut dyn io::Write,
) -> io::Result<()> {
    let frame = frame::encode_stream_header(kind, header)
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    output.write_all(&frame)
}

/// The bytes of one data stream on their way between the I/O thread and a worker.
struct Pipe {
    state: Mutex<PipeState>,
    changed: Condvar,
}

#[derive(Default)]
struct PipeState {
    bytes: VecDeque<u8>,
    /// The writing side wrote its last byte.
    ended: bool,
    /// The reading side took the last byte and the carrier ended the stream.
    delivered: bool,
    /// One side abandoned the stream, or the connection ended.
    broken: bool,
    /// The I/O thread waits for the worker: for room on a stream it reads, for bytes on one
    /// it writes.
    waiting: bool,
}

impl Pipe {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::default(),
            changed: Condvar::new(),
        })
    }

    fn state(&self) -> MutexGuard<'_, PipeState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn break_off(&self) {
        self.state().broken = true;
        self.changed.notify_all();
    }
}

/// The data streams of one connection, shared by its I/O thread and its workers.
#[derive(Clone)]
pub struct DataTable {
    shared: Arc<Shared>,
}

struct Shared {
    state: Mutex<TableState>,
    /// A stream the peer opened arrived, or the table closed.
    arrived: Condvar,
    wake: Arc<dyn Wake>,
}

#[derive(Default)]
struct TableState {
    closed: bool,
    incoming: Vec<(DataStream, Arc<Pipe>)>,
    /// Streams this end writes. One without a carrier stream still waits for the peer's
    /// credit to open it.
    outgoing: Vec<(Option<DataStream>, Arc<Pipe>)>,
    /// Streams the peer opened that no worker took yet.
    accepted: VecDeque<DataReader>,
    /// Streams the peer opened whose first header a worker read on its way to its own stream,
    /// oldest first.
    named: VecDeque<(StreamHeader, DataReader)>,
}

impl DataTable {
    /// A table whose workers ring `wake` when the I/O thread has something to move.
    pub fn new(wake: Arc<dyn Wake>) -> Self {
        Self {
            shared: Arc::new(Shared {
                state: Mutex::default(),
                arrived: Condvar::new(),
                wake,
            }),
        }
    }

    fn state(&self) -> MutexGuard<'_, TableState> {
        self.shared.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Opens a data stream to the peer, which this end may write at once: the bytes wait
    /// until the peer's credit lets the stream open. `None` when this end already writes
    /// [`MAX_DATA_STREAMS`] or the connection ended.
    pub fn open(&self) -> Option<DataWriter> {
        let pipe = Pipe::new();
        {
            let mut state = self.state();
            if state.closed || state.outgoing.len() >= MAX_DATA_STREAMS {
                return None;
            }
            state.outgoing.push((None, Arc::clone(&pipe)));
        }
        self.shared.wake.wake();
        Some(DataWriter {
            pipe,
            wake: Arc::clone(&self.shared.wake),
            finished: false,
        })
    }

    /// Whether the connection ended, so nothing more opens or arrives.
    pub fn is_closed(&self) -> bool {
        self.state().closed
    }

    /// The next data stream the peer opened, waiting until `deadline` for one. `None` at the
    /// deadline or once the connection ended. For an end that takes the peer's streams itself
    /// instead of in [`Self::pump`]'s callback.
    pub fn accept(&self, deadline: Instant) -> Option<DataReader> {
        let mut state = self.state();
        loop {
            if let Some(reader) = state.accepted.pop_front() {
                return Some(reader);
            }
            let left = deadline.checked_duration_since(Instant::now())?;
            if state.closed {
                return None;
            }
            state = self
                .shared
                .arrived
                .wait_timeout(state, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    /// The stream the peer opened whose first item is `header`, positioned after that header
    /// frame of `kind`, waiting until `deadline` for it. `None` at the deadline or once the
    /// connection ended. Several workers may wait at once, each for its own stream: whoever
    /// takes a stream reads its header and leaves it for the worker that asked for it. A
    /// stream with the same token and another offset answers an earlier request and is
    /// abandoned.
    pub fn receive(
        &self,
        kind: Kind,
        header: StreamHeader,
        deadline: Instant,
    ) -> Option<DataReader> {
        let mut state = self.state();
        loop {
            while let Some(index) = state
                .named
                .iter()
                .position(|(named, _)| named.stream == header.stream)
            {
                let (named, reader) = state.named.remove(index)?;
                if named.offset == header.offset {
                    return Some(reader);
                }
            }
            if state.closed {
                return None;
            }
            if let Some(mut reader) = state.accepted.pop_front() {
                drop(state);
                // The header is the stream's first bytes, so this read ends with them or
                // with the stream.
                let named = read_item_header(kind, &mut reader);
                state = self.state();
                if let Ok(Some(named)) = named {
                    // Streams nobody asks for any more make room for those that follow.
                    if state.named.len() >= 2 * MAX_DATA_STREAMS {
                        state.named.pop_front();
                    }
                    state.named.push_back((named, reader));
                    self.shared.arrived.notify_all();
                }
                continue;
            }
            let left = deadline.checked_duration_since(Instant::now())?;
            state = self
                .shared
                .arrived
                .wait_timeout(state, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    /// Moves what the carrier and the pipes allow, on the I/O thread. Each stream the peer
    /// opened goes to `incoming`, which must not block; without one it waits for
    /// [`Self::accept`]. Returns the bytes that arrived from the peer, and whether a stream
    /// stopped at its bound for this turn, so the caller should run another turn without
    /// waiting. A closed table moves nothing and takes no stream.
    pub fn pump(
        &self,
        streams: &mut dyn DataStreams,
        mut incoming: Option<&mut dyn FnMut(DataReader)>,
    ) -> (usize, bool) {
        let mut state = self.state();
        if state.closed {
            return (0, false);
        }
        while let Some(stream) = streams.accept() {
            let pipe = Pipe::new();
            state.incoming.push((stream, Arc::clone(&pipe)));
            let reader = DataReader {
                pipe,
                wake: Arc::clone(&self.shared.wake),
            };
            match incoming.as_mut() {
                Some(incoming) => incoming(reader),
                // A peer that opens streams faster than this end takes them has the rest
                // abandoned, so streams that already ended never pile up here.
                None if state.accepted.len() >= 2 * MAX_DATA_STREAMS => drop(reader),
                None => {
                    state.accepted.push_back(reader);
                    self.shared.arrived.notify_all();
                }
            }
        }
        let (mut received, mut more) = (0, false);
        let mut chunk = Vec::with_capacity(CHUNK);
        state.incoming.retain(|(stream, pipe)| {
            let mut moved = 0;
            loop {
                let mut piped = pipe.state();
                if piped.broken {
                    streams.abandon(*stream);
                    return false;
                }
                let room = PIPE_BYTES.saturating_sub(piped.bytes.len());
                if room == 0 {
                    piped.waiting = true;
                    return true;
                }
                if moved >= TURN_BYTES {
                    more = true;
                    return true;
                }
                chunk.clear();
                match streams.read(*stream, &mut chunk, room.min(CHUNK)) {
                    DataRead::Bytes => {
                        moved += chunk.len();
                        received += chunk.len();
                        piped.bytes.extend(&chunk);
                        pipe.changed.notify_all();
                    }
                    DataRead::Blocked => return true,
                    DataRead::Ended => {
                        piped.ended = true;
                        pipe.changed.notify_all();
                        return false;
                    }
                    DataRead::Abandoned => {
                        piped.broken = true;
                        pipe.changed.notify_all();
                        return false;
                    }
                }
            }
        });
        state.outgoing.retain_mut(|(stream, pipe)| {
            let mut piped = pipe.state();
            if piped.broken {
                if let Some(stream) = stream {
                    streams.abandon(*stream);
                }
                return false;
            }
            if stream.is_none() {
                *stream = streams.open();
            }
            let Some(stream) = *stream else {
                return true;
            };
            let mut moved = 0;
            loop {
                if piped.bytes.is_empty() {
                    if piped.ended {
                        streams.finish(stream);
                        piped.delivered = true;
                        pipe.changed.notify_all();
                        return false;
                    }
                    piped.waiting = true;
                    return true;
                }
                if moved >= TURN_BYTES {
                    more = true;
                    return true;
                }
                let (front, _) = piped.bytes.as_slices();
                let offered = &front[..front.len().min(CHUNK)];
                match streams.write(stream, offered) {
                    DataWrite::Wrote(count) => {
                        moved += count;
                        piped.bytes.drain(..count);
                        pipe.changed.notify_all();
                    }
                    DataWrite::Blocked => return true,
                    DataWrite::Abandoned => {
                        piped.broken = true;
                        pipe.changed.notify_all();
                        return false;
                    }
                }
            }
        });
        (received, more)
    }

    /// The connection ended: every reader and writer fails, and nothing more opens.
    pub fn close(&self) {
        let mut state = self.state();
        state.closed = true;
        for (_, pipe) in state.incoming.drain(..) {
            pipe.break_off();
        }
        for (_, pipe) in state.outgoing.drain(..) {
            pipe.break_off();
        }
        state.accepted.clear();
        state.named.clear();
        self.shared.arrived.notify_all();
    }
}

/// The reading end of a data stream the peer opened. Reads block until bytes arrive, and
/// return `Ok(0)` once the peer ended the stream after its last byte. A stream the peer
/// abandoned, or whose connection ended, fails with `ConnectionAborted`. Dropping the reader
/// abandons the stream.
pub struct DataReader {
    pipe: Arc<Pipe>,
    wake: Arc<dyn Wake>,
}

impl io::Read for DataReader {
    fn read(&mut self, into: &mut [u8]) -> io::Result<usize> {
        if into.is_empty() {
            return Ok(0);
        }
        let mut piped = self.pipe.state();
        loop {
            if !piped.bytes.is_empty() {
                let count = io::Read::read(&mut piped.bytes, into)?;
                if std::mem::take(&mut piped.waiting) {
                    self.wake.wake();
                }
                return Ok(count);
            }
            if piped.ended {
                return Ok(0);
            }
            if piped.broken {
                return Err(io::ErrorKind::ConnectionAborted.into());
            }
            piped = self
                .pipe
                .changed
                .wait(piped)
                .unwrap_or_else(|e| e.into_inner());
        }
    }
}

impl Drop for DataReader {
    fn drop(&mut self) {
        let mut piped = self.pipe.state();
        if !piped.ended {
            piped.broken = true;
            drop(piped);
            self.wake.wake();
        }
    }
}

/// The writing end of a data stream this end opened. Writes block while the pipe is full, and
/// fail with `BrokenPipe` once the peer abandoned the stream or the connection ended.
/// [`DataWriter::finish`] ends the stream; dropping the writer without it abandons the stream,
/// so the peer never takes a cut item for a whole one.
pub struct DataWriter {
    pipe: Arc<Pipe>,
    wake: Arc<dyn Wake>,
    finished: bool,
}

impl DataWriter {
    /// Ends the stream after its last byte, and waits until the carrier took every byte.
    pub fn finish(mut self) -> io::Result<()> {
        self.finished = true;
        let mut piped = self.pipe.state();
        piped.ended = true;
        piped.waiting = false;
        self.wake.wake();
        loop {
            if piped.delivered {
                return Ok(());
            }
            if piped.broken {
                return Err(io::ErrorKind::BrokenPipe.into());
            }
            piped = self
                .pipe
                .changed
                .wait(piped)
                .unwrap_or_else(|e| e.into_inner());
        }
    }
}

impl io::Write for DataWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.is_empty() {
            return Ok(0);
        }
        let mut piped = self.pipe.state();
        loop {
            if piped.broken {
                return Err(io::ErrorKind::BrokenPipe.into());
            }
            let room = PIPE_BYTES.saturating_sub(piped.bytes.len());
            if room > 0 {
                let count = room.min(bytes.len());
                piped.bytes.extend(&bytes[..count]);
                if std::mem::take(&mut piped.waiting) {
                    self.wake.wake();
                }
                return Ok(count);
            }
            piped = self
                .pipe
                .changed
                .wait(piped)
                .unwrap_or_else(|e| e.into_inner());
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for DataWriter {
    fn drop(&mut self) {
        if !self.finished {
            self.pipe.state().broken = true;
            self.wake.wake();
        }
    }
}

#[cfg(test)]
mod tests;
