//! Git facts a SpaceTerm Server read for the directories its Workspaces show.
//!
//! The server reads Repository Status and Worktree inventory on its own machine and publishes them
//! with its live inventory. It retains none of them. This client presents the facts in the views it
//! already has and adds only what stays local: its Git Settings and Pull Requests from its own
//! GitHub CLI.
//!
//! Every path here names the server's files. A path is displayed, or compared with other server
//! values to find the facts for a view; it is never read, opened, or acted on here, even when the
//! server runs on this machine.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use spaceterm_core::hierarchy::{Id, Pane, Workspace};
use spaceterm_core::repository::{
    ChangeCounting, DirectoryFacts, RepositoryReadError, Snapshot, WorktreeInventory,
};

use crate::repository_status::{
    ChangeState, Freshness, PullRequest, RemoteMachineKey, RepositoryKey, RepositoryMachine,
    RepositoryRoot, RepositoryStatus, RepositoryStatusPreferences, RepositoryView,
};
use crate::ui::repository_status_store::CorePullRequestKey;

/// The machine every server repository is keyed by. Its root is an opaque spelling rather than a
/// local path, so no local read or file action can start from it.
const CORE_MACHINE: &str = "spaceterm-core";

/// The server's latest Git facts, and when this client first saw each directory's current facts.
#[derive(Debug, Default)]
pub(crate) struct CoreRepositories {
    snapshot: Option<Snapshot>,
    /// A status reads this as its update time. It changes only when the facts do, so an unchanged
    /// reading presents an unchanged view.
    seen: HashMap<PathBuf, Instant>,
    /// An exact linked root can disappear before its own first read, or across a Core restart.
    /// Keep the classification for this pin until a successful read replaces it.
    checkouts: HashMap<Id, (u64, Checkout)>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Checkout {
    NotLinkedRoot,
    Present,
    Hidden,
    Reopened,
}

/// What this client adds to the server's facts when it presents them.
pub(crate) struct LocalPresentation<'a> {
    pub(crate) preferences: RepositoryStatusPreferences,
    /// Whether this client is connected to the server. Facts kept from before a disconnection are
    /// presented as last known, because the server may have read newer ones since.
    pub(crate) connected: bool,
    /// The cached Pull Request this client's GitHub CLI found for a server branch.
    pub(crate) pull_request: &'a dyn Fn(&CorePullRequestKey) -> Option<PullRequest>,
}

impl CoreRepositories {
    /// Accepts the server's latest reading, and reports whether it differs from the one
    /// presented. A new revision can arrive while the organization revision stays the same, and a
    /// restarted server starts a new revision sequence, so the server boot identifies it too.
    pub(crate) fn accept(&mut self, snapshot: Option<&Snapshot>, now: Instant) -> bool {
        let revision = |snapshot: Option<&Snapshot>| {
            snapshot.map(|snapshot| (snapshot.boot, snapshot.revision))
        };
        if revision(self.snapshot.as_ref()) == revision(snapshot) {
            return false;
        }
        let previous = self.snapshot.take();
        let mut seen = HashMap::new();
        for facts in snapshot.iter().flat_map(|snapshot| &snapshot.directories) {
            let Some(repository) = &facts.repository else {
                continue;
            };
            let unchanged = previous
                .as_ref()
                .and_then(|previous| previous.facts(&facts.directory))
                .and_then(|previous| previous.repository.as_ref())
                .is_some_and(|previous| previous == repository);
            let at = self
                .seen
                .get(&facts.directory)
                .copied()
                .filter(|_| unchanged)
                .unwrap_or(now);
            seen.insert(facts.directory.clone(), at);
        }
        self.seen = seen;
        self.snapshot = snapshot.cloned();
        true
    }

    /// A missing directory alone cannot distinguish a removed checkout from an ordinary pin.
    /// Only hide a known linked root, and never infer deletion from a failed Git command.
    pub(super) fn reconcile_checkouts(&mut self, workspaces: &[Workspace]) {
        let Some(snapshot) = &self.snapshot else {
            return;
        };
        let listed: std::collections::HashSet<&Path> = snapshot
            .directories
            .iter()
            .filter(|facts| facts.failure.is_none())
            .filter_map(|facts| facts.worktrees.as_ref())
            .flat_map(|list| {
                list.worktrees
                    .iter()
                    .filter(move |tree| tree.root != list.main_root)
            })
            .map(|tree| tree.root.as_path())
            .collect();
        self.checkouts.retain(|id, (version, _)| {
            workspaces
                .iter()
                .any(|w| w.id == *id && w.pin_version == *version)
        });
        for workspace in workspaces {
            let Some(pin) = workspace.pinned_directory.as_deref() else {
                continue;
            };
            let facts = snapshot.facts(pin);
            let own_listing = facts.and_then(|f| f.worktrees.as_ref());
            // Git can still list a moved checkout after another directory takes its path.
            // Only use a sibling's listing when the pin has no classification of its own.
            let linked = own_listing.is_some_and(|list| {
                list.main_root != pin
                    && list
                        .current
                        .and_then(|i| list.worktrees.get(i))
                        .is_some_and(|tree| tree.root == pin)
            });
            if self.pin_classified(workspace) || (own_listing.is_some() && !linked) {
                let state = if linked {
                    Checkout::Present
                } else {
                    Checkout::NotLinkedRoot
                };
                self.checkouts
                    .insert(workspace.id, (workspace.pin_version, state));
                continue;
            }
            if linked || (own_listing.is_none() && listed.contains(pin)) {
                self.checkouts
                    .entry(workspace.id)
                    .or_insert((workspace.pin_version, Checkout::Present));
            }
            if facts.is_some_and(|f| f.failure == Some(RepositoryReadError::DirectoryMissing))
                && let Some((_, state @ Checkout::Present)) = self.checkouts.get_mut(&workspace.id)
            {
                *state = Checkout::Hidden;
            }
        }
    }

