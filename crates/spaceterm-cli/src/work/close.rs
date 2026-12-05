//! Exact close consent and confirmation-free closes under the inventory's Active Client fence.
use crate::{
    contract::{CloseEffects, Code, EndedSession},
    scope::Snapshot,
};
use spaceterm_core::{
    hierarchy::{CloseConfirmation, CloseTarget, Id, Mutation},
    labels,
    pane::metadata::{CommandState, Freshness, PromptZone},
};

pub enum Review {
    Direct {
        mutation: Mutation,
        effects: CloseEffects,
    },
    Confirm {
        confirmation: CloseConfirmation,
        effects: CloseEffects,
    },
}

pub fn review(snapshot: &Snapshot, target: CloseTarget, actor: Id) -> Result<Review, Code> {
    let mut confirmation = snapshot
        .inventory
        .close_confirmation(target)
        .ok_or(Code::Changed)?;
    let mut idle = snapshot.inventory.close_would_end_work(target) != Some(true);
    let mut sessions = Vec::new();
    for reviewed in &confirmation.panes {
        let pane = snapshot
            .inventory
            .workspaces
            .iter()
            .flat_map(|w| &w.tabs)
            .flat_map(|t| &t.panes)
            .find(|p| p.id == reviewed.id)
            .ok_or(Code::Changed)?;
        if reviewed.session.is_some() {
            idle &= pane.presentation.as_deref().is_some_and(|p| {
                p.freshness == Freshness::Live
                    && (matches!(
                        p.command.as_ref().map(|c| c.state),
                        Some(CommandState::Finished { .. })
                    ) || matches!(p.prompt_zone, PromptZone::Prompt | PromptZone::CommandInput))
            });
        }
        let label = labels::pane(pane);
        if let Some(session) = reviewed.session {
            sessions.push(EndedSession {
                pane: super::hex(&pane.id),
                session: super::hex(&session),
                label: label.line,
            });
        }
    }
    let own_controls = snapshot.inventory.close.as_ref().and_then(|live| {
        confirmation
            .panes
            .iter()
            .map(|p| {
                live.controls
                    .iter()
                    .find(|c| c.pane == p.id && c.session == p.session && c.owner == actor)
                    .cloned()
            })
            .collect::<Option<Vec<_>>>()
    });
    let ends_sessions = sessions.len().try_into().unwrap_or(u32::MAX);
    let effects = CloseEffects {
        ends_sessions,
        sessions,
        removes_tab: confirmation.removes_tab,
        removes_workspace: confirmation.removes_workspace,
    };
    if matches!(target, CloseTarget::Pane { .. } | CloseTarget::Tab { .. })
        && !confirmation.removes_workspace
        && idle
        && own_controls.is_some()
    {
        confirmation.own_controls = own_controls;
        return Ok(Review::Direct {
            mutation: Mutation::Close {
                target,
                confirmation,
            },
            effects,
        });
    }
    Ok(Review::Confirm {
        confirmation,
        effects,
    })
}

/// Revalidate the reviewed exact membership before journal dispatch. The server fences it again.
pub fn confirmed(
    snapshot: &Snapshot,
    target: CloseTarget,
    confirmation: CloseConfirmation,
) -> Result<Mutation, Code> {
    if confirmation.own_controls.is_some()
        || snapshot
            .inventory
            .close_confirmation(target)
            .is_none_or(|current| !current.same_targets(&confirmation))
    {
        return Err(Code::Changed);
    }
    Ok(Mutation::Close {
        target,
        confirmation,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scope::fixtures::{fixture, id};
    use spaceterm_core::hierarchy::{CloseInventory, ConfirmedControl, ConfirmedPane};

    fn live(snapshot: &mut Snapshot) {
        let panes: Vec<_> = snapshot
            .inventory
            .workspaces
            .iter()
            .flat_map(|w| &w.tabs)
            .flat_map(|t| &t.panes)
            .map(|p| p.id)
            .collect();
        snapshot.inventory.close = Some(CloseInventory {
            boot: id(9),
            sessions: panes
                .iter()
                .map(|p| ConfirmedPane {
                    id: *p,
                    session: Some(*p),
                })
                .collect(),
            controls: panes
                .iter()
                .map(|p| ConfirmedControl {
                    pane: *p,
                    session: Some(*p),
                    owner: id(5),
                    epoch: 1,
                })
                .collect(),
        });
    }

    #[test]
    fn idle_own_closes_bind_exact_control_grants() {
        let mut snapshot = fixture();
        live(&mut snapshot);
        let target = CloseTarget::Pane {
            workspace: id(1),
            tab: id(11),
            pane: id(21),
        };
        let Review::Direct {
            mutation: Mutation::Close { confirmation, .. },
            ..
        } = review(&snapshot, target, id(5)).unwrap()
        else {
            panic!("expected own close")
        };
        assert_eq!(confirmation.own_controls.unwrap()[0].epoch, 1);
        snapshot.inventory.close.as_mut().unwrap().controls[0].owner = id(6);
        assert!(matches!(
            review(&snapshot, target, id(5)).unwrap(),
            Review::Confirm { .. }
        ));
    }

    #[test]
    fn busy_stale_and_workspace_removing_closes_require_consent() {
        let mut snapshot = fixture();
        live(&mut snapshot);
        let target = CloseTarget::Tab {
            workspace: id(1),
            tab: id(11),
        };
        snapshot.inventory.workspaces[0].tabs[0].panes[0]
            .presentation
            .as_mut()
            .unwrap()
            .prompt_zone = PromptZone::CommandOutput;
        assert!(matches!(
            review(&snapshot, target, id(5)).unwrap(),
            Review::Confirm { .. }
        ));
        snapshot.inventory.workspaces[0].tabs[0].panes[0]
            .presentation
            .as_mut()
            .unwrap()
            .prompt_zone = PromptZone::Prompt;
        snapshot.inventory.workspaces[0].tabs[0].panes[0]
            .presentation
            .as_mut()
            .unwrap()
            .freshness = Freshness::Stale;
        assert!(matches!(
            review(&snapshot, target, id(5)).unwrap(),
            Review::Confirm { .. }
        ));
        assert!(
            matches!(review(&snapshot, CloseTarget::Tab { workspace: id(2), tab: id(13) }, id(5)).unwrap(), Review::Confirm { effects, .. } if effects.removes_workspace)
        );
    }

    #[test]
    fn reviewed_membership_is_never_broadened_by_a_later_session() {
        let mut snapshot = fixture();
        live(&mut snapshot);
        let target = CloseTarget::KillWorkspace { workspace: id(1) };
        let Review::Confirm { confirmation, .. } = review(&snapshot, target, id(5)).unwrap() else {
            panic!("expected consent")
        };
        snapshot.inventory.close.as_mut().unwrap().sessions[0].session = Some(id(99));
        assert!(matches!(
            confirmed(&snapshot, target, confirmation),
            Err(Code::Changed)
        ));
    }

    #[test]
    fn reviewed_workspace_close_survives_tab_reorder() {
        let mut snapshot = fixture();
        live(&mut snapshot);
        let target = CloseTarget::KillWorkspace { workspace: id(1) };
        let Review::Confirm { confirmation, .. } = review(&snapshot, target, id(5)).unwrap() else {
            panic!("expected consent")
        };
        assert!(confirmation.panes.len() > 1);
        snapshot.inventory.workspaces[0].tabs.reverse();
        assert!(confirmed(&snapshot, target, confirmation).is_ok());
    }
}
