//! Frames: `len:u32be | kind:u8 | body`.
//!
//! `len` counts the bytes after it: the kind byte and the body. The kind's low seven bits name the
//! message; the high bit marks a frame that more frames of the same kind continue. A writer
//! builds each frame in one buffer and never starts a message of a kind while another message of
//! that kind is partly written. Frames run back to back, over IPC on one socket and over QUIC on
//! each stream.
//!
//! Decoding is bounded per kind before allocation, and errors never carry peer bytes.
use super::limits;
use super::message::{
    AccessibilityAck, AccessibilityMessage, Acknowledge, Cancel, ClientMessage, CoreMessage,
    EffectDone, Fatal, Frame, FrameAck, Input, InventoryRevision, PaneMessage, Ping, Pong, Reply,
    Request, View,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

const MORE: u8 = 0x80;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Kind {
    Request = 0x01,
    Input = 0x02,
    FrameAck = 0x03,
    View = 0x04,
    EffectDone = 0x05,
    Acknowledge = 0x06,
    Cancel = 0x07,
    ClientPing = 0x08,
    ClientPong = 0x09,
    AccessibilityAck = 0x0a,
    /// The header a client writes before each item on an upload data stream, never on a work
    /// connection.
    UploadStream = 0x0b,
    Reply = 0x41,
    /// A reply written at L2 in chunks of at most [`limits::BULK_CHUNK_BYTES`].
    BulkReply = 0x42,
    Frame = 0x43,
    Pane = 0x44,
    CorePing = 0x46,
    CorePong = 0x47,
    Goodbye = 0x48,
    Accessibility = 0x49,
    /// The update facts with what only the Core's update engine knows.
    DetailedUpdateFacts = 0x4c,
    /// The inventory, followed by the latest foreground and close work of each Pane.
    Inventory = 0x4d,
    TransferProgress = 0x4e,
    /// The header SpaceTerm Core writes before each item on a download data stream, never on a
    /// work connection.
    DownloadStream = 0x4f,
}

impl Kind {
    pub fn from_byte(byte: u8) -> Option<Self> {
        Some(match byte & !MORE {
            0x01 => Self::Request,
            0x02 => Self::Input,
            0x03 => Self::FrameAck,
            0x04 => Self::View,
            0x05 => Self::EffectDone,
            0x06 => Self::Acknowledge,
            0x07 => Self::Cancel,
            0x08 => Self::ClientPing,
            0x09 => Self::ClientPong,
            0x0a => Self::AccessibilityAck,
            0x0b => Self::UploadStream,
            0x41 => Self::Reply,
            0x42 => Self::BulkReply,
            0x43 => Self::Frame,
            0x44 => Self::Pane,
            0x46 => Self::CorePing,
            0x47 => Self::CorePong,
            0x48 => Self::Goodbye,
            0x49 => Self::Accessibility,
            0x4c => Self::DetailedUpdateFacts,
            0x4d => Self::Inventory,
            0x4e => Self::TransferProgress,
            0x4f => Self::DownloadStream,
            _ => return None,
        })
    }

    /// Whether clients send this kind. Servers send every other kind.
    pub fn from_client(self) -> bool {
        (self as u8) < 0x40
    }

    /// The largest message of this kind across all of its frames.
    pub fn max_message(self) -> usize {
        match self {
            Self::Request => limits::MAX_REQUEST_BYTES,
            Self::Input => limits::MAX_INPUT_BYTES,
            Self::EffectDone => limits::MAX_EFFECT_DONE_BYTES,
            Self::FrameAck
            | Self::AccessibilityAck
            | Self::View
            | Self::Acknowledge
            | Self::Cancel
            | Self::ClientPing
            | Self::ClientPong
            | Self::CorePing
            | Self::CorePong
            | Self::Goodbye
            | Self::UploadStream
            | Self::DownloadStream => limits::MAX_CONTROL_BYTES,
            Self::Reply | Self::BulkReply => limits::MAX_REPLY_BYTES,
            Self::Frame => limits::MAX_UPDATE_BYTES,
            Self::Accessibility => limits::MAX_ACCESSIBILITY_BYTES,
            Self::Pane => limits::MAX_PANE_EVENT_BYTES,
            Self::Inventory => limits::MAX_INVENTORY_BYTES,
            Self::DetailedUpdateFacts => limits::MAX_DETAILED_UPDATE_FACTS_BYTES,
            Self::TransferProgress => limits::MAX_TRANSFER_PROGRESS_BYTES,
        }
    }

    /// The largest body one frame of this kind carries.
    pub fn max_frame_body(self) -> usize {
        match self {
            Self::BulkReply => limits::BULK_CHUNK_BYTES,
            _ => limits::MAX_FRAME_BODY,
        }
    }
}

/// Typed decode failures. They carry no peer bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum DecodeError {
    #[error("frame exceeds its limit")]
    Oversized,
    #[error("unknown frame kind")]
    UnknownKind,
    #[error("frame kind sent by the wrong peer")]
    WrongDirection,
    #[error("malformed frame")]
    Malformed,
    #[error("message exceeds a protocol bound")]
    OutOfBounds,
}

