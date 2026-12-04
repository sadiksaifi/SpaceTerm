//! Shared organization plans, so the desktop and the CLI create and close work identically.
use crate::hierarchy::{Axis, CreateControl, Id, Inventory, Mutation, TabPosition, Workspace};
use crate::repository;

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum OrganizeError {
    #[error("The target is not in the inventory.")]
    Missing,
}

/// The Workspace's repository facts, including Worktrees that have no Tabs.
pub fn workspace_worktrees<'a>(
    inv: &Inventory,
    repos: &'a repository::Snapshot,
    workspace: Id,
) -> Option<&'a repository::WorktreeInventory> {
    workspace_listing(inv.workspaces.iter().find(|w| w.id == workspace)?, repos)
}

/// The Worktrees of the repository a Workspace is in, as git on the server lists them.
///
/// The Workspace is in the repository containing its Pinned Directory, else its Root Tab's Root
/// Pane's Repository Source Directory, under
/// [ADR 0067](../../../docs/adr/0067-give-each-worktree-its-own-workspace-and-group-workspaces.md).
pub fn workspace_listing<'a>(
    workspace: &Workspace,
    repos: &'a repository::Snapshot,
) -> Option<&'a repository::WorktreeInventory> {
    let directory = workspace.pinned_directory.as_deref().or_else(|| {
        let tab = workspace.tabs.iter().find(|t| t.id == workspace.root_tab)?;
        tab.panes
            .iter()
            .find(|p| p.id == tab.root_pane)
            .map(crate::hierarchy::Pane::repository_directory)
    })?;
    repos.directory_worktrees(directory)
}

/// The mutation that opens a new Tab in `workspace` at `position`, or after its last Tab. The
/// Tab starts beside the Pane `source` when that Pane is in the Workspace, else beside its Root
/// Tab's Root Pane. SpaceTerm Core judges `position` when it applies the mutation.
pub fn new_tab(
    inv: &Inventory,
    workspace: Id,
    source: Option<Id>,
    position: Option<TabPosition>,
    control: CreateControl,
) -> Result<Mutation, OrganizeError> {
    let w = inv
        .workspaces
        .iter()
        .find(|w| w.id == workspace)
        .ok_or(OrganizeError::Missing)?;
    let source_tab = source.and_then(|source| {
        w.tabs
            .iter()
            .find(|t| t.panes.iter().any(|p| p.id == source))
    });
    let tab = source_tab
        .or_else(|| w.tabs.iter().find(|t| t.id == w.root_tab))
        .ok_or(OrganizeError::Missing)?;
    let source = source
        .filter(|_| source_tab.is_some())
        .unwrap_or(tab.root_pane);
    if !tab.panes.iter().any(|p| p.id == source) {
        return Err(OrganizeError::Missing);
    }
    Ok(Mutation::CreateTab {
        workspace,
        source: Some(source),
        position,
        control,
    })
}

