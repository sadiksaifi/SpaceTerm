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
        let group = match group {
            Some(group) if group.id == [0; 32] || !valid_name(&group.name) => {
                return Err(Outcome::Invalid);
            }
            Some(group) => Some(Group {
                name: group.name.trim().to_owned(),
                ..group.clone()
            }),
            None => None,
        };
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
        target.group = None;
        let Some(mut group) = group else {
            return Ok(workspace);
        };
        if let Some(newer) = self
            .inventory
            .workspaces
            .iter()
            .filter_map(|w| w.group.as_ref())
            .filter(|member| member.id == group.id && member.named_after(&group))
            .max_by(|a, b| (a.named_at, &a.name).cmp(&(b.named_at, &b.name)))
        {
            group = newer.clone();
        }
        for w in &mut self.inventory.workspaces {
            if w.id == workspace || w.group.as_ref().is_some_and(|g| g.id == group.id) {
                w.group = Some(group.clone());
            }
        }
        Ok(workspace)
    }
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
