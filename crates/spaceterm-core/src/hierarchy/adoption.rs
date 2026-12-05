//! Worktree adoption under
//! [ADR 0068](../../../../docs/adr/0068-adopt-every-worktree-of-a-presented-repository.md).
//!
//! A Core gives every Worktree of a repository it presents a Workspace of its own, however the
//! Worktree was made. It remembers each Worktree it has seen presented, so a Workspace the person
//! killed or closed is not made again while git still lists that Worktree.

use super::{Id, State, valid_path};
use crate::repository::{Snapshot, WorktreeHead, WorktreeInventory};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// The most Worktrees a Core remembers. Past it, the oldest is forgotten first.
pub(super) const MAX_KNOWN_WORKTREES: usize = 512;

/// A Worktree this Core has presented as a Workspace, by its repository's Main Worktree and its
/// own root, as git on this Machine reports them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct KnownWorktree {
    repository: PathBuf,
    root: PathBuf,
}

impl State {
    /// Gives a Workspace to each Worktree of a presented repository that this Core has not
    /// presented before. A repository is presented while a Workspace is pinned in it and the latest
    /// read of that pin succeeded. `snapshot` is this Core's latest reading of git. Returns the
    /// Workspaces made.
    ///
    /// Every successful listing of the repository decides together, because a directory can
    /// report a listing older than another's. A Worktree is adopted only while every one names it
    /// present, and a remembered Worktree is forgotten only once none names it present, so a
    /// Worktree removed, or seen missing, and then made again at its path is adopted again.
    ///
    /// Each new Workspace is pinned at its Worktree with one Tab and one Root Pane. It joins the
    /// Group of the first pinned Workspace of the repository that has one. When none has, it forms
    /// a Group with the first, as New Worktree would, unless the repository already had a linked
    /// Worktree remembered: then the person left its Group, and the new Workspace joins none.
    ///
    /// Nothing is adopted while a pin has no reading yet, since that pin may already present a
    /// Worktree through a symbolic link or from inside it; past the Workspace bound; or while no
    /// room remains to remember another Worktree.
    pub fn adopt_worktrees(&mut self, snapshot: &Snapshot, named_at: u64) -> Vec<Id> {
        let repositories = self.presented_repositories(snapshot);
        for (main, _) in &repositories {
            let listings = listings(snapshot, main);
            self.known_worktrees.retain(|known| {
                known.repository != *main
                    || listings
                        .iter()
                        .any(|listing| names_present(listing, &known.root))
            });
            for tree in listings.iter().flat_map(|listing| &listing.worktrees) {
                if self.presents(snapshot, &tree.root) {
                    self.remember(main, &tree.root);
                }
            }
        }
        let unread = self.inventory.workspaces.iter().any(|workspace| {
            workspace
                .pinned_directory
                .as_deref()
                .is_some_and(|pin| !placed(snapshot, pin))
        });
        let mut adopted = Vec::new();
        if unread {
            return adopted;
        }
        for (main, sources) in &repositories {
            let listings = listings(snapshot, main);
            let left_group = self
                .known_worktrees
                .iter()
                .any(|known| known.repository == *main && known.root != *main);
            for tree in listings[0].worktrees.iter() {
                if tree.head == WorktreeHead::Bare
                    || !listings
                        .iter()
                        .all(|listing| names_present(listing, &tree.root))
                    || self.knows(main, &tree.root)
                    || self.presents(snapshot, &tree.root)
                {
                    continue;
                }
                if self.known_worktrees.len() >= MAX_KNOWN_WORKTREES {
                    return adopted;
                }
                let grouped = sources
                    .iter()
                    .copied()
                    .find(|id| self.workspace(*id).is_some_and(|w| w.group.is_some()));
                let source = match grouped {
                    Some(source) => Some(source),
                    None if left_group => None,
                    None => Some(sources[0]),
                };
                match self.add_pinned_worktree(None, source, main, tree.root.clone(), named_at) {
                    Ok(id) => {
                        self.remember(main, &tree.root);
                        adopted.push(id);
                    }
                    Err(_) => return adopted,
                }
            }
        }
        adopted
    }

    /// Remembers the Worktree `root` of the repository whose Main Worktree is `repository`, as
    /// New Worktree does in the same change that makes its Workspace. A Worktree this Core
    /// remembers is never adopted again while git lists it.
    pub fn remember_worktree(&mut self, repository: &Path, root: &Path) {
        self.remember(repository, root);
    }

