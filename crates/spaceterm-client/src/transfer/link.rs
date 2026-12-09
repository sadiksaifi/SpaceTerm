//! The routes of real connections: [`WorkLink`] carries the engine's requests on an admitted
//! work link, and file bytes on the link's own QUIC data streams or on account-local
//! connections of the Transfer lane.
use super::route::{
    DataError, DataPaths, DownloadStream, LinkFailure, ProgressSink, ReplySink, TransferLink,
    UploadStream,
};
use super::{Error, Request, StreamHeader, TransferId};
use crate::connection::data::{
    DataReader, DataTable, DataWriter, read_item_header, write_item_header,
};
use crate::connection::link::{CoreLink, LinkError, RequestError};
use crate::protocol::{Kind, Operation, Refusal, ReplyBody};
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How long an account-local data connection may make no progress before it counts as lost.
const SIDE_STALL: Duration = Duration::from_secs(60);

/// Opens one account-local data connection: dialed, admitted on the Transfer lane as the work
/// link's client, and blocking. [`DataError::Busy`] when SpaceTerm Core serves as many as it
/// allows.
pub type SideDial = dyn Fn() -> Result<UnixStream, DataError> + Send + Sync;

/// One admitted work link as the transfer engine uses it.
pub struct WorkLink {
    link: CoreLink,
    data: Arc<dyn DataPaths>,
}

impl WorkLink {
    /// For a link whose carrier has data streams of its own, as paired QUIC has.
    pub fn with_streams(link: CoreLink) -> Arc<dyn TransferLink> {
        let data = Arc::new(StreamPaths(link.data()));
        Arc::new(Self { link, data })
    }

    /// For an account-local link, whose data streams are connections that `dial` opens.
    pub fn with_connections(link: CoreLink, dial: Arc<SideDial>) -> Arc<dyn TransferLink> {
        Arc::new(Self {
            link,
            data: Arc::new(SidePaths {
                dial,
                stall: SIDE_STALL,
            }),
        })
    }
}

impl TransferLink for WorkLink {
    fn request(&self, request: Request, reply: ReplySink) {
        // The reply sink runs once: with the answer, or here when nothing was sent.
        let reply = Arc::new(Mutex::new(Some(reply)));
        let answer = Arc::clone(&reply);
        let sent = self
            .link
            .request_then(Operation::Transfer(request), move |result| {
                let taken = answer.lock().unwrap_or_else(|e| e.into_inner()).take();
                if let Some(reply) = taken {
                    reply(match result {
                        Ok(ReplyBody::Transfer(result)) => Ok(result),
                        // The reply exceeded what one reply may carry.
                        Err(RequestError::Refused(Refusal::Capacity)) => Ok(Err(Error::Capacity)),
                        Err(RequestError::Refused(Refusal::Unsupported)) => {
                            Err(LinkFailure::Unsupported)
                        }
                        Ok(_) | Err(RequestError::Refused(_)) => Ok(Err(Error::Unavailable)),
                        Err(RequestError::Link(error)) => Err(failure(error)),
                    });
                }
            });
        if let Err(error) = sent {
            let taken = reply.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(reply) = taken {
                reply(Err(failure(error)));
            }
        }
    }

    fn follow(&self, transfer: TransferId, progress: ProgressSink) {
        self.link.follow_transfer(transfer, progress);
    }

    fn unfollow(&self, transfer: TransferId) {
        self.link.unfollow_transfer(transfer);
    }

    fn data(&self) -> Arc<dyn DataPaths> {
        Arc::clone(&self.data)
    }
}

fn failure(error: LinkError) -> LinkFailure {
    match error {
        LinkError::Busy => LinkFailure::Busy,
        LinkError::Unsupported | LinkError::OutOfBounds => LinkFailure::Unsupported,
        _ => LinkFailure::Lost,
    }
}

/// The data streams of a link's own carrier. `None` when the link has none.
struct StreamPaths(Option<DataTable>);

