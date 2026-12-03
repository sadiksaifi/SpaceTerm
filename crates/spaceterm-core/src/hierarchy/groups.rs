//! The Workspace Group each Workspace carries, under
//! [ADR 0067](../../../../docs/adr/0067-give-each-worktree-its-own-workspace-and-group-workspaces.md).
//!
//! Every Workspace of this Core that carries one Group identity carries the same name: the newest
//! one any edit gave it, as [`Group::named_after`] orders names.

use super::{Group, Id, Outcome, State, valid_name};

impl State {
    /// Puts `workspace` in `group`, or in no Group, when `version` is its current `group_version`.
    /// Joining a Group this Core's other Workspaces carry gives every member the newer name.
    pub(super) fn set_workspace_group(
        &mut self,
        workspace: Id,
        version: u64,
        group: Option<&Group>,
    ) -> Result<Id, Outcome> {
        let group = group.map(usable).transpose()?;
        let target = self
            .inventory
            .workspaces
            .iter_mut()
            .find(|w| w.id == workspace)
            .ok_or(Outcome::Missing)?;
        if target.group_version != version {
            return Err(Outcome::Conflict);
        }
        target.group_version += 1;
        match group {
            Some(group) => self.join(workspace, group),
            None => target.group = None,
        }
        Ok(workspace)
    }

    /// Puts `workspace` in `group` under the newest name this Core holds for it, `workspace`'s
    /// own included, and gives every member that name.
    pub(super) fn join(&mut self, workspace: Id, group: Group) {
        let id = group.id;
        let group = self
            .inventory
            .workspaces
            .iter()
            .filter_map(|w| w.group.as_ref())
            .filter(|member| member.id == id)
            .fold(group, |newest, member| {
                if member.named_after(&newest) {
                    member.clone()
                } else {
                    newest
                }
            });
        for w in &mut self.inventory.workspaces {
            if w.id == workspace || w.group.as_ref().is_some_and(|g| g.id == group.id) {
                w.group = Some(group.clone());
            }
        }
    }

    /// Gives `name` to every Workspace that carries `group`, unless its name there was set later.
    pub(super) fn rename_group(
        &mut self,
        group: Id,
        name: &str,
        named_at: u64,
    ) -> Result<Id, Outcome> {
        if !valid_name(name) {
            return Err(Outcome::Invalid);
        }
        let renamed = Group {
            id: group,
            name: name.trim().to_owned(),
            named_at,
        };
        let mut members = self
            .inventory
            .workspaces
            .iter_mut()
            .filter_map(|w| w.group.as_mut())
            .filter(|member| member.id == group)
            .peekable();
        if members.peek().is_none() {
            return Err(Outcome::Missing);
        }
        for member in members.filter(|member| renamed.named_after(member)) {
            member.clone_from(&renamed);
        }
        Ok(group)
    }

    /// Takes every Workspace that carries `group` out of it, which ends the Group on this Core.
    pub(super) fn ungroup(&mut self, group: Id) -> Result<Id, Outcome> {
        let mut found = false;
        for w in &mut self.inventory.workspaces {
            if w.group.as_ref().is_some_and(|g| g.id == group) {
                w.group = None;
                w.group_version += 1;
                found = true;
            }
        }
        if found {
            Ok(group)
        } else {
            Err(Outcome::Missing)
        }
    }
}

/// `group` with its name trimmed, or `Invalid` when it has no identity or no usable name.
pub(super) fn usable(group: &Group) -> Result<Group, Outcome> {
    if group.id == [0; 32] || !valid_name(&group.name) {
        return Err(Outcome::Invalid);
    }
    Ok(Group {
        name: group.name.trim().to_owned(),
        ..group.clone()
    })
}

#[cfg(test)]
mod tests {
    use super::super::{CreateControl, Mutation};
    use super::*;

    const GROUP: Id = [7; 32];

    fn group(name: &str, named_at: u64) -> Group {
        Group {
            id: GROUP,
            name: name.into(),
            named_at,
        }
    }

