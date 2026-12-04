//! Work commands share one snapshot, organization policy and journal dispatch boundary.
pub mod backend;
pub mod close;
pub mod consent;
pub mod dispatch;
pub mod execute;
pub mod output;
pub mod pane;
pub mod paths;
pub mod start;
pub mod tab;
pub mod workspace;
pub mod worktree;

use crate::contract::{Code, Source};
use crate::scope::{Current, Resolved, Snapshot, TargetError};
use spaceterm_core::hierarchy::{CreateControl, Id, Mutation};

pub fn create_control(
    agent: bool,
    current: Option<&Current>,
    snapshot: &Snapshot,
) -> CreateControl {
    if agent {
        return CreateControl::Creator;
    }
    match current.filter(|c| {
        c.core == snapshot.core
            && snapshot
                .inventory
                .workspaces
                .iter()
                .flat_map(|w| &w.tabs)
                .flat_map(|t| &t.panes)
                .any(|p| p.id == c.pane)
    }) {
        Some(current) => CreateControl::OriginController { pane: current.pane },
        None => CreateControl::Unclaimed,
    }
}

pub(crate) fn hex(id: &Id) -> String {
    id.iter().map(|b| format!("{b:02x}")).collect()
}

#[derive(Debug)]
pub enum WorkError {
    Target(TargetError),
    Code(Code),
}

impl From<TargetError> for WorkError {
    fn from(error: TargetError) -> Self {
        Self::Target(error)
    }
}

pub struct Planned {
    pub target: Resolved,
    pub mutation: Mutation,
}

pub(crate) fn organize_error(error: spaceterm_core::organize::OrganizeError) -> Code {
    match error {
        spaceterm_core::organize::OrganizeError::Missing => Code::NotFound,
    }
}