    /// Each repository a Workspace's pin presents, by its Main Worktree, with those Workspaces in
    /// inventory order.
    fn presented_repositories(&self, snapshot: &Snapshot) -> Vec<(PathBuf, Vec<Id>)> {
        let mut repositories: Vec<(PathBuf, Vec<Id>)> = Vec::new();
        for workspace in &self.inventory.workspaces {
            let Some(read) = workspace
                .pinned_directory
                .as_deref()
                .and_then(|pin| snapshot.facts(pin))
                .filter(|facts| facts.failure.is_none())
                .and_then(|facts| facts.worktrees.as_ref())
            else {
                continue;
            };
            match repositories
                .iter_mut()
                .find(|(main, _)| *main == read.main_root)
            {
                Some((_, sources)) => sources.push(workspace.id),
                None => repositories.push((read.main_root.clone(), vec![workspace.id])),
            }
        }
        repositories
    }

    /// Whether a Workspace of this Core is pinned in the Worktree `root`: at it, or in a directory
    /// git last placed in it.
    fn presents(&self, snapshot: &Snapshot, root: &Path) -> bool {
        self.inventory.workspaces.iter().any(|workspace| {
            workspace.pinned_directory.as_deref().is_some_and(|pin| {
                pin == root
                    || snapshot
                        .facts(pin)
                        .and_then(|facts| facts.worktrees.as_ref())
                        .and_then(|read| read.worktrees.get(read.current?))
                        .is_some_and(|tree| tree.root == root)
            })
        })
    }

    fn knows(&self, repository: &Path, root: &Path) -> bool {
        self.known_worktrees
            .iter()
            .any(|known| known.repository == repository && known.root == root)
    }

    /// Remembers a Worktree while room remains. A full record adopts nothing more, so no
    /// remembered choice is ever dropped to make room.
    fn remember(&mut self, repository: &Path, root: &Path) {
        if self.knows(repository, root) || self.known_worktrees.len() >= MAX_KNOWN_WORKTREES {
            return;
        }
        self.known_worktrees.push(KnownWorktree {
            repository: repository.to_owned(),
            root: root.to_owned(),
        });
    }

    fn workspace(&self, id: Id) -> Option<&super::Workspace> {
        self.inventory.workspaces.iter().find(|w| w.id == id)
    }

    /// Whether the remembered Worktrees are bounded, distinct and absolute.
    pub(super) fn valid_known_worktrees(&self) -> bool {
        let distinct: std::collections::BTreeSet<_> = self
            .known_worktrees
            .iter()
            .map(|known| (&known.repository, &known.root))
            .collect();
        self.known_worktrees.len() <= MAX_KNOWN_WORKTREES
            && distinct.len() == self.known_worktrees.len()
            && self
                .known_worktrees
                .iter()
                .all(|known| valid_path(&known.repository) && valid_path(&known.root))
    }
}

/// The listings of the repository whose Main Worktree is `main` from every directory whose latest
/// read succeeded, first by path.
fn listings<'a>(snapshot: &'a Snapshot, main: &Path) -> Vec<&'a WorktreeInventory> {
    let mut listings: Vec<_> = snapshot
        .directories
        .iter()
        .filter(|facts| facts.failure.is_none())
        .filter_map(|facts| Some((&facts.directory, facts.worktrees.as_ref()?)))
        .filter(|(_, listing)| listing.main_root == main)
        .collect();
    listings.sort_by_key(|(directory, _)| *directory);
    listings.into_iter().map(|(_, listing)| listing).collect()
}

/// Whether `listing` names the Worktree `root` with its directory present.
fn names_present(listing: &WorktreeInventory, root: &Path) -> bool {
    listing
        .worktrees
        .iter()
        .any(|tree| tree.root == root && !tree.missing)
}

