//! New Worktree and Remove Worktree from the sidebar. Each Worktree is a Workspace pinned to its
//! directory, and the owning server lists a Workspace's repository and runs Git for it.

use gpui::{App, Context, Entity, SharedString, Window};

use super::WorkspaceManager;
use crate::domain::WorkspaceId;
use crate::ui::worktree_form::WorktreeForm;

mod core_worktrees;
mod removal;

#[derive(Default)]
pub(super) struct SidebarWorktrees {
    form: Option<Entity<WorktreeForm>>,
    /// The removal being checked, confirmed, or run. One runs at a time.
    removal: Option<u64>,
    removal_generation: u64,
    core_review: Option<core_worktrees::RemovalReview>,
}

impl SidebarWorktrees {
    /// Whether a removal is being checked, confirmed, or run.
    pub(super) const fn removal_running(&self) -> bool {
        self.removal.is_some()
    }
}

impl WorkspaceManager {
    /// Whether a Workspace's owning server can create Worktrees in it. That server runs Git on its
    /// own computer, whichever route reaches it.
    pub(super) fn creates_worktrees(&self, workspace_id: WorkspaceId, cx: &App) -> bool {
        self.owner_writes_worktrees(workspace_id, cx)
            && self.workspace_inventory(workspace_id).is_some()
    }

    /// Whether this client has a writer for the server that owns a Workspace, which takes its
    /// Worktree writes. Reading it reaches no computer.
    pub(super) fn owner_writes_worktrees(&self, workspace_id: WorkspaceId, cx: &App) -> bool {
        use crate::ui::core_worktrees::Client;

        let Some(origin) = self
            .binding
            .owner(workspace_id)
            .and_then(|key| self.binding.origin(key))
        else {
            return false;
        };
        match origin {
            super::MachineOrigin::Local => cx.has_global::<Client>(),
            super::MachineOrigin::Direct(direct) => Client::direct(&direct.route, cx).is_some(),
        }
    }

    /// The edit writer of the server that owns a Workspace. Every Worktree read and write for
    /// that Workspace goes through it, so Git runs on the owning server's computer and never on
    /// this one's unless that server is this computer's.
    pub(super) fn owning_worktree_client(
        &self,
        workspace_id: WorkspaceId,
        cx: &mut App,
    ) -> Option<crate::ui::core_worktrees::Client> {
        self.owning_client(workspace_id, cx)
    }

    /// The name of the other computer whose server owns a Workspace, or `None` for this
    /// computer's.
    pub(super) fn owning_machine(&self, workspace_id: WorkspaceId) -> Option<String> {
        self.binding
            .owner(workspace_id)
            .and_then(|key| self.binding.origin(key))
            .and_then(super::MachineOrigin::remote_name)
    }

    /// Presents the New Worktree dialog for a Workspace's repository.
    pub(super) fn new_worktree(
        &mut self,
        workspace_id: WorkspaceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self
            .sidebar_worktrees
            .form
            .as_ref()
            .is_some_and(|form| form.read(cx).is_open())
        {
            return false;
        }
        self.has_workspace(workspace_id) && self.new_core_worktree(workspace_id, window, cx)
    }
}

/// A directory's last component, or the whole path for a root.
pub(super) fn directory_name(directory: &std::path::Path) -> SharedString {
    directory
        .file_name()
        .map_or_else(
            || directory.display().to_string(),
            |name| name.to_string_lossy().into_owned(),
        )
        .into()
}
