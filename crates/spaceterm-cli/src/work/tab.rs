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
    let plan = organize::new_tab(&snapshot.inventory, workspace, target.pane, None, control)
        .map_err(|e| WorkError::Code(organize_error(e)))?;
    let organize::NewTab::Mutation(mutation) = plan else {
        // A Tab opens in its Workspace only, so no plan opens one in a Worktree.
        return Err(WorkError::Code(Code::ProtocolError));
    };
    if let Mutation::CreateTab {
        source: Some(source),
        ..
    } = &mutation
    {
        root_source(snapshot, &mut target, *source);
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
