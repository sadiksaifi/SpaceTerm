//! Transfers: copying files and folder trees between a SpaceTerm Client and SpaceTerm Core, under
//! ADR 0070.
//!
//! Every type here travels only on a work connection whose selected version carries
//! [`crate::version::transfers`]. Shapes are frozen like every work type (ADR 0035): a later
//! minor may only append variants.
//!
//! Destination kinds and entry kinds are open. Each travels as a [`Tag`] and a length-prefixed
//! postcard body, and an unknown tag decodes as `Unknown`, which SpaceTerm Core refuses as
//! [`Error::Unsupported`]. A known tag's body never changes; a new shape takes a new tag.
//!
//! `validate` bounds bytes only, and a peer that breaks a bound commits a protocol violation.
//! Content rules, such as a relative manifest path without `..`, are typed [`Error`]s that
//! [`EntryPath::components`] and [`Hash::blake3`] report.
use crate::protocol::Fatal;
use crate::protocol::limits::MAX_PATH_BYTES;
use crate::protocol::message::check;
use serde::de::{self, DeserializeOwned};
use serde::{Deserialize, Deserializer, Serialize, Serializer, ser};

/// Longest [`Tag`], in bytes.
pub const MAX_TAG_BYTES: usize = 32;
/// Longest [`Hash`](struct@Hash), in bytes.
pub const MAX_HASH_BYTES: usize = 128;

/// Tags SpaceTerm Core lists in [`Capabilities`].
pub mod tags {
    /// [`super::Capabilities::directions`]: uploads to SpaceTerm Core.
    pub const TO_CORE: &str = "to_core";
    /// [`super::Capabilities::directions`]: downloads from SpaceTerm Core.
    pub const FROM_CORE: &str = "from_core";
    /// [`super::Destination::Staging`].
    pub const STAGING: &str = "staging";
    /// [`super::Destination::Path`].
    pub const PATH: &str = "path";
    /// The one hash algorithm, [`super::Hash::blake3`].
    pub const BLAKE3: &str = "blake3";
    /// [`super::EntryKind::File`] and [`super::SourceKind::File`].
    pub const FILE: &str = "file";
    /// [`super::EntryKind::Directory`] and [`super::SourceKind::Directory`].
    pub const DIRECTORY: &str = "directory";
    /// [`super::EntryKind::Symlink`] and [`super::SourceKind::Symlink`].
    pub const SYMLINK: &str = "symlink";
}

/// Names one transfer of one Client Identity. SpaceTerm Core creates it at random.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct TransferId(pub [u8; 16]);

/// Binds one data stream to one planned file. SpaceTerm Core creates it at random, and a fresh
/// plan replaces it.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct StreamToken(pub [u8; 16]);

impl std::fmt::Debug for StreamToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("StreamToken(<redacted>)")
    }
}

/// Identifies one version of a download source, so a client can tell whether a partial download
/// still resumes. SpaceTerm Core derives it with a private key and never reveals file identity.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SourceToken(pub [u8; 16]);

impl std::fmt::Debug for SourceToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SourceToken(<redacted>)")
    }
}

/// A path on the Machine as bytes, so names that aren't UTF-8 survive. SpaceTerm Core requires
/// it to be absolute. At most [`MAX_PATH_BYTES`].
#[derive(Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct MachinePath(#[serde(with = "serde_bytes")] pub Vec<u8>);

impl std::fmt::Debug for MachinePath {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MachinePath(<redacted>)")
    }
}

/// A manifest path relative to the transfer's destination, with `/` between components. Its
/// first component is a top-level name. At most [`MAX_PATH_BYTES`].
#[derive(Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct EntryPath(#[serde(with = "serde_bytes")] pub Vec<u8>);

impl std::fmt::Debug for EntryPath {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("EntryPath(<redacted>)")
    }
}