    pub(super) fn hidden_checkout(&self, workspace: &Workspace) -> bool {
        self.checkouts.get(&workspace.id) == Some(&(workspace.pin_version, Checkout::Hidden))
    }

    pub(super) fn reopen_checkout(&mut self, id: Id) {
        if let Some((_, state @ Checkout::Hidden)) = self.checkouts.get_mut(&id) {
            *state = Checkout::Reopened;
        }
    }

    /// The facts the server read for one directory it reported.
    pub(crate) fn facts(&self, directory: &Path) -> Option<&DirectoryFacts> {
        self.snapshot.as_ref()?.facts(directory)
    }

    /// The Worktrees of the repository whose Main Worktree is `main_root`, including a bare one.
    pub(crate) fn repository_worktrees(&self, main_root: &Path) -> Option<&WorktreeInventory> {
        self.snapshot.as_ref()?.repository_worktrees(main_root)
    }

    /// The Worktrees of the repository a Workspace is in, as git on the server lists them.
    /// [`spaceterm_core::organize::workspace_listing`] owns the rule the CLI shares.
    pub(crate) fn workspace_worktrees(&self, workspace: &Workspace) -> Option<&WorktreeInventory> {
        spaceterm_core::organize::workspace_listing(workspace, self.snapshot.as_ref()?)
    }

    /// The listed Worktree that holds a Workspace's Pinned Directory, as its server found it.
    /// [`Snapshot::pinned_worktree`] owns the rule the CLI shares.
    pub(crate) fn pinned_worktree(
        &self,
        workspace: &Workspace,
    ) -> Option<spaceterm_core::repository::PinnedWorktree<'_>> {
        self.snapshot.as_ref()?.pinned_worktree(workspace)
    }

    /// What is missing of a Workspace's Pinned Directory. See [`pin_missing`].
    pub(crate) fn pin_missing(&self, workspace: &Workspace) -> Option<bool> {
        pin_missing(self.snapshot.as_ref()?, workspace)
    }

    /// Whether the server's git has placed a Workspace's Pinned Directory, so
    /// [`Self::pinned_worktree`] answers for it: its latest read succeeded and either found it
    /// outside every repository or listed its repository's Worktrees. The server publishes a
    /// directory's repository before git lists its Worktrees, and until that listing completes
    /// nothing says whether the pin is in a Worktree. A failed read says nothing either.
    pub(crate) fn pin_classified(&self, workspace: &Workspace) -> bool {
        workspace
            .pinned_directory
            .as_deref()
            .and_then(|pin| self.facts(pin))
            .is_some_and(|facts| {
                facts.failure.is_none() && (facts.repository.is_none() || facts.worktrees.is_some())
            })
    }

    /// The Pull Request lookups the presented repositories need, one per branch and upstream.
    pub(crate) fn pull_request_keys(&self) -> Vec<CorePullRequestKey> {
        self.snapshot
            .iter()
            .flat_map(|snapshot| &snapshot.directories)
            .filter_map(|facts| pull_request_key(facts.repository.as_ref()?))
            .collect()
    }

    /// What a Pane, sidebar row, or chrome presents for one server directory.
    ///
    /// A failed read keeps the last facts, dimmed with the failure; facts without a connection are
    /// dimmed as last known. A directory outside any repository, and every directory while
    /// Repository Status is off, presents nothing.
    pub(crate) fn view(&self, directory: &Path, local: &LocalPresentation<'_>) -> RepositoryView {
        if !local.preferences.show_repository_status {
            return RepositoryView::Hidden;
        }
        let Some(facts) = self.facts(directory) else {
            return RepositoryView::Hidden;
        };
        let Some(repository) = &facts.repository else {
            return RepositoryView::Hidden;
        };
        let Some(&read_at) = self.seen.get(directory) else {
            return RepositoryView::Hidden;
        };
        let freshness = if facts.failure.is_some() || !local.connected {
            Freshness::LastKnown { as_of: read_at }
        } else {
            Freshness::Current
        };
        let pull_request = pull_request_key(repository)
            .filter(|_| local.preferences.pull_requests_enabled())
            .and_then(|key| (local.pull_request)(&key));
        RepositoryView::Repository(Arc::new(RepositoryStatus {
            key: RepositoryKey {
                machine: RepositoryMachine::Remote(RemoteMachineKey::new(CORE_MACHINE)),
                root: RepositoryRoot::Remote(repository.root.to_string_lossy().into()),
            },
            head: repository.head.clone(),
            commit: repository.commit.clone(),
            upstream: repository.upstream.clone(),
            operation: repository.operation,
            changes: match &repository.changes {
                Ok(changes) => ChangeState::Known(changes.clone()),
                Err(_) if repository.counting == Some(ChangeCounting::Pending) => {
                    ChangeState::NotCounted
                }
                Err(_) if repository.counting == Some(ChangeCounting::Counting) => {
                    ChangeState::Counting
                }
                Err(error) => ChangeState::Unavailable(*error),
            },
            freshness,
            read_at,
            pull_request,
            read_failure: facts.failure,
        }))
    }
}