impl From<DecodeError> for Fatal {
    fn from(_: DecodeError) -> Self {
        Self::ProtocolViolation
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum EncodeError {
    #[error("message exceeds its limit")]
    TooLarge,
    #[error("message has no wire form")]
    Unencodable,
}

/// One frame as received: the kind byte, including the continuation bit, and the body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawFrame {
    pub kind: u8,
    pub body: Vec<u8>,
}

impl RawFrame {
    /// Parses exactly one whole frame.
    pub fn parse(bytes: &[u8]) -> Result<Self, DecodeError> {
        let (frame, used) = parse_prefix(bytes)?.ok_or(DecodeError::Malformed)?;
        if used != bytes.len() {
            return Err(DecodeError::Malformed);
        }
        Ok(frame)
    }

    fn kind(&self) -> Result<Kind, DecodeError> {
        Kind::from_byte(self.kind).ok_or(DecodeError::UnknownKind)
    }

    fn continued(&self) -> bool {
        self.kind & MORE != 0
    }
}

fn parse_prefix(bytes: &[u8]) -> Result<Option<(RawFrame, usize)>, DecodeError> {
    let Some(header) = bytes.get(..limits::HEADER_BYTES) else {
        return Ok(None);
    };
    let len = u32::from_be_bytes([header[0], header[1], header[2], header[3]]) as usize;
    if len == 0 {
        return Err(DecodeError::Malformed);
    }
    let kind = Kind::from_byte(header[4]).ok_or(DecodeError::UnknownKind)?;
    if len - 1 > kind.max_frame_body() {
        return Err(DecodeError::Oversized);
    }
    let end = 4 + len;
    let Some(body) = bytes.get(limits::HEADER_BYTES..end) else {
        return Ok(None);
    };
    Ok(Some((
        RawFrame {
            kind: header[4],
            body: body.to_vec(),
        },
        end,
    )))
}

/// One message as whole frames, each ready for one write.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WireMessage {
    pub kind: Kind,
    pub frames: Vec<Vec<u8>>,
}

impl WireMessage {
    pub fn bytes(&self) -> usize {
        self.frames.iter().map(Vec::len).sum()
    }
}

pub fn encode_client(message: &ClientMessage) -> Result<WireMessage, EncodeError> {
    match message {
        ClientMessage::Request(value) => encode(Kind::Request, value),
        ClientMessage::Input(value) => encode(Kind::Input, value),
        ClientMessage::FrameAck(value) => encode(Kind::FrameAck, value),
        ClientMessage::AccessibilityAck(value) => encode(Kind::AccessibilityAck, value),
        ClientMessage::View(value) => encode(Kind::View, value),
        ClientMessage::EffectDone(value) => encode(Kind::EffectDone, value),
        ClientMessage::Acknowledge(value) => encode(Kind::Acknowledge, value),
        ClientMessage::Cancel(value) => encode(Kind::Cancel, value),
        ClientMessage::Ping(value) => encode(Kind::ClientPing, value),
        ClientMessage::Pong(value) => encode(Kind::ClientPong, value),
    }
}

