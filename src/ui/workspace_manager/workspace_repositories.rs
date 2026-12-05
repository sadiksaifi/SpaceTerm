//! Repository Status and Worktrees of the server Workspaces this window presents.
//!
//! The owning server reads git for every directory its Workspaces show and publishes the facts
//! with its live inventory, so a Workspace nobody looks at stays as current as the Active one. This
//! window presents those facts in the views a local Workspace already has: the sidebar row's
//! branch or Pull Request, the collapsed title-bar chip, and each Pane's Repository Status.
//!
//! This window reads no git for a Workspace. A server path is displayed and copied as
//! text; it grants no local file action. Explicit Worktree writes use the owning server.

pub(super) use core_repositories::WorkspaceRepositories;

mod core_repositories {
    use std::collections::HashMap;
    use std::path::Path;

    use gpui::{App, Context, Subscription};
    use spaceterm_core::hierarchy::{Id, Workspace as CoreWorkspace};
    use spaceterm_core::repository::WorktreeInventory;

    use super::super::{MachineKey, WorkspaceManager};
    use crate::domain::WorkspaceId;
    use crate::repository_status::RepositoryView;
    use crate::repository_status::presentation::{SidebarBadge, chip_tooltip_line};
    use crate::ui::repository_status_store::{CorePullRequestsChanged, InstalledRepositoryStatus};
    use crate::ui::workspace_sidebar::WorktreeRemoval;
    use crate::ui::workspaces::{LocalPresentation, pane_directory, workspace_directory};
    use crate::worktrees::listing::WorktreeHead;

    /// What this window keeps beside the server's facts: the Pull Requests it follows.
    #[derive(Default)]
    pub(in crate::ui::workspace_manager) struct WorkspaceRepositories {
        _pull_requests: Option<Subscription>,
    }

    impl WorkspaceManager {
        /// Follows the Pull Requests this client's GitHub CLI finds for server branches, and
        /// presents the server's facts again whenever one changes.
        pub(in crate::ui::workspace_manager) fn follow_pull_requests(
            &mut self,
            cx: &mut Context<Self>,
        ) {
            let Some(store) = InstalledRepositoryStatus::store(cx) else {
                return;
            };
            self.workspace_repositories._pull_requests = Some(cx.subscribe(
                &store,
                |manager, _, _: &CorePullRequestsChanged, cx| {
                    manager.present_repositories(cx);
                },
            ));
        }

        /// Presents the server's latest Git facts in every Workspace, active or not: each
        /// Pane's Repository Status, and the sidebar.
        pub(in crate::ui::workspace_manager) fn present_repositories(
            &mut self,
            cx: &mut Context<Self>,
        ) {
            let keys = self
                .binding
                .iter()
                .flat_map(|(_, binding)| binding.repositories().pull_request_keys())
                .collect::<Vec<_>>();
            if let Some(store) = InstalledRepositoryStatus::store(cx) {
                store.update(cx, |store, cx| store.follow_core_pull_requests(keys, cx));
            }
            let workspace_ids: Vec<WorkspaceId> = self
                .workspaces
                .iter()
                .map(|workspace| workspace.id())
                .filter(|&workspace_id| self.has_workspace(workspace_id))
                .collect();
            let views = self.pane_views(&workspace_ids, cx);
            for workspace_id in workspace_ids {
                let Some(manager) = self
                    .workspaces
                    .workspace(workspace_id)
                    .map(|workspace| workspace.payload().clone())
                else {
                    continue;
                };
                manager.update(cx, |manager, cx| {
                    manager.present_repositories(
                        &|pane| views.get(&pane).cloned().unwrap_or_default(),
                        cx,
                    );
                });
            }
            cx.notify();
        }

        /// What one server directory presents, with this client's Settings and Pull Requests.
        fn repository_view(
            &self,
            workspace_id: WorkspaceId,
            directory: &Path,
            cx: &App,
        ) -> RepositoryView {
            #[cfg(feature = "developer-tools")]
            if let Some(view) = crate::ui::developer_workbench::repository_view_fixture(cx) {
                return view;
            }
            let Some(binding) = self.binding.owning(workspace_id) else {
                return RepositoryView::Hidden;
            };
            let store = InstalledRepositoryStatus::store(cx);
            let store = store.as_ref().map(|store| store.read(cx));
            let lookup = |key: &_| store.and_then(|store| store.core_pull_request(key));
            binding.repositories().view(
                directory,
                &LocalPresentation {
                    preferences: store.map(|store| store.preferences()).unwrap_or_default(),
                    connected: binding.connected(),
                    pull_request: &lookup,
                },
            )
        }

        /// Each Pane's view, by its server identity.
        fn pane_views(
            &self,
            workspace_ids: &[WorkspaceId],
            cx: &App,
        ) -> HashMap<Id, RepositoryView> {
            workspace_ids
                .iter()
                .filter_map(|&workspace_id| {
                    let workspace = self
                        .binding
                        .owning(workspace_id)?
                        .core_workspace(workspace_id)?;
                    Some((workspace_id, workspace))
                })
                .flat_map(|(workspace_id, workspace)| {
                    workspace
                        .tabs
                        .iter()
                        .flat_map(|tab| &tab.panes)
                        .map(move |pane| (workspace_id, pane))
                })
                .map(|(workspace_id, pane)| {
                    (
                        pane.id,
                        self.repository_view(workspace_id, pane_directory(pane), cx),
                    )
                })
                .collect()
        }