    /// A Core with `count` Workspaces in no Group.
    fn workspaces(count: usize) -> (State, Vec<Id>) {
        let mut state = State::empty();
        let ids = (0..count)
            .map(|index| {
                let create = Mutation::CreateWorkspace {
                    name: format!("w{index}"),
                    directory: None,
                    group: None,
                    control: CreateControl::Creator,
                };
                let sequence = state.next_sequence([1; 32]);
                match state.apply([1; 32], sequence, create, "/tmp".as_ref(), |_| true) {
                    Ok(Outcome::Accepted { target }) => target,
                    other => panic!("create a Workspace: {other:?}"),
                }
            })
            .collect();
        (state, ids)
    }

    fn apply(state: &mut State, device: Id, mutation: Mutation) -> Outcome {
        let sequence = state.next_sequence(device);
        state
            .apply(device, sequence, mutation, "/tmp".as_ref(), |_| true)
            .unwrap()
    }

    fn set(workspace: Id, version: u64, group: Option<Group>) -> Mutation {
        Mutation::SetWorkspaceGroup {
            workspace,
            version,
            group,
        }
    }

    fn groups(state: &State) -> Vec<Option<Group>> {
        state
            .inventory
            .workspaces
            .iter()
            .map(|w| w.group.clone())
            .collect()
    }

    #[test]
    fn a_stale_group_edit_conflicts_and_keeps_the_accepted_group() {
        let (mut state, ids) = workspaces(1);
        let first = set(ids[0], 0, Some(group("api", 10)));
        assert_eq!(
            apply(&mut state, [1; 32], first),
            Outcome::Accepted { target: ids[0] }
        );

        let stale = set(ids[0], 0, None);
        assert_eq!(apply(&mut state, [2; 32], stale.clone()), Outcome::Conflict);
        assert_eq!(state.outcome([2; 32], 1).unwrap().mutation, stale);
        assert_eq!(groups(&state), [Some(group("api", 10))]);

        assert_eq!(
            apply(&mut state, [2; 32], set(ids[0], 1, None)),
            Outcome::Accepted { target: ids[0] }
        );
        assert_eq!(groups(&state), [None]);
        assert_eq!(state.inventory.workspaces[0].group_version, 2);
    }

    #[test]
    fn joining_a_group_gives_every_member_its_newest_name() {
        let (mut state, ids) = workspaces(3);
        apply(&mut state, [1; 32], set(ids[0], 0, Some(group("api", 10))));

        apply(&mut state, [1; 32], set(ids[1], 0, Some(group("old", 5))));
        assert_eq!(
            groups(&state),
            [Some(group("api", 10)), Some(group("api", 10)), None]
        );

        apply(&mut state, [1; 32], set(ids[2], 0, Some(group("new", 20))));
        assert_eq!(groups(&state), vec![Some(group("new", 20)); 3]);
    }

    /// The only member on this Core carries a name set after the one a reapplied membership
    /// edit carries for the same Group.
    #[test]
    fn rejoining_the_same_group_keeps_its_newer_name() {
        let (mut state, ids) = workspaces(1);
        apply(&mut state, [1; 32], set(ids[0], 0, Some(group("new", 20))));
        assert_eq!(
            apply(&mut state, [2; 32], set(ids[0], 1, Some(group("old", 10)))),
            Outcome::Accepted { target: ids[0] }
        );
        assert_eq!(groups(&state), [Some(group("new", 20))]);
        assert_eq!(state.inventory.workspaces[0].group_version, 2);
    }

    /// New Workspace in Group names the Group on the creation itself.
    #[test]
    fn a_created_workspace_carries_its_group_under_the_newest_name() {
        let (mut state, ids) = workspaces(1);
        apply(&mut state, [1; 32], set(ids[0], 0, Some(group("web", 20))));
        let create = |name: &str, group: Group| Mutation::CreateWorkspace {
            name: name.into(),
            directory: None,
            group: Some(group),
            control: CreateControl::Creator,
        };
        let Outcome::Accepted { target } =
            apply(&mut state, [1; 32], create("w1", group("api", 10)))
        else {
            panic!("create a Workspace in a Group");
        };
        assert_eq!(state.inventory.workspaces[1].id, target);
        assert_eq!(groups(&state), vec![Some(group("web", 20)); 2]);
        assert_eq!(state.inventory.workspaces[1].group_version, 0);

        let unnamed = Group {
            name: " ".into(),
            ..group("web", 30)
        };
        assert_eq!(
            apply(&mut state, [1; 32], create("w2", unnamed)),
            Outcome::Invalid
        );
        assert_eq!(state.inventory.workspaces.len(), 2);
    }