impl DataPaths for StreamPaths {
    fn open_upload(&self) -> Result<Box<dyn UploadStream>, DataError> {
        let table = self.0.as_ref().ok_or(DataError::Lost)?;
        match table.open() {
            Some(writer) => Ok(Box::new(StreamUpload(writer))),
            None if table.is_closed() => Err(DataError::Lost),
            None => Err(DataError::Busy),
        }
    }

    fn receive(
        &self,
        header: StreamHeader,
        deadline: Instant,
    ) -> Result<Box<dyn DownloadStream>, DataError> {
        let table = self.0.clone().ok_or(DataError::Lost)?;
        if table.is_closed() {
            return Err(DataError::Lost);
        }
        Ok(Box::new(StreamDownload {
            table,
            header,
            deadline,
            reader: None,
        }))
    }
}

struct StreamUpload(DataWriter);

impl UploadStream for StreamUpload {
    fn begin(&mut self, header: StreamHeader) -> Result<(), DataError> {
        write_item_header(Kind::UploadStream, &header, &mut self.0).map_err(|_| DataError::Lost)
    }

    fn write(&mut self, bytes: &[u8]) -> Result<(), DataError> {
        self.0.write_all(bytes).map_err(|_| DataError::Lost)
    }

    fn finish(self: Box<Self>) -> Result<(), DataError> {
        self.0.finish().map_err(|_| DataError::Lost)
    }
}

/// The stream SpaceTerm Core opens for one `Pull`, taken at the first read.
struct StreamDownload {
    table: DataTable,
    header: StreamHeader,
    deadline: Instant,
    reader: Option<DataReader>,
}

impl StreamDownload {
    /// The item's stream, taken when SpaceTerm Core opened it.
    fn reader(&mut self) -> Result<&mut DataReader, DataError> {
        if self.reader.is_none() {
            let arrived = self
                .table
                .receive(Kind::DownloadStream, self.header, self.deadline)
                .ok_or(if self.table.is_closed() {
                    DataError::Lost
                } else {
                    DataError::TimedOut
                })?;
            self.reader = Some(arrived);
        }
        self.reader.as_mut().ok_or(DataError::Lost)
    }
}

impl DownloadStream for StreamDownload {
    fn read(&mut self, into: &mut [u8]) -> Result<usize, DataError> {
        self.reader()?.read(into).map_err(|_| DataError::Lost)
    }

    fn done(mut self: Box<Self>) {
        // SpaceTerm Core ends the stream after the item. Reading that end, instead of dropping
        // the stream before it, keeps SpaceTerm Core from taking the item for abandoned. An
        // item without bytes still has its stream.
        if let Ok(reader) = self.reader() {
            let _ = reader.read(&mut [0]);
        }
    }
}

/// Account-local data connections.
struct SidePaths {
    dial: Arc<SideDial>,
    /// How long a connection may make no progress, [`SIDE_STALL`] outside tests.
    stall: Duration,
}

impl SidePaths {
    fn dial(&self) -> Result<UnixStream, DataError> {
        let stream = (self.dial)()?;
        // A socket whose peer already closed takes no option; its reads and writes end at once.
        let _ = stream.set_read_timeout(Some(self.stall));
        let _ = stream.set_write_timeout(Some(self.stall));
        Ok(stream)
    }
}

impl DataPaths for SidePaths {
    fn open_upload(&self) -> Result<Box<dyn UploadStream>, DataError> {
        Ok(Box::new(SideUpload(self.dial()?)))
    }

