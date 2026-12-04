use super::*;
use crate::scope::{self, Effect, IdPrefix, ScopeArgs, Selector, Want};
use spaceterm_core::{
    hierarchy::{CloseTarget, TabPosition},
    organize,
};

/// Where `tab create` places the new Tab: beside a Tab its selector names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Anchor {
    After(Selector),
    Before(Selector),
}

pub fn create(
    snapshot: &Snapshot,
    args: &ScopeArgs,
    anchor: Option<&Anchor>,
    current: Option<&Current>,
    control: CreateControl,
) -> Result<Planned, WorkError> {
    let (position, args) = match anchor {
        None => (None, args.clone()),
        Some(anchor) => {
            let (position, workspace) = place(snapshot, args, anchor, current)?;
            // The Workspace the anchor and any `--workspace` or `--pane` agree on is where the
            // Tab opens.
            let args = ScopeArgs {
                workspace: Some(Selector::Id(IdPrefix::of(&workspace))),
                ..args.clone()
            };
            (Some(position), args)
        }
    };
    let mut target = scope::resolve(snapshot, &args, current, Want::Workspace, Effect::Mutating)?;
    let workspace = target.workspace.ok_or(WorkError::Code(Code::NotFound))?;
    let mutation = organize::new_tab(
        &snapshot.inventory,
        workspace,
        target.pane,
        position,
        control,
    )
    .map_err(|e| WorkError::Code(organize_error(e)))?;
    if let Mutation::CreateTab {
        source: Some(source),
        ..
    } = &mutation
    {
        root_source(snapshot, &mut target, *source);
    }
    Ok(Planned { target, mutation })
}

/// The anchor Tab, matched exactly as `tab close --tab` matches, and its Workspace. An explicit
/// source Pane and the anchor narrow each other to one Workspace, where the Pane may be in
/// another Tab.
fn place(
    snapshot: &Snapshot,
    args: &ScopeArgs,
    anchor: &Anchor,
    current: Option<&Current>,
) -> Result<(TabPosition, Id), WorkError> {
    let anchor_in = |workspace: Option<Selector>| {
        let selector = match anchor {
            Anchor::After(selector) | Anchor::Before(selector) => selector,
        };
        let scope = ScopeArgs {
            workspace,
            tab: Some(selector.clone()),
            pane: None,
        };
        let resolved = scope::resolve(snapshot, &scope, current, Want::Tab, Effect::Confirmed)?;
        let (Some(workspace), Some(tab)) = (resolved.workspace, resolved.tab) else {
            return Err(WorkError::Code(Code::NotFound));
        };
        let position = match anchor {
            Anchor::After(_) => TabPosition::After(tab),
            Anchor::Before(_) => TabPosition::Before(tab),
        };
        Ok((position, workspace))
    };
    if args.pane.is_none() {
        return anchor_in(args.workspace.clone());
    }
    match scope::resolve(snapshot, args, current, Want::Workspace, Effect::Mutating) {
        Ok(source) => {
            let workspace = source.workspace.ok_or(WorkError::Code(Code::NotFound))?;
            anchor_in(Some(Selector::Id(IdPrefix::of(&workspace))))
        }
        // A Pane that matches in several Workspaces resolves again inside the one a unique
        // anchor picks. An anchor that matches nothing, or nothing in `--workspace`, says so.
        Err(ambiguous @ TargetError::Ambiguous { .. }) => match anchor_in(args.workspace.clone()) {
            Err(WorkError::Target(TargetError::Ambiguous { .. })) => {
                Err(WorkError::Target(ambiguous))
            }
            placed => placed,
        },
        Err(error) => Err(error.into()),
    }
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