        /// The server Workspace one local Workspace presents, and the directory its row reads.
        fn workspace_row_source(
            &self,
            workspace_id: WorkspaceId,
        ) -> Option<(&CoreWorkspace, &Path)> {
            let workspace = self
                .binding
                .owning(workspace_id)?
                .core_workspace(workspace_id)?;
            Some((workspace, workspace_directory(workspace)?))
        }

        /// What a Workspace row's second line shows after its directory.
        pub(in crate::ui::workspace_manager) fn sidebar_badge(
            &self,
            workspace_id: WorkspaceId,
            cx: &App,
        ) -> Option<SidebarBadge> {
            let (workspace, directory) = self.workspace_row_source(workspace_id)?;
            if let Some(worktree) = self.pin_missing(workspace_id, workspace) {
                return Some(SidebarBadge::Missing { worktree });
            }
            SidebarBadge::from_view(&self.repository_view(workspace_id, directory, cx))
        }

        /// What the owning server found missing of a Workspace's Pinned Directory. See
        /// [`crate::ui::workspaces::repositories::CoreRepositories::pin_missing`].
        fn pin_missing(
            &self,
            workspace_id: WorkspaceId,
            workspace: &CoreWorkspace,
        ) -> Option<bool> {
            self.binding
                .owning(workspace_id)?
                .repositories()
                .pin_missing(workspace)
        }

        /// The collapsed title-bar chip's tooltip line for a Workspace.
        pub(in crate::ui::workspace_manager) fn chip_line(
            &self,
            workspace_id: WorkspaceId,
            cx: &App,
        ) -> Option<String> {
            let (workspace, directory) = self.workspace_row_source(workspace_id)?;
            if let Some(worktree) = self.pin_missing(workspace_id, workspace) {
                return Some(SidebarBadge::Missing { worktree }.text().to_owned());
            }
            chip_tooltip_line(&self.repository_view(workspace_id, directory, cx))
        }

        /// The Worktrees of the repository a Workspace's row reads, as git on the server
        /// lists them.
        pub(in crate::ui::workspace_manager) fn workspace_inventory(
            &self,
            workspace_id: WorkspaceId,
        ) -> Option<&WorktreeInventory> {
            let binding = self.binding.owning(workspace_id)?;
            binding
                .repositories()
                .workspace_worktrees(binding.core_workspace(workspace_id)?)
        }

        /// The Worktree that holds a Workspace's Pinned Directory, as its server found it. Git on
        /// that server compares physical paths, so a pin spelled through a symbolic link still
        /// names its Worktree.
        pub(in crate::ui::workspace_manager) fn pinned_worktree(
            &self,
            workspace_id: WorkspaceId,
        ) -> Option<PinnedWorktree> {
            let binding = self.binding.owning(workspace_id)?;
            let pinned = binding
                .repositories()
                .pinned_worktree(binding.core_workspace(workspace_id)?)
                .filter(|pinned| pinned.worktree.head != WorktreeHead::Bare)?;
            Some(PinnedWorktree {
                main_root: pinned.main_root.to_path_buf(),
                root: pinned.worktree.root.clone(),
                main: pinned.main,
                locked: pinned.worktree.locked,
            })
        }

        /// Whether Unpin Directory may act on a Workspace now. Unpinning starts its shells in
        /// its Root Pane's directory, which only this client's own Machine shows it, and a
        /// Worktree's Workspace stays pinned to it. A pin its server's git has not placed yet may
        /// be a Worktree, so it waits until git lists its repository's Worktrees or finds it in
        /// none.
        pub(in crate::ui::workspace_manager) fn unpins(&self, workspace_id: WorkspaceId) -> bool {
            if self.binding.owner(workspace_id) != Some(MachineKey::LOCAL) {
                return false;
            }
            let Some(binding) = self.binding.owning(workspace_id) else {
                return false;
            };
            binding
                .core_workspace(workspace_id)
                .is_some_and(|workspace| binding.repositories().pin_classified(workspace))
                && self.pinned_worktree(workspace_id).is_none()
        }

        /// Whether Remove Worktree can act on the Worktree a Workspace is pinned to now.
        pub(in crate::ui::workspace_manager) fn worktree_removal(
            &self,
            workspace_id: WorkspaceId,
            worktree: &PinnedWorktree,
            cx: &App,
        ) -> WorktreeRemoval {
            if worktree.locked {
                WorktreeRemoval::Locked
            } else if !self.owner_writes_worktrees(workspace_id, cx)
                || !self
                    .binding
                    .owning(workspace_id)
                    .is_some_and(|binding| binding.editability().available())
            {
                WorktreeRemoval::NeedsCore
            } else if self.sidebar_worktrees.removal_running() {
                WorktreeRemoval::RemovalRunning
            } else {
                WorktreeRemoval::Allowed
            }
        }
    }

    /// The Worktree a Workspace is pinned in, as the menus and Remove Worktree need it.
    #[derive(Clone, Debug, Eq, PartialEq)]
    pub(in crate::ui::workspace_manager) struct PinnedWorktree {
        /// The repository's Main Worktree, as its server's git reports it.
        pub(in crate::ui::workspace_manager) main_root: std::path::PathBuf,
        /// The Worktree's root, as its server's git reports it.
        pub(in crate::ui::workspace_manager) root: std::path::PathBuf,
        /// The repository's Main Worktree, which is never removed.
        pub(in crate::ui::workspace_manager) main: bool,
        pub(in crate::ui::workspace_manager) locked: bool,
    }
}