    fn receive(
        &self,
        header: StreamHeader,
        _deadline: Instant,
    ) -> Result<Box<dyn DownloadStream>, DataError> {
        let mut stream = self.dial()?;
        // The connection names the file with an upload header, and SpaceTerm Core answers on
        // it with the download header and the bytes once the `Pull` arrives.
        write_item_header(Kind::UploadStream, &header, &mut stream).map_err(|_| DataError::Lost)?;
        // Until the first byte SpaceTerm Core bounds the wait itself: it ends the connection
        // when no `Pull` comes in time, and it hashes the prefix the client holds, which takes
        // as long as the disk needs, before it sends the bytes or ends the item. The stall
        // timer measures only the bytes.
        let _ = stream.set_read_timeout(None);
        Ok(Box::new(SideDownload {
            stream,
            header,
            begun: false,
            stall: Some(self.stall),
        }))
    }
}

struct SideUpload(UnixStream);

impl UploadStream for SideUpload {
    fn begin(&mut self, header: StreamHeader) -> Result<(), DataError> {
        write_item_header(Kind::UploadStream, &header, &mut self.0).map_err(|_| DataError::Lost)
    }

    fn write(&mut self, bytes: &[u8]) -> Result<(), DataError> {
        self.0.write_all(bytes).map_err(|_| DataError::Lost)
    }

    fn finish(self: Box<Self>) -> Result<(), DataError> {
        self.0
            .shutdown(std::net::Shutdown::Write)
            .map_err(|_| DataError::Lost)
    }
}

struct SideDownload {
    stream: UnixStream,
    header: StreamHeader,
    begun: bool,
    /// The stall timer that starts with the first byte.
    stall: Option<Duration>,
}

impl SideDownload {
    /// Reads the header SpaceTerm Core answers with once the `Pull` arrived.
    fn begin(&mut self) -> Result<(), DataError> {
        if !self.begun {
            match read_item_header(Kind::DownloadStream, &mut self.stream) {
                Ok(Some(header)) if header == self.header => self.begun = true,
                _ => return Err(DataError::Lost),
            }
        }
        Ok(())
    }
}

impl DownloadStream for SideDownload {
    fn read(&mut self, into: &mut [u8]) -> Result<usize, DataError> {
        self.begin()?;
        loop {
            match self.stream.read(into) {
                Ok(count) => {
                    if let Some(stall) = self.stall.take() {
                        let _ = self.stream.set_read_timeout(Some(stall));
                    }
                    return Ok(count);
                }
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => return Err(DataError::Lost),
            }
        }
    }

    fn done(mut self: Box<Self>) {
        // An item without bytes still has its header, which SpaceTerm Core must be able to
        // write before the connection closes.
        let _ = self.begin();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transfer::StreamToken;

    #[test]
    fn a_side_download_waits_out_the_prefix_hash_and_then_times_its_bytes() {
        let stall = Duration::from_millis(100);
        let (client, core) = UnixStream::pair().unwrap();
        let client = Mutex::new(Some(client));
        let paths = SidePaths {
            dial: Arc::new(move || client.lock().unwrap().take().ok_or(DataError::Lost)),
            stall,
        };
        let header = StreamHeader {
            stream: StreamToken([3; 16]),
            offset: 5,
        };
        let mut download = paths.receive(header, Instant::now()).unwrap();
        let serving = std::thread::spawn(move || {
            let mut core = core;
            let named = read_item_header(Kind::UploadStream, &mut core).unwrap();
            assert_eq!(named, Some(header));
            write_item_header(Kind::DownloadStream, &header, &mut core).unwrap();
            // SpaceTerm Core hashes the prefix the client holds, for longer than the stall.
            std::thread::sleep(stall * 4);
            core.write_all(b"bytes").unwrap();
            // Then the bytes stop.
            std::thread::sleep(stall * 4);
        });
        let mut buffer = [0; 5];
        let mut read = 0;
        while read < buffer.len() {
            read += download.read(&mut buffer[read..]).unwrap();
        }
        assert_eq!(&buffer, b"bytes");
        // Once bytes flow, a stall ends the stream.
        assert_eq!(download.read(&mut buffer).err(), Some(DataError::Lost));
        serving.join().unwrap();
    }
}
