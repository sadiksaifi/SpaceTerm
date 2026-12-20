//! Worktree adoption under
//! [ADR 0068](../../../../docs/adr/0068-adopt-every-worktree-of-a-presented-repository.md).
//!
//! A Core gives every Worktree of a repository it presents a Workspace of its own, however the
//! Worktree was made. It remembers each Worktree it has seen presented, so a Workspace the person
//! killed or closed is not made again while git still lists that Worktree, and each repository it
//! grouped, so a repository the person ungrouped stays ungrouped.

use super::{Id, State, valid_path};
use crate::repository::{DirectoryFacts, Snapshot, WorktreeHead, WorktreeInventory};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// The most Worktrees a Core remembers. A full record adopts nothing more.
pub(super) const MAX_KNOWN_WORKTREES: usize = 512;
/// Room only New Worktree may use, so a Worktree the person made always keeps its choice.
const NEW_WORKTREE_RESERVE: usize = 64;
/// The most repositories a Core remembers grouping. Past it, the oldest is forgotten first.
const MAX_GROUPED: usize = 256;

/// What a Core remembers for adoption.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Adoption {
    worktrees: Vec<KnownWorktree>,
    /// The Main Worktrees of the repositories whose Worktrees a Group gathered, by adoption or by
    /// New Worktree. One whose Workspaces are in no Group now was ungrouped by the person.
    grouped: Vec<PathBuf>,
}

/// A Worktree this Core has presented as a Workspace, by its repository's Main Worktree and its
/// own root, as git on this Machine reports them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct KnownWorktree {
    repository: PathBuf,
    root: PathBuf,
}