    fn rename(name: &str, named_at: u64) -> Mutation {
        Mutation::RenameGroup {
            group: GROUP,
            name: name.into(),
            named_at,
        }
    }

    #[test]
    fn the_newest_rename_wins_whatever_order_renames_arrive_in() {
        let (mut state, ids) = workspaces(2);
        apply(&mut state, [1; 32], set(ids[0], 0, Some(group("api", 10))));
        apply(&mut state, [1; 32], set(ids[1], 0, Some(group("api", 10))));
        let versions = |state: &State| -> Vec<u64> {
            state
                .inventory
                .workspaces
                .iter()
                .map(|w| w.group_version)
                .collect()
        };

        assert_eq!(
            apply(&mut state, [1; 32], rename("web", 30)),
            Outcome::Accepted { target: GROUP }
        );
        assert_eq!(
            apply(&mut state, [2; 32], rename("old", 20)),
            Outcome::Accepted { target: GROUP }
        );
        assert_eq!(groups(&state), vec![Some(group("web", 30)); 2]);
        assert_eq!(versions(&state), [1, 1], "a rename moves no Workspace");
    }

    #[test]
    fn renames_set_at_the_same_time_keep_the_larger_name_on_every_core() {
        for order in [["alpha", "beta"], ["beta", "alpha"]] {
            let (mut state, ids) = workspaces(1);
            apply(&mut state, [1; 32], set(ids[0], 0, Some(group("api", 10))));
            for name in order {
                apply(&mut state, [1; 32], rename(name, 30));
            }
            assert_eq!(groups(&state), [Some(group("beta", 30))]);
        }
    }

    #[test]
    fn renaming_a_group_no_workspace_carries_is_missing() {
        let (mut state, ids) = workspaces(1);
        assert_eq!(
            apply(&mut state, [1; 32], rename("web", 1)),
            Outcome::Missing
        );
        apply(&mut state, [1; 32], set(ids[0], 0, Some(group("api", 10))));
        assert_eq!(
            apply(&mut state, [1; 32], rename(" ", 20)),
            Outcome::Invalid
        );
        assert_eq!(groups(&state), [Some(group("api", 10))]);
    }

    #[test]
    fn ungrouping_takes_every_member_out_and_leaves_other_groups() {
        let (mut state, ids) = workspaces(3);
        let other = Group {
            id: [8; 32],
            ..group("web", 10)
        };
        apply(&mut state, [1; 32], set(ids[0], 0, Some(group("api", 10))));
        apply(&mut state, [1; 32], set(ids[1], 0, Some(group("api", 10))));
        apply(&mut state, [1; 32], set(ids[2], 0, Some(other.clone())));

        assert_eq!(
            apply(&mut state, [1; 32], Mutation::Ungroup { group: GROUP }),
            Outcome::Accepted { target: GROUP }
        );
        assert_eq!(groups(&state), [None, None, Some(other)]);
        assert_eq!(
            apply(&mut state, [2; 32], set(ids[0], 1, None)),
            Outcome::Conflict,
            "ungrouping moved the Workspace"
        );
        assert_eq!(
            apply(&mut state, [1; 32], Mutation::Ungroup { group: GROUP }),
            Outcome::Missing
        );
    }

    #[test]
    fn a_group_edit_refuses_a_missing_workspace_and_an_unusable_group() {
        let (mut state, ids) = workspaces(1);
        assert_eq!(
            apply(&mut state, [1; 32], set([9; 32], 0, None)),
            Outcome::Missing
        );
        for unusable in [
            group(" ", 1),
            group("a\nb", 1),
            Group {
                id: [0; 32],
                ..group("api", 1)
            },
        ] {
            assert_eq!(
                apply(&mut state, [1; 32], set(ids[0], 0, Some(unusable))),
                Outcome::Invalid
            );
        }
        assert_eq!(groups(&state), [None]);
    }
}
