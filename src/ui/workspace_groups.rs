//! Workspace Groups as this client's sidebar arranges them, under
//! [ADR 0067](../../docs/adr/0067-give-each-worktree-its-own-workspace-and-group-workspaces.md).
//!
//! Each Workspace's own SpaceTerm Core says which Group it is in, so a Group is every presented
//! Workspace that carries one Group identity, on any Machine. The client keeps one flat Workspace
//! order. A Group stands at its first member's place in that order, and its members follow in
//! that order. Nothing here reaches a Core: the Workspace Manager supplies what each Core
//! published and sends the edits these rules choose.

use spaceterm_core::hierarchy::{Group, Id};

/// One presented Workspace in this client's order, with the Group its Core says it is in.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Placed<K> {
    pub(crate) workspace: K,
    pub(crate) group: Option<Group>,
}

/// One top-level item of the sidebar.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Entry<K> {
    Workspace(K),
    Group(GroupEntry<K>),
}

/// A Group as the sidebar presents it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct GroupEntry<K> {
    pub(crate) id: Id,
    /// The newest name any presented member carries.
    pub(crate) name: Group,
    /// The presented members, in this client's order.
    pub(crate) members: Vec<K>,
}

/// A top-level item, by identity.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) enum EntryKey<K> {
    Workspace(K),
    Group(Id),
}

impl<K: Copy> Entry<K> {
    pub(crate) fn key(&self) -> EntryKey<K> {
        match self {
            Self::Workspace(workspace) => EntryKey::Workspace(*workspace),
            Self::Group(group) => EntryKey::Group(group.id),
        }
    }

    /// The Workspaces this item presents, top to bottom.
    pub(crate) fn workspaces(&self) -> &[K] {
        match self {
            Self::Workspace(workspace) => std::slice::from_ref(workspace),
            Self::Group(group) => &group.members,
        }
    }
}

/// The sidebar's items for `order`. A Group takes the place of its first member and lists every
/// member in order; a Workspace in no Group stands alone.
pub(crate) fn arrange<K: Copy + PartialEq>(order: &[Placed<K>]) -> Vec<Entry<K>> {
    let mut entries: Vec<Entry<K>> = Vec::new();
    for placed in order {
        let Some(group) = &placed.group else {
            entries.push(Entry::Workspace(placed.workspace));
            continue;
        };
        let existing = entries.iter_mut().find_map(|entry| match entry {
            Entry::Group(entry) if entry.id == group.id => Some(entry),
            _ => None,
        });
        match existing {
            Some(entry) => {
                entry.members.push(placed.workspace);
                if group.named_after(&entry.name) {
                    entry.name = group.clone();
                }
            }
            None => entries.push(Entry::Group(GroupEntry {
                id: group.id,
                name: group.clone(),
                members: vec![placed.workspace],
            })),
        }
    }
    entries
}

/// Every Workspace row top to bottom, members of collapsed Groups included. Position shortcuts
/// and the Workspace Switcher number Workspaces in this order.
pub(crate) fn rows<K: Copy>(entries: &[Entry<K>]) -> Vec<K> {
    entries
        .iter()
        .flat_map(|entry| entry.workspaces().iter().copied())
        .collect()
}

/// The Group whose members include `workspace`.
pub(crate) fn group_of<K: Copy + PartialEq>(
    entries: &[Entry<K>],
    workspace: K,
) -> Option<&GroupEntry<K>> {
    entries.iter().find_map(|entry| match entry {
        Entry::Group(group) if group.members.contains(&workspace) => Some(group),
        _ => None,
    })
}

/// The member after or before `active` in its Group, wrapping at either end. A Workspace in no
/// Group, or alone in one, has no neighbor.
pub(crate) fn step_in_group<K: Copy + PartialEq>(
    entries: &[Entry<K>],
    active: K,
    forward: bool,
) -> Option<K> {
    let members = &group_of(entries, active)?.members;
    let count = members.len();
    if count < 2 {
        return None;
    }
    let index = members.iter().position(|member| *member == active)?;
    let next = if forward {
        (index + 1) % count
    } else {
        (index + count - 1) % count
    };
    Some(members[next])
}

/// This client's order after moving the item `moved` to `position` among the items. Every
/// Group's members end up together, in their order.
pub(crate) fn move_entry<K: Copy + PartialEq>(
    entries: &[Entry<K>],
    moved: EntryKey<K>,
    position: usize,
) -> Option<Vec<K>> {
    let from = entries.iter().position(|entry| entry.key() == moved)?;
    let mut entries = entries.to_vec();
    let entry = entries.remove(from);
    entries.insert(position.min(entries.len()), entry);
    Some(rows(&entries))
}

/// This client's order after moving `member` to `position` among its Group's members. Every
/// Group's members end up together.
pub(crate) fn move_member<K: Copy + PartialEq>(
    entries: &[Entry<K>],
    member: K,
    position: usize,
) -> Option<Vec<K>> {
    let mut entries = entries.to_vec();
    let members = entries.iter_mut().find_map(|entry| match entry {
        Entry::Group(group) if group.members.contains(&member) => Some(&mut group.members),
        _ => None,
    })?;
    let from = members.iter().position(|candidate| *candidate == member)?;
    members.remove(from);
    members.insert(position.min(members.len()), member);
    Some(rows(&entries))
}