impl EntryPath {
    /// The path's components, or [`Error::InvalidEntry`] when the path is empty or absolute, or
    /// a component is empty, `.` or `..`, holds a NUL byte, or is longer than 255 bytes.
    pub fn components(&self) -> Result<Vec<&[u8]>, Error> {
        let components: Vec<&[u8]> = self.0.split(|byte| *byte == b'/').collect();
        let valid = components.iter().all(|component| {
            !component.is_empty()
                && *component != b"."
                && *component != b".."
                && component.len() <= 255
                && !component.contains(&0)
        });
        if valid {
            Ok(components)
        } else {
            Err(Error::InvalidEntry)
        }
    }
}

/// A symlink's target, as bytes. At most [`MAX_PATH_BYTES`].
#[derive(Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct LinkTarget(#[serde(with = "serde_bytes")] pub Vec<u8>);

impl std::fmt::Debug for LinkTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("LinkTarget(<redacted>)")
    }
}

/// `<algorithm>:<hex digest>`, such as `blake3:` and 64 lowercase hex digits. Open, so an
/// algorithm SpaceTerm Core doesn't know is a typed refusal. At most [`MAX_HASH_BYTES`].
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Hash(pub String);

impl Hash {
    /// The `blake3:` hash of `digest`.
    pub fn from_blake3(digest: &[u8; 32]) -> Self {
        use std::fmt::Write;
        let mut text = String::with_capacity(tags::BLAKE3.len() + 1 + 64);
        text.push_str(tags::BLAKE3);
        text.push(':');
        for byte in digest {
            let _ = write!(text, "{byte:02x}");
        }
        Self(text)
    }

    /// The BLAKE3 digest. Another algorithm is [`Error::Unsupported`], and a `blake3:` hash
    /// that isn't 64 lowercase hex digits is [`Error::InvalidEntry`].
    pub fn blake3(&self) -> Result<[u8; 32], Error> {
        let Some((algorithm, hex)) = self.0.split_once(':') else {
            return Err(Error::InvalidEntry);
        };
        if algorithm != tags::BLAKE3 {
            return Err(Error::Unsupported);
        }
        let hex = hex.as_bytes();
        if hex.len() != 64 {
            return Err(Error::InvalidEntry);
        }
        let digit = |byte: u8| match byte {
            b'0'..=b'9' => Ok(byte - b'0'),
            b'a'..=b'f' => Ok(byte - b'a' + 10),
            _ => Err(Error::InvalidEntry),
        };
        let mut digest = [0; 32];
        for (index, [high, low]) in hex.as_chunks::<2>().0.iter().enumerate() {
            digest[index] = digit(*high)? << 4 | digit(*low)?;
        }
        Ok(digest)
    }
}

/// A modification time: seconds since the Unix epoch, and nanoseconds within that second.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Mtime {
    pub seconds: i64,
    pub nanos: u32,
}

/// A kind name: 1 to [`MAX_TAG_BYTES`] bytes of `[a-z0-9_]`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Tag(pub String);

impl Tag {
    /// A tag of `name`.
    pub fn new(name: &str) -> Self {
        Self(name.to_owned())
    }

    fn validate(&self) -> Result<(), Fatal> {
        let bytes = self.0.as_bytes();
        check(
            (1..=MAX_TAG_BYTES).contains(&bytes.len())
                && bytes.iter().all(|byte| {
                    byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'_'
                }),
        )
    }
}

