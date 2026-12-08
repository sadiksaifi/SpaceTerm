mod download;
mod fake;
mod fs_sink;
mod fs_source;
mod upload;

use super::source::{LocalKind, SourceFile, SourceItem, UploadSource};
use super::{EntryPath, Error, Hash, LinkTarget, Mtime, Transfer, TransferEvent};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// Every event until the stream closes. Fails the test if it stays open too long.
fn events<P>(transfer: &Transfer<P>) -> Vec<TransferEvent<P>> {
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    let mut events = Vec::new();
    loop {
        match transfer.events().try_recv() {
            Ok(event) => events.push(event),
            Err(async_channel::TryRecvError::Closed) => return events,
            Err(async_channel::TryRecvError::Empty) => {
                assert!(
                    std::time::Instant::now() < deadline,
                    "the transfer never settled"
                );
                std::thread::sleep(Duration::from_millis(2));
            }
        }
    }
}

fn mtime() -> Mtime {
    Mtime {
        seconds: 1_700_000_000,
        nanos: 5,
    }
}

/// Deterministic, non-repeating file contents.
fn contents(seed: u8, len: usize) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(len);
    let mut hasher = blake3::Hasher::new();
    hasher.update(&[seed]);
    let mut reader = hasher.finalize_xof();
    bytes.resize(len, 0);
    reader.fill(&mut bytes);
    bytes
}

/// An upload source held in memory: the file-access boundary a mobile app would supply.
#[derive(Clone)]
struct MemorySource {
    entries: Vec<(u32, &'static str, Memory)>,
    /// Bytes read from files, hashing included.
    read: Arc<AtomicU64>,
}

#[derive(Clone)]
enum Memory {
    File(Arc<Vec<u8>>, Option<Hash>),
    Directory,
    Symlink(&'static [u8]),
}

impl MemorySource {
    fn new() -> Self {
        Self {
            entries: Vec::new(),
            read: Arc::default(),
        }
    }

    fn file(mut self, item: u32, path: &'static str, bytes: Vec<u8>) -> Self {
        self.entries
            .push((item, path, Memory::File(Arc::new(bytes), None)));
        self
    }

    fn hashed_file(mut self, item: u32, path: &'static str, bytes: Vec<u8>, hash: Hash) -> Self {
        self.entries
            .push((item, path, Memory::File(Arc::new(bytes), Some(hash))));
        self
    }

    fn directory(mut self, item: u32, path: &'static str) -> Self {
        self.entries.push((item, path, Memory::Directory));
        self
    }

    fn symlink(mut self, item: u32, path: &'static str, target: &'static [u8]) -> Self {
        self.entries.push((item, path, Memory::Symlink(target)));
        self
    }
}

impl UploadSource for MemorySource {
    fn entries(&mut self, _cancelled: &dyn Fn() -> bool) -> Result<Vec<SourceItem>, Error> {
        Ok(self
            .entries
            .iter()
            .map(|(item, path, memory)| SourceItem {
                item: *item,
                path: EntryPath(path.as_bytes().to_vec()),
                kind: match memory {
                    Memory::File(bytes, hash) => LocalKind::File {
                        size: bytes.len() as u64,
                        mode: 0o644,
                        mtime: mtime(),
                        hash: hash.clone(),
                    },
                    Memory::Directory => LocalKind::Directory {
                        mode: 0o755,
                        mtime: mtime(),
                    },
                    Memory::Symlink(target) => LocalKind::Symlink {
                        target: LinkTarget(target.to_vec()),
                    },
                },
            })
            .collect())
    }

    fn open(&mut self, entry: u32) -> Result<Box<dyn SourceFile>, Error> {
        match &self.entries[entry as usize].2 {
            Memory::File(bytes, _) => Ok(Box::new(MemoryFile {
                bytes: Arc::clone(bytes),
                read: Arc::clone(&self.read),
            })),
            _ => Err(Error::InvalidEntry),
        }
    }
}

struct MemoryFile {
    bytes: Arc<Vec<u8>>,
    read: Arc<AtomicU64>,
}

impl SourceFile for MemoryFile {
    fn read_at(&mut self, offset: u64, into: &mut [u8]) -> Result<usize, Error> {
        let start = (offset as usize).min(self.bytes.len());
        let count = into.len().min(self.bytes.len() - start);
        into[..count].copy_from_slice(&self.bytes[start..start + count]);
        self.read.fetch_add(count as u64, Ordering::Relaxed);
        Ok(count)
    }

    fn check(&self) -> Result<(), Error> {
        Ok(())
    }
}

/// A fresh directory under the system temporary directory, removed on drop.
struct Scratch(std::path::PathBuf);

impl Scratch {
    fn new() -> Self {
        let mut id = [0u8; 8];
        getrandom::fill(&mut id).unwrap();
        let name = id
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        let path = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("st-transfer-{name}"));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn path(&self, relative: &str) -> std::path::PathBuf {
        self.0.join(relative)
    }

    fn write(&self, relative: &str, bytes: &[u8]) -> std::path::PathBuf {
        let path = self.path(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, bytes).unwrap();
        path
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn mkfifo(path: &std::path::Path) {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
    // SAFETY: `path` is a NUL-terminated string that outlives the call.
    assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o644) }, 0);
}
