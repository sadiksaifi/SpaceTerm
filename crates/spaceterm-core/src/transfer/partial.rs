//! Partial files: the bytes of an upload before its commit, kept in `uploads/.partial` under
//! the hash and size of the file they become.
//!
//! - **Resume.** A partial file outlives its transfer, so a retry of the same file continues
//!   from the last byte that was written durably, from any client.
//! - **One writer.** Only one data stream writes a partial at a time. Another transfer's stream
//!   is refused as `upload_in_progress`, and so is any stream once the partial is whole, so the
//!   bytes a commit verified stay the bytes it places. A transfer that asks for fresh plans
//!   takes its own partial over: its earlier stream then writes nothing more.
//! - **Holders.** Every open transfer that plans a file holds its partial. A partial with a
//!   holder is never swept, and it moves to its destination only when the transfer placing it
//!   is its sole holder; otherwise that transfer takes a copy.
//!
//! Every filesystem call on one partial runs under that partial's own lock, so discarding,
//! sweeping, taking over and placing never interleave. Nothing here blocks another partial.
use super::fs;
use super::layout::PartialKey;
use spaceterm_protocol::transfer::{Error, Mtime, TransferId};
use std::collections::HashMap;
use std::ffi::CString;
use std::fs::File;
use std::io;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::fs::FileExt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

/// One transfer of one Client Identity.
pub(super) type Holder = ([u8; 32], TransferId);

pub(super) struct Partials {
    directory: OwnedFd,
    slots: Mutex<HashMap<PartialKey, Arc<Slot>>>,
    /// Numbers the leases, so no two leases of any partial share a number.
    leases: AtomicU64,
}

#[derive(Default)]
struct Slot {
    state: Mutex<SlotState>,
}

#[derive(Default)]
struct SlotState {
    holders: Vec<Holder>,
    /// The transfer whose data stream writes the file now.
    writer: Option<Holder>,
    /// Counts takeovers. A writer of an earlier generation writes nothing more.
    generation: u64,
    /// The slot left the table. Whoever still holds it looks the key up again.
    dead: bool,
    /// The number of the last lease, zero before the first.
    lease: u64,
}

/// The right of one data stream to write a partial file.
pub(super) struct Lease {
    slot: Arc<Slot>,
    holder: Holder,
    generation: u64,
    number: u64,
    file: File,
}

/// Why a write through a [`Lease`] did not happen.
pub(super) enum WriteError {
    /// The transfer took the partial over, was cancelled or placed the file.
    Superseded,
    Io(io::Error),
}

/// What a transfer did with a partial it placed from.
pub(super) enum Taken {
    /// The file moved to its destination, so the partial is gone.
    Moved,
    /// The transfer no longer needs the partial, which stays for its other holders or is
    /// discarded when it has none.
    Released,
    /// The transfer keeps holding the partial.
    Kept,
}

impl Partials {
    pub(super) fn new(directory: OwnedFd) -> Self {
        Self {
            directory,
            slots: Mutex::default(),
            leases: AtomicU64::new(0),
        }
    }