/// One transfer request, carried by `Operation::Transfer`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Request {
    /// Replied [`Reply::Capabilities`].
    Capabilities,
    /// Opens an upload. Replied [`Reply::Planned`].
    Upload(Upload),
    /// Opens a download. Replied [`Reply::Manifest`].
    Download(Download),
    /// Continues an upload's manifest. Replied [`Reply::Planned`] for these entries.
    Append {
        transfer: TransferId,
        entries: Vec<Entry>,
        /// Whether more `Append` requests follow.
        more: bool,
    },
    /// Fresh plans for every file entry after a reconnect, a lost data stream or a restart
    /// after [`Error::IntegrityFailed`]. Replied [`Reply::Planned`].
    Resume { transfer: TransferId },
    /// Asks for download entry `entry` from `offset`. SpaceTerm Core writes it on a data stream
    /// and replies [`Reply::Pulled`] after the last byte.
    Pull {
        transfer: TransferId,
        entry: u32,
        offset: u64,
    },
    /// Verifies every entry of an upload, then places them. Replied [`Reply::Committed`], and
    /// the same outcome again when repeated.
    Commit { transfer: TransferId },
    /// Discards the transfer's partial files, or releases a finished download. Replied
    /// [`Reply::Cancelled`].
    Cancel { transfer: TransferId },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Upload {
    pub destination: Destination,
    pub entries: Vec<Entry>,
    /// Whether `Append` requests follow with more entries.
    pub more: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Download {
    /// The roots to copy, each named by its index in the manifest.
    pub paths: Vec<MachinePath>,
    /// Whether a directory root brings its contents.
    pub recurse: bool,
}

/// Where an upload goes. Open: tags [`tags::STAGING`] and [`tags::PATH`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Destination {
    /// Upload Staging, under the folder of `owner`.
    Staging { owner: Owner },
    /// The existing parent directory `path`. The manifest's top-level names are the final names.
    Path {
        path: MachinePath,
        if_exists: IfExists,
    },
    /// A kind this build doesn't know.
    Unknown(Tag),
}

/// Whose folder in Upload Staging an upload lands in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Owner {
    Pane(crate::hierarchy::Id),
    /// The uploading Client Identity.
    Client,
}

/// What happens to an entry whose destination exists.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum IfExists {
    /// Keep what exists, and report the entry as [`EntryStatus::Existed`].
    Refuse,
    /// Replace it. A symlink there is replaced itself, never its target.
    Replace,
}

/// One manifest entry of an upload.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub path: EntryPath,
    pub kind: EntryKind,
}

/// Open: tags [`tags::FILE`], [`tags::DIRECTORY`] and [`tags::SYMLINK`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EntryKind {
    File {
        size: u64,
        hash: Hash,
        mode: u32,
        mtime: Mtime,
    },
    Directory {
        mode: u32,
        mtime: Mtime,
    },
    Symlink {
        target: LinkTarget,
    },
    /// A kind this build doesn't know.
    Unknown(Tag),
}

/// One transfer reply, carried by `ReplyBody::Transfer`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Reply {
    Capabilities(Capabilities),
    /// One plan for each file entry with bytes, in entry order, for `Upload`, `Append` and
    /// `Resume`. Directories, symlinks and empty files need none.
    Planned {
        transfer: TransferId,
        plans: Vec<EntryPlan>,
    },
    /// Every entry of a download, in order, each under its root.
    Manifest {
        transfer: TransferId,
        entries: Vec<SourceEntry>,
    },
    /// The hash of the whole pulled file, sent after its last byte.
    Pulled {
        hash: Hash,
    },
    Committed(Committed),
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntryPlan {
    /// The entry's index in the transfer's manifest.
    pub entry: u32,
    pub plan: Plan,
    /// Why the entry's last data stream stopped since its previous plan, if it did.
    pub stopped: Option<Error>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Plan {
    /// Send the file from `offset` on a data stream that names `stream`.
    Need { offset: u64, stream: StreamToken },
    /// SpaceTerm Core already holds the whole file.
    Have,
}

/// One entry of a download manifest.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceEntry {
    /// The index of the requested path this entry belongs to. The client names each root after
    /// the path it requested, never after the manifest.
    pub root: u32,
    /// The entry below its root, or `None` for the root itself.
    pub path: Option<EntryPath>,
    pub kind: SourceKind,
}

/// Open, with the tags of [`EntryKind`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SourceKind {
    File {
        size: u64,
        mode: u32,
        mtime: Mtime,
        source: SourceToken,
        stream: StreamToken,
    },
    Directory {
        mode: u32,
        mtime: Mtime,
    },
    Symlink {
        target: LinkTarget,
    },
    /// A kind this build doesn't know.
    Unknown(Tag),
}

