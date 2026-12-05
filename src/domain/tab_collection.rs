use crate::close_confirmation::{CloseContinuation, CloseTabOutcome, HierarchyClose};
use std::collections::BTreeMap;
use thiserror::Error;

use super::TabId;

#[derive(Clone, Copy, Debug, Error, Eq, PartialEq)]
pub(crate) enum TabError {
    #[error("Tab {0} does not belong to this collection")]
    TabNotFound(TabId),
    #[error("Tab ID space is exhausted")]
    IdSpaceExhausted,
    #[error("Tab position {position} is outside a collection of {len} Tabs")]
    PositionOutOfRange { position: usize, len: usize },
}

struct TabEntry<T> {
    id: TabId,
    payload: T,
}

/// A presentation removed after consent while the server still owns its outcome.
pub(crate) struct ParkedTab<T> {
    entry: TabEntry<T>,
    was_root: bool,
    /// The Tab parking selected in its place, when this Tab was the Active Tab, with the count
    /// of explicit selections at that moment.
    successor: Option<(TabId, u64)>,
    /// The Tab this Tab was opened from, which a refusal that gives the selection back keeps.
    opener: Option<Opener>,
}

impl<T> ParkedTab<T> {
    pub(crate) fn payload(&self) -> &T {
        &self.entry.payload
    }
}

/// A step through the Tab order, as Next Tab, Previous Tab, and Move Tab take it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TabStep {
    Previous,
    Next,
}

