use super::*;
use crate::scope::{self, Effect, ScopeArgs, Want};
use spaceterm_core::{hierarchy::CloseTarget, organize};

pub fn create(
    snapshot: &Snapshot,
    args: &ScopeArgs,
    current: Option<&Current>,
    control: CreateControl,
) -> Result<Planned, WorkError> {
    let mut target = scope::resolve(snapshot, args, current, Want::Workspace, Effect::Mutating)?;
    let workspace = target.workspace.ok_or(WorkError::Code(Code::NotFound))?;
    let plan = organize::new_tab(
        &snapshot.inventory,
        workspace,
        target.pane,
        target.worktree.as_deref(),
        control,
    )
    .map_err(|e| WorkError::Code(organize_error(e)))?;
    let mutation = match plan {
        organize::NewTab::Mutation(m) => m,
        organize::NewTab::Worktree(op) => Mutation::Worktree(op),
    };
    let source = match &mutation {
        Mutation::CreateTab { source, .. }
        | Mutation::Worktree(spaceterm_core::worktree::Operation::OpenTab { source, .. }) => {
            *source
        }
        _ => None,
    };
    if let Some(source) = source {
        root_source(snapshot, &mut target, source);
    }
    Ok(Planned { target, mutation })
}

pub fn close(
    snapshot: &Snapshot,
    args: &ScopeArgs,
    current: Option<&Current>,
) -> Result<(Resolved, CloseTarget), WorkError> {
    let target = scope::resolve(snapshot, args, current, Want::Tab, Effect::Confirmed)?;
    let workspace = target.workspace.ok_or(WorkError::Code(Code::NotFound))?;
    let tab = target.tab.ok_or(WorkError::Code(Code::NotFound))?;
    Ok((target, CloseTarget::Tab { workspace, tab }))
}