/// The outcome of an upload's commit.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Committed {
    /// Where each placed top-level entry is: in Upload Staging, or below the chosen parent.
    pub roots: Vec<Root>,
    /// One status for each entry, in manifest order.
    pub statuses: Vec<EntryStatus>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Root {
    pub entry: u32,
    pub path: MachinePath,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum EntryStatus {
    Placed,
    /// The destination existed under [`IfExists::Refuse`] and stays.
    Existed,
    /// Placement stopped before this entry.
    NotPlaced,
    Failed(Error),
}

/// What SpaceTerm Core supports. The limits are SpaceTerm Core's, not the protocol's.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capabilities {
    /// [`tags::TO_CORE`] and [`tags::FROM_CORE`].
    pub directions: Vec<Tag>,
    /// Destination kinds, such as [`tags::STAGING`] and [`tags::PATH`].
    pub destinations: Vec<Tag>,
    /// Hash algorithms, such as [`tags::BLAKE3`].
    pub hashes: Vec<Tag>,
    /// Entry kinds, such as [`tags::FILE`], [`tags::DIRECTORY`] and [`tags::SYMLINK`].
    pub entries: Vec<Tag>,
    /// Data streams one connection runs at once.
    pub parallel_streams: u16,
    /// Open transfers one Client Identity keeps before commit.
    pub max_transfers: u16,
    /// Entries in one transfer.
    pub max_entries: u32,
    /// Encoded manifest bytes in one transfer.
    pub max_manifest_bytes: u64,
    /// How long a Staged Upload stays.
    pub staged_retention_seconds: u64,
    /// How long an untouched partial file stays.
    pub partial_retention_seconds: u64,
}

/// Pushed by SpaceTerm Core as `CoreMessage::TransferProgress` at most about four times a
/// second. It only feeds a progress display; replies carry every error.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Progress {
    pub transfer: TransferId,
    pub entries: Vec<EntryProgress>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntryProgress {
    pub entry: u32,
    /// Bytes SpaceTerm Core wrote durably.
    pub confirmed: u64,
    pub phase: Phase,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Phase {
    Receiving,
    Verifying,
    Finishing,
}

/// The header frame before each item on a data stream. Exactly the file's size minus `offset`
/// raw bytes follow it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamHeader {
    pub stream: StreamToken,
    pub offset: u64,
}

/// Typed transfer failures. They never carry paths, names or contents.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Error {
    InsufficientSpace,
    IntegrityFailed,
    UploadInProgress,
    DestinationExists,
    ParentMissing,
    NotADirectory,
    NotPermitted,
    SourceChanged,
    Unsupported,
    Cancelled,
    /// No such transfer, entry or source, as after SpaceTerm Core restarted.
    NotFound,
    /// A manifest entry breaks a content rule, or a data stream doesn't match its plan.
    InvalidEntry,
    /// A limit in [`Capabilities`] or another SpaceTerm Core capacity.
    Capacity,
    Unavailable,
}

impl Request {
    /// Checks the byte bounds postcard cannot express.
    pub fn validate(&self) -> Result<(), Fatal> {
        match self {
            Self::Upload(upload) => {
                upload.destination.validate()?;
                upload.entries.iter().try_for_each(Entry::validate)
            }
            Self::Download(download) => download.paths.iter().try_for_each(MachinePath::validate),
            Self::Append { entries, .. } => entries.iter().try_for_each(Entry::validate),
            Self::Capabilities
            | Self::Resume { .. }
            | Self::Pull { .. }
            | Self::Commit { .. }
            | Self::Cancel { .. } => Ok(()),
        }
    }
}

impl Reply {
    /// Checks the byte bounds postcard cannot express.
    pub fn validate(&self) -> Result<(), Fatal> {
        match self {
            Self::Capabilities(capabilities) => [
                &capabilities.directions,
                &capabilities.destinations,
                &capabilities.hashes,
                &capabilities.entries,
            ]
            .into_iter()
            .flatten()
            .try_for_each(Tag::validate),
            Self::Manifest { entries, .. } => entries.iter().try_for_each(|entry| {
                entry.path.as_ref().map_or(Ok(()), EntryPath::validate)?;
                entry.kind.validate()
            }),
            Self::Pulled { hash } => hash.validate(),
            Self::Committed(committed) => committed
                .roots
                .iter()
                .try_for_each(|root| root.path.validate()),
            Self::Planned { .. } | Self::Cancelled => Ok(()),
        }
    }