/// Whether git has placed `pin`: a read failed, found no repository, or listed its Worktrees.
fn placed(snapshot: &Snapshot, pin: &Path) -> bool {
    snapshot.facts(pin).is_some_and(|facts| {
        facts.failure.is_some() || facts.repository.is_none() || facts.worktrees.is_some()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repository::{DirectoryFacts, GitToolStatus, RepositoryReadError, WorktreeRecord};

    const MAIN: &str = "/private/tmp/api";
    const FEATURE: &str = "/private/tmp/elsewhere/feature";
    const OTHER: &str = "/private/tmp/worktrees/other";

    fn tree(root: &str) -> WorktreeRecord {
        WorktreeRecord {
            root: root.into(),
            head: WorktreeHead::Branch("main".into()),
            locked: false,
            missing: false,
        }
    }

    /// The facts git reported for `directory`, which it placed in the listed Worktree `current`.
    fn read(directory: &str, current: usize, trees: Vec<WorktreeRecord>) -> DirectoryFacts {
        DirectoryFacts {
            directory: directory.into(),
            repository: None,
            worktrees: Some(WorktreeInventory {
                main_root: MAIN.into(),
                current: Some(current),
                worktrees: trees,
            }),
            failure: None,
        }
    }

    /// Adopts what `state`'s last observation lists.
    fn adopt(state: &mut State, named_at: u64) -> Vec<Id> {
        let snapshot = state.inventory.repositories.take().unwrap();
        let adopted = state.adopt_worktrees(&snapshot, named_at);
        state.inventory.repositories = Some(snapshot);
        adopted
    }

    fn observe(state: &mut State, directories: Vec<DirectoryFacts>) {
        state.inventory.repositories = Some(Snapshot {
            boot: [1; 32],
            revision: 1,
            git: GitToolStatus::Unknown,
            directories,
        });
    }

    /// A Core whose one Workspace is pinned at the Main Worktree.
    fn presented() -> State {
        let mut state = State::first(Path::new(MAIN)).unwrap();
        state.inventory.workspaces[0].pinned_directory = Some(MAIN.into());
        state
    }

    fn pins(state: &State) -> Vec<&Path> {
        state
            .inventory
            .workspaces
            .iter()
            .filter_map(|w| w.pinned_directory.as_deref())
            .collect()
    }

    #[test]
    fn a_listed_worktree_gets_one_grouped_workspace_pinned_at_it() {
        let mut state = presented();
        observe(
            &mut state,
            vec![read(MAIN, 0, vec![tree(MAIN), tree(FEATURE)])],
        );
        let adopted = adopt(&mut state, 7);
        assert_eq!(adopted.len(), 1);
        assert_eq!(pins(&state), [Path::new(MAIN), Path::new(FEATURE)]);
        let [main, feature] = &state.inventory.workspaces[..] else {
            panic!("expected two Workspaces");
        };
        assert_eq!(feature.id, adopted[0]);
        assert_eq!(feature.tabs.len(), 1);
        assert_eq!(
            feature.tabs[0].panes[0].starting_directory,
            Path::new(FEATURE)
        );
        let group = main.group.as_ref().expect("the repository's Group");
        assert_eq!((group.name.as_str(), group.named_at), ("api", 7));
        assert_eq!(feature.group, main.group);
        assert!(state.validate().is_ok());

        assert!(adopt(&mut state, 8).is_empty(), "adopted once");
        assert_eq!(state.inventory.workspaces.len(), 2);
    }

    #[test]
    fn a_worktree_whose_workspace_went_away_stays_without_one_until_git_drops_it() {
        let mut state = presented();
        observe(
            &mut state,
            vec![read(MAIN, 0, vec![tree(MAIN), tree(FEATURE)])],
        );
        let feature = adopt(&mut state, 1)[0];
        state.inventory.workspaces.retain(|w| w.id != feature);
        state.names.retain(|n| n.workspace != feature);
        assert!(adopt(&mut state, 2).is_empty(), "killed stays killed");

        observe(&mut state, vec![read(MAIN, 0, vec![tree(MAIN)])]);
        assert!(adopt(&mut state, 3).is_empty());
        observe(
            &mut state,
            vec![read(MAIN, 0, vec![tree(MAIN), tree(FEATURE)])],
        );
        assert_eq!(adopt(&mut state, 4).len(), 1, "made again at its path");
    }

    #[test]
    fn a_worktree_a_workspace_already_presents_gets_no_other() {
        let mut state = presented();
        let existing = state
            .add_worktree_workspace(
                None,
                state.inventory.workspaces[0].id,
                MAIN.as_ref(),
                "/tmp/elsewhere/feature/src".into(),
                1,
            )
            .unwrap();
        observe(
            &mut state,
            vec![
                read(MAIN, 0, vec![tree(MAIN), tree(FEATURE)]),
                read(
                    "/tmp/elsewhere/feature/src",
                    1,
                    vec![tree(MAIN), tree(FEATURE)],
                ),
            ],
        );
        assert!(adopt(&mut state, 2).is_empty());
        assert!(state.inventory.workspaces.iter().any(|w| w.id == existing));

        // Killing that Workspace later does not bring a new one.
        state.inventory.workspaces.retain(|w| w.id != existing);
        state.names.retain(|n| n.workspace != existing);
        assert!(adopt(&mut state, 3).is_empty());
    }

    #[test]
    fn missing_bare_and_unpresented_worktrees_get_none() {
        let mut state = presented();
        let mut missing = tree(OTHER);
        missing.missing = true;
        let mut bare = tree("/private/tmp/api.git");
        bare.head = WorktreeHead::Bare;
        observe(
            &mut state,
            vec![read(MAIN, 0, vec![tree(MAIN), missing, bare])],
        );
        assert!(adopt(&mut state, 1).is_empty());

        // A pin whose latest read failed presents nothing.
        let mut failed = read(MAIN, 0, vec![tree(MAIN), tree(FEATURE)]);
        failed.failure = Some(RepositoryReadError::Unavailable);
        observe(&mut state, vec![failed]);
        assert!(adopt(&mut state, 2).is_empty());

        // Nor does a Workspace without a Pinned Directory.
        state.inventory.workspaces[0].pinned_directory = None;
        observe(
            &mut state,
            vec![read(MAIN, 0, vec![tree(MAIN), tree(FEATURE)])],
        );
        assert!(adopt(&mut state, 3).is_empty());
    }

    #[test]
    fn an_adopted_workspace_joins_the_group_a_moved_workspace_left() {
        let mut state = presented();
        observe(
            &mut state,
            vec![read(MAIN, 0, vec![tree(MAIN), tree(FEATURE)])],
        );
        let feature = adopt(&mut state, 1)[0];
        let group = state.inventory.workspaces[0].group.clone();
        // The person moves the Main Worktree's Workspace out of the Group.
        state.inventory.workspaces[0].group = None;
        observe(
            &mut state,
            vec![
                read(MAIN, 0, vec![tree(MAIN), tree(FEATURE), tree(OTHER)]),
                read(FEATURE, 1, vec![tree(MAIN), tree(FEATURE), tree(OTHER)]),
            ],
        );
        let other = adopt(&mut state, 2)[0];
        let group_of = |id| state.workspace(id).and_then(|w| w.group.clone());
        assert_eq!(group_of(other), group);
        assert_eq!(group_of(feature), group);
        assert_eq!(state.inventory.workspaces[0].group, None, "left alone");
    }

    #[test]
    fn a_workspace_that_left_its_group_is_not_regrouped_by_a_later_worktree() {
        let mut state = presented();
        observe(
            &mut state,
            vec![read(MAIN, 0, vec![tree(MAIN), tree(FEATURE)])],
        );
        let feature = adopt(&mut state, 1)[0];
        // The person ungroups the repository.
        for workspace in &mut state.inventory.workspaces {
            workspace.group = None;
        }
        let trees = || vec![tree(MAIN), tree(FEATURE), tree(OTHER)];
        observe(
            &mut state,
            vec![read(MAIN, 0, trees()), read(FEATURE, 1, trees())],
        );
        let other = adopt(&mut state, 2)[0];
        let group_of = |id| state.workspace(id).and_then(|w| w.group.clone());
        assert_eq!(
            (
                group_of(state.inventory.workspaces[0].id),
                group_of(feature),
                group_of(other)
            ),
            (None, None, None)
        );
    }

    #[test]
    fn listings_decide_together_so_an_older_one_neither_adopts_nor_forgets() {
        let mut state = presented();
        let second = state.inventory.workspaces[0].id;
        // A second Workspace pinned in the repository reads an older listing.
        state.inventory.workspaces[0].pinned_directory = Some(MAIN.into());
        let mut older = read("/private/tmp/api/docs", 0, vec![tree(MAIN)]);
        older.directory = "/private/tmp/api/docs".into();
        let newer = read(MAIN, 0, vec![tree(MAIN), tree(FEATURE)]);
        observe(&mut state, vec![newer.clone(), older.clone()]);
        assert!(
            adopt(&mut state, 1).is_empty(),
            "not every listing names it yet"
        );
        observe(&mut state, vec![newer.clone()]);
        let feature = adopt(&mut state, 2)[0];
        state.inventory.workspaces.retain(|w| w.id != feature);
        state.names.retain(|n| n.workspace != feature);
        // The older listing alone does not forget the killed Worktree.
        observe(&mut state, vec![newer, older]);
        assert!(adopt(&mut state, 3).is_empty());
        observe(
            &mut state,
            vec![read(MAIN, 0, vec![tree(MAIN), tree(FEATURE)])],
        );
        assert!(adopt(&mut state, 4).is_empty(), "killed stays killed");
        assert_eq!(state.inventory.workspaces[0].id, second);
    }

    #[test]
    fn a_worktree_seen_missing_and_made_again_is_adopted_again() {
        let mut state = presented();
        observe(
            &mut state,
            vec![read(MAIN, 0, vec![tree(MAIN), tree(FEATURE)])],
        );
        let feature = adopt(&mut state, 1)[0];
        state.inventory.workspaces.retain(|w| w.id != feature);
        state.names.retain(|n| n.workspace != feature);
        let mut gone = tree(FEATURE);
        gone.missing = true;
        observe(&mut state, vec![read(MAIN, 0, vec![tree(MAIN), gone])]);
        assert!(adopt(&mut state, 2).is_empty());
        observe(
            &mut state,
            vec![read(MAIN, 0, vec![tree(MAIN), tree(FEATURE)])],
        );
        assert_eq!(adopt(&mut state, 3).len(), 1);
    }

    #[test]
    fn nothing_is_adopted_while_a_pin_has_no_reading() {
        let mut state = presented();
        // A Workspace pinned inside the feature Worktree, which git has not read yet.
        let inside = "/private/tmp/elsewhere/feature/src";
        state
            .add_worktree_workspace(
                None,
                state.inventory.workspaces[0].id,
                MAIN.as_ref(),
                inside.into(),
                1,
            )
            .unwrap();
        observe(
            &mut state,
            vec![read(MAIN, 0, vec![tree(MAIN), tree(FEATURE)])],
        );
        assert!(adopt(&mut state, 2).is_empty());
        observe(
            &mut state,
            vec![
                read(MAIN, 0, vec![tree(MAIN), tree(FEATURE)]),
                read(inside, 1, vec![tree(MAIN), tree(FEATURE)]),
            ],
        );
        assert!(adopt(&mut state, 3).is_empty(), "the pin presents it");
        assert_eq!(state.inventory.workspaces.len(), 2);
    }

    #[test]
    fn a_remembered_worktree_is_not_adopted() {
        let mut state = presented();
        state.remember_worktree(MAIN.as_ref(), FEATURE.as_ref());
        observe(
            &mut state,
            vec![read(MAIN, 0, vec![tree(MAIN), tree(FEATURE)])],
        );
        assert!(adopt(&mut state, 1).is_empty());
    }

    #[test]
    fn a_full_record_adopts_nothing_and_forgets_nothing() {
        let mut state = presented();
        for n in 0..MAX_KNOWN_WORKTREES {
            state.remember_worktree(
                "/private/tmp/other".as_ref(),
                format!("/private/tmp/o/{n}").as_ref(),
            );
        }
        observe(
            &mut state,
            vec![read(MAIN, 0, vec![tree(MAIN), tree(FEATURE)])],
        );
        assert!(adopt(&mut state, 1).is_empty());
        assert_eq!(state.known_worktrees.len(), MAX_KNOWN_WORKTREES);
        assert!(state.knows("/private/tmp/other".as_ref(), "/private/tmp/o/0".as_ref()));
    }

    #[test]
    fn adoption_stops_at_the_workspace_bound() {
        let mut state = presented();
        let roots: Vec<String> = (0..super::super::MAX_WORKSPACES + 2)
            .map(|n| format!("/private/tmp/worktrees/{n}"))
            .collect();
        let mut trees = vec![tree(MAIN)];
        trees.extend(roots.iter().map(|root| tree(root)));
        observe(&mut state, vec![read(MAIN, 0, trees)]);
        let adopted = adopt(&mut state, 1);
        assert_eq!(adopted.len(), super::super::MAX_WORKSPACES - 1);
        assert!(state.validate().is_ok());
    }
}
