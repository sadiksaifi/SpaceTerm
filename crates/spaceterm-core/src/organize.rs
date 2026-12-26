//! Shared organization plans, so the desktop and the CLI create and close work identically.
use crate::hierarchy::{Axis, CreateControl, Id, Inventory, Mutation, TabPosition};

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum OrganizeError {
    #[error("The target is not in the inventory.")]
    Missing,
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
    use std::path::Path;

    fn state(pin: Option<&str>) -> State {
        let mut state = State::empty();
        state
            .apply(
                [1; 32],
                1,
                Mutation::CreateWorkspace {
                    name: "api".into(),
                    directory: pin.map(Into::into),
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
}