impl State {
    /// Gives a Workspace to each Worktree of a presented repository that this Core has not
    /// presented before. A repository is presented while a Workspace is pinned in it and the latest
    /// read of that pin succeeded. `snapshot` is this Core's latest reading of git, and
    /// `excluded` names stale readings and failed reads of directories last known to be
    /// outside Git. Returns the Workspaces made.
    ///
    /// Every listing of the repository whose read succeeded and is held decides together,
    /// because a directory can report a listing older than another's. A Worktree is adopted only
    /// while every one names it present, and a remembered Worktree is forgotten only once held
    /// listings exist and none names it present, so a Worktree removed, or seen missing, and then
    /// made again at its path is adopted again. A Worktree write makes every held reading stale
    /// until it is read again, so no listing older than the write decides.
    ///
    /// Each new Workspace is pinned at its Worktree with one Tab and one Root Pane. It joins the
    /// Group of the first pinned Workspace of the repository that has one. When none has, it forms
    /// a Group with the first, as New Worktree would, unless a Group gathered the repository's
    /// Worktrees before: the person then ungrouped it, and the new Workspace joins none.
    ///
    /// If a Workspace already pins a different listed root, it joins the same Group unless
    /// the person has already chosen its membership.
    ///
    /// Nothing is adopted while a pin has no reading yet, since that pin may already present a
    /// Worktree through a symbolic link; past the Workspace bound; or while no room remains to
    /// remember another Worktree.
    pub fn adopt_worktrees(
        &mut self,
        snapshot: &Snapshot,
        excluded: &BTreeSet<PathBuf>,
        named_at: u64,
    ) -> Vec<Id> {
        let mut facts: BTreeMap<&Path, &DirectoryFacts> = snapshot
            .directories
            .iter()
            .map(|facts| (facts.directory.as_path(), facts))
            .collect();
        let mut presented = Presented::default();
        for pin in self
            .inventory
            .workspaces
            .iter()
            .filter_map(|w| w.pinned_directory.as_deref())
        {
            match facts
                .get(pin)
                .and_then(|facts| facts.worktrees.as_ref())
                .and_then(|read| read.worktrees.get(read.current?))
            {
                Some(tree) => presented.roots.insert(tree.root.clone()),
                None => presented.unplaced.insert(pin.to_owned()),
            };
            presented.roots.insert(pin.to_owned());
        }
        // A stale read can prevent a duplicate pin, but cannot decide Group membership.
        facts.retain(|pin, _| !excluded.contains(*pin));
        let repositories: Vec<Repository> = self
            .presented_repositories(&facts)
            .into_iter()
            .map(|(main, sources)| Repository::read(snapshot, excluded, main, sources))
            .collect();
        for repository in &repositories {
            let main = &repository.main;
            // Without a held listing nothing says a Worktree went away.
            if !repository.listings.is_empty() {
                self.adoption.worktrees.retain(|known| {
                    known.repository != *main || repository.names_present_anywhere(&known.root)
                });
            }
            for root in repository.present_anywhere() {
                if presented.contains(root) {
                    self.remember(main, root, MAX_KNOWN_WORKTREES - NEW_WORKTREE_RESERVE);
                }
            }
        }
        let unread = self.inventory.workspaces.iter().any(|workspace| {
            workspace.pinned_directory.as_deref().is_some_and(|pin| {
                !excluded.contains(pin)
                    && !facts.get(pin).is_some_and(|facts| {
                        facts.failure.is_some()
                            || facts.repository.is_none()
                            || facts.worktrees.is_some()
                    })
            })
        });
        let mut adopted = Vec::new();
        if unread {
            return adopted;
        }
        for repository in &repositories {
            let main = &repository.main;
            let roots = repository.present_everywhere();
            let source = self.group_source(repository, &facts);
            for root in roots {
                if repository.bare.contains(root) {
                    continue;
                }
                // Opening a checkout can beat discovery. Reconcile the existing root pin even
                // if an earlier read already remembered it. A Group edit always wins.
                if presented.contains(root) {
                    if let Some((id, source_root)) = &source
                        && root != source_root
                        && facts.get(root).is_some_and(|read| {
                            read.failure.is_none() && repository.matches_root(read)
                        })
                    {
                        self.group_existing_root(*id, main, root, named_at);
                    }
                    continue;
                }
                if self.knows(main, root) {
                    continue;
                }
                if self.adoption.worktrees.len() >= MAX_KNOWN_WORKTREES - NEW_WORKTREE_RESERVE {
                    return adopted;
                }
                match self.add_pinned_worktree(
                    None,
                    source.as_ref().map(|(id, _)| *id),
                    main,
                    root.to_owned(),
                    named_at,
                ) {
                    Ok(id) => {
                        self.remember(main, root, MAX_KNOWN_WORKTREES);
                        if source.is_some() {
                            self.grouped(main);
                        }
                        presented.roots.insert(root.to_owned());
                        adopted.push(id);
                    }
                    Err(_) => return adopted,
                }
            }
        }
        adopted
    }

    /// The Group source and its own checkout. A sibling listing can still place a grouped
    /// root when its own read failed. Never move two pins in the same checkout together.
    fn group_source(
        &self,
        repository: &Repository,
        facts: &BTreeMap<&Path, &DirectoryFacts>,
    ) -> Option<(Id, PathBuf)> {
        let grouped = self.inventory.workspaces.iter().find(|w| {
            w.group.is_some()
                && (repository.sources.contains(&w.id)
                    || w.pinned_directory.as_deref().is_some_and(|pin| {
                        repository.lists_root(pin)
                            && facts.get(pin).is_some_and(|read| {
                                read.failure.is_some()
                                    && (read.worktrees.is_none() || repository.matches_root(read))
                            })
                    }))
        });
        let source = match grouped {
            Some(w) => w,
            None if self.adoption.grouped.contains(&repository.main) => return None,
            None => self
                .workspace(repository.sources[0])
                .filter(|w| w.group_version == 0)?,
        };
        let pin = source.pinned_directory.as_deref()?;
        let root = facts
            .get(pin)
            .and_then(|f| f.worktrees.as_ref())
            .and_then(|list| list.worktrees.get(list.current?))
            .map_or(pin, |tree| &tree.root);
        Some((source.id, root.to_owned()))
    }