pub fn split(
    inv: &Inventory,
    tab: Id,
    source: Option<Id>,
    axis: Axis,
    control: CreateControl,
) -> Result<Mutation, OrganizeError> {
    let (workspace, tab) = inv
        .workspaces
        .iter()
        .find_map(|w| w.tabs.iter().find(|t| t.id == tab).map(|t| (w.id, t)))
        .ok_or(OrganizeError::Missing)?;
    let source = source
        .filter(|id| tab.panes.iter().any(|p| p.id == *id))
        .unwrap_or(tab.root_pane);
    if !tab.panes.iter().any(|p| p.id == source) {
        return Err(OrganizeError::Missing);
    }
    Ok(Mutation::SplitPane {
        workspace,
        tab: tab.id,
        source,
        axis,
        control,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hierarchy::{Outcome, State};
    use crate::repository::{
        DirectoryFacts, GitToolStatus, WorktreeHead, WorktreeInventory, WorktreeRecord,
    };
    use std::path::{Path, PathBuf};

    fn state(pin: Option<&str>) -> State {
        let mut state = State::empty();
        state
            .apply(
                [1; 32],
                1,
                Mutation::CreateWorkspace {
                    name: "api".into(),
                    directory: pin.map(Into::into),
                    group: None,
                    control: CreateControl::Creator,
                },
                Path::new("/home/account"),
                |_| true,
            )
            .unwrap();
        let pane = state.inventory.workspaces[0].tabs[0].root_pane;
        state.confirm_directory(pane, "/repo/source".into());
        state
    }

    fn trees() -> repository::Snapshot {
        repository::Snapshot {
            boot: [9; 32],
            revision: 1,
            git: GitToolStatus::Unknown,
            directories: vec![DirectoryFacts {
                directory: "/repo/source".into(),
                repository: None,
                failure: None,
                worktrees: Some(WorktreeInventory {
                    main_root: "/repo".into(),
                    current: None,
                    worktrees: vec![
                        WorktreeRecord {
                            root: "/repo".into(),
                            head: WorktreeHead::Branch("main".into()),
                            locked: false,
                            missing: false,
                        },
                        WorktreeRecord {
                            root: "/feature".into(),
                            head: WorktreeHead::Branch("feature/x".into()),
                            locked: false,
                            missing: false,
                        },
                    ],
                }),
            }],
        }
    }

    #[test]
    fn tab_and_split_creation_preserve_core_directory_policy_for_pinned_and_unpinned_workspaces() {
        for (pin, expected) in [(None, "/repo/source"), (Some("/pinned"), "/pinned")] {
            let mut state = state(pin);
            let workspace = state.inventory.workspaces[0].id;
            let mutation = new_tab(
                &state.inventory,
                workspace,
                None,
                None,
                CreateControl::Unclaimed,
            )
            .unwrap();
            let Outcome::Accepted { target } = state
                .apply([1; 32], 2, mutation, Path::new("/home/account"), |_| true)
                .unwrap()
            else {
                panic!("expected acceptance")
            };
            let tab = state.inventory.workspaces[0]
                .tabs
                .iter()
                .find(|t| t.id == target)
                .unwrap();
            assert_eq!(tab.panes[0].starting_directory, Path::new(expected));
            let mutation = split(
                &state.inventory,
                target,
                None,
                Axis::Down,
                CreateControl::Unclaimed,
            )
            .unwrap();
            let Outcome::Accepted { target: pane } = state
                .apply([1; 32], 3, mutation, Path::new("/home/account"), |_| true)
                .unwrap()
            else {
                panic!("expected acceptance")
            };
            assert_eq!(
                state.pane(pane).unwrap().2.starting_directory,
                Path::new(expected)
            );
        }
    }

    #[test]
    fn unrelated_current_panes_use_stable_roots() {
        let state = state(None);
        let workspace = &state.inventory.workspaces[0];
        assert_eq!(
            new_tab(
                &state.inventory,
                workspace.id,
                Some([99; 32]),
                None,
                CreateControl::Unclaimed
            )
            .unwrap(),
            Mutation::CreateTab {
                workspace: workspace.id,
                source: Some(workspace.tabs[0].root_pane),
                position: None,
                control: CreateControl::Unclaimed,
            }
        );
        assert_eq!(
            split(
                &state.inventory,
                workspace.root_tab,
                Some([99; 32]),
                Axis::Right,
                CreateControl::Unclaimed
            )
            .unwrap(),
            Mutation::SplitPane {
                workspace: workspace.id,
                tab: workspace.root_tab,
                source: workspace.tabs[0].root_pane,
                axis: Axis::Right,
                control: CreateControl::Unclaimed,
            }
        );
    }

    fn listing(directory: &str, main_root: &str, roots: &[&str]) -> DirectoryFacts {
        DirectoryFacts {
            directory: directory.into(),
            repository: None,
            failure: None,
            worktrees: Some(WorktreeInventory {
                main_root: main_root.into(),
                current: None,
                worktrees: roots
                    .iter()
                    .map(|root| WorktreeRecord {
                        root: root.into(),
                        head: WorktreeHead::Branch("main".into()),
                        locked: false,
                        missing: false,
                    })
                    .collect(),
            }),
        }
    }

    fn listed(inv: &Inventory, repos: &repository::Snapshot) -> Option<Vec<PathBuf>> {
        let trees = workspace_worktrees(inv, repos, inv.workspaces[0].id)?;
        Some(trees.worktrees.iter().map(|r| r.root.clone()).collect())
    }

    /// Another shell ran `git worktree remove --force` on the Root Pane's Worktree. The Core
    /// keeps that directory's last listing for its failed read, and the Main Worktree's read
    /// no longer lists it.
    #[test]
    fn a_failed_read_lists_the_repository_another_directory_still_reads() {
        let state = state(None);
        let mut repos = trees();
        repos.directories = vec![
            DirectoryFacts {
                failure: Some(repository::RepositoryReadError::Unavailable),
                ..listing("/repo/source", "/repo", &["/repo", "/repo/source"])
            },
            listing("/repo", "/repo", &["/repo"]),
        ];

        assert_eq!(
            listed(&state.inventory, &repos),
            Some(vec![PathBuf::from("/repo")])
        );
    }

    /// A Workspace is in the repository of its Pinned Directory, wherever its shells are.
    #[test]
    fn a_workspace_lists_its_pinned_directory_else_its_root_panes_repository() {
        let mut repos = trees();
        repos.directories = vec![
            listing("/repo/source", "/repo", &["/repo"]),
            DirectoryFacts {
                directory: "/outside".into(),
                repository: None,
                worktrees: None,
                failure: None,
            },
        ];

        assert_eq!(
            listed(&state(None).inventory, &repos),
            Some(vec![PathBuf::from("/repo")])
        );
        assert_eq!(listed(&state(Some("/outside")).inventory, &repos), None);
    }

    /// A Workspace pinned to a linked Worktree of a bare repository, whose Main Worktree the
    /// server reads outside any work tree.
    #[test]
    fn a_workspace_in_a_linked_worktree_of_a_bare_repository_lists_it() {
        let state = state(Some("/wt"));
        let mut repos = trees();
        let mut linked = listing("/wt", "/app.git", &["/app.git", "/wt"]);
        linked.worktrees.as_mut().unwrap().worktrees[0].head = WorktreeHead::Bare;
        repos.directories = vec![
            DirectoryFacts {
                directory: "/app.git".into(),
                repository: None,
                worktrees: None,
                failure: None,
            },
            linked,
        ];

        assert_eq!(
            listed(&state.inventory, &repos),
            Some(vec![PathBuf::from("/app.git"), PathBuf::from("/wt")])
        );
    }
}
