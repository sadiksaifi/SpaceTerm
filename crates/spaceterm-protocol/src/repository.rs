//! Bounded Git facts from the owning server. Paths describe that server and grant no local authority.
use serde::{Deserialize, Serialize};
use std::{
    fmt,
    path::{Path, PathBuf},
    sync::Arc,
};
use thiserror::Error;

/// What `HEAD` names.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum RepositoryHead {
    Branch(Arc<str>),
    /// A detached `HEAD`, carrying the abbreviated commit id.
    Detached(Arc<str>),
    /// A branch with no commits yet.
    Unborn(Arc<str>),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Divergence {
    pub ahead: u32,
    pub behind: u32,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Upstream {
    /// The upstream's short name, such as `origin/main`.
    pub name: Arc<str>,
    /// `None` when the configured upstream no longer exists.
    pub divergence: Option<Divergence>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct OperationStep {
    pub current: u32,
    pub total: u32,
}

/// An unfinished multi-step git operation, in Starship's `git_state` precedence order.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum RepositoryOperation {
    Rebasing {
        step: Option<OperationStep>,
    },
    /// `git am`.
    Applying {
        step: Option<OperationStep>,
    },
    Merging,
    Reverting,
    CherryPicking,
    Bisecting,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum ChangeKind {
    Staged,
    Modified,
    Deleted,
    Renamed,
    Conflicted,
    Untracked,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ChangeEntry {
    pub kind: ChangeKind,
    /// Repository-relative path, sanitized for display.
    pub path: Arc<str>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum ChangeTotal {
    Exact(u32),
    /// The output was truncated after this many records.
    AtLeast(u32),
}

impl Default for ChangeTotal {
    fn default() -> Self {
        Self::Exact(0)
    }
}

/// Changed paths by kind. A path counts once in `total` and once per kind it has.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ChangeSummary {
    pub total: ChangeTotal,
    pub staged: u32,
    pub modified: u32,
    pub deleted: u32,
    pub renamed: u32,
    pub conflicted: u32,
    pub untracked: u32,
    /// The first [`MAXIMUM_CHANGE_ENTRIES`] records, in git's order.
    pub entries: Vec<ChangeEntry>,
}

/// The most changed paths retained for the Repository Status popover.
pub const MAXIMUM_CHANGE_ENTRIES: usize = 20;

/// Whether a read may use Git's built-in fsmonitor daemon.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub enum FsmonitorPolicy {
    #[default]
    Disabled,
    Builtin,
}

#[derive(Clone, Copy, Debug, Error, Eq, PartialEq, Serialize, Deserialize)]
/// Content-free Repository Status read failure.
pub enum RepositoryReadError {
    #[error("git is unavailable")]
    ToolMissing,
    #[error("the repository could not be read")]
    Unavailable,
    #[error("the repository read exceeded its deadline")]
    TimedOut,
    #[error("the repository read was cancelled")]
    Cancelled,
    #[error("the repository read exceeded its output limit")]
    OutputTooLarge,
    #[error("the repository read returned an invalid response")]
    InvalidResponse,
}

/// A GitHub repository named by a remote URL: the Pull Request lookup's `--repo` target.
#[derive(Clone, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub struct GitHubRepository {
    /// Lowercase host name, such as `github.com` or an Enterprise host.
    pub host: Arc<str>,
    pub owner: Arc<str>,
    pub name: Arc<str>,
}

impl fmt::Debug for GitHubRepository {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("GitHubRepository(<redacted>)")
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
pub struct ToolVersion {
    pub major: u16,
    pub minor: u16,
    pub patch: u16,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub enum GitToolStatus {
    #[default]
    Unknown,
    Ready(ToolVersion),
    TooOld(ToolVersion),
    NotFound,
}

/// What a Worktree has checked out.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum WorktreeHead {
    /// A branch's short name, such as `feature/login`.
    Branch(String),
    /// A detached commit's short object name.
    Detached(String),
    /// A bare repository has no work tree and no checkout.
    Bare,
}

/// One entry of `git worktree list`.
#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
pub struct WorktreeRecord {
    /// The work tree root as git reports it.
    pub root: PathBuf,
    pub head: WorktreeHead,
    pub locked: bool,
    /// Git reports the work tree as prunable: its directory no longer exists.
    pub missing: bool,
}

impl std::fmt::Debug for WorktreeRecord {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("WorktreeRecord")
            .field("root", &"<redacted>")
            .field("locked", &self.locked)
            .field("missing", &self.missing)
            .finish_non_exhaustive()
    }
}

/// One Pull Request lookup: the base repository, the head branch, and the account that owns the
/// head when it lives in a fork.
#[derive(Clone, Eq, Hash, PartialEq, Serialize, Deserialize)]
pub struct PullRequestQuery {
    pub repository: GitHubRepository,
    pub head_branch: Arc<str>,
    /// The push remote's owner. When known, every pull request must come from it.
    pub head_owner: Option<Arc<str>>,
}

impl fmt::Debug for PullRequestQuery {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("PullRequestQuery(<redacted>)")
    }
}