pub(crate) fn root_source(snapshot: &Snapshot, target: &mut Resolved, pane: Id) {
    if target.pane != Some(pane) {
        target.pane = Some(pane);
        target.sources.pane = Some(Source::Root);
    }
    if target.tab.is_none()
        && let Some(tab) = snapshot
            .inventory
            .workspaces
            .iter()
            .flat_map(|w| &w.tabs)
            .find(|t| t.panes.iter().any(|p| p.id == pane))
    {
        target.tab = Some(tab.id);
        target.sources.tab = Some(Source::Root);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scope::{
        ScopeArgs, Selector,
        fixtures::{fixture, id},
    };
    use spaceterm_core::hierarchy::Axis;

    fn args(workspace: Option<&str>, tab: Option<&str>) -> ScopeArgs {
        ScopeArgs {
            workspace: workspace.map(|s| Selector::parse(s).unwrap()),
            tab: tab.map(|s| Selector::parse(s).unwrap()),
            pane: None,
        }
    }

    #[test]
    fn tab_creation_in_the_current_workspace_opens_from_the_current_pane() {
        let snapshot = fixture();
        let current = Current {
            core: id(9),
            pane: id(22),
        };
        let plan = tab::create(
            &snapshot,
            &args(Some("api"), None),
            None,
            Some(&current),
            CreateControl::Creator,
        )
        .unwrap();
        assert_eq!(
            plan.mutation,
            Mutation::CreateTab {
                workspace: id(1),
                source: Some(id(22)),
                position: None,
                control: CreateControl::Creator,
            }
        );
        let split = pane::split(
            &snapshot,
            &args(None, Some("id:0b0b0b")),
            None,
            Axis::Down,
            CreateControl::Unclaimed,
        )
        .unwrap();
        assert!(
            matches!(split.mutation, Mutation::SplitPane { source, axis: Axis::Down, .. } if source == id(21))
        );
        assert_eq!(split.target.sources.pane, Some(Source::Root));
    }

    #[test]
    fn tab_creation_beside_an_anchor_opens_in_its_workspace_or_names_the_failure() {
        use spaceterm_core::hierarchy::TabPosition;
        use tab::Anchor;

        let snapshot = fixture();
        let selector = |text: &str| Selector::parse(text).unwrap();
        let create = |args: &ScopeArgs, anchor: Anchor| {
            tab::create(
                &snapshot,
                args,
                Some(&anchor),
                None,
                CreateControl::Unclaimed,
            )
        };

        let plan = create(&args(None, None), Anchor::After(selector("id:0b0b0b"))).unwrap();
        assert_eq!(
            plan.mutation,
            Mutation::CreateTab {
                workspace: id(1),
                source: Some(id(21)),
                position: Some(TabPosition::After(id(11))),
                control: CreateControl::Unclaimed,
            },
            "the anchor's Workspace is where the Tab opens"
        );
        let plan = create(&args(None, None), Anchor::Before(selector("id:0d0d0d"))).unwrap();
        assert!(matches!(
            plan.mutation,
            Mutation::CreateTab { workspace, position: Some(TabPosition::Before(tab)), .. }
                if workspace == id(2) && tab == id(13)
        ));

        let failure = |args: &ScopeArgs, anchor| match create(args, anchor) {
            Err(WorkError::Target(error)) => error,
            other => panic!(
                "expected a target failure, got {:?}",
                other.map(|p| p.mutation)
            ),
        };
        assert!(matches!(
            failure(&args(None, None), Anchor::After(selector("id:ffffff"))),
            TargetError::NotFound { .. }
        ));
        assert!(matches!(
            failure(&args(None, None), Anchor::After(selector("cargo test"))),
            TargetError::Ambiguous { .. }
        ));
        assert!(matches!(
            failure(
                &args(Some("tools"), None),
                Anchor::After(selector("id:0b0b0b"))
            ),
            TargetError::Mismatch { .. }
        ));
        let elsewhere = ScopeArgs {
            pane: Some(selector("id:161616")),
            ..args(None, None)
        };
        assert!(matches!(
            failure(&elsewhere, Anchor::Before(selector("id:0d0d0d"))),
            TargetError::Mismatch { .. }
        ));

        // An explicit Pane narrows an anchor that names Tabs in several Workspaces.
        let mut repeated = fixture();
        let mut logs = repeated.inventory.workspaces[0].tabs[1].clone();
        logs.id = id(14);
        logs.root_pane = id(24);
        logs.panes[0].id = id(24);
        repeated.inventory.workspaces[1].tabs.push(logs);
        let plan = tab::create(
            &repeated,
            &ScopeArgs {
                pane: Some(selector("id:171717")),
                ..args(None, None)
            },
            Some(&Anchor::After(selector("id:0c0c0c"))),
            None,
            CreateControl::Unclaimed,
        );
        assert!(
            matches!(plan, Err(WorkError::Target(TargetError::Mismatch { .. }))),
            "an anchor outside the Pane's Workspace"
        );
        let plan = tab::create(
            &repeated,
            &ScopeArgs {
                pane: Some(selector("id:171717")),
                ..args(None, None)
            },
            Some(&Anchor::After(selector("cargo test"))),
            None,
            CreateControl::Unclaimed,
        )
        .unwrap();
        assert!(matches!(
            plan.mutation,
            Mutation::CreateTab { workspace, source: Some(source), position: Some(TabPosition::After(tab)), .. }
                if workspace == id(2) && source == id(23) && tab == id(14)
        ));

        // A Pane title in both Workspaces resolves inside the Workspace a unique anchor picks.
        let mut titled = fixture();
        for (workspace, tab) in [(0, 1), (1, 0)] {
            titled.inventory.workspaces[workspace].tabs[tab].panes[0]
                .presentation
                .as_mut()
                .unwrap()
                .title = "Logs".into();
        }
        let plan = tab::create(
            &titled,
            &ScopeArgs {
                pane: Some(selector("Logs")),
                ..args(None, None)
            },
            Some(&Anchor::After(selector("id:0b0b0b"))),
            None,
            CreateControl::Unclaimed,
        )
        .unwrap();
        assert_eq!(
            plan.mutation,
            Mutation::CreateTab {
                workspace: id(1),
                source: Some(id(22)),
                position: Some(TabPosition::After(id(11))),
                control: CreateControl::Unclaimed,
            }
        );
        let titled_failure = |anchor: &str| {
            tab::create(
                &titled,
                &ScopeArgs {
                    pane: Some(selector("Logs")),
                    ..args(None, None)
                },
                Some(&Anchor::After(selector(anchor))),
                None,
                CreateControl::Unclaimed,
            )
            .map(|plan| plan.mutation)
        };
        assert!(
            matches!(
                titled_failure("id:ffffff"),
                Err(WorkError::Target(TargetError::NotFound {
                    level: crate::contract::Level::Tab
                }))
            ),
            "a missing anchor is reported, not the Pane's ambiguity"
        );
        assert!(
            matches!(
                titled_failure("Logs"),
                Err(WorkError::Target(TargetError::Ambiguous {
                    level: crate::contract::Level::Pane,
                    ..
                }))
            ),
            "an ambiguous anchor leaves the Pane's ambiguity"
        );

        // Two Workspaces named `api`: the anchor picks one, and the Tab opens there.
        let mut named_twice = fixture();
        named_twice.inventory.workspaces[1].name = "api".into();
        let plan = tab::create(
            &named_twice,
            &args(Some("api"), None),
            Some(&Anchor::After(selector("id:0d0d0d"))),
            None,
            CreateControl::Unclaimed,
        )
        .unwrap();
        assert!(matches!(
            plan.mutation,
            Mutation::CreateTab { workspace, position: Some(TabPosition::After(tab)), .. }
                if workspace == id(2) && tab == id(13)
        ));
    }

    #[test]
    fn creation_control_uses_agents_then_valid_current_context_then_unclaimed() {
        let snapshot = fixture();
        let current = Current {
            core: id(9),
            pane: id(22),
        };
        assert_eq!(
            create_control(true, Some(&current), &snapshot),
            CreateControl::Creator
        );
        assert_eq!(
            create_control(false, Some(&current), &snapshot),
            CreateControl::OriginController { pane: id(22) }
        );
        assert_eq!(
            create_control(false, None, &snapshot),
            CreateControl::Unclaimed
        );
        assert_eq!(
            create_control(
                false,
                Some(&Current {
                    core: id(8),
                    pane: id(22)
                }),
                &snapshot
            ),
            CreateControl::Unclaimed
        );
    }
}
