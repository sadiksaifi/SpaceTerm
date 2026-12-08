//! How the transfer engine reaches SpaceTerm Core. A route implements these traits over one
//! Machine's connections: paired QUIC, whose data streams are its own one-way streams, or
//! account-local IPC, whose data streams are short-lived side connections on the Transfer lane.
use super::{Error, Progress, Reply, Request, StreamHeader, TransferId};
use crate::CoreError;
use std::sync::Arc;
use std::time::Instant;

/// One Machine's way to a live link.
pub trait TransferRoute: Send + Sync {
    /// The live work link, opening a new one when the last one ended. Waits at most until
    /// `deadline`. The engine calls it again after a link reports [`LinkFailure::Lost`].
    fn connect(&self, deadline: Instant) -> Result<Arc<dyn TransferLink>, CoreError>;
}

/// What a transfer request came back with: SpaceTerm Core's reply or typed refusal, or why the
/// link could not carry it.
pub type Answer = Result<Result<Reply, Error>, LinkFailure>;

/// Receives one [`Answer`], exactly once. It may run on the link's I/O thread and never blocks.
pub type ReplySink = Box<dyn FnOnce(Answer) + Send>;

/// Receives every `CoreMessage::TransferProgress` for one transfer. It may run on the link's
/// I/O thread and never blocks.
pub type ProgressSink = Box<dyn Fn(Progress) + Send + Sync>;

/// One admitted work connection that carries Transfers.
pub trait TransferLink: Send + Sync {
    /// Sends `Operation::Transfer(request)`. `reply` receives `ReplyBody::Transfer`, or
    /// [`LinkFailure::Lost`] when the link ends first.
    fn request(&self, request: Request, reply: ReplySink);
    /// Delivers the progress SpaceTerm Core pushes for `transfer` to `progress`, replacing an
    /// earlier sink for it, until [`TransferLink::unfollow`] or the link ends.
    fn follow(&self, transfer: TransferId, progress: ProgressSink);
    fn unfollow(&self, transfer: TransferId);
    /// The data streams of this link.
    fn data(&self) -> Arc<dyn DataPaths>;
}

/// Why a link did not carry a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkFailure {
    /// The link ended. The engine reconnects through [`TransferRoute::connect`] and resumes.
    Lost,
    /// The link's selected work protocol has no Transfers, or SpaceTerm Core refused the
    /// operation as unsupported.
    Unsupported,
    /// The link stays usable but has too many requests in flight. The engine retries shortly.
    Busy,
}

/// Data streams carry file bytes, never work frames. Each stream carries one or more items back
/// to back: a header frame naming a [`StreamHeader`], then exactly the file's size minus the
/// header's offset in raw bytes, then the next header or the end. Errors never travel on a data
/// stream: SpaceTerm Core reports them in replies.
pub trait DataPaths: Send + Sync {
    /// Opens a new upload data stream: a label-3 QUIC stream, or a Transfer-lane side
    /// connection. Blocks at most a few seconds.
    fn open_upload(&self) -> Result<Box<dyn UploadStream>, DataError>;
    /// Takes the download stream for the item `header` names, before the engine sends the
    /// item's `Pull`, and returns without waiting for SpaceTerm Core. On QUIC SpaceTerm Core
    /// opens the stream in answer to the `Pull`, and the first read waits for it at most until
    /// `deadline`. Over IPC this dials a side connection and writes `header`, and SpaceTerm
    /// Core answers on it once the `Pull` arrives.
    fn receive(
        &self,
        header: StreamHeader,
        deadline: Instant,
    ) -> Result<Box<dyn DownloadStream>, DataError>;
}

/// The client's end of one upload data stream. Dropping it without
/// [`UploadStream::finish`] abandons the stream.
pub trait UploadStream: Send {
    /// Writes the header frame of the next item. Exactly its size minus `header.offset` bytes
    /// follow through [`UploadStream::write`] before the next header or the end.
    fn begin(&mut self, header: StreamHeader) -> Result<(), DataError>;
    /// Writes all of `bytes`, blocking while the stream has no credit.
    fn write(&mut self, bytes: &[u8]) -> Result<(), DataError>;
    /// Ends the stream after its last item.
    fn finish(self: Box<Self>) -> Result<(), DataError>;
}

/// The client's end of one item on a download data stream.
pub trait DownloadStream: Send {
    /// Reads the item's next bytes, blocking until some arrive. `Ok(0)` means the stream ended
    /// early. The engine never reads past the item's size.
    fn read(&mut self, into: &mut [u8]) -> Result<usize, DataError>;
    /// The engine read the whole item, which for an item without bytes means no read at all.
    /// Waits for what SpaceTerm Core still sends to end the item.
    fn done(self: Box<Self>);
}

/// Why a data stream failed. The engine asks SpaceTerm Core for fresh plans and resumes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DataError {
    /// The stream or its link ended.
    Lost,
    /// No more data streams fit now, such as a full Transfer lane. The engine retries.
    Busy,
    /// The awaited stream did not arrive in time.
    TimedOut,
}