/// The lookup one repository's branch needs. The server sends only the parsed query; raw remote
/// URLs and Git configuration stay on the server.
fn pull_request_key(
    repository: &spaceterm_core::repository::Repository,
) -> Option<CorePullRequestKey> {
    Some(CorePullRequestKey {
        query: repository.pull_request.clone()?,
        upstream: repository
            .upstream
            .as_ref()
            .map(|upstream| Arc::clone(&upstream.name)),
    })
}

/// The protected Repository Source Directory a server Pane reports.
/// Whether git on the server removed the Worktree that held a Workspace's Pinned Directory:
/// the pin's latest read failed, and a current listing of its repository from a directory whose
/// read succeeded names that Worktree missing, or no longer names it. A failed read alone says
/// nothing, since git can fail in a directory that still exists.
pub(crate) fn pinned_worktree_missing(snapshot: &Snapshot, workspace: &Workspace) -> bool {
    let Some((pin, read)) = workspace.pinned_directory.as_deref().and_then(|pin| {
        let facts = snapshot
            .facts(pin)
            .filter(|facts| facts.failure.is_some())?;
        Some((pin, facts.worktrees.as_ref()?))
    }) else {
        return false;
    };
    let Some(root) = read
        .current
        .and_then(|current| read.worktrees.get(current))
        .map(|tree| &tree.root)
    else {
        return false;
    };
    snapshot
        .directory_worktrees(pin)
        .filter(|listing| !std::ptr::eq(*listing, read))
        .is_some_and(|listing| {
            listing
                .worktrees
                .iter()
                .find(|tree| tree.root == *root)
                .is_none_or(|tree| tree.missing)
        })
}

/// What is missing of a Workspace's Pinned Directory, if anything. `Some(true)`: the Worktree it
/// was in is gone, because [`pinned_worktree_missing`] says so, or the server found the pin gone
/// and the pin was that Worktree's root. `Some(false)`: the server found the pin gone and nothing
/// says its Worktree went with it, as for a deleted directory inside a Worktree that remains, or
/// after a server restart. The sidebar and a Pane's screen both read this.
pub(crate) fn pin_missing(snapshot: &Snapshot, workspace: &Workspace) -> Option<bool> {
    if pinned_worktree_missing(snapshot, workspace) {
        return Some(true);
    }
    let pin = workspace.pinned_directory.as_deref()?;
    let facts = snapshot.facts(pin)?;
    (facts.failure == Some(RepositoryReadError::DirectoryMissing)).then(|| {
        facts
            .worktrees
            .as_ref()
            .and_then(|read| read.worktrees.get(read.current?))
            .is_some_and(|tree| tree.root == pin)
    })
}

pub(crate) fn pane_directory(pane: &Pane) -> &Path {
    pane.repository_directory()
}