    /// Whether the reply travels as a bulk reply, so it never holds up smaller ones. Every
    /// reply that grows with the manifest does.
    pub fn bulk(&self) -> bool {
        matches!(
            self,
            Self::Planned { .. } | Self::Manifest { .. } | Self::Committed(_)
        )
    }
}

impl MachinePath {
    pub(crate) fn validate(&self) -> Result<(), Fatal> {
        check(self.0.len() <= MAX_PATH_BYTES)
    }
}

impl EntryPath {
    fn validate(&self) -> Result<(), Fatal> {
        check(self.0.len() <= MAX_PATH_BYTES)
    }
}

impl LinkTarget {
    fn validate(&self) -> Result<(), Fatal> {
        check(self.0.len() <= MAX_PATH_BYTES)
    }
}

impl Hash {
    fn validate(&self) -> Result<(), Fatal> {
        check(self.0.len() <= MAX_HASH_BYTES)
    }
}

impl Destination {
    fn validate(&self) -> Result<(), Fatal> {
        match self {
            Self::Staging { .. } => Ok(()),
            Self::Path { path, .. } => path.validate(),
            Self::Unknown(tag) => tag.validate(),
        }
    }
}

impl Entry {
    fn validate(&self) -> Result<(), Fatal> {
        self.path.validate()?;
        match &self.kind {
            EntryKind::File { hash, .. } => hash.validate(),
            EntryKind::Directory { .. } => Ok(()),
            EntryKind::Symlink { target } => target.validate(),
            EntryKind::Unknown(tag) => tag.validate(),
        }
    }
}

impl SourceKind {
    fn validate(&self) -> Result<(), Fatal> {
        match self {
            Self::File { .. } | Self::Directory { .. } => Ok(()),
            Self::Symlink { target } => target.validate(),
            Self::Unknown(tag) => tag.validate(),
        }
    }
}

/// The open encoding: a tag, then the body as length-prefixed postcard bytes.
#[derive(Serialize)]
struct TaggedRef<'a> {
    tag: &'a str,
    #[serde(with = "serde_bytes")]
    body: &'a [u8],
}

#[derive(Deserialize)]
struct Tagged {
    tag: String,
    #[serde(with = "serde_bytes")]
    body: Vec<u8>,
}

fn serialize_tagged<S: Serializer>(
    serializer: S,
    tag: &str,
    body: &impl Serialize,
) -> Result<S::Ok, S::Error> {
    let body = postcard::to_allocvec(body).map_err(|_| ser::Error::custom("unencodable body"))?;
    TaggedRef { tag, body: &body }.serialize(serializer)
}

/// A known tag's whole body. A body that doesn't decode, or has bytes left over, is malformed.
fn body<T: DeserializeOwned, E: de::Error>(bytes: &[u8]) -> Result<T, E> {
    match postcard::take_from_bytes(bytes) {
        Ok((value, [])) => Ok(value),
        _ => Err(E::custom("malformed body")),
    }
}

impl Serialize for Destination {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Staging { owner } => serialize_tagged(serializer, tags::STAGING, owner),
            Self::Path { path, if_exists } => {
                serialize_tagged(serializer, tags::PATH, &(path, if_exists))
            }
            Self::Unknown(tag) => serialize_tagged(serializer, &tag.0, &()),
        }
    }
}

impl<'de> Deserialize<'de> for Destination {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let Tagged { tag, body: bytes } = Tagged::deserialize(deserializer)?;
        Ok(match tag.as_str() {
            tags::STAGING => Self::Staging {
                owner: body(&bytes)?,
            },
            tags::PATH => {
                let (path, if_exists) = body(&bytes)?;
                Self::Path { path, if_exists }
            }
            _ => Self::Unknown(Tag(tag)),
        })
    }
}

