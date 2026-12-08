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