/// The directory a server Workspace's row reads: its Pinned Directory, else its Root Pane's.
pub(crate) fn workspace_directory(workspace: &Workspace) -> Option<&Path> {
    if let Some(pinned) = &workspace.pinned_directory {
        return Some(pinned);
    }
    workspace
        .tabs
        .iter()
        .find(|tab| tab.id == workspace.root_tab)
        .and_then(|tab| tab.panes.iter().find(|pane| pane.id == tab.root_pane))
        .map(pane_directory)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use spaceterm_core::hierarchy::{Side, Tab};
    use spaceterm_core::repository::{
        ChangeSummary, ChangeTotal, GitHubRepository, GitToolStatus, PullRequestQuery, Repository,
        RepositoryHead, RepositoryReadError, WorktreeHead, WorktreeRecord,
    };

    use super::*;

    fn repository(branch: &str) -> Repository {
        Repository {
            root: "/srv/app".into(),
            head: RepositoryHead::Branch(branch.into()),
            commit: Some("abc1234".into()),
            upstream: None,
            operation: None,
            counting: None,
            changes: Ok(ChangeSummary {
                total: ChangeTotal::Exact(2),
                modified: 2,
                ..ChangeSummary::default()
            }),
            pull_request: Some(PullRequestQuery {
                repository: GitHubRepository {
                    host: "github.com".into(),
                    owner: "owner".into(),
                    name: "app".into(),
                },
                head_branch: branch.into(),
                head_owner: None,
            }),
        }
    }

    fn snapshot(revision: u64, directories: Vec<DirectoryFacts>) -> Snapshot {
        Snapshot {
            boot: [1; 32],
            revision,
            git: GitToolStatus::Unknown,
            directories,
        }
    }

    fn facts(
        repository: Option<Repository>,
        failure: Option<RepositoryReadError>,
    ) -> DirectoryFacts {
        DirectoryFacts {
            directory: "/srv/app/src".into(),
            repository,
            worktrees: None,
            failure,
        }
    }

    fn pull_request(number: u32) -> PullRequest {
        PullRequest {
            number,
            title: "Title".into(),
            draft: false,
            url: "https://github.com/owner/app/pull/1".into(),
            head: "feature".into(),
            base: "main".into(),
        }
    }

    fn present(
        repositories: &CoreRepositories,
        preferences: RepositoryStatusPreferences,
        connected: bool,
    ) -> RepositoryView {
        let lookup = |_: &CorePullRequestKey| Some(pull_request(7));
        repositories.view(
            Path::new("/srv/app/src"),
            &LocalPresentation {
                preferences,
                connected,
                pull_request: &lookup,
            },
        )
    }

    fn status(view: &RepositoryView) -> &RepositoryStatus {
        match view {
            RepositoryView::Repository(status) => status,
            RepositoryView::Hidden => panic!("the view should present a repository"),
        }
    }

    #[test]
    fn a_new_revision_or_machine_boot_should_present_new_facts_and_a_repeat_should_not() {
        let mut repositories = CoreRepositories::default();
        let now = Instant::now();
        let restarted = Snapshot {
            boot: [2; 32],
            ..snapshot(1, vec![facts(Some(repository("feature")), None)])
        };

        assert!(repositories.accept(
            Some(&snapshot(1, vec![facts(Some(repository("main")), None)])),
            now
        ));
        assert!(!repositories.accept(
            Some(&snapshot(1, vec![facts(Some(repository("main")), None)])),
            now
        ));
        // A restarted server's first revision can repeat the former boot's latest one.
        assert!(repositories.accept(Some(&restarted), now));
        let view = present(&repositories, RepositoryStatusPreferences::default(), true);
        assert!(repositories.accept(None, now));

        assert_eq!(
            status(&view).head,
            spaceterm_core::repository::RepositoryHead::Branch("feature".into())
        );
        assert_eq!(
            present(&repositories, RepositoryStatusPreferences::default(), true),
            RepositoryView::Hidden
        );
    }

    #[test]
    fn unchanged_facts_should_keep_their_update_time_and_changed_facts_should_take_a_new_one() {
        let mut repositories = CoreRepositories::default();
        let first = Instant::now();
        let later = first + Duration::from_secs(30);
        repositories.accept(
            Some(&snapshot(1, vec![facts(Some(repository("main")), None)])),
            first,
        );
        repositories.accept(
            Some(&snapshot(2, vec![facts(Some(repository("main")), None)])),
            later,
        );
        let kept = present(&repositories, RepositoryStatusPreferences::default(), true);

        repositories.accept(
            Some(&snapshot(3, vec![facts(Some(repository("feature")), None)])),
            later,
        );
        let changed = present(&repositories, RepositoryStatusPreferences::default(), true);

        assert_eq!(status(&kept).read_at, first);
        assert_eq!(status(&changed).read_at, later);
    }

    #[test]
    fn a_failed_read_or_a_lost_connection_should_present_the_last_facts_as_last_known() {
        let mut repositories = CoreRepositories::default();
        let now = Instant::now();
        repositories.accept(
            Some(&snapshot(
                1,
                vec![facts(
                    Some(repository("main")),
                    Some(RepositoryReadError::TimedOut),
                )],
            )),
            now,
        );
        let failed = present(&repositories, RepositoryStatusPreferences::default(), true);
        repositories.accept(
            Some(&snapshot(2, vec![facts(Some(repository("main")), None)])),
            now,
        );
        let offline = present(&repositories, RepositoryStatusPreferences::default(), false);
        let current = present(&repositories, RepositoryStatusPreferences::default(), true);

        assert_eq!(
            status(&failed).freshness,
            Freshness::LastKnown { as_of: now }
        );
        assert_eq!(
            status(&failed).read_failure,
            Some(RepositoryReadError::TimedOut)
        );
        assert_eq!(
            status(&offline).freshness,
            Freshness::LastKnown { as_of: now }
        );
        assert_eq!(status(&offline).read_failure, None);
        assert_eq!(status(&current).freshness, Freshness::Current);
    }

    #[test]
    fn decoded_count_failure_keeps_fresh_facts_and_client_pull_request_lookup() {
        let now = Instant::now();
        let mut repositories = CoreRepositories::default();
        repositories.accept(
            Some(&snapshot(1, vec![facts(Some(repository("main")), None)])),
            now,
        );
        for error in [
            RepositoryReadError::Unavailable,
            RepositoryReadError::TimedOut,
        ] {
            let mut current = repository("feature");
            current.changes = Err(error);
            current.upstream = Some(spaceterm_core::repository::Upstream {
                name: "origin/main".into(),
                divergence: Some(spaceterm_core::repository::Divergence {
                    ahead: 2,
                    behind: 1,
                }),
            });
            let mut directory = facts(Some(current), None);
            directory.worktrees = Some(WorktreeInventory {
                main_root: "/srv/app".into(),
                current: Some(0),
                worktrees: vec![WorktreeRecord {
                    root: "/srv/app".into(),
                    head: WorktreeHead::Branch("feature".into()),
                    locked: false,
                    missing: false,
                }],
            });
            let revision = if error == RepositoryReadError::Unavailable {
                2
            } else {
                3
            };
            let decoded: Snapshot = serde_json::from_slice(
                &serde_json::to_vec(&snapshot(revision, vec![directory])).unwrap(),
            )
            .unwrap();
            assert!(repositories.accept(Some(&decoded), now));
            let keys = repositories.pull_request_keys();
            assert_eq!(keys[0].query.head_branch.as_ref(), "feature");
            assert_eq!(keys[0].upstream.as_deref(), Some("origin/main"));
            let presented = present(&repositories, RepositoryStatusPreferences::default(), true);
            let status = status(&presented);
            assert_eq!(status.changes, ChangeState::Unavailable(error));
            assert_eq!(status.head, RepositoryHead::Branch("feature".into()));
            assert_eq!(status.freshness, Freshness::Current);
            assert_eq!(status.read_failure, None);
            assert_eq!(status.pull_request.as_ref().unwrap().number, 7);
            assert_eq!(
                repositories
                    .snapshot
                    .as_ref()
                    .and_then(|snapshot| snapshot.directory_worktrees(Path::new("/srv/app/src")))
                    .unwrap()
                    .worktrees[0]
                    .head,
                WorktreeHead::Branch("feature".into())
            );
        }
    }

    #[test]
    fn decoded_count_progress_keeps_branch_and_last_known_changes_visible() {
        let mut repositories = CoreRepositories::default();
        let now = Instant::now();
        for (revision, counting, changes, expected) in [
            (
                1,
                Some(ChangeCounting::Pending),
                Err(RepositoryReadError::Unavailable),
                ChangeState::NotCounted,
            ),
            (
                2,
                Some(ChangeCounting::Counting),
                Err(RepositoryReadError::Unavailable),
                ChangeState::Counting,
            ),
            (
                3,
                None,
                Ok(ChangeSummary::default()),
                ChangeState::Known(ChangeSummary::default()),
            ),
            (
                4,
                Some(ChangeCounting::Pending),
                Ok(ChangeSummary::default()),
                ChangeState::Known(ChangeSummary::default()),
            ),
            (
                5,
                Some(ChangeCounting::Counting),
                Ok(ChangeSummary::default()),
                ChangeState::Known(ChangeSummary::default()),
            ),
        ] {
            let mut current = repository("feature");
            current.counting = counting;
            current.changes = changes;
            let decoded: Snapshot = serde_json::from_slice(
                &serde_json::to_vec(&snapshot(revision, vec![facts(Some(current), None)])).unwrap(),
            )
            .unwrap();
            repositories.accept(Some(&decoded), now);
            let view = present(&repositories, RepositoryStatusPreferences::default(), true);
            assert_eq!(status(&view).head, RepositoryHead::Branch("feature".into()));
            assert_eq!(status(&view).changes, expected);
            assert_eq!(status(&view).read_failure, None);
            assert_eq!(status(&view).freshness, Freshness::Current);
        }
    }

    #[test]
    fn client_settings_should_decide_what_machine_facts_present() {
        let mut repositories = CoreRepositories::default();
        repositories.accept(
            Some(&snapshot(1, vec![facts(Some(repository("main")), None)])),
            Instant::now(),
        );

        let hidden = present(
            &repositories,
            RepositoryStatusPreferences {
                show_repository_status: false,
                show_pull_requests: true,
            },
            true,
        );
        let without_pull_requests = present(
            &repositories,
            RepositoryStatusPreferences {
                show_repository_status: true,
                show_pull_requests: false,
            },
            true,
        );
        let with_pull_requests =
            present(&repositories, RepositoryStatusPreferences::default(), true);

        assert_eq!(hidden, RepositoryView::Hidden);
        assert_eq!(status(&without_pull_requests).pull_request, None);
        assert_eq!(
            status(&with_pull_requests)
                .pull_request
                .as_ref()
                .map(|pull_request| pull_request.number),
            Some(7)
        );
    }

    #[test]
    fn a_core_root_should_never_present_as_a_local_path() {
        let mut repositories = CoreRepositories::default();
        repositories.accept(
            Some(&snapshot(1, vec![facts(Some(repository("main")), None)])),
            Instant::now(),
        );

        let view = present(&repositories, RepositoryStatusPreferences::default(), true);

        assert!(matches!(status(&view).key.root, RepositoryRoot::Remote(_)));
        assert_eq!(status(&view).key.root.display(), "/srv/app");
    }

    fn listing(directory: &str, main_root: &str, listed: &[&str]) -> DirectoryFacts {
        DirectoryFacts {
            directory: directory.into(),
            worktrees: Some(WorktreeInventory {
                main_root: main_root.into(),
                current: None,
                worktrees: listed
                    .iter()
                    .map(|root| WorktreeRecord {
                        root: root.into(),
                        head: WorktreeHead::Branch("main".into()),
                        locked: false,
                        missing: false,
                    })
                    .collect(),
            }),
            ..facts(Some(repository("main")), None)
        }
    }

    fn listed(repositories: &CoreRepositories, directory: &str) -> Vec<PathBuf> {
        repositories
            .snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.directory_worktrees(Path::new(directory)))
            .expect("the directory has a listing")
            .worktrees
            .iter()
            .map(|record| record.root.clone())
            .collect()
    }

    #[test]
    fn a_failed_directory_should_list_the_worktrees_a_surviving_sibling_reads() {
        let failed = DirectoryFacts {
            failure: Some(RepositoryReadError::Unavailable),
            ..listing("/srv/app-gone", "/srv/app", &["/srv/app", "/srv/app-gone"])
        };
        let siblings = [
            listing("/srv/app-b", "/srv/app", &["/srv/app", "/srv/app-b"]),
            listing("/srv/app-a", "/srv/app", &["/srv/app", "/srv/app-a"]),
            listing("/srv/other", "/srv/other", &["/srv/other"]),
        ];
        let mut forward = CoreRepositories::default();
        let mut reversed = CoreRepositories::default();
        let mut alone = CoreRepositories::default();
        let mut directories = vec![failed.clone()];
        directories.extend(siblings.iter().cloned());
        forward.accept(Some(&snapshot(1, directories.clone())), Instant::now());
        directories.reverse();
        reversed.accept(Some(&snapshot(1, directories)), Instant::now());
        alone.accept(
            Some(&snapshot(1, vec![failed, siblings[2].clone()])),
            Instant::now(),
        );

        let chosen = [PathBuf::from("/srv/app"), PathBuf::from("/srv/app-a")];
        assert_eq!(listed(&forward, "/srv/app-gone"), chosen);
        assert_eq!(listed(&reversed, "/srv/app-gone"), chosen);
        assert_eq!(
            listed(&alone, "/srv/app-gone"),
            [PathBuf::from("/srv/app"), PathBuf::from("/srv/app-gone")],
            "with no surviving sibling, the last listing stays"
        );
    }

    #[test]
    fn a_pin_whose_worktree_git_removed_or_marks_missing_should_present_it_missing() {
        // The pin's last successful read placed it in the listed Worktree `/srv/app-gone`.
        let failed = DirectoryFacts {
            failure: Some(RepositoryReadError::Unavailable),
            ..listing("/srv/app-gone", "/srv/app", &["/srv/app", "/srv/app-gone"])
        };
        let mut failed = failed;
        failed.worktrees.as_mut().unwrap().current = Some(1);
        let pinned = workspace_in(Some("/srv/app-gone"));
        let missing = |directories: Vec<DirectoryFacts>| {
            let mut repositories = CoreRepositories::default();
            repositories.accept(Some(&snapshot(1, directories)), Instant::now());
            repositories.pin_missing(&pinned) == Some(true)
        };
        let main = |listed: &[&str]| listing("/srv/app", "/srv/app", listed);

        assert!(
            missing(vec![failed.clone(), main(&["/srv/app"])]),
            "removed"
        );
        let mut marked = main(&["/srv/app", "/srv/app-gone"]);
        marked.worktrees.as_mut().unwrap().worktrees[1].missing = true;
        assert!(missing(vec![failed.clone(), marked]), "prunable");
        assert!(
            !missing(vec![failed.clone(), main(&["/srv/app", "/srv/app-gone"])]),
            "git still has it, so the read failed for another reason"
        );
        assert!(
            !missing(vec![failed.clone()]),
            "no current listing says anything"
        );
        let mut read = failed;
        read.failure = None;
        assert!(
            !missing(vec![read, main(&["/srv/app"])]),
            "the pin still reads"
        );
    }

    #[test]
    fn only_a_known_linked_root_hides_when_the_pin_disappears_before_its_first_listing() {
        let main = "/srv/app";
        let linked = "/srv/linked";
        let mut repositories = CoreRepositories::default();
        let mut pin = workspace_in(Some(linked));
        let missing = |directory: &str| DirectoryFacts {
            directory: directory.into(),
            repository: None,
            worktrees: None,
            failure: Some(RepositoryReadError::DirectoryMissing),
        };
        let mut sibling = listing(main, main, &[main, linked]);
        sibling.worktrees.as_mut().unwrap().worktrees[1].missing = true;
        repositories.accept(
            Some(&snapshot(1, vec![sibling, missing(linked)])),
            Instant::now(),
        );
        repositories.reconcile_checkouts(std::slice::from_ref(&pin));
        assert!(repositories.hidden_checkout(&pin));

        for (revision, path) in [(2, main), (3, "/srv/linked/src"), (4, "/srv/notes")] {
            pin.pin_version += 1;
            pin.pinned_directory = Some(path.into());
            let mut gone = listing(path, main, &[main, linked]);
            gone.failure = Some(RepositoryReadError::DirectoryMissing);
            repositories.accept(Some(&snapshot(revision, vec![gone])), Instant::now());
            repositories.reconcile_checkouts(std::slice::from_ref(&pin));
            assert!(!repositories.hidden_checkout(&pin));
        }
    }

    #[test]
    fn a_subdirectory_at_a_former_checkout_path_stays_visible_when_deleted() {
        let main = "/srv/app";
        let path = "/srv/app/old";
        let pin = workspace_in(Some(path));
        let mut repositories = CoreRepositories::default();
        // Git still lists the moved checkout, but the pin belongs to the Main Worktree.
        let mut own = listing(path, main, &[main, path]);
        own.worktrees.as_mut().unwrap().current = Some(0);
        repositories.accept(Some(&snapshot(1, vec![own.clone()])), Instant::now());
        repositories.reconcile_checkouts(std::slice::from_ref(&pin));
        own.failure = Some(RepositoryReadError::DirectoryMissing);
        repositories.accept(Some(&snapshot(2, vec![own])), Instant::now());
        repositories.reconcile_checkouts(std::slice::from_ref(&pin));
        assert!(!repositories.hidden_checkout(&pin));
    }

    #[test]
    fn an_ordinary_directory_at_a_former_checkout_path_stays_visible_when_deleted() {
        let main = "/srv/app";
        let path = "/srv/old";
        let pin = workspace_in(Some(path));
        let mut repositories = CoreRepositories::default();
        let mut own = DirectoryFacts {
            directory: path.into(),
            repository: None,
            worktrees: None,
            failure: None,
        };
        repositories.accept(Some(&snapshot(1, vec![own.clone()])), Instant::now());
        repositories.reconcile_checkouts(std::slice::from_ref(&pin));
        own.failure = Some(RepositoryReadError::DirectoryMissing);
        let sibling = listing(main, main, &[main, path]);
        repositories.accept(Some(&snapshot(2, vec![sibling, own])), Instant::now());
        repositories.reconcile_checkouts(std::slice::from_ref(&pin));
        assert!(!repositories.hidden_checkout(&pin));
    }

    #[test]
    fn a_pin_the_server_found_gone_should_present_what_it_was_in() {
        let pinned = workspace_in(Some("/srv/app-gone"));
        let missing = |facts: DirectoryFacts| {
            let mut repositories = CoreRepositories::default();
            repositories.accept(Some(&snapshot(1, vec![facts])), Instant::now());
            repositories.pin_missing(&pinned)
        };
        // Its last read placed it in a linked Worktree, as for a bare repository's only one.
        let mut placed = listing("/srv/app-gone", "/srv/app.git", &["/srv/app-gone"]);
        placed.worktrees.as_mut().unwrap().current = Some(0);
        placed.failure = Some(RepositoryReadError::DirectoryMissing);
        assert_eq!(missing(placed.clone()), Some(true));
        // After a server restart, nothing says it was in a Worktree.
        let restarted = DirectoryFacts {
            directory: "/srv/app-gone".into(),
            repository: None,
            worktrees: None,
            failure: Some(RepositoryReadError::DirectoryMissing),
        };
        assert_eq!(missing(restarted), Some(false));
        // A directory gone inside a Worktree that remains is a missing directory.
        let inside = workspace_in(Some("/srv/app-gone/src"));
        let mut nested = listing("/srv/app-gone/src", "/srv/app.git", &["/srv/app-gone"]);
        nested.worktrees.as_mut().unwrap().current = Some(0);
        nested.failure = Some(RepositoryReadError::DirectoryMissing);
        let mut repositories = CoreRepositories::default();
        repositories.accept(Some(&snapshot(1, vec![nested])), Instant::now());
        assert_eq!(repositories.pin_missing(&inside), Some(false));
        // An ordinary failed read says nothing.
        placed.failure = Some(RepositoryReadError::Unavailable);
        assert_eq!(missing(placed), None);
    }

    /// A Workspace whose Root Pane starts in `/srv/app-gone`, beside a Tab in another repository.
    fn workspace_in(pinned: Option<&str>) -> Workspace {
        let tab = |id: u8, directory: &str| Tab {
            id: [id; 32],
            root_pane: [id; 32],
            panes: vec![Pane {
                id: [id; 32],
                source: None,
                side: Side::Right,
                starting_directory: directory.into(),
                current_directory: None,
                repository_directory: None,
                presentation: None,
                activity: None,
                confirmed_directory: None,
                creator: None,
            }],
        };
        Workspace {
            id: [9; 32],
            name: "Build".to_owned(),
            name_version: 0,
            group: None,
            group_version: 0,
            split_from: None,
            pin_version: 0,
            pinned_directory: pinned.map(Into::into),
            root_tab: [1; 32],
            tabs: vec![tab(1, "/srv/app-gone"), tab(2, "/srv/other-feature")],
        }
    }

    #[test]
    fn machine_repository_views_follow_the_protected_source_independently_of_live_display() {
        let mut workspace = workspace_in(None);
        let pane = &mut workspace.tabs[0].panes[0];
        pane.current_directory = Some("/srv/nested".into());
        pane.repository_directory = Some("/srv/app/src".into());
        pane.confirmed_directory = Some("/srv/restore".into());
        // Consume the hierarchy as an observer receives it over SpaceTerm Protocol.
        let mut workspace: Workspace =
            serde_json::from_slice(&serde_json::to_vec(&workspace).unwrap()).unwrap();
        let mut repositories = CoreRepositories::default();
        let mut source = listing("/srv/app/src", "/srv/app", &["/srv/app", "/srv/feature"]);
        source.repository = Some(repository("owner"));
        let mut nested = listing("/srv/nested", "/srv/nested", &["/srv/nested"]);
        nested.repository = Some(repository("nested"));
        repositories.accept(Some(&snapshot(1, vec![source, nested])), Instant::now());
        let presentation = LocalPresentation {
            preferences: RepositoryStatusPreferences::default(),
            connected: true,
            pull_request: &|_| None,
        };
        let view = repositories.view(pane_directory(&workspace.tabs[0].panes[0]), &presentation);
        assert_eq!(status(&view).head, RepositoryHead::Branch("owner".into()));
        assert_eq!(
            repositories
                .workspace_worktrees(&workspace)
                .unwrap()
                .main_root,
            Path::new("/srv/app")
        );
        assert_eq!(
            workspace.tabs[0].panes[0].presented_directory(),
            Path::new("/srv/nested")
        );
        assert_eq!(
            workspace.tabs[0].panes[0].confirmed_directory.as_deref(),
            Some(Path::new("/srv/restore"))
        );
        // The owning server's next protected source update moves the Pane's Repository Status,
        // and an unpinned Workspace lists the repository its Root Pane is in.
        workspace.tabs[0].panes[0].repository_directory = Some("/srv/nested".into());
        let view = repositories.view(pane_directory(&workspace.tabs[0].panes[0]), &presentation);
        assert_eq!(status(&view).head, RepositoryHead::Branch("nested".into()));
        assert_eq!(
            repositories
                .workspace_worktrees(&workspace)
                .unwrap()
                .main_root,
            Path::new("/srv/nested")
        );
    }

    #[test]
    fn a_pinned_workspace_should_list_the_repository_of_its_pinned_directory() {
        let extra = listing(
            "/srv/app-extra",
            "/srv/app",
            &["/srv/app", "/srv/app-extra"],
        );
        let gone = listing("/srv/app-gone", "/srv/gone", &["/srv/gone"]);
        let mut repositories = CoreRepositories::default();
        repositories.accept(Some(&snapshot(1, vec![extra, gone])), Instant::now());
        let main_root = |workspace: &Workspace| {
            repositories
                .workspace_worktrees(workspace)
                .map(|inventory| inventory.main_root.clone())
        };

        assert_eq!(
            main_root(&workspace_in(Some("/srv/app-extra"))),
            Some(PathBuf::from("/srv/app")),
            "the Pinned Directory decides, wherever the Root Pane is"
        );
        assert_eq!(
            main_root(&workspace_in(None)),
            Some(PathBuf::from("/srv/gone")),
            "without a pin, the Root Pane's directory decides"
        );
    }

    #[test]
    fn a_directory_outside_a_repository_or_unreported_should_present_nothing() {
        let mut repositories = CoreRepositories::default();
        repositories.accept(
            Some(&snapshot(
                1,
                vec![facts(None, Some(RepositoryReadError::Unavailable))],
            )),
            Instant::now(),
        );

        assert_eq!(
            present(&repositories, RepositoryStatusPreferences::default(), true),
            RepositoryView::Hidden
        );
        assert_eq!(
            repositories.view(
                Path::new("/elsewhere"),
                &LocalPresentation {
                    preferences: RepositoryStatusPreferences::default(),
                    connected: true,
                    pull_request: &|_| None,
                },
            ),
            RepositoryView::Hidden
        );
    }
}