/// The newest of the names `holders` carry for one Group, and each holder that carries an older
/// one. A holder is a Machine with whether its Core takes edits now. While any holder can't, no
/// holder is stale: the newest name may be one that holder carries but this client hasn't read,
/// so a repair waits until every holder takes edits.
pub(crate) fn stale_names<'a, M: Copy + PartialEq>(
    holders: impl IntoIterator<Item = (M, bool, &'a Group)>,
) -> Option<(Group, Vec<M>)> {
    let holders: Vec<_> = holders.into_iter().collect();
    let every_holder_takes_edits = holders.iter().all(|(_, reachable, _)| *reachable);
    let newest = holders
        .iter()
        .map(|(_, _, group)| *group)
        .reduce(|newest, group| {
            if group.named_after(newest) {
                group
            } else {
                newest
            }
        })?
        .clone();
    let mut stale = Vec::new();
    for (machine, _, group) in holders.iter().filter(|_| every_holder_takes_edits) {
        if (group.name != newest.name || group.named_at != newest.named_at)
            && !stale.contains(machine)
        {
            stale.push(*machine);
        }
    }
    Some((newest, stale))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn group(id: u8, name: &str, named_at: u64) -> Group {
        Group {
            id: [id; 32],
            name: name.to_owned(),
            named_at,
        }
    }

    fn placed(workspace: u32, group: Option<Group>) -> Placed<u32> {
        Placed { workspace, group }
    }

    fn members(entries: &[Entry<u32>]) -> Vec<Vec<u32>> {
        entries
            .iter()
            .map(|entry| entry.workspaces().to_vec())
            .collect()
    }

    #[test]
    fn a_group_should_stand_at_its_first_member_and_list_its_members_in_order() {
        let repository = group(1, "repo", 1);
        let order = [
            placed(1, None),
            placed(2, Some(repository.clone())),
            placed(3, None),
            placed(4, Some(repository.clone())),
        ];

        let entries = arrange(&order);

        assert_eq!(members(&entries), vec![vec![1], vec![2, 4], vec![3]]);
        assert_eq!(entries[1].key(), EntryKey::Group([1; 32]));
        assert_eq!(rows(&entries), vec![1, 2, 4, 3]);
    }

    #[test]
    fn members_on_several_machines_should_form_one_group_with_the_newest_name() {
        // Two Machines carry one Group. The Workspaces of a Machine this client doesn't reach
        // aren't presented, so they are simply absent.
        let order = [
            placed(1, Some(group(1, "old", 1))),
            placed(2, Some(group(1, "new", 5))),
        ];

        let entries = arrange(&order);

        let Entry::Group(entry) = &entries[0] else {
            panic!("one Group");
        };
        assert_eq!(entries.len(), 1);
        assert_eq!(entry.members, vec![1, 2]);
        assert_eq!(entry.name.name, "new");
        let partial = arrange(&order[..1]);
        assert_eq!(members(&partial), vec![vec![1]]);
        assert!(matches!(&partial[0], Entry::Group(entry) if entry.name.name == "old"));
    }

    #[test]
    fn moving_a_group_should_keep_its_members_together() {
        let repository = group(1, "repo", 1);
        let entries = arrange(&[
            placed(1, Some(repository.clone())),
            placed(2, None),
            placed(3, Some(repository.clone())),
            placed(4, None),
        ]);

        let moved = move_entry(&entries, EntryKey::Group([1; 32]), 2).expect("moved");

        assert_eq!(moved, vec![2, 4, 1, 3]);
        let alone = move_entry(&entries, EntryKey::Workspace(4), 0).expect("moved");
        assert_eq!(alone, vec![4, 1, 3, 2]);
    }

    #[test]
    fn reordering_inside_a_group_should_move_one_member_among_the_members() {
        let repository = group(1, "repo", 1);
        let entries = arrange(&[
            placed(1, Some(repository.clone())),
            placed(2, None),
            placed(3, Some(repository.clone())),
            placed(5, Some(repository.clone())),
        ]);

        assert_eq!(move_member(&entries, 5, 0), Some(vec![5, 1, 3, 2]));
        assert_eq!(move_member(&entries, 2, 0), None);
    }

    #[test]
    fn stepping_in_a_group_should_follow_sidebar_order_and_wrap() {
        let repository = group(1, "repo", 1);
        let entries = arrange(&[
            placed(1, Some(repository.clone())),
            placed(2, None),
            placed(3, Some(repository.clone())),
            placed(4, Some(group(2, "alone", 1))),
        ]);

        assert_eq!(step_in_group(&entries, 1, true), Some(3));
        assert_eq!(step_in_group(&entries, 3, true), Some(1));
        assert_eq!(step_in_group(&entries, 1, false), Some(3));
        assert_eq!(step_in_group(&entries, 2, true), None);
        assert_eq!(step_in_group(&entries, 4, true), None);
    }

    #[test]
    fn name_repair_should_choose_the_newest_and_target_each_stale_machine_once() {
        let newest = group(1, "new", 5);
        let older = group(1, "old", 3);
        let tie_loser = group(1, "abc", 5);
        let holders = [
            ('a', true, &older),
            ('b', true, &newest),
            ('d', true, &tie_loser),
            ('a', true, &older),
        ];

        let (name, stale) = stale_names(holders).expect("a Group has holders");

        assert_eq!(name, newest);
        assert_eq!(stale, vec!['a', 'd']);
        assert_eq!(stale_names::<char>([]), None);
    }

    /// A holder that takes no edits now may carry a newer name than this client read, so no
    /// holder is repaired until every holder takes edits.
    #[test]
    fn name_repair_should_wait_while_any_holder_takes_no_edits() {
        let newest = group(1, "new", 5);
        let older = group(1, "old", 3);
        let holders = [('a', true, &older), ('b', false, &newest)];

        let (_, stale) = stale_names(holders).expect("a Group has holders");

        assert!(stale.is_empty(), "'a' waits for 'b'");
    }
}