/// Facts for one validated directory. Failures preserve the last successful facts as stale.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirectoryFacts {
    pub directory: PathBuf,
    pub repository: Option<Repository>,
    pub worktrees: Option<WorktreeInventory>,
    pub failure: Option<RepositoryReadError>,
    /// The directory is inside a work tree repository's Git directory, such as `.git/hooks`.
    /// Repository Status shows nothing there, but the directory is inside its repository.
    pub inside_git_directory: bool,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Repository {
    pub root: PathBuf,
    pub head: RepositoryHead,
    pub commit: Option<Arc<str>>,
    pub upstream: Option<Upstream>,
    pub operation: Option<RepositoryOperation>,
    /// Change counting can fail independently of branch, upstream, and Worktree discovery.
    pub changes: Result<ChangeSummary, RepositoryReadError>,
    /// A pending count carries the last successful summary, or an unavailable placeholder.
    /// Readers that understand progress ignore that placeholder until the count finishes.
    pub counting: Option<ChangeCounting>,
    /// Parsed target only. Raw remote URLs and Git configuration stay on the server.
    pub pull_request: Option<PullRequestQuery>,
}

/// Progress for an incomplete change count; the last successful summary can remain visible.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChangeCounting {
    /// The count has not run long enough to announce progress.
    Pending,
    /// The count has exceeded the presentation delay.
    Counting,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeInventory {
    pub main_root: PathBuf,
    pub current: Option<usize>,
    pub worktrees: Vec<WorktreeRecord>,
}
/// The Worktree that holds a Workspace's Pinned Directory. See [`Snapshot::pinned_worktree`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PinnedWorktree<'a> {
    /// The Main Worktree of its repository, as git reports it.
    pub main_root: &'a Path,
    pub worktree: &'a WorktreeRecord,
    /// Whether it is the Main Worktree.
    pub main: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    /// Server boot that owns this revision sequence.
    pub boot: crate::hierarchy::Id,
    pub revision: u64,
    pub git: GitToolStatus,
    pub directories: Vec<DirectoryFacts>,
}

impl Snapshot {
    /// The facts the server read for one directory it reported.
    pub fn facts(&self, directory: &Path) -> Option<&DirectoryFacts> {
        self.directories
            .iter()
            .find(|facts| facts.directory == directory)
    }

    /// The Worktrees of the repository containing one directory, as git on the server lists them.
    ///
    /// A failed read keeps the directory's last listing, which a removed Worktree would keep
    /// forever. Another directory in the same repository that the server still reads lists its
    /// current Worktrees instead. Without one, the last listing stays.
    pub fn directory_worktrees(&self, directory: &Path) -> Option<&WorktreeInventory> {
        let facts = self.facts(directory)?;
        let last = facts.worktrees.as_ref()?;
        if facts.failure.is_none() {
            return Some(last);
        }
        self.current_worktrees(&last.main_root).or(Some(last))
    }

    /// The Worktrees of the repository whose Main Worktree is `main_root`.
    ///
    /// The Main Worktree's own reading comes first. A bare Main Worktree has no work tree, so the
    /// server reads no Worktrees there; any directory whose read lists its repository does.
    pub fn repository_worktrees(&self, main_root: &Path) -> Option<&WorktreeInventory> {
        self.directory_worktrees(main_root)
            .or_else(|| self.current_worktrees(main_root))
    }

