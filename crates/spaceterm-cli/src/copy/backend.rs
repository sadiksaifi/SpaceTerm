//! The seam between `cp` and a route's transfers and folder reads on the selected machine.

/// One entry of a folder on the machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    /// A folder, or a symlink to one.
    pub directory: bool,
}

/// A folder's entries, in any order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Listing {
    pub entries: Vec<Entry>,
    /// The machine stopped listing at its limit.
    pub truncated: bool,
}

/// What a transfer is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Bytes are moving.
    Transferring,
    /// The receiving side checks every file's hash.
    Verifying,
    /// The receiving side places the files.
    Finishing,
}

/// How far a transfer got, across all its items.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Progress {
    /// Items, counting each source as one, that are done.
    pub done_items: u64,
    pub total_items: u64,
    /// Bytes the receiving side confirmed.
    pub bytes: u64,
    pub total_bytes: u64,
    /// Bytes a second, recently.
    pub rate: u64,
    pub phase: Phase,
}