pub fn encode_core(message: &CoreMessage) -> Result<WireMessage, EncodeError> {
    match message {
        CoreMessage::Reply(value) => {
            let bulk = matches!(&value.result, Ok(body) if body.bulk());
            encode(if bulk { Kind::BulkReply } else { Kind::Reply }, value)
        }
        CoreMessage::Frame(value) => encode(Kind::Frame, value),
        CoreMessage::Accessibility(value) => encode(Kind::Accessibility, value),
        CoreMessage::Pane(value) => encode(Kind::Pane, value),
        CoreMessage::Inventory(value) => encode_inventory(value),
        CoreMessage::DetailedUpdateFacts(value) => encode(Kind::DetailedUpdateFacts, value),
        CoreMessage::Ping(value) => encode(Kind::CorePing, value),
        CoreMessage::Pong(value) => encode(Kind::CorePong, value),
        CoreMessage::Goodbye(value) => encode(Kind::Goodbye, value),
        CoreMessage::TransferProgress(value) => encode(Kind::TransferProgress, value),
    }
}

/// The header frame before an item on a data stream: [`Kind::UploadStream`] from a client,
/// [`Kind::DownloadStream`] from SpaceTerm Core.
pub fn encode_stream_header(
    kind: Kind,
    header: &crate::transfer::StreamHeader,
) -> Result<Vec<u8>, EncodeError> {
    if !matches!(kind, Kind::UploadStream | Kind::DownloadStream) {
        return Err(EncodeError::Unencodable);
    }
    let mut wire = encode(kind, header)?;
    Ok(wire.frames.swap_remove(0))
}

/// Reads the header frame of `kind` at the start of `bytes`: the header and the bytes it used,
/// or `None` until the whole frame arrived. The item's raw bytes follow it. Any other frame is
/// an error.
pub fn decode_stream_header(
    kind: Kind,
    bytes: &[u8],
) -> Result<Option<(crate::transfer::StreamHeader, usize)>, DecodeError> {
    if !matches!(kind, Kind::UploadStream | Kind::DownloadStream) {
        return Err(DecodeError::WrongDirection);
    }
    let Some(header) = bytes.get(..limits::HEADER_BYTES) else {
        return Ok(None);
    };
    let len = u32::from_be_bytes([header[0], header[1], header[2], header[3]]) as usize;
    if header[4] != kind as u8 || len == 0 {
        return Err(DecodeError::Malformed);
    }
    if len - 1 > kind.max_message() {
        return Err(DecodeError::Oversized);
    }
    let end = 4 + len;
    let Some(body) = bytes.get(limits::HEADER_BYTES..end) else {
        return Ok(None);
    };
    Ok(Some((decode(body)?, end)))
}

/// The inventory followed by one activity observation per Pane, in inventory order. Retained
/// organization never holds activity, so it stays outside [`crate::hierarchy::Pane`]'s encoding.
#[derive(Serialize, Deserialize)]
struct PaneActivityInventory<Revision> {
    revision: Revision,
    activity: Vec<Option<crate::hierarchy::PaneActivity>>,
}

fn encode_inventory(revision: &InventoryRevision) -> Result<WireMessage, EncodeError> {
    let activity = revision
        .inventory
        .workspaces
        .iter()
        .flat_map(|workspace| &workspace.tabs)
        .flat_map(|tab| &tab.panes)
        .map(|pane| pane.activity)
        .collect();
    encode(
        Kind::Inventory,
        &PaneActivityInventory { revision, activity },
    )
}

