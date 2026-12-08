//! The names in Upload Staging, under ADR 0070:
//!
//! - `uploads/<owner>/<upload>/<name…>`: a Staged Upload. `<owner>` is the first 16 hex digits
//!   of the Pane ID, or `cli-` and the first 16 hex digits of the Client Identity. `<upload>`
//!   is 16 hex digits that sort by creation time.
//! - `uploads/.partial/<digest>-<size>`: a partial file, named by the hash and size of the
//!   file it becomes, so any client's retry of that file finds it.
//! - `uploads/.key`: the private key of download source tokens.
use spaceterm_protocol::transfer::Owner;
use std::ffi::{CStr, CString};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub(super) const PARTIALS: &CStr = c".partial";
pub(super) const KEY: &CStr = c".key";

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(text, "{byte:02x}");
    }
    text
}

fn unhex<const N: usize>(text: &[u8]) -> Option<[u8; N]> {
    if text.len() != N * 2 {
        return None;
    }
    let digit = |byte: u8| match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        _ => None,
    };
    let mut bytes = [0; N];
    for (index, [high, low]) in text.as_chunks::<2>().0.iter().enumerate() {
        bytes[index] = digit(*high)? << 4 | digit(*low)?;
    }
    Some(bytes)
}

/// The folder of `owner` in Upload Staging. `client` owns an upload with no Pane.
pub(super) fn owner(owner: Owner, client: &[u8; 32]) -> String {
    match owner {
        Owner::Pane(pane) => hex(&pane[..8]),
        Owner::Client => format!("cli-{}", hex(&client[..8])),
    }
}

/// Whether `name` is an owner folder, so a sweep leaves every other name alone.
pub(super) fn is_owner(name: &[u8]) -> bool {
    let digits = name.strip_prefix(b"cli-").unwrap_or(name);
    unhex::<8>(digits).is_some()
}

/// Names one Staged Upload: six bytes of milliseconds since the Unix epoch, then two random
/// bytes, so the names of one owner sort by creation time.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct UploadId([u8; 8]);

impl UploadId {
    pub(super) fn new(now: SystemTime, random: [u8; 2]) -> Self {
        let millis = now
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_millis());
        let millis = u64::try_from(millis).unwrap_or(u64::MAX).to_be_bytes();
        let mut id = [0; 8];
        id[..6].copy_from_slice(&millis[2..]);
        id[6..].copy_from_slice(&random);
        Self(id)
    }

    pub(super) fn parse(name: &[u8]) -> Option<Self> {
        unhex(name).map(Self)
    }

    pub(super) fn name(self) -> String {
        hex(&self.0)
    }

    pub(super) fn created(self) -> SystemTime {
        let mut millis = [0; 8];
        millis[2..].copy_from_slice(&self.0[..6]);
        UNIX_EPOCH + Duration::from_millis(u64::from_be_bytes(millis))
    }
}

/// Names one partial file by the BLAKE3 digest and the size of the whole file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct PartialKey {
    pub digest: [u8; 32],
    pub size: u64,
}

impl PartialKey {
    pub(super) fn name(self) -> CString {
        // Hex digits and a number hold no NUL.
        CString::new(format!("{}-{}", hex(&self.digest), self.size)).unwrap_or_default()
    }

    pub(super) fn parse(name: &[u8]) -> Option<Self> {
        let (digest, size) = name.split_at_checked(64)?;
        let size = std::str::from_utf8(size.strip_prefix(b"-")?).ok()?;
        // Only the name this build writes: no sign, no leading zero.
        let parsed: u64 = size.parse().ok()?;
        (parsed.to_string() == size).then_some(Self {
            digest: unhex(digest)?,
            size: parsed,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owner_folders_name_the_pane_or_the_client() {
        let mut pane = [0; 32];
        pane[..8].copy_from_slice(&[0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef]);
        let client = [0xfe; 32];
        assert_eq!(owner(Owner::Pane(pane), &client), "0123456789abcdef");
        assert_eq!(owner(Owner::Client, &client), "cli-fefefefefefefefe");
        assert!(is_owner(b"0123456789abcdef"));
        assert!(is_owner(b"cli-fefefefefefefefe"));
        for other in [
            &b".partial"[..],
            b".key",
            b"0123",
            b"cli-",
            b"0123456789ABCDEF",
        ] {
            assert!(!is_owner(other));
        }
    }

    #[test]
    fn upload_names_sort_by_creation_time_and_give_it_back() {
        let at = |millis| UNIX_EPOCH + Duration::from_millis(millis);
        // 2026-12-09T00:00:00Z.
        let early = UploadId::new(at(1_796_774_400_000), [0xff, 0xff]);
        let late = UploadId::new(at(1_796_774_400_001), [0, 0]);
        assert_eq!(early.name(), "01a258199000ffff");
        assert!(early.name() < late.name());
        assert_eq!(early.created(), at(1_796_774_400_000));
        assert_eq!(UploadId::parse(early.name().as_bytes()), Some(early));
        assert_eq!(UploadId::parse(b"01a258199000fff"), None);
        assert_eq!(UploadId::parse(b"index.json"), None);
    }

    #[test]
    fn partial_names_carry_the_digest_and_size() {
        let key = PartialKey {
            digest: [0xa5; 32],
            size: 1_048_576,
        };
        let name = key.name();
        assert_eq!(
            name.to_bytes(),
            format!("{}-1048576", "a5".repeat(32)).as_bytes()
        );
        assert_eq!(PartialKey::parse(name.to_bytes()), Some(key));
        for other in [
            format!("{}-", "a5".repeat(32)),
            format!("{}-01", "a5".repeat(32)),
            format!("{}-+1", "a5".repeat(32)),
            format!("{}1", "a5".repeat(32)),
            format!("{}-1", "A5".repeat(32)),
            "short-1".to_owned(),
        ] {
            assert_eq!(PartialKey::parse(other.as_bytes()), None, "{other}");
        }
    }
}