/// A Workspace's Tabs in one order. Closing the final Tab closes the Workspace.
pub(crate) struct TabCollection<T> {
    tabs: Vec<TabEntry<T>>,
    parked_positions: BTreeMap<TabId, usize>,
    active_tab_id: TabId,
    root_tab_id: TabId,
    /// Tabs from least to most recently activated.
    activation_order: Vec<TabId>,
    /// How many times a person explicitly selected a Tab, including the Tab already selected.
    /// A Tab parking selects is an automatic handoff until a person claims it.
    selections: u64,
    /// The Active Tab a person opened and the Tab they opened it from: the Tab that was active,
    /// or the Tab whose menu they used. Closing it before activating another Tab returns there.
    opener: Option<Opener>,
    /// Tabs one change removes together, which a close never returns to.
    departing: Vec<TabId>,
    next_tab_id: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Opener {
    opened: TabId,
    from: TabId,
}

impl<T> TabCollection<T> {
    pub(crate) fn new(create_initial_payload: impl FnOnce(TabId) -> T) -> Self {
        let initial_tab_id = TabId::from_raw(1);
        Self {
            tabs: vec![TabEntry {
                id: initial_tab_id,
                payload: create_initial_payload(initial_tab_id),
            }],
            parked_positions: BTreeMap::new(),
            active_tab_id: initial_tab_id,
            root_tab_id: initial_tab_id,
            activation_order: vec![initial_tab_id],
            selections: 0,
            opener: None,
            departing: Vec::new(),
            next_tab_id: 2,
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.tabs.len()
    }

    pub(crate) const fn active_tab_id(&self) -> TabId {
        self.active_tab_id
    }

    pub(crate) fn active_tab(&self) -> &T {
        let Some(tab) = self.tab(self.active_tab_id) else {
            unreachable!("the Active Tab ID must always reference an owned Tab")
        };
        tab
    }

    pub(crate) const fn root_tab_id(&self) -> TabId {
        self.root_tab_id
    }

    #[cfg(test)]
    pub(crate) fn root_tab(&self) -> &T {
        self.tab(self.root_tab_id)
            .expect("the Root Tab must belong to the Workspace")
    }

    pub(crate) fn tab(&self, tab_id: TabId) -> Option<&T> {
        self.tabs
            .iter()
            .find(|tab| tab.id == tab_id)
            .map(|tab| &tab.payload)
    }

    pub(crate) fn iter(&self) -> impl ExactSizeIterator<Item = (TabId, &T)> {
        self.tabs.iter().map(|tab| (tab.id, &tab.payload))
    }

    /// A Tab's position in Tab order.
    pub(crate) fn position_of(&self, tab_id: TabId) -> Option<usize> {
        self.index_of(tab_id).ok()
    }

    /// Creates and activates a Tab after the last Tab.
    pub(crate) fn create_tab(
        &mut self,
        create_payload: impl FnOnce(TabId) -> T,
    ) -> Result<TabId, TabError> {
        let (tab_id, next_tab_id) = self.next_tab_id()?;
        let payload = create_payload(tab_id);
        self.tabs.push(TabEntry {
            id: tab_id,
            payload,
        });
        self.next_tab_id = next_tab_id;
        self.set_active(tab_id);
        Ok(tab_id)
    }

    pub(crate) fn activate_tab(&mut self, tab_id: TabId) -> Result<(), TabError> {
        self.index_of(tab_id)?;
        if self.opener.is_some_and(|opener| opener.opened != tab_id) {
            self.opener = None;
        }
        self.set_active(tab_id);
        Ok(())
    }

    /// Records that a person opened the Active Tab `opened` from the Tab `from`, so closing
    /// `opened` before activating another Tab returns to `from` while it exists.
    pub(crate) fn record_opener(&mut self, opened: TabId, from: TabId) {
        self.opener = (opened == self.active_tab_id && opened != from && self.owns(from))
            .then_some(Opener { opened, from });
    }

    /// Names the Tabs one change removes together, until the next call. Closing an opened Tab
    /// never returns to one of them, while the return itself survives in case a refusal brings
    /// that Tab back.
    pub(crate) fn set_departing(&mut self, departing: &[TabId]) {
        self.departing = departing.to_vec();
    }

    fn owns(&self, tab_id: TabId) -> bool {
        self.index_of(tab_id).is_ok()
    }

    /// Records that a person explicitly selected the Active Tab, even when it was already the
    /// Active Tab. A refused close then leaves the selection where the person put it.
    pub(crate) const fn claim_active_tab(&mut self) {
        self.selections = self.selections.wrapping_add(1);
    }

    /// Moves a Tab to `position` and reports whether the order changed.
    ///
    /// The Active Tab and the Root Tab keep their identities; only presentation order changes.
    pub(crate) fn move_tab(&mut self, tab_id: TabId, position: usize) -> Result<bool, TabError> {
        let index = self.index_of(tab_id)?;
        if position >= self.tabs.len() {
            return Err(TabError::PositionOutOfRange {
                position,
                len: self.tabs.len(),
            });
        }
        let target = position;
        if index == target {
            return Ok(false);
        }

        let tab = self.tabs.remove(index);
        self.tabs.insert(target, tab);
        Ok(true)
    }

    /// Mirrors Core's order without changing selection.
    pub(crate) fn align_order(&mut self, tabs: &[TabId]) -> bool {
        let ranks: BTreeMap<_, _> = tabs
            .iter()
            .copied()
            .enumerate()
            .map(|(position, tab)| (tab, position))
            .collect();
        let rank = |tab: &TabEntry<T>| ranks.get(&tab.id).copied().unwrap_or(usize::MAX);
        if self.tabs.is_sorted_by_key(rank) {
            return false;
        }
        self.tabs.sort_by_key(rank);
        true
    }

    /// The Tab one step from the Active Tab, wrapping around the ends of the Tab order.
    pub(crate) fn neighbor_of_active_tab(&self, step: TabStep) -> TabId {
        let len = self.tabs.len();
        let index = self.active_index();
        let neighbor = match step {
            TabStep::Previous => (index + len - 1) % len,
            TabStep::Next => (index + 1) % len,
        };
        self.tabs[neighbor].id
    }

    /// Moves the Active Tab one step and reports whether the order changed.
    ///
    /// The Active Tab stays put at either end instead of wrapping around.
    pub(crate) fn move_active_tab(&mut self, step: TabStep) -> bool {
        self.step_index(self.active_index(), step)
    }

    /// Moves a Tab one step and reports whether the order changed.
    ///
    /// The Tab stays put at either end instead of wrapping around.
    pub(crate) fn step_tab(&mut self, tab_id: TabId, step: TabStep) -> Result<bool, TabError> {
        let index = self.index_of(tab_id)?;
        Ok(self.step_index(index, step))
    }

    fn step_index(&mut self, index: usize, step: TabStep) -> bool {
        let position = match step {
            TabStep::Previous => index.checked_sub(1),
            TabStep::Next => Some(index + 1).filter(|&position| position < self.tabs.len()),
        };
        let Some(position) = position else {
            return false;
        };
        self.tabs.swap(index, position);
        true
    }

    fn index_of(&self, tab_id: TabId) -> Result<usize, TabError> {
        self.tabs
            .iter()
            .position(|tab| tab.id == tab_id)
            .ok_or(TabError::TabNotFound(tab_id))
    }

    fn active_index(&self) -> usize {
        self.index_of(self.active_tab_id)
            .expect("the Active Tab ID must always reference an owned Tab")
    }

    fn set_active(&mut self, tab_id: TabId) {
        self.activation_order.retain(|&id| id != tab_id);
        self.activation_order.push(tab_id);
        self.active_tab_id = tab_id;
    }

    pub(crate) fn close_tab(&mut self, tab_id: TabId) -> Result<CloseTabOutcome<T>, TabError> {
        let position = self.retained_position(tab_id)?;
        let outcome = self.take_tab(tab_id)?;
        if matches!(outcome, CloseTabOutcome::TabClosed { .. }) {
            self.retire_parked_position(position);
        }
        Ok(outcome)
    }

    fn take_tab(&mut self, tab_id: TabId) -> Result<CloseTabOutcome<T>, TabError> {
        let index = self.index_of(tab_id)?;
        if HierarchyClose::Tab.resolve(self.tabs.len()) == CloseContinuation::Parent {
            return Ok(CloseTabOutcome::CloseWorkspace {
                final_tab_id: tab_id,
            });
        }

        let closed_tab = self.tabs.remove(index);
        self.activation_order.retain(|&id| id != tab_id);
        if self.root_tab_id == tab_id {
            self.root_tab_id = self.tabs[0].id;
        }
        let opener = self.opener.filter(|opener| {
            opener.opened == tab_id
                && self.owns(opener.from)
                && !self.departing.contains(&opener.from)
        });
        if self.opener.is_some_and(|opener| opener.opened == tab_id) {
            self.opener = None;
        }
        if self.active_tab_id == tab_id {
            let fallback = opener.map_or_else(
                || self.tabs[index.min(self.tabs.len() - 1)].id,
                |opener| opener.from,
            );
            self.set_active(fallback);
        }

        Ok(CloseTabOutcome::TabClosed {
            closed_tab_id: closed_tab.id,
            active_tab_id: self.active_tab_id,
            payload: closed_tab.payload,
        })
    }

    /// Remove a nonfinal Tab from presentation without destroying its payload.
    pub(crate) fn park_tab(&mut self, id: TabId) -> Result<Option<ParkedTab<T>>, TabError> {
        let position = self.retained_position(id)?;
        let was_root = self.root_tab_id == id;
        let was_active = self.active_tab_id == id;
        let opener = self.opener.filter(|opener| opener.opened == id);
        match self.take_tab(id)? {
            CloseTabOutcome::TabClosed { payload, .. } => {
                self.parked_positions.insert(id, position);
                Ok(Some(ParkedTab {
                    entry: TabEntry { id, payload },
                    was_root,
                    successor: was_active.then_some((self.active_tab_id, self.selections)),
                    opener,
                }))
            }
            CloseTabOutcome::CloseWorkspace { .. } => Ok(None),
        }
    }

    /// A refusal restores only this Tab. Later selection and rearrangement stay where they are.
    ///
    /// Returns whether the Tab should take the selection back: it was the Active Tab, and the
    /// Tab parking selected in its place still is, with no explicit selection since, so nobody
    /// chose a Tab, not even that one. The caller activates it.
    pub(crate) fn restore_parked_tab(&mut self, parked: ParkedTab<T>) -> bool {
        let reselect = parked.successor == Some((self.active_tab_id, self.selections));
        let retained = self
            .parked_positions
            .remove(&parked.entry.id)
            .expect("a parked Tab retains its position");
        let before = self
            .parked_positions
            .values()
            .filter(|position| **position < retained)
            .count();
        let position = retained.saturating_sub(before).min(self.tabs.len());
        if parked.was_root {
            self.root_tab_id = parked.entry.id;
        }
        if reselect && let Some(opener) = parked.opener.filter(|opener| self.owns(opener.from)) {
            self.opener = Some(opener);
        }
        self.activation_order.insert(0, parked.entry.id);
        self.tabs.insert(position, parked.entry);
        reselect
    }

    pub(crate) fn discard_parked_tab(&mut self, parked: ParkedTab<T>) -> T {
        if let Some(position) = self.parked_positions.remove(&parked.entry.id) {
            self.retire_parked_position(position);
        }
        parked.entry.payload
    }

    fn retained_position(&self, id: TabId) -> Result<usize, TabError> {
        let mut position = self.index_of(id)?;
        let mut parked: Vec<_> = self.parked_positions.values().copied().collect();
        parked.sort_unstable();
        for other in parked {
            if other <= position {
                position += 1;
            }
        }
        Ok(position)
    }

    fn retire_parked_position(&mut self, position: usize) {
        for retained in self.parked_positions.values_mut() {
            if *retained > position {
                *retained -= 1;
            }
        }
    }

    fn next_tab_id(&self) -> Result<(TabId, u64), TabError> {
        let value = self.next_tab_id;
        let next = value.checked_add(1).ok_or(TabError::IdSpaceExhausted)?;
        Ok((TabId::from_raw(value), next))
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use super::*;

    #[test]
    fn a_refused_close_keeps_order_after_other_tabs_are_permanently_removed() {
        let mut tabs = TabCollection::new(|id| id);
        let first = tabs.root_tab_id();
        let second = tabs.create_tab(|id| id).unwrap();
        let third = tabs.create_tab(|id| id).unwrap();
        let fourth = tabs.create_tab(|id| id).unwrap();
        let accepted = tabs.park_tab(second).unwrap().unwrap();
        let refused = tabs.park_tab(third).unwrap().unwrap();
        tabs.close_tab(first).unwrap();
        tabs.discard_parked_tab(accepted);
        assert!(!tabs.restore_parked_tab(refused));
        assert_eq!(
            tabs.iter().map(|(id, _)| id).collect::<Vec<_>>(),
            [third, fourth]
        );
        assert_eq!(tabs.active_tab_id(), fourth);
    }

    #[test]
    fn a_refused_close_takes_the_selection_back_only_from_the_tab_parking_selected() {
        let mut tabs = TabCollection::new(|id| id);
        let first = tabs.root_tab_id();
        let second = tabs.create_tab(|id| id).unwrap();
        let third = tabs.create_tab(|id| id).unwrap();
        tabs.activate_tab(second).unwrap();
        let parked = tabs.park_tab(second).unwrap().unwrap();
        let successor = tabs.active_tab_id();
        assert_ne!(successor, second);
        assert!(tabs.restore_parked_tab(parked));

        // A person who chose another Tab meanwhile keeps it.
        let parked = tabs.park_tab(second).unwrap().unwrap();
        let chosen = if tabs.active_tab_id() == first {
            third
        } else {
            first
        };
        tabs.activate_tab(chosen).unwrap();
        assert!(!tabs.restore_parked_tab(parked));

        // A person who chose the Tab parking selected, which is already the Active Tab, keeps it.
        tabs.activate_tab(second).unwrap();
        let parked = tabs.park_tab(second).unwrap().unwrap();
        let successor = tabs.active_tab_id();
        tabs.claim_active_tab();
        assert!(!tabs.restore_parked_tab(parked));
        assert_eq!(tabs.active_tab_id(), successor);

        // An inactive Tab never takes the selection.
        let parked = tabs.park_tab(second).unwrap().unwrap();
        assert!(!tabs.restore_parked_tab(parked));
    }

    #[test]
    fn root_tab_should_ignore_focus_and_reordering_and_promote_on_close() {
        let mut tabs = TabCollection::new(|_| "initial");
        let second = tabs.create_tab(|_| "second").unwrap();
        tabs.create_tab(|_| "third").unwrap();
        assert!(tabs.move_tab(TabId::new(1), 1).unwrap());
        assert_eq!(tabs.root_tab(), &"initial");
        tabs.close_tab(TabId::new(1)).unwrap();
        assert_eq!(tabs.root_tab(), &"second");
        tabs.close_tab(second).unwrap();
        assert_eq!(tabs.root_tab(), &"third");
    }

    struct DropProbe {
        drops: Rc<Cell<usize>>,
    }

    impl Drop for DropProbe {
        fn drop(&mut self) {
            self.drops.update(|drops| drops + 1);
        }
    }

    #[test]
    fn move_tab_should_reorder_without_changing_the_active_or_root_tab() {
        let mut tabs = TabCollection::new(|_| "first");
        tabs.create_tab(|_| "second").unwrap();
        let third = tabs.create_tab(|_| "third").unwrap();
        tabs.activate_tab(TabId::new(2)).unwrap();

        let moved_forward = tabs.move_tab(TabId::new(1), 2).unwrap();
        let moved_back = tabs.move_tab(third, 0).unwrap();
        let unchanged = tabs.move_tab(third, 0).unwrap();

        assert_eq!(
            (
                moved_forward,
                moved_back,
                unchanged,
                tabs.iter().map(|(_, tab)| *tab).collect::<Vec<_>>(),
                tabs.active_tab(),
                tabs.root_tab(),
            ),
            (
                true,
                true,
                false,
                vec!["third", "second", "first"],
                &"second",
                &"first",
            )
        );
    }

    fn order(tabs: &TabCollection<&'static str>) -> Vec<&'static str> {
        tabs.iter().map(|(_, tab)| *tab).collect()
    }

    #[test]
    fn neighbor_of_active_tab_should_wrap_around_the_tab_order() {
        let mut tabs = TabCollection::new(|_| "first");
        let second = tabs.create_tab(|_| "second").unwrap();
        let third = tabs.create_tab(|_| "third").unwrap();
        let first = TabId::new(1);

        let from_last = (
            tabs.neighbor_of_active_tab(TabStep::Next),
            tabs.neighbor_of_active_tab(TabStep::Previous),
        );
        tabs.activate_tab(first).unwrap();
        let from_first = (
            tabs.neighbor_of_active_tab(TabStep::Next),
            tabs.neighbor_of_active_tab(TabStep::Previous),
        );

        assert_eq!((from_last, from_first), ((first, second), (second, third)));
        let single = TabCollection::new(|_| "only");
        assert_eq!(single.neighbor_of_active_tab(TabStep::Next), first);
        assert_eq!(single.neighbor_of_active_tab(TabStep::Previous), first);
    }

    #[test]
    fn move_active_tab_should_step_within_the_tab_order_without_wrapping() {
        let mut tabs = TabCollection::new(|_| "first");
        tabs.create_tab(|_| "second").unwrap();
        let third = tabs.create_tab(|_| "third").unwrap();

        assert!(!tabs.move_active_tab(TabStep::Next));
        assert_eq!(order(&tabs), ["first", "second", "third"]);
        assert!(tabs.move_active_tab(TabStep::Previous));
        assert_eq!(order(&tabs), ["first", "third", "second"]);
        assert!(tabs.move_active_tab(TabStep::Previous));
        assert_eq!(order(&tabs), ["third", "first", "second"]);
        assert!(!tabs.move_active_tab(TabStep::Previous));
        assert_eq!(order(&tabs), ["third", "first", "second"]);
        assert!(tabs.move_active_tab(TabStep::Next));
        assert_eq!(order(&tabs), ["first", "third", "second"]);
        assert_eq!((tabs.active_tab_id(), tabs.root_tab()), (third, &"first"));
    }

    #[test]
    fn move_tab_should_reject_an_unknown_tab_or_position_without_mutation() {
        let mut tabs = TabCollection::new(|_| "first");
        tabs.create_tab(|_| "second").unwrap();

        let unknown = tabs.move_tab(TabId::new(99), 0);
        let beyond = tabs.move_tab(TabId::new(1), 2);

        assert_eq!(
            (
                unknown,
                beyond,
                tabs.iter().map(|(_, tab)| *tab).collect::<Vec<_>>(),
            ),
            (
                Err(TabError::TabNotFound(TabId::new(99))),
                Err(TabError::PositionOutOfRange {
                    position: 2,
                    len: 2
                }),
                vec!["first", "second"],
            )
        );
    }

    #[test]
    fn new_should_create_one_valid_active_tab() {
        let tabs = TabCollection::new(|_| "first");

        assert_eq!(
            (tabs.len(), tabs.active_tab_id(), tabs.active_tab()),
            (1, TabId::new(1), &"first")
        );
    }

    #[test]
    fn iter_should_preserve_tab_creation_order() {
        let mut tabs = TabCollection::new(|_| "first");
        tabs.create_tab(|_| "second").unwrap();
        tabs.create_tab(|_| "third").unwrap();

        let ordered_tabs = tabs.iter().collect::<Vec<_>>();

        assert_eq!(
            ordered_tabs,
            vec![
                (TabId::new(1), &"first"),
                (TabId::new(2), &"second"),
                (TabId::new(3), &"third"),
            ]
        );
    }

    #[test]
    fn create_tab_should_create_and_activate_the_new_tab() {
        let mut tabs = TabCollection::new(|_| "first");

        let created = tabs.create_tab(|_| "second").unwrap();

        assert_eq!(
            (created, tabs.len(), tabs.active_tab_id(), tabs.active_tab()),
            (TabId::new(2), 2, TabId::new(2), &"second")
        );
    }

    #[test]
    fn create_tab_should_reject_exhausted_ids_before_creating_its_payload() {
        let mut tabs = TabCollection::new(|_| "first");
        tabs.next_tab_id = u64::MAX;
        let creations = Cell::new(0);

        let result = tabs.create_tab(|_| {
            creations.update(|count| count + 1);
            "second"
        });

        assert_eq!(
            (result, creations.get(), tabs.len()),
            (Err(TabError::IdSpaceExhausted), 0, 1)
        );
    }

    #[test]
    fn activate_tab_should_select_an_owned_tab() {
        let mut tabs = TabCollection::new(|_| "first");
        tabs.create_tab(|_| "second").unwrap();

        tabs.activate_tab(TabId::new(1)).unwrap();

        assert_eq!(
            (tabs.active_tab_id(), tabs.active_tab()),
            (TabId::new(1), &"first")
        );
    }

    #[test]
    fn closing_an_opened_tab_returns_to_its_opener_until_another_tab_is_activated() {
        // A, B, C, E with C active. D opens from C and lands between C and E.
        let opened = || {
            let mut tabs = TabCollection::new(|_| "a");
            tabs.create_tab(|_| "b").unwrap();
            let c = tabs.create_tab(|_| "c").unwrap();
            let e = tabs.create_tab(|_| "e").unwrap();
            tabs.activate_tab(c).unwrap();
            let d = tabs.create_tab(|_| "d").unwrap();
            tabs.move_tab(d, 3).unwrap();
            tabs.record_opener(d, c);
            (tabs, c, d, e)
        };

        let (mut tabs, c, d, _) = opened();
        tabs.close_tab(d).unwrap();
        assert_eq!(tabs.active_tab_id(), c, "closing D returns to C");

        let (mut tabs, _, d, e) = opened();
        tabs.activate_tab(e).unwrap();
        tabs.activate_tab(d).unwrap();
        tabs.close_tab(d).unwrap();
        assert_eq!(
            tabs.active_tab_id(),
            e,
            "activating another Tab first leaves the current rule: the Tab now in D's place"
        );

        let (mut tabs, c, d, _) = opened();
        let parked = tabs.park_tab(d).unwrap().unwrap();
        assert_eq!(tabs.active_tab_id(), c, "parking D selects C");
        assert!(
            tabs.restore_parked_tab(parked),
            "a refusal gives D the selection back"
        );
        tabs.activate_tab(d).unwrap();
        tabs.close_tab(d).unwrap();
        assert_eq!(
            tabs.active_tab_id(),
            c,
            "a refused close keeps the return to C"
        );

        let (mut tabs, c, d, e) = opened();
        tabs.set_departing(&[d, c]);
        tabs.close_tab(d).unwrap();
        assert_eq!(
            tabs.active_tab_id(),
            e,
            "C leaving in the same change is no return"
        );
        tabs.close_tab(c).unwrap();
        tabs.set_departing(&[]);

        let (mut tabs, c, d, _) = opened();
        tabs.set_departing(&[c]);
        let parked = tabs.park_tab(c).unwrap().unwrap();
        tabs.set_departing(&[]);
        tabs.restore_parked_tab(parked);
        tabs.close_tab(d).unwrap();
        assert_eq!(
            tabs.active_tab_id(),
            c,
            "a refused close of C keeps the return to it"
        );

        let (mut tabs, c, d, e) = opened();
        tabs.close_tab(c).unwrap();
        tabs.close_tab(d).unwrap();
        assert_eq!(
            tabs.active_tab_id(),
            e,
            "with C gone, the current rule picks the Tab now in D's place"
        );
    }

    #[test]
    fn activate_tab_should_reject_an_unknown_id_without_changing_the_active_tab() {
        let mut tabs = TabCollection::new(|_| "first");

        let result = tabs.activate_tab(TabId::new(99));

        assert_eq!(
            (result, tabs.active_tab_id()),
            (Err(TabError::TabNotFound(TabId::new(99))), TabId::new(1))
        );
    }

    #[test]
    fn close_tab_should_preserve_the_active_tab_when_closing_an_inactive_tab() {
        let mut tabs = TabCollection::new(|_| "first");
        tabs.create_tab(|_| "second").unwrap();
        tabs.create_tab(|_| "third").unwrap();

        let outcome = tabs.close_tab(TabId::new(1)).unwrap();

        let CloseTabOutcome::TabClosed {
            closed_tab_id,
            active_tab_id,
            payload,
        } = outcome
        else {
            panic!("closing one of multiple Tabs must remove it")
        };
        assert_eq!(
            (closed_tab_id, active_tab_id, payload),
            (TabId::new(1), TabId::new(3), "first")
        );
    }

    #[test]
    fn close_tab_should_focus_the_next_tab_when_closing_the_active_middle_tab() {
        let mut tabs = TabCollection::new(|_| "first");
        tabs.create_tab(|_| "second").unwrap();
        tabs.create_tab(|_| "third").unwrap();
        tabs.activate_tab(TabId::new(2)).unwrap();

        let outcome = tabs.close_tab(TabId::new(2)).unwrap();

        let CloseTabOutcome::TabClosed { active_tab_id, .. } = outcome else {
            panic!("closing one of multiple Tabs must remove it")
        };
        assert_eq!(active_tab_id, TabId::new(3));
    }

    #[test]
    fn close_tab_should_focus_the_previous_tab_when_closing_the_active_last_tab() {
        let mut tabs = TabCollection::new(|_| "first");
        tabs.create_tab(|_| "second").unwrap();

        let outcome = tabs.close_tab(TabId::new(2)).unwrap();

        let CloseTabOutcome::TabClosed { active_tab_id, .. } = outcome else {
            panic!("closing one of multiple Tabs must remove it")
        };
        assert_eq!(active_tab_id, TabId::new(1));
    }

    #[test]
    fn close_tab_should_reject_an_unknown_id_without_mutation() {
        let mut tabs = TabCollection::new(|_| "first");

        let result = tabs.close_tab(TabId::new(99));

        assert_eq!(
            (
                result.err(),
                tabs.len(),
                tabs.active_tab_id(),
                tabs.active_tab()
            ),
            (
                Some(TabError::TabNotFound(TabId::new(99))),
                1,
                TabId::new(1),
                &"first"
            )
        );
    }

    #[test]
    fn closed_tab_ids_should_not_be_reused() {
        let mut tabs = TabCollection::new(|_| "first");
        let second = tabs.create_tab(|_| "second").unwrap();
        tabs.close_tab(second).unwrap();

        let third = tabs.create_tab(|_| "third").unwrap();

        assert_eq!(third, TabId::new(3));
    }

    #[test]
    fn close_tab_should_request_workspace_close_for_the_final_tab() {
        let mut tabs = TabCollection::new(|_| "first");

        let outcome = tabs.close_tab(TabId::new(1)).unwrap();

        let CloseTabOutcome::CloseWorkspace { final_tab_id } = outcome else {
            panic!("closing the final Tab must request its Workspace close")
        };
        assert_eq!(final_tab_id, TabId::new(1));
        assert_eq!(
            (tabs.len(), tabs.active_tab_id(), tabs.active_tab()),
            (1, TabId::new(1), &"first")
        );
    }

    #[test]
    fn close_tab_should_transfer_ownership_and_drop_each_payload_exactly_once() {
        let drops = Rc::new(Cell::new(0));
        let mut tabs = TabCollection::new(|_| DropProbe {
            drops: Rc::clone(&drops),
        });
        tabs.create_tab(|_| DropProbe {
            drops: Rc::clone(&drops),
        })
        .unwrap();

        let outcome = tabs.close_tab(TabId::new(2)).unwrap();
        assert_eq!(drops.get(), 0);

        drop(outcome);
        assert_eq!(drops.get(), 1);

        drop(tabs);
        assert_eq!(drops.get(), 2);
    }
}
