//! Remove Worktree from the row of a Workspace pinned to the Worktree. The owning server removes
//! the Worktree with every Workspace pinned in it.

use gpui::{Context, Window};

use super::super::WorkspaceManager;
use crate::domain::WorkspaceId;

impl WorkspaceManager {
    /// Asks the owning server to remove the Worktree a Workspace is pinned to, after it checks
    /// for changes removing it would discard.
    pub(in crate::ui::workspace_manager) fn request_worktree_removal(
        &mut self,
        workspace_id: WorkspaceId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.has_workspace(workspace_id) {
            self.request_machine_worktree_removal(workspace_id, window, cx);
        }
    }
}