    fn group_existing_root(&mut self, source: Id, main: &Path, root: &Path, named_at: u64) {
        let Some(index) = self
            .inventory
            .workspaces
            .iter()
            .position(|w| w.pinned_directory.as_deref() == Some(root))
        else {
            return;
        };
        let target = &self.inventory.workspaces[index];
        if target.group.is_some() || target.group_version != 0 {
            return;
        }
        if let Ok(Some(group)) = self.worktree_group(Some(source), main, named_at) {
            let target = &mut self.inventory.workspaces[index];
            target.group = Some(group);
            target.group_version += 1;
            self.grouped(main);
            self.inventory.revision = self.inventory.revision.saturating_add(1);
        }
    }

    /// Records the Worktree `root` that New Worktree made in the repository whose Main Worktree is
    /// `repository`, in the same change that makes its Workspace: it is never adopted again while
    /// git lists it, and its repository counts as grouped.
    pub fn record_new_worktree(&mut self, repository: &Path, root: &Path) {
        self.remember(repository, root, MAX_KNOWN_WORKTREES);
        self.grouped(repository);
    }

    /// Whether New Worktree can record one more Worktree. Its write waits for room, so a
    /// Worktree the person made always keeps its choice.
    pub fn has_room_for_new_worktree(&self) -> bool {
        self.adoption.worktrees.len() < MAX_KNOWN_WORKTREES
    }

    /// Each repository a Workspace's pin presents, by its Main Worktree, with those Workspaces in
    /// inventory order.
    fn presented_repositories(
        &self,
        facts: &BTreeMap<&Path, &DirectoryFacts>,
    ) -> Vec<(PathBuf, Vec<Id>)> {
        let mut repositories: Vec<(PathBuf, Vec<Id>)> = Vec::new();
        for workspace in &self.inventory.workspaces {
            let Some(read) = workspace
                .pinned_directory
                .as_deref()
                .and_then(|pin| facts.get(pin))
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

    fn knows(&self, repository: &Path, root: &Path) -> bool {
        self.adoption
            .worktrees
            .iter()
            .any(|known| known.repository == repository && known.root == root)
    }

    /// Remembers a Worktree while the record holds fewer than `room`. No remembered choice is ever
    /// dropped to make room.
    fn remember(&mut self, repository: &Path, root: &Path, room: usize) {
        if self.knows(repository, root) || self.adoption.worktrees.len() >= room {
            return;
        }
        self.adoption.worktrees.push(KnownWorktree {
            repository: repository.to_owned(),
            root: root.to_owned(),
        });
    }

    fn grouped(&mut self, repository: &Path) {
        if self.adoption.grouped.iter().any(|main| main == repository) {
            return;
        }
        if self.adoption.grouped.len() >= MAX_GROUPED {
            self.adoption.grouped.remove(0);
        }
        self.adoption.grouped.push(repository.to_owned());
    }

    fn workspace(&self, id: Id) -> Option<&super::Workspace> {
        self.inventory.workspaces.iter().find(|w| w.id == id)
    }

    /// Whether what this Core remembers for adoption is bounded, distinct and absolute.
    pub(super) fn valid_adoption(&self) -> bool {
        let worktrees: BTreeSet<_> = self
            .adoption
            .worktrees
            .iter()
            .map(|known| (&known.repository, &known.root))
            .collect();
        let grouped: BTreeSet<_> = self.adoption.grouped.iter().collect();
        self.adoption.worktrees.len() <= MAX_KNOWN_WORKTREES
            && worktrees.len() == self.adoption.worktrees.len()
            && self
                .adoption
                .worktrees
                .iter()
                .all(|known| valid_path(&known.repository) && valid_path(&known.root))
            && self.adoption.grouped.len() <= MAX_GROUPED
            && grouped.len() == self.adoption.grouped.len()
            && self.adoption.grouped.iter().all(|main| valid_path(main))
    }
}

/// The Worktrees a Workspace of this Core is pinned in.
#[derive(Default)]
struct Presented {
    /// Each Worktree root a pin is at, or that git placed a pin in.
    roots: BTreeSet<PathBuf>,
    /// Pins git has not placed in a Worktree, which present any Worktree they are inside.
    unplaced: BTreeSet<PathBuf>,
}

impl Presented {
    fn contains(&self, root: &Path) -> bool {
        self.roots.contains(root) || self.unplaced.iter().any(|pin| pin.starts_with(root))
    }
}

/// A presented repository and what its held listings name.
struct Repository<'a> {
    main: PathBuf,
    sources: Vec<Id>,
    /// Successful held listings, first by path. Missing entries still identify Group sources.
    listings: Vec<&'a WorktreeInventory>,
    bare: BTreeSet<PathBuf>,
}

impl<'a> Repository<'a> {
    fn read(
        snapshot: &'a Snapshot,
        unheld: &BTreeSet<PathBuf>,
        main: PathBuf,
        sources: Vec<Id>,
    ) -> Self {
        let mut held: Vec<(&Path, &WorktreeInventory)> = snapshot
            .directories
            .iter()
            .filter(|facts| facts.failure.is_none() && !unheld.contains(&facts.directory))
            .filter_map(|facts| Some((facts.directory.as_path(), facts.worktrees.as_ref()?)))
            .filter(|(_, listing)| listing.main_root == main)
            .collect();
        held.sort_by_key(|(directory, _)| *directory);
        let bare = held
            .iter()
            .flat_map(|(_, listing)| &listing.worktrees)
            .filter(|tree| tree.head == WorktreeHead::Bare)
            .map(|tree| tree.root.clone())
            .collect();
        let listings = held.into_iter().map(|(_, listing)| listing).collect();
        Self {
            main,
            sources,
            listings,
            bare,
        }
    }