    pub(super) fn directory(&self) -> BorrowedFd<'_> {
        self.directory.as_fd()
    }

    fn slots(&self) -> MutexGuard<'_, HashMap<PartialKey, Arc<Slot>>> {
        self.slots.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Runs `with` under the lock of the live slot of `key`, creating the slot when none is
    /// in the table.
    fn with<T>(&self, key: PartialKey, with: impl FnOnce(&mut SlotState, &Arc<Slot>) -> T) -> T {
        let mut with = Some(with);
        loop {
            let slot = Arc::clone(self.slots().entry(key).or_default());
            let mut state = slot.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.dead {
                drop(state);
                let mut slots = self.slots();
                if slots.get(&key).is_some_and(|live| Arc::ptr_eq(live, &slot)) {
                    slots.remove(&key);
                }
                continue;
            }
            let result = with.take().map(|with| with(&mut state, &slot));
            // A slot nothing holds leaves the table, so the table only grows with open
            // transfers.
            if state.holders.is_empty() && state.writer.is_none() {
                state.dead = true;
                drop(state);
                let mut slots = self.slots();
                if slots.get(&key).is_some_and(|live| Arc::ptr_eq(live, &slot)) {
                    slots.remove(&key);
                }
            }
            if let Some(result) = result {
                return result;
            }
        }
    }

    fn open(&self, name: &CString, create: bool) -> io::Result<File> {
        let flags = libc::O_RDWR | libc::O_NOFOLLOW | if create { libc::O_CREAT } else { 0 };
        let file = File::from(fs::open_at(self.directory(), name, flags, 0o600)?);
        let facts = fs::facts(file.as_fd())?;
        if facts.kind != fs::Kind::File || facts.links != 1 {
            // Nothing this build wrote. Upload Staging is private, so this is damage.
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(file)
    }

    /// Makes `holder` a holder of the partial of `key` and returns how many of its bytes are
    /// durable: where a data stream continues. A data stream `holder` still has on the partial
    /// writes nothing more. `now` becomes the file's modification time, so a partial in use
    /// never ages.
    pub(super) fn hold(&self, key: PartialKey, holder: Holder, now: Mtime) -> io::Result<u64> {
        self.with(key, |state, _| {
            if !state.holders.contains(&holder) {
                state.holders.push(holder);
            }
            if state.writer == Some(holder) {
                state.writer = None;
                state.generation += 1;
            }
            let name = key.name();
            let file = match self.open(&name, true) {
                Ok(file) => file,
                Err(error) if error.kind() == io::ErrorKind::InvalidData => {
                    fs::remove_at(self.directory(), &name, false)?;
                    self.open(&name, true)?
                }
                Err(error) => return Err(error),
            };
            // More bytes than the file has are no prefix of it.
            if file.metadata()?.len() > key.size {
                file.set_len(0)?;
            }
            let _ = fs::touch(file.as_fd(), now);
            file.sync_all()?;
            fs::sync(self.directory());
            Ok(file.metadata()?.len())
        })
    }

    /// Ends `holder`'s hold on the partial of `key`. When no other transfer holds or writes
    /// it, the file is removed with `discard`, and also when it holds no byte: such a file has
    /// nothing to continue, as after an upload that was refused before any byte arrived.
    pub(super) fn release(&self, key: PartialKey, holder: Holder, discard: bool) {
        self.with(key, |state, _| {
            state.holders.retain(|held| *held != holder);
            if state.writer == Some(holder) {
                state.writer = None;
                state.generation += 1;
            }
            if !state.holders.is_empty() || state.writer.is_some() {
                return;
            }
            let name = key.name();
            let empty = || {
                self.open(&name, false)
                    .and_then(|file| file.metadata())
                    .is_ok_and(|metadata| metadata.len() == 0)
            };
            if discard || empty() {
                let _ = fs::remove_at(self.directory(), &name, false);
                fs::sync(self.directory());
            }
        });
    }

    /// Lets `holder`'s data stream write the partial of `key`. Another transfer's stream that
    /// writes it now refuses this one as [`Error::UploadInProgress`], and so does a partial
    /// that is already whole: another stream finished it since this one's plan.
    pub(super) fn lease(&self, key: PartialKey, holder: Holder) -> Result<Lease, Error> {
        self.with(key, |state, slot| {
            match state.writer {
                Some(writer) if writer != holder => return Err(Error::UploadInProgress),
                // The transfer's own earlier stream.
                Some(_) => state.generation += 1,
                None => {}
            }
            if !state.holders.contains(&holder) {
                return Err(Error::NotFound);
            }
            let file = self
                .open(&key.name(), false)
                .map_err(|error| fs::classify(&error))?;
            if file.metadata().map_err(|error| fs::classify(&error))?.len() >= key.size {
                return Err(Error::UploadInProgress);
            }
            let number = self.leases.fetch_add(1, Ordering::Relaxed) + 1;
            state.lease = number;
            state.writer = Some(holder);
            Ok(Lease {
                slot: Arc::clone(slot),
                holder,
                generation: state.generation,
                number,
                file,
            })
        })
    }

    /// Whether no data stream wrote the partial of `key` since the lease `number`, and none
    /// writes it now.
    pub(super) fn unchanged_since(&self, key: PartialKey, number: u64) -> bool {
        self.with(key, |state, _| {
            state.lease == number && state.writer.is_none()
        })
    }

    /// The whole partial of `key`, to read.
    pub(super) fn read(&self, key: PartialKey) -> io::Result<File> {
        self.with(key, |_, _| self.open(&key.name(), false))
    }

    /// Removes the partial of `key` after its bytes failed their hash, unless a data stream
    /// writes it now. Its holders keep holding the name, and start over.
    pub(super) fn discard_corrupt(&self, key: PartialKey) {
        self.with(key, |state, _| {
            if state.writer.is_none() {
                state.generation += 1;
                let _ = fs::remove_at(self.directory(), &key.name(), false);
                fs::sync(self.directory());
            }
        });
    }

    /// Lets `holder` place the partial of `key`, which must still be the whole file of the
    /// device and inode `verified`. `place` gets the directory and name of the file, the open
    /// file, and whether the file may move away: no stream writes it, and no transfer holds
    /// it but `holder` and those in `waiting`, whose connections ended. It runs under the
    /// partial's lock, so no stream writes meanwhile.
    pub(super) fn take<T>(
        &self,
        key: PartialKey,
        verified: (u64, u64),
        holder: Holder,
        waiting: &[Holder],
        place: impl FnOnce(BorrowedFd<'_>, &CString, &File, bool) -> (T, Taken),
    ) -> io::Result<T> {
        self.with(key, |state, _| {
            let name = key.name();
            let file = self.open(&name, false)?;
            let facts = fs::facts(file.as_fd())?;
            if (facts.device, facts.inode) != verified || facts.size != key.size {
                // Another upload moved the verified file away, and the name holds a file no
                // commit checked.
                return Err(io::ErrorKind::InvalidData.into());
            }
            // A transfer whose connection ended only waits for its client. It gives the file
            // up to one that places it, and starts over should its client come back.
            let last = |state: &SlotState| {
                state.writer.is_none()
                    && state
                        .holders
                        .iter()
                        .all(|held| *held == holder || waiting.contains(held))
            };
            let sole = last(state);
            let (result, taken) = place(self.directory(), &name, &file, sole);
            match taken {
                Taken::Moved => {
                    state.holders.clear();
                    state.generation += 1;
                    fs::sync(self.directory());
                }
                Taken::Released => {
                    state.holders.retain(|held| *held != holder);
                    if last(state) {
                        state.holders.clear();
                        state.generation += 1;
                        let _ = fs::remove_at(self.directory(), &name, false);
                        fs::sync(self.directory());
                    }
                }
                Taken::Kept => {}
            }
            Ok(result)
        })
    }

    pub(super) fn sweep(&self, expired: impl Fn(Mtime) -> bool) {
        loop {
            // In rounds, so a directory of any size needs only bounded memory. Removing names
            // brings the rest into the next round's listing.
            let Ok((names, more)) = fs::names(self.directory(), 16_384) else {
                return;
            };
            let mut removed = false;
            for key in names.iter().filter_map(|name| PartialKey::parse(name)) {
                removed |= self.with(key, |state, _| {
                    if !state.holders.is_empty() || state.writer.is_some() {
                        return false;
                    }
                    let name = key.name();
                    let old = fs::facts_at(self.directory(), &name).is_ok_and(|facts| {
                        facts.kind != fs::Kind::Directory && expired(facts.mtime)
                    });
                    old && fs::remove_at(self.directory(), &name, false).is_ok()
                });
            }
            if !(more && removed) {
                break;
            }
        }
        fs::sync(self.directory());
    }
}

impl Lease {
    /// This lease's number, which no other lease shares.
    pub(super) fn number(&self) -> u64 {
        self.number
    }

    /// Writes `bytes` at `offset`, unless the lease was superseded.
    pub(super) fn write(&self, offset: u64, bytes: &[u8]) -> Result<(), WriteError> {
        let state = self.slot.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.dead || state.generation != self.generation || state.writer != Some(self.holder) {
            return Err(WriteError::Superseded);
        }
        self.file
            .write_all_at(bytes, offset)
            .map_err(WriteError::Io)
    }

    /// Makes what was written durable.
    pub(super) fn sync(&self) -> io::Result<()> {
        self.file.sync_data()
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let mut state = self.slot.state.lock().unwrap_or_else(|e| e.into_inner());
        if !state.dead && state.generation == self.generation && state.writer == Some(self.holder) {
            state.writer = None;
        }
    }
}
