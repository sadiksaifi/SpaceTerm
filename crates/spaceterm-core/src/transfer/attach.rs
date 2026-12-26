//! How connections reach the [`TransferHost`].
//!
//! - A work connection whose version carries Transfers hands its `Operation::Transfer`
//!   requests over through [`ConnectionTransfers`] and receives progress on its outbox. On a
//!   carrier with data streams of its own, the client's upload streams are served from the
//!   connection's [`DataTable`], and each `Pull` opens a download stream on it.
//! - An account-local data connection, admitted on the Transfer lane, is one data stream:
//!   [`serve_side`] serves it on its own thread until it ends. These connections have their
//!   own budget, [`TransferSlots`], apart from the work connections'.
use super::{Caller, DataSink, ProgressSink, Reply, StreamOpener, TransferHost};
use crate::connection::outbox::Outbox;
use crate::connection::service::Peer;
use spaceterm_client::connection::data::{DataReader, DataTable, DataWriter};
use spaceterm_protocol::protocol::limits::STALL_AFTER;
use spaceterm_protocol::transfer as wire;
use std::io;
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// Account-local data connections served at once: the data streams of four clients that each
/// run as many as SpaceTerm Core advertises.
pub(crate) const MAX_TRANSFER_CONNECTIONS: usize = 16;

/// One work connection's way to the Transfer host. Dropping it ends the connection's data
/// streams and tells the host that the connection is gone.
pub(crate) struct ConnectionTransfers {
    host: Arc<TransferHost>,
    caller: Caller,
    table: Option<DataTable>,
}

struct OutboxProgress(Outbox);

impl ProgressSink for OutboxProgress {
    fn progress(&self, progress: wire::Progress) {
        // Progress only feeds a display, so a connection that takes none loses nothing.
        let _ = self.0.transfer_progress(progress);
    }
}

struct TableOpener(DataTable);

impl StreamOpener for TableOpener {
    fn open(&self) -> Option<Box<dyn DataSink>> {
        Some(Box::new(TableSink(self.0.open()?)))
    }
}

struct TableSink(DataWriter);

impl io::Write for TableSink {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

impl DataSink for TableSink {
    fn finish(self: Box<Self>) -> io::Result<()> {
        self.0.finish()
    }
}

impl ConnectionTransfers {
    /// For the work connection of `peer`. `table` holds the data streams of a carrier that
    /// has its own; without one the client opens every data stream as a connection.
    pub(crate) fn new(
        host: Arc<TransferHost>,
        peer: &Peer,
        outbox: &Outbox,
        table: Option<DataTable>,
    ) -> Self {
        let caller = Caller {
            client: peer.client,
            connection: peer.connection,
            progress: Some(Arc::new(OutboxProgress(outbox.clone()))),
            opener: table
                .clone()
                .map(|table| Arc::new(TableOpener(table)) as Arc<dyn StreamOpener>),
        };
        if let Some(table) = &table {
            outbox.carry(table.clone());
        }
        Self {
            host,
            caller,
            table,
        }
    }

    pub(crate) fn request(&self, request: wire::Request, reply: Reply) {
        self.host.request(&self.caller, request, reply);
    }

    pub(crate) fn table(&self) -> Option<&DataTable> {
        self.table.as_ref()
    }

    /// Serves a data stream the client opened, on a thread of its own. Never blocks.
    pub(crate) fn serve(&self, mut reader: DataReader) {
        let (host, caller) = (Arc::clone(&self.host), self.caller.clone());
        // A stream whose thread cannot start is dropped, which abandons it.
        let _ = std::thread::Builder::new()
            .name("spaceterm-transfer-stream".into())
            .spawn(move || host.serve_stream(&caller, &mut reader, None));
    }
}

impl Drop for ConnectionTransfers {
    fn drop(&mut self) {
        if let Some(table) = &self.table {
            table.close();
        }
        self.host.disconnected(self.caller.connection);
    }
}

/// The budget of account-local data connections.
#[derive(Clone, Default)]
pub(crate) struct TransferSlots(Arc<AtomicUsize>);

/// One data connection's place in the budget, free again when it drops.
pub(crate) struct TransferSlot(Arc<AtomicUsize>);

impl TransferSlots {
    /// A place for one more data connection, or `None` at [`MAX_TRANSFER_CONNECTIONS`].
    pub(crate) fn acquire(&self) -> Option<TransferSlot> {
        self.0
            .try_update(Ordering::AcqRel, Ordering::Acquire, |held| {
                (held < MAX_TRANSFER_CONNECTIONS).then_some(held + 1)
            })
            .ok()
            .map(|_| TransferSlot(Arc::clone(&self.0)))
    }
}

impl Drop for TransferSlot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Writes download items to an account-local data connection. An item that ends cut closes
/// the connection, so its reader never takes it for whole.
struct SideSink {
    stream: UnixStream,
    finished: bool,
    /// Tells the serving thread that the connection carries nothing more.
    cut: Arc<AtomicBool>,
}

impl io::Write for SideSink {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        io::Write::write(&mut self.stream, bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl DataSink for SideSink {
    fn finish(mut self: Box<Self>) -> io::Result<()> {
        self.finished = true;
        Ok(())
    }
}

impl Drop for SideSink {
    fn drop(&mut self) {
        if !self.finished {
            self.cut.store(true, Ordering::Release);
            let _ = self.stream.shutdown(std::net::Shutdown::Both);
        }
    }
}

/// Serves one account-local data connection of `client` until it ends. A read or a write that
/// makes no progress for [`STALL_AFTER`] ends it, and the partial files stay.
pub(crate) fn serve_side(host: &TransferHost, client: [u8; 32], stream: UnixStream) {
    if stream.set_nonblocking(false).is_err() {
        return;
    }
    // A socket whose client already closed takes no option. What it sent is still read.
    let _ = stream.set_read_timeout(Some(STALL_AFTER));
    let _ = stream.set_write_timeout(Some(STALL_AFTER));
    let Ok(connection) = crate::protocol::random() else {
        return;
    };
    let caller = Caller {
        client,
        connection,
        progress: None,
        opener: None,
    };
    let cut = Arc::new(AtomicBool::new(false));
    let mut output = || {
        let stream = stream.try_clone().ok()?;
        Some(Box::new(SideSink {
            stream,
            finished: false,
            cut: Arc::clone(&cut),
        }) as Box<dyn DataSink>)
    };
    let mut input = &stream;
    host.serve_stream(&caller, &mut input, Some(&mut output));
    // What the client still sent is read before the close, which would reset the connection
    // otherwise and could cost the client the last bytes of a download.
    if !cut.load(Ordering::Acquire) {
        let _ = stream.shutdown(std::net::Shutdown::Write);
        use std::os::fd::AsRawFd;
        crate::connection::io::discard_unread(stream.as_raw_fd());
    }
}