    // A sibling can still list a path after another repository has taken it over.
    // Check the pin's own listing, including the last one retained across a failed read.
    fn matches_root(&self, facts: &DirectoryFacts) -> bool {
        let Some(list) = &facts.worktrees else {
            return false;
        };
        list.main_root == self.main
            && list
                .current
                .and_then(|i| list.worktrees.get(i))
                .is_some_and(|tree| tree.root == facts.directory)
    }

    /// Each listing must agree on the identity, even when the directory is missing.
    fn lists_root(&self, root: &Path) -> bool {
        !self.listings.is_empty()
            && self
                .listings
                .iter()
                .all(|list| list.worktrees.iter().any(|tree| tree.root == root))
    }

    fn present(list: &WorktreeInventory) -> impl Iterator<Item = &Path> {
        list.worktrees
            .iter()
            .filter(|tree| !tree.missing)
            .map(|tree| tree.root.as_path())
    }

    fn names_present_anywhere(&self, root: &Path) -> bool {
        self.listings
            .iter()
            .any(|list| Self::present(list).any(|path| path == root))
    }

    /// Each Worktree some listing names present, once.
    fn present_anywhere(&self) -> BTreeSet<&Path> {
        self.listings
            .iter()
            .flat_map(|list| Self::present(list))
            .collect()
    }

