use std::fmt;
use std::path::{Path, PathBuf};

/// The repository a Worktree belongs to, identified by its Main Worktree's root as git reports it.
///
/// Every Worktree of a repository reports the same Main Worktree first, so this identity is
/// stable across Worktrees without normalizing git's common directory.
#[derive(Clone, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub(crate) struct RepositoryIdentity {
    main_root: PathBuf,
}

impl RepositoryIdentity {
    pub(crate) fn new(main_root: PathBuf) -> Self {
        Self { main_root }
    }

    pub(crate) fn main_root(&self) -> &Path {
        &self.main_root
    }
}

impl fmt::Debug for RepositoryIdentity {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RepositoryIdentity")
            .field("main_root", &"<redacted>")
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repository_identities_should_redact_paths_in_debug_output() {
        let debug = format!(
            "{:?}",
            RepositoryIdentity::new("/home/someone/app".into())
        );

        assert!(!debug.contains("someone"), "{debug}");
    }
}
