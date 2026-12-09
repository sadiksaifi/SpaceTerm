//! A host's Transfers for another crate's tests, which serve their connections in process
//! and so never pass the host that attaches Transfers to them.
use super::{Limits, SystemClock, SystemSpace, TransferHost};
use crate::CoreError;
use crate::connection::admitted::AdmittedConnection;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::Arc;

/// Upload Staging and the Transfers of one test host. Dropping it stops them.
pub struct HostTransfers(Arc<TransferHost>);

impl HostTransfers {
    /// Opens Upload Staging at `uploads`, as a host does when it starts.
    pub fn open(uploads: &Path) -> Result<Self, CoreError> {
        TransferHost::open(
            uploads,
            Arc::new(SystemClock),
            Arc::new(SystemSpace),
            Limits::default(),
        )
        .map(Self)
    }

    /// Lets `connection` answer Transfer requests when its work version carries them, as a
    /// host does for a connection whose carrier has no data streams of its own.
    pub fn attach(&self, connection: AdmittedConnection) -> AdmittedConnection {
        let outbox = connection.outbox().clone();
        if !crate::protocol::version::transfers(outbox.work()) {
            return connection;
        }
        let peer = *connection.peer();
        connection.with_transfers(super::ConnectionTransfers::new(
            Arc::clone(&self.0),
            &peer,
            &outbox,
            None,
        ))
    }

    /// Serves `stream` as one data connection of `client` on the Transfer lane, on a thread
    /// of its own, until it ends.
    pub fn serve_data_connection(&self, client: [u8; 32], stream: UnixStream) {
        let host = Arc::clone(&self.0);
        let _ = std::thread::Builder::new()
            .name("spaceterm-transfer-side".into())
            .spawn(move || super::serve_side(&host, client, stream));
    }
}

impl Drop for HostTransfers {
    fn drop(&mut self) {
        self.0.stop();
    }
}