    /// Each Worktree every listing names present, in the first listing's order.
    fn present_everywhere(&self) -> Vec<&Path> {
        let Some((first, rest)) = self.listings.split_first() else {
            return Vec::new();
        };
        let rest: Vec<BTreeSet<&Path>> = rest
            .iter()
            .map(|list| Self::present(list).collect())
            .collect();
        Self::present(first)
            .filter(|root| rest.iter().all(|listing| listing.contains(root)))
            .collect()
    }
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
        let adopted = state.adopt_worktrees(&snapshot, &BTreeSet::new(), named_at);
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
    fn opening_a_linked_root_before_adoption_groups_it_once_and_respects_leaving() {
        use super::super::{CreateControl, Mutation, Outcome};
        let mut state = presented();
        for root in [FEATURE, OTHER] {
            let create = Mutation::CreateWorkspace {
                name: String::new(),
                directory: Some(root.into()),
                group: None,
                control: CreateControl::Creator,
            };
            let device = [2; 32];
            let sequence = state.next_sequence(device);
            let Ok(Outcome::Accepted { target }) =
                state.apply(device, sequence, create, MAIN.as_ref(), |_| true)
            else {
                panic!("open the linked checkout")
            };
            let roots = pins(&state);
            let trees: Vec<_> = roots.iter().map(|p| tree(p.to_str().unwrap())).collect();
            let reads = roots
                .iter()
                .enumerate()
                .map(|(i, p)| read(p.to_str().unwrap(), i, trees.clone()))
                .collect();
            observe(&mut state, reads);
            let before = state.inventory.revision;
            assert!(adopt(&mut state, 7).is_empty(), "no duplicate");
            let group = state.inventory.workspaces[0]
                .group
                .as_ref()
                .expect("repository Group");
            let opened = state.workspace(target).unwrap();
            assert_eq!(opened.group.as_ref(), Some(group));
            assert!(state.inventory.revision > before);
            if root == OTHER {
                state
                    .set_workspace_group(target, opened.group_version, None)
                    .unwrap();
                adopt(&mut state, 8);
                assert!(state.workspace(target).unwrap().group.is_none());
            }
        }
    }

    #[test]
    fn a_stale_worktree_path_does_not_group_the_repository_that_replaced_it() {
        let mut state = presented();
        let replacement = state
            .add_pinned_worktree(None, None, FEATURE.as_ref(), FEATURE.into(), 1)
            .unwrap();
        // Git can still list a moved Worktree as present if another repository took its path.
        let mut own = read(FEATURE, 0, vec![tree(FEATURE)]);
        own.worktrees.as_mut().unwrap().main_root = FEATURE.into();
        observe(
            &mut state,
            vec![read(MAIN, 0, vec![tree(MAIN), tree(FEATURE)]), own.clone()],
        );
        assert!(adopt(&mut state, 2).is_empty());
        assert!(state.workspace(replacement).unwrap().group.is_none());
        assert!(state.inventory.workspaces[0].group.is_none());

        // A failed read keeps the last listing. The replacement's Group must not become
        // the source for another checkout of the original repository.
        let unrelated = state
            .worktree_group(Some(replacement), FEATURE.as_ref(), 3)
            .unwrap();
        own.failure = Some(RepositoryReadError::Unavailable);
        observe(
            &mut state,
            vec![
                read(MAIN, 0, vec![tree(MAIN), tree(FEATURE), tree(OTHER)]),
                own,
            ],
        );
        let other = adopt(&mut state, 4)[0];
        let group = &state.inventory.workspaces[0].group;
        assert!(group.is_some());
        assert_ne!(group, &unrelated);
        assert_eq!(&state.workspace(other).unwrap().group, group);
    }

    #[test]
    fn a_grouped_pin_with_a_failed_read_still_supplies_the_group_of_a_listed_root() {
        let mut state = presented();
        observe(
            &mut state,
            vec![read(MAIN, 0, vec![tree(MAIN), tree(FEATURE)])],
        );
        let feature = adopt(&mut state, 1)[0];
        let group = state.workspace(feature).unwrap().group.clone();
        let main = &state.inventory.workspaces[0];
        state
            .set_workspace_group(main.id, main.group_version, None)
            .unwrap();
        for failure in [
            RepositoryReadError::Unavailable,
            RepositoryReadError::DirectoryMissing,
        ] {
            let mut state = state.clone();
            let mut feature = tree(FEATURE);
            feature.missing = failure == RepositoryReadError::DirectoryMissing;
            let mut failed = read(FEATURE, 1, vec![]);
            failed.worktrees = None;
            failed.failure = Some(failure);
            observe(
                &mut state,
                vec![
                    read(MAIN, 0, vec![tree(MAIN), feature, tree(OTHER)]),
                    failed,
                ],
            );
            let other = adopt(&mut state, 2)[0];
            assert_eq!(state.workspace(other).unwrap().group, group);
            assert!(state.inventory.workspaces[0].group.is_none());
        }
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
        state.record_new_worktree(MAIN.as_ref(), FEATURE.as_ref());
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
            state.record_new_worktree(
                "/private/tmp/other".as_ref(),
                format!("/private/tmp/o/{n}").as_ref(),
            );
        }
        observe(
            &mut state,
            vec![read(MAIN, 0, vec![tree(MAIN), tree(FEATURE)])],
        );
        assert!(adopt(&mut state, 1).is_empty());
        assert_eq!(state.adoption.worktrees.len(), MAX_KNOWN_WORKTREES);
        assert!(state.knows("/private/tmp/other".as_ref(), "/private/tmp/o/0".as_ref()));
    }