fn decode_inventory(body: &[u8]) -> Result<InventoryRevision, DecodeError> {
    let PaneActivityInventory {
        mut revision,
        activity,
    } = decode::<PaneActivityInventory<InventoryRevision>>(body)?;
    let mut activity = activity.into_iter();
    for pane in revision
        .inventory
        .workspaces
        .iter_mut()
        .flat_map(|workspace| &mut workspace.tabs)
        .flat_map(|tab| &mut tab.panes)
    {
        pane.activity = activity.next().ok_or(DecodeError::OutOfBounds)?;
    }
    if activity.next().is_some() {
        return Err(DecodeError::OutOfBounds);
    }
    Ok(revision)
}

/// Serializes into the first frame's buffer, and splits only a message larger than one frame.
fn encode(kind: Kind, value: &impl Serialize) -> Result<WireMessage, EncodeError> {
    let mut buffer = postcard::to_extend(value, vec![0; limits::HEADER_BYTES])
        .map_err(|_| EncodeError::Unencodable)?;
    let body = buffer.len() - limits::HEADER_BYTES;
    if body > kind.max_message() {
        return Err(EncodeError::TooLarge);
    }
    let chunk = kind.max_frame_body();
    if body <= chunk {
        write_header(&mut buffer[..limits::HEADER_BYTES], kind as u8, body);
        return Ok(WireMessage {
            kind,
            frames: vec![buffer],
        });
    }
    let mut parts = buffer[limits::HEADER_BYTES..].chunks(chunk).peekable();
    let mut frames = Vec::with_capacity(body.div_ceil(chunk));
    while let Some(part) = parts.next() {
        let mut frame = vec![0; limits::HEADER_BYTES];
        let flag = if parts.peek().is_some() { MORE } else { 0 };
        write_header(&mut frame, kind as u8 | flag, part.len());
        frame.extend_from_slice(part);
        frames.push(frame);
    }
    Ok(WireMessage { kind, frames })
}

fn write_header(header: &mut [u8], kind: u8, body: usize) {
    header[..4].copy_from_slice(&((body + 1) as u32).to_be_bytes());
    header[4] = kind;
}

/// Splits a byte stream into whole frames. Account-local carriers feed it what they read, then
/// call [`FrameReader::next_frame`] until it returns `Ok(None)`.
#[derive(Default)]
pub struct FrameReader {
    buffer: Vec<u8>,
    /// Bytes before this offset are already returned as frames.
    read: usize,
}

impl FrameReader {
    /// Appends received bytes, first discarding the frames already returned.
    pub fn feed(&mut self, bytes: &[u8]) {
        if self.read > 0 {
            self.buffer.drain(..self.read);
            self.read = 0;
        }
        self.buffer.extend_from_slice(bytes);
    }

    /// The next whole frame, if one has arrived. An error is final for the connection.
    pub fn next_frame(&mut self) -> Result<Option<RawFrame>, DecodeError> {
        let Some((frame, used)) = parse_prefix(&self.buffer[self.read..])? else {
            return Ok(None);
        };
        self.read += used;
        Ok(Some(frame))
    }

    /// Whether a frame is partly received.
    pub fn partial(&self) -> bool {
        self.read < self.buffer.len()
    }
}

/// Joins continued frames into messages and decodes them for one side of a connection.
#[derive(Default)]
pub struct Assembler {
    partial: Vec<(Kind, Vec<u8>)>,
}