    /// The listed Worktree that holds `workspace`'s Pinned Directory, as the owning server read
    /// it. Git on that server reports physical roots and finds the Worktree containing the
    /// directory itself, so the answer holds where the Pinned Directory spells its path through a
    /// symbolic link. A Workspace without a Pinned Directory, or whose Pinned Directory the server
    /// placed in no Worktree, has none.
    ///
    /// When the Pinned Directory's latest read failed, the Worktree it last named counts only
    /// while a current listing of its repository still lists it.
    pub fn pinned_worktree(
        &self,
        workspace: &crate::hierarchy::Workspace,
    ) -> Option<PinnedWorktree<'_>> {
        let pin = workspace.pinned_directory.as_deref()?;
        let read = self.facts(pin)?.worktrees.as_ref()?;
        let root = &read.worktrees.get(read.current?)?.root;
        let listing = self.directory_worktrees(pin)?;
        let worktree = listing.worktrees.iter().find(|tree| tree.root == *root)?;
        Some(PinnedWorktree {
            main_root: &listing.main_root,
            worktree,
            main: worktree.root == listing.main_root,
        })
    }

    /// The listing of the repository whose Main Worktree is `main_root` from a directory whose
    /// latest read succeeded. The first by path is chosen so every reading picks the same one.
    fn current_worktrees(&self, main_root: &Path) -> Option<&WorktreeInventory> {
        self.directories
            .iter()
            .filter(|facts| facts.failure.is_none())
            .filter_map(|facts| Some((&facts.directory, facts.worktrees.as_ref()?)))
            .filter(|(_, inventory)| inventory.main_root == main_root)
            .min_by_key(|(directory, _)| *directory)
            .map(|(_, inventory)| inventory)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hierarchy::Workspace;

    const MAIN: &str = "/private/tmp/api";
    const FEATURE: &str = "/private/tmp/worktrees/feature";

    fn tree(root: &str) -> WorktreeRecord {
        WorktreeRecord {
            root: root.into(),
            head: WorktreeHead::Detached("abc1234".into()),
            locked: false,
            missing: false,
        }
    }

    /// The facts of `directory`, which git placed in the listed Worktree `current`.
    fn read(directory: &str, current: usize, roots: &[&str]) -> DirectoryFacts {
        DirectoryFacts {
            directory: directory.into(),
            repository: None,
            worktrees: Some(WorktreeInventory {
                main_root: MAIN.into(),
                current: Some(current),
                worktrees: roots.iter().map(|root| tree(root)).collect(),
            }),
            failure: None,
            inside_git_directory: false,
        }
    }

    fn snapshot(directories: Vec<DirectoryFacts>) -> Snapshot {
        Snapshot {
            boot: [1; 32],
            revision: 1,
            git: GitToolStatus::Unknown,
            directories,
        }
    }

    fn pinned(pin: Option<&str>) -> Workspace {
        Workspace {
            id: [2; 32],
            name: "feature".into(),
            name_version: 0,
            pin_version: 0,
            pinned_directory: pin.map(PathBuf::from),
            root_tab: [3; 32],
            tabs: Vec::new(),
            group: None,
            group_version: 0,
        }
    }

    /// `/tmp` is a symbolic link to `/private/tmp`, and git reports physical roots.
    #[test]
    fn a_pin_spelled_through_a_symbolic_link_names_the_worktree_git_placed_it_in() {
        let snapshot = snapshot(vec![
            read("/tmp/worktrees/feature/src", 1, &[MAIN, FEATURE]),
            read("/tmp/api", 0, &[MAIN, FEATURE]),
        ]);
        let feature = snapshot
            .pinned_worktree(&pinned(Some("/tmp/worktrees/feature/src")))
            .unwrap();
        assert_eq!(
            (feature.main_root, &*feature.worktree.root, feature.main),
            (Path::new(MAIN), Path::new(FEATURE), false)
        );
        let main = snapshot.pinned_worktree(&pinned(Some("/tmp/api"))).unwrap();
        assert_eq!((&*main.worktree.root, main.main), (Path::new(MAIN), true));
    }

    #[test]
    fn a_scratch_workspace_or_a_pin_outside_every_worktree_has_none() {
        let mut outside = read("/tmp/notes", 0, &[]);
        outside.worktrees = None;
        let snapshot = snapshot(vec![outside]);
        assert_eq!(snapshot.pinned_worktree(&pinned(None)), None);
        assert_eq!(snapshot.pinned_worktree(&pinned(Some("/tmp/notes"))), None);
        assert_eq!(snapshot.pinned_worktree(&pinned(Some("/tmp/unread"))), None);
    }

    /// A failed read keeps the Worktree the pin last named, which git has since removed.
    #[test]
    fn a_failed_read_names_its_last_worktree_only_while_git_still_lists_it() {
        let mut stale = read("/tmp/worktrees/feature", 1, &[MAIN, FEATURE]);
        stale.failure = Some(RepositoryReadError::Unavailable);
        let pin = pinned(Some("/tmp/worktrees/feature"));
        let listed = snapshot(vec![stale.clone(), read("/tmp/api", 0, &[MAIN, FEATURE])]);
        assert_eq!(
            listed
                .pinned_worktree(&pin)
                .map(|tree| &*tree.worktree.root),
            Some(Path::new(FEATURE))
        );
        let removed = snapshot(vec![stale, read("/tmp/api", 0, &[MAIN])]);
        assert_eq!(removed.pinned_worktree(&pin), None);
    }
}