    #[test]
    fn an_older_listing_never_forgets_what_new_worktree_just_made() {
        let mut state = presented();
        let source = state.inventory.workspaces[0].id;
        // New Worktree made FEATURE. The held listing predates the write, so it is unheld.
        let made = state
            .add_worktree_workspace(None, source, MAIN.as_ref(), FEATURE.into(), 1)
            .unwrap();
        state.record_new_worktree(MAIN.as_ref(), FEATURE.as_ref());
        let stale = Snapshot {
            boot: [1; 32],
            revision: 1,
            git: GitToolStatus::Unknown,
            directories: vec![read(MAIN, 0, vec![tree(MAIN)])],
        };
        let unheld = BTreeSet::from([PathBuf::from(MAIN)]);
        assert!(state.adopt_worktrees(&stale, &unheld, 2).is_empty());
        // The person kills it before git lists it.
        state.inventory.workspaces.retain(|w| w.id != made);
        state.names.retain(|n| n.workspace != made);
        assert!(state.adopt_worktrees(&stale, &unheld, 3).is_empty());
        observe(
            &mut state,
            vec![read(MAIN, 0, vec![tree(MAIN), tree(FEATURE)])],
        );
        assert!(adopt(&mut state, 4).is_empty(), "killed stays killed");
    }

    #[test]
    fn a_new_worktree_removed_before_any_listing_is_adopted_when_made_again() {
        let mut state = presented();
        let source = state.inventory.workspaces[0].id;
        let made = state
            .add_worktree_workspace(None, source, MAIN.as_ref(), FEATURE.into(), 1)
            .unwrap();
        state.record_new_worktree(MAIN.as_ref(), FEATURE.as_ref());
        state.inventory.workspaces.retain(|w| w.id != made);
        state.names.retain(|n| n.workspace != made);
        // A listing read after the write no longer names it: it was removed.
        observe(&mut state, vec![read(MAIN, 0, vec![tree(MAIN)])]);
        assert!(adopt(&mut state, 2).is_empty());
        observe(
            &mut state,
            vec![read(MAIN, 0, vec![tree(MAIN), tree(FEATURE)])],
        );
        assert_eq!(adopt(&mut state, 3).len(), 1);
    }

    #[test]
    fn without_a_held_listing_nothing_is_forgotten() {
        let mut state = presented();
        observe(
            &mut state,
            vec![read(MAIN, 0, vec![tree(MAIN), tree(FEATURE)])],
        );
        let feature = adopt(&mut state, 1)[0];
        state.inventory.workspaces.retain(|w| w.id != feature);
        state.names.retain(|n| n.workspace != feature);
        let snapshot = state.inventory.repositories.take().unwrap();
        let unheld = BTreeSet::from([PathBuf::from(MAIN)]);
        state.adopt_worktrees(&snapshot, &unheld, 2);
        assert!(state.knows(MAIN.as_ref(), FEATURE.as_ref()));
    }