impl Assembler {
    /// Server side: the next client message, once its last frame arrives.
    pub fn client(&mut self, frame: RawFrame) -> Result<Option<ClientMessage>, DecodeError> {
        let Some((kind, body)) = self.join(frame, true)? else {
            return Ok(None);
        };
        let message = match kind {
            Kind::Request => ClientMessage::Request(Box::new(decode::<Request>(&body)?)),
            Kind::Input => ClientMessage::Input(decode::<Input>(&body)?),
            Kind::FrameAck => ClientMessage::FrameAck(decode::<FrameAck>(&body)?),
            Kind::AccessibilityAck => {
                ClientMessage::AccessibilityAck(decode::<AccessibilityAck>(&body)?)
            }
            Kind::View => ClientMessage::View(decode::<View>(&body)?),
            Kind::EffectDone => ClientMessage::EffectDone(decode::<EffectDone>(&body)?),
            Kind::Acknowledge => ClientMessage::Acknowledge(decode::<Acknowledge>(&body)?),
            Kind::Cancel => ClientMessage::Cancel(decode::<Cancel>(&body)?),
            Kind::ClientPing => ClientMessage::Ping(decode::<Ping>(&body)?),
            Kind::ClientPong => ClientMessage::Pong(decode::<Pong>(&body)?),
            _ => return Err(DecodeError::WrongDirection),
        };
        message.validate().map_err(|_| DecodeError::OutOfBounds)?;
        Ok(Some(message))
    }

    /// Client side: the next server message, once its last frame arrives.
    pub fn core(&mut self, frame: RawFrame) -> Result<Option<CoreMessage>, DecodeError> {
        let Some((kind, body)) = self.join(frame, false)? else {
            return Ok(None);
        };
        let message = match kind {
            Kind::Reply | Kind::BulkReply => CoreMessage::Reply(Box::new(decode::<Reply>(&body)?)),
            Kind::Frame => CoreMessage::Frame(Box::new(decode::<Frame>(&body)?)),
            Kind::Accessibility => {
                CoreMessage::Accessibility(Box::new(decode::<AccessibilityMessage>(&body)?))
            }
            Kind::Pane => CoreMessage::Pane(decode::<PaneMessage>(&body)?),
            Kind::Inventory => CoreMessage::Inventory(Box::new(decode_inventory(&body)?)),
            Kind::DetailedUpdateFacts => {
                CoreMessage::DetailedUpdateFacts(Box::new(decode::<
                    crate::update::facts::DetailedUpdateFacts,
                >(&body)?))
            }
            Kind::CorePing => CoreMessage::Ping(decode::<Ping>(&body)?),
            Kind::CorePong => CoreMessage::Pong(decode::<Pong>(&body)?),
            Kind::Goodbye => CoreMessage::Goodbye(decode::<Fatal>(&body)?),
            Kind::TransferProgress => {
                CoreMessage::TransferProgress(Box::new(decode::<crate::transfer::Progress>(&body)?))
            }
            _ => return Err(DecodeError::WrongDirection),
        };
        message.validate().map_err(|_| DecodeError::OutOfBounds)?;
        Ok(Some(message))
    }

    fn join(
        &mut self,
        frame: RawFrame,
        from_client: bool,
    ) -> Result<Option<(Kind, Vec<u8>)>, DecodeError> {
        let kind = frame.kind()?;
        if kind.from_client() != from_client {
            return Err(DecodeError::WrongDirection);
        }
        if frame.body.len() > kind.max_frame_body() {
            return Err(DecodeError::Oversized);
        }
        let continued = frame.continued();
        let index = self.partial.iter().position(|(open, _)| *open == kind);
        let body = match index {
            Some(index) => {
                let open = &mut self.partial[index].1;
                if open.len() + frame.body.len() > kind.max_message() {
                    return Err(DecodeError::Oversized);
                }
                open.extend_from_slice(&frame.body);
                if continued {
                    return Ok(None);
                }
                self.partial.swap_remove(index).1
            }
            None if continued => {
                self.partial.push((kind, frame.body));
                return Ok(None);
            }
            None => frame.body,
        };
        if body.len() > kind.max_message() {
            return Err(DecodeError::Oversized);
        }
        Ok(Some((kind, body)))
    }
}

fn decode<T: DeserializeOwned>(body: &[u8]) -> Result<T, DecodeError> {
    match postcard::take_from_bytes(body) {
        Ok((value, [])) => Ok(value),
        _ => Err(DecodeError::Malformed),
    }
}