impl Serialize for EntryKind {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::File {
                size,
                hash,
                mode,
                mtime,
            } => serialize_tagged(serializer, tags::FILE, &(size, hash, mode, mtime)),
            Self::Directory { mode, mtime } => {
                serialize_tagged(serializer, tags::DIRECTORY, &(mode, mtime))
            }
            Self::Symlink { target } => serialize_tagged(serializer, tags::SYMLINK, target),
            Self::Unknown(tag) => serialize_tagged(serializer, &tag.0, &()),
        }
    }
}

impl<'de> Deserialize<'de> for EntryKind {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let Tagged { tag, body: bytes } = Tagged::deserialize(deserializer)?;
        Ok(match tag.as_str() {
            tags::FILE => {
                let (size, hash, mode, mtime) = body(&bytes)?;
                Self::File {
                    size,
                    hash,
                    mode,
                    mtime,
                }
            }
            tags::DIRECTORY => {
                let (mode, mtime) = body(&bytes)?;
                Self::Directory { mode, mtime }
            }
            tags::SYMLINK => Self::Symlink {
                target: body(&bytes)?,
            },
            _ => Self::Unknown(Tag(tag)),
        })
    }
}

impl Serialize for SourceKind {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::File {
                size,
                mode,
                mtime,
                source,
                stream,
            } => serialize_tagged(serializer, tags::FILE, &(size, mode, mtime, source, stream)),
            Self::Directory { mode, mtime } => {
                serialize_tagged(serializer, tags::DIRECTORY, &(mode, mtime))
            }
            Self::Symlink { target } => serialize_tagged(serializer, tags::SYMLINK, target),
            Self::Unknown(tag) => serialize_tagged(serializer, &tag.0, &()),
        }
    }
}

impl<'de> Deserialize<'de> for SourceKind {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let Tagged { tag, body: bytes } = Tagged::deserialize(deserializer)?;
        Ok(match tag.as_str() {
            tags::FILE => {
                let (size, mode, mtime, source, stream) = body(&bytes)?;
                Self::File {
                    size,
                    mode,
                    mtime,
                    source,
                    stream,
                }
            }
            tags::DIRECTORY => {
                let (mode, mtime) = body(&bytes)?;
                Self::Directory { mode, mtime }
            }
            tags::SYMLINK => Self::Symlink {
                target: body(&bytes)?,
            },
            _ => Self::Unknown(Tag(tag)),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entry_paths_refuse_absolute_dot_and_empty_components_as_invalid_entries() {
        let path = |bytes: &[u8]| EntryPath(bytes.to_vec());
        assert_eq!(
            path(b"photos/\xff.png").components(),
            Ok(vec![&b"photos"[..], &b"\xff.png"[..]])
        );
        assert_eq!(path(b"..data/x..").components().map(|c| c.len()), Ok(2));
        for invalid in [
            &b""[..],
            b"/etc/passwd",
            b"a/../b",
            b"a/./b",
            b"..",
            b"a//b",
            b"a/",
            b"a\0b",
        ] {
            assert_eq!(path(invalid).components(), Err(Error::InvalidEntry));
        }
        assert_eq!(path(&[b'a'; 255]).components().map(|c| c.len()), Ok(1));
        assert_eq!(path(&[b'a'; 256]).components(), Err(Error::InvalidEntry));
    }

    #[test]
    fn hashes_name_their_algorithm_and_refuse_others_as_unsupported() {
        let digest: [u8; 32] = std::array::from_fn(|index| index as u8 * 8);
        let hash = Hash::from_blake3(&digest);
        assert_eq!(
            hash.0,
            "blake3:0008101820283038404850586068707880889098a0a8b0b8c0c8d0d8e0e8f0f8"
        );
        assert_eq!(hash.blake3(), Ok(digest));
        assert_eq!(
            Hash(format!("sha256:{}", "0".repeat(64))).blake3(),
            Err(Error::Unsupported)
        );
        for invalid in [
            "blake3".to_owned(),
            format!("blake3:{}", "0".repeat(63)),
            format!("blake3:{}", "A".repeat(64)),
            format!("blake3:{}g", "0".repeat(63)),
        ] {
            assert_eq!(Hash(invalid).blake3(), Err(Error::InvalidEntry));
        }
    }
}