    #[test]
    fn a_repository_first_presented_from_a_linked_worktree_is_grouped() {
        let mut state = presented();
        state.inventory.workspaces[0].pinned_directory = Some(FEATURE.into());
        let trees = || vec![tree(MAIN), tree(FEATURE)];
        observe(&mut state, vec![read(FEATURE, 1, trees())]);
        let main = adopt(&mut state, 1)[0];
        let group = state.inventory.workspaces[0].group.clone();
        assert!(group.is_some(), "a first presentation is no ungrouping");
        assert_eq!(state.workspace(main).unwrap().group, group);
    }

    #[test]
    fn an_ungrouped_repository_stays_ungrouped_after_its_worktrees_change() {
        let mut state = presented();
        observe(
            &mut state,
            vec![read(MAIN, 0, vec![tree(MAIN), tree(FEATURE)])],
        );
        let feature = adopt(&mut state, 1)[0];
        for workspace in &mut state.inventory.workspaces {
            workspace.group = None;
        }
        // Its only linked Worktree goes away, and later another appears.
        state.inventory.workspaces.retain(|w| w.id != feature);
        state.names.retain(|n| n.workspace != feature);
        observe(&mut state, vec![read(MAIN, 0, vec![tree(MAIN)])]);
        assert!(adopt(&mut state, 2).is_empty());
        observe(
            &mut state,
            vec![read(MAIN, 0, vec![tree(MAIN), tree(OTHER)])],
        );
        let other = adopt(&mut state, 3)[0];
        assert_eq!(state.workspace(other).unwrap().group, None);
        assert_eq!(state.inventory.workspaces[0].group, None);
    }

    #[test]
    fn a_pin_inside_a_worktree_that_git_cannot_read_presents_it() {
        let mut state = presented();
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
        let mut failed = read(inside, 1, vec![]);
        failed.worktrees = None;
        failed.failure = Some(RepositoryReadError::Unavailable);
        observe(
            &mut state,
            vec![read(MAIN, 0, vec![tree(MAIN), tree(FEATURE)]), failed],
        );
        assert!(adopt(&mut state, 2).is_empty());
    }

    #[test]
    fn a_reading_the_core_could_not_hold_neither_blocks_nor_decides() {
        let mut state = presented();
        let other = state
            .add_worktree_workspace(
                None,
                state.inventory.workspaces[0].id,
                MAIN.as_ref(),
                "/private/tmp/notes".into(),
                1,
            )
            .unwrap();
        let held = read(MAIN, 0, vec![tree(MAIN), tree(FEATURE)]);
        // A stale listing from a directory whose newer reading was too large to hold.
        let stale = read("/private/tmp/api/docs", 0, vec![tree(MAIN)]);
        let snapshot = Snapshot {
            boot: [1; 32],
            revision: 1,
            git: GitToolStatus::Unknown,
            directories: vec![held, stale],
        };
        let unheld = BTreeSet::from([
            PathBuf::from("/private/tmp/notes"),
            PathBuf::from("/private/tmp/api/docs"),
        ]);
        let adopted = state.adopt_worktrees(&snapshot, &unheld, 2);
        assert_eq!(adopted.len(), 1);
        assert!(state.workspace(other).is_some());
    }

    #[test]
    fn new_worktree_keeps_its_choice_when_adoption_has_filled_its_room() {
        let mut state = presented();
        for n in 0..MAX_KNOWN_WORKTREES - NEW_WORKTREE_RESERVE {
            state.remember(
                "/private/tmp/other".as_ref(),
                format!("/private/tmp/o/{n}").as_ref(),
                MAX_KNOWN_WORKTREES,
            );
        }
        observe(
            &mut state,
            vec![read(MAIN, 0, vec![tree(MAIN), tree(FEATURE)])],
        );
        assert!(adopt(&mut state, 1).is_empty(), "adoption's room is full");
        state.record_new_worktree(MAIN.as_ref(), OTHER.as_ref());
        assert!(state.knows(MAIN.as_ref(), OTHER.as_ref()));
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
