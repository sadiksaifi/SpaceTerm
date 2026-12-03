//! Member rows that leave a Workspace Group, presented to the sidebar directly.

use gpui::{Entity, Modifiers, TestAppContext, VisualTestContext};

use super::*;
use crate::repository_status::presentation::{PullRequestHover, PullRequestState, SidebarBadge};
use crate::ui::drag_and_drop::{AnimatePresence, LEAVING_FADE, PRESENCE_DURATION, finish_slides};

const GROUP: GroupId = [7; 32];
const PULL_REQUEST_URL: &str = "https://github.com/owner/app/pull/7";
const PULL_REQUEST_LABEL: &str = "Pull Request 7";

/// The Group's number in element selectors.
fn number() -> u64 {
    group_number(GROUP)
}

/// The Workspace of member `id`.
fn member_id(id: u64) -> WorkspaceId {
    WorkspaceId::new(10 + id)
}

/// A standalone Workspace row, which the Group's members copy.
fn workspace() -> WorkspaceRowViewModel {
    WorkspaceRowViewModel {
        workspace_id: WorkspaceId::new(2),
        name: "Docs".into(),
        path: "/srv/docs".into(),
        machine: None,
        tooltip: "/srv/docs".into(),
        pinned: false,
        remote_connection_phase: None,
        repository: None,
        creates_worktrees: false,
        worktree_removal: None,
        unpins: false,
        group: None,
        active: false,
        binding: None,
    }
}

fn member(id: u64, badge: Option<SidebarBadge>) -> WorkspaceRowViewModel {
    let name: SharedString = format!("app-{id}").into();
    WorkspaceRowViewModel {
        workspace_id: member_id(id),
        name,
        path: format!("/srv/app-{id}").into(),
        tooltip: format!("/srv/app-{id}").into(),
        pinned: true,
        repository: badge,
        group: Some((GROUP, "app".into())),
        ..workspace()
    }
}

fn pull_request() -> SidebarBadge {
    SidebarBadge::PullRequest {
        text: "#7".into(),
        state: PullRequestState::Open,
        url: PULL_REQUEST_URL.into(),
        hover: PullRequestHover {
            heading: "#7".into(),
            title: "Fix".into(),
            branches: "feature into main".into(),
        },
        accessible_label: PULL_REQUEST_LABEL.into(),
    }
}

/// The Group, expanded over `members`.
fn group(members: Vec<WorkspaceRowViewModel>) -> SidebarItem {
    SidebarItem::Group(GroupRowViewModel {
        group: GROUP,
        name: "app".into(),
        expanded: true,
        members,
        edits_blocker: None,
        creates: true,
    })
}

fn sidebar(cx: &mut TestAppContext) -> (Entity<WorkspaceSidebar>, &mut VisualTestContext) {
    cx.update(crate::ui::init)
        .expect("UI initialization should succeed");
    let (sidebar, cx) = cx.add_window_view(|window, cx| WorkspaceSidebar::new(true, window, cx));
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    (sidebar, cx)
}

fn items(sidebar: &Entity<WorkspaceSidebar>, items: Vec<SidebarItem>, cx: &mut VisualTestContext) {
    cx.update(|_, cx| sidebar.update(cx, |sidebar, cx| sidebar.set_items(items, cx)));
    cx.run_until_parked();
}

fn present(
    sidebar: &Entity<WorkspaceSidebar>,
    members: Vec<WorkspaceRowViewModel>,
    cx: &mut VisualTestContext,
) {
    items(sidebar, vec![group(members)], cx);
}

/// A member row that draws while its place closes, or `None`.
fn closing(id: u64, cx: &mut VisualTestContext) -> Option<gpui::Bounds<Pixels>> {
    ["active", "inactive"].into_iter().find_map(|state| {
        cx.debug_bounds(format!("workspace-row-leaving-{}-{state}", member_id(id).get()).leak())
    })
}

fn row(id: u64, cx: &mut VisualTestContext) -> gpui::Bounds<Pixels> {
    ["active", "inactive"]
        .into_iter()
        .find_map(|state| {
            cx.debug_bounds(format!("workspace-row-{}-{state}", member_id(id).get()).leak())
        })
        .unwrap_or_else(|| panic!("member row {id} was not rendered"))
}

/// A member row that leaves draws its Pull Request number as plain text while its place closes:
/// no link to click and none announced.
#[gpui::test]
fn a_leaving_member_row_should_draw_its_pull_request_without_a_link(cx: &mut TestAppContext) {
    let (sidebar, cx) = sidebar(cx);
    present(
        &sidebar,
        vec![member(1, None), member(2, Some(pull_request()))],
        cx,
    );
    finish_slides(cx);
    let links = |cx: &mut VisualTestContext| {
        spaceterm_ui::a11y_testing::A11yTree::read(cx)
            .with_role("Link")
            .iter()
            .filter(|link| link["aria"]["label"] == PULL_REQUEST_LABEL)
            .count()
    };
    let listed = links(cx);
    cx.update(|_, cx| cx.set_global(AnimatePresence));

    present(&sidebar, vec![member(1, None)], cx);
    let leaving = closing(2, cx).expect("the leaving row must draw while its place closes");
    let announced = links(cx);
    let number = leaving.bottom_right() - gpui::point(px(12.0), px(14.0));
    cx.simulate_mouse_move(number, None, Modifiers::none());
    cx.simulate_click(number, Modifiers::none());
    cx.run_until_parked();

    assert_eq!(listed, 1, "the listed row must offer its Pull Request link");
    assert_eq!(
        (announced, cx.opened_url()),
        (0, None),
        "a leaving row must neither announce nor open its Pull Request"
    );
}

/// When the row that carries a closing gap leaves too, the row that left first keeps what showed
/// of it, so the second row keeps its place as both close.
#[gpui::test]
fn removing_the_row_below_a_closing_gap_should_keep_both_rows_where_they_draw(
    cx: &mut TestAppContext,
) {
    let (sidebar, cx) = sidebar(cx);
    let rows = |ids: &[u64]| ids.iter().map(|id| member(*id, None)).collect::<Vec<_>>();
    present(&sidebar, rows(&[1, 2, 3, 4]), cx);
    finish_slides(cx);
    cx.update(|_, cx| cx.set_global(AnimatePresence));

    present(&sidebar, rows(&[1, 3, 4]), cx);
    cx.executor().advance_clock(PRESENCE_DURATION / 4);
    cx.update(|window, cx| window.simulate_next_frame(cx));
    cx.run_until_parked();
    let (first, third) = (row(1, cx), row(3, cx));
    present(&sidebar, rows(&[1, 4]), cx);
    let second = closing(2, cx).expect("the row that left first must still draw");
    let leaving = closing(3, cx).expect("the row that left second must draw");

    assert!(
        third.top() - first.bottom() < second.size.height,
        "the first gap must have closed partly for this test, got {third:?} below {first:?}"
    );
    assert_eq!(
        (second.top(), leaving.top()),
        (first.bottom(), third.top()),
        "the rows that left must keep drawing where they drew"
    );
}

/// When time passes after the last frame and the row that carries a closing gap then leaves,
/// the rows that left keep drawing where that frame drew them, so nothing jumps.
#[gpui::test]
fn removing_a_gaps_row_after_an_unpainted_moment_should_keep_the_rows_where_they_drew(
    cx: &mut TestAppContext,
) {
    let (sidebar, cx) = sidebar(cx);
    let rows = |ids: &[u64]| ids.iter().map(|id| member(*id, None)).collect::<Vec<_>>();
    present(&sidebar, rows(&[1, 2, 3, 4]), cx);
    finish_slides(cx);
    cx.update(|_, cx| cx.set_global(AnimatePresence));

    present(&sidebar, rows(&[1, 3, 4]), cx);
    cx.executor().advance_clock(PRESENCE_DURATION / 8);
    cx.update(|window, cx| window.simulate_next_frame(cx));
    cx.run_until_parked();
    let (third, fourth) = (row(3, cx), row(4, cx));
    cx.executor().advance_clock(PRESENCE_DURATION / 8);
    present(&sidebar, rows(&[1, 4]), cx);
    let leaving = closing(3, cx).expect("the row that left second must draw");

    assert_eq!(
        (leaving.top(), row(4, cx).top()),
        (third.top(), fourth.top()),
        "the rows must start from where the last frame drew them"
    );
}

/// A row that returns while its old place still closes leaves that place empty, so a row that
/// left after it, already clipped away, stays hidden.
#[gpui::test]
fn a_row_returning_into_a_closing_gap_should_keep_the_rows_after_it_hidden(
    cx: &mut TestAppContext,
) {
    let (sidebar, cx) = sidebar(cx);
    let rows = |ids: &[u64]| ids.iter().map(|id| member(*id, None)).collect::<Vec<_>>();
    present(&sidebar, rows(&[1, 2, 3, 4]), cx);
    finish_slides(cx);
    let height = row(2, cx).size.height;
    cx.update(|_, cx| cx.set_global(AnimatePresence));

    present(&sidebar, rows(&[1, 4]), cx);
    cx.executor()
        .advance_clock(LEAVING_FADE + PRESENCE_DURATION / 4);
    cx.update(|window, cx| window.simulate_next_frame(cx));
    cx.run_until_parked();
    let gap = row(4, cx).top() - row(1, cx).bottom();
    present(&sidebar, rows(&[1, 2, 4]), cx);
    let hidden = closing(3, cx);
    let fourth = row(4, cx);

    assert!(
        gap < height,
        "the gap must have closed past the first row for this test, got {gap:?}"
    );
    assert!(
        hidden.is_none_or(|third| third.top() >= fourth.top()),
        "the row that left second must stay clipped away, got {hidden:?} above {fourth:?}"
    );
}

/// A Group that leaves while one of its members carries the selection keeps drawing its member
/// rows, takes no input, and fades the selection where the list drew it, on that member row
/// rather than on the Group row.
#[gpui::test]
fn a_group_leaving_with_a_selected_member_should_fade_as_it_drew(cx: &mut TestAppContext) {
    use crate::ui::drag_and_drop::painted_quad;

    let (sidebar, cx) = sidebar(cx);
    let other = workspace();
    let leaving = group(vec![
        WorkspaceRowViewModel {
            active: true,
            ..member(1, None)
        },
        member(2, Some(pull_request())),
    ]);
    items(
        &sidebar,
        vec![leaving, SidebarItem::Workspace(other.clone())],
        cx,
    );
    finish_slides(cx);
    let selected = cx
        .debug_bounds(format!("workspace-row-selection-{}", member_id(1).get()).leak())
        .expect("the active member row carries the selection");
    let links = |cx: &mut VisualTestContext| {
        spaceterm_ui::a11y_testing::A11yTree::read(cx)
            .with_role("Link")
            .iter()
            .filter(|link| link["aria"]["label"] == PULL_REQUEST_LABEL)
            .count()
    };
    cx.update(|_, cx| cx.set_global(AnimatePresence));

    items(
        &sidebar,
        vec![SidebarItem::Workspace(WorkspaceRowViewModel {
            active: true,
            ..other
        })],
        cx,
    );
    cx.update(|window, cx| window.simulate_next_frame(cx));
    cx.run_until_parked();
    let departing = painted_quad("workspace-departing-selection", cx);
    let header = cx.debug_bounds(format!("group-row-leaving-{}-expanded", number()).leak());
    let member_rows = [1, 2].map(|id| closing(id, cx));

    assert!(
        header.is_some() && member_rows.iter().all(Option::is_some),
        "the leaving Group must keep drawing its own row and its member rows, got {header:?} \
         and {member_rows:?}"
    );
    assert_eq!(
        departing.map(|(bounds, _, _)| bounds.origin),
        Some(selected.origin),
        "the selection must fade on the member row the list drew it on"
    );
    assert!(
        painted_quad(
            format!("group-row-leaving-selection-{}", number()).leak(),
            cx
        )
        .is_none_or(|(_, _, opacity)| opacity == 0.0),
        "the leaving Group row must not paint a selection of its own"
    );
    assert_eq!(
        links(cx),
        0,
        "a leaving Group must not offer its Pull Request"
    );
}

/// A Group expanded as its last member becomes active moves the selection to that member's row
/// while the row discloses. The selection paints whole on its way, and stays within as much of
/// the Group as has opened.
#[gpui::test]
fn activating_a_member_as_its_group_discloses_should_move_the_selection_whole_into_its_rows(
    cx: &mut TestAppContext,
) {
    use crate::ui::drag_and_drop::{painted_quad, within};

    let (sidebar, cx) = sidebar(cx);
    // The last of six members is active, well below where the Group first opens.
    let members = |active: bool| {
        (1..=6)
            .map(|id| WorkspaceRowViewModel {
                active: active && id == 6,
                ..member(id, None)
            })
            .collect::<Vec<_>>()
    };
    let other = WorkspaceRowViewModel {
        active: true,
        ..workspace()
    };
    let collapsed = SidebarItem::Group(GroupRowViewModel {
        group: GROUP,
        name: "app".into(),
        expanded: false,
        members: members(false),
        edits_blocker: None,
        creates: true,
    });
    items(
        &sidebar,
        vec![SidebarItem::Workspace(other.clone()), collapsed],
        cx,
    );
    finish_slides(cx);
    cx.update(|_, cx| cx.set_global(AnimatePresence));

    items(
        &sidebar,
        vec![
            SidebarItem::Workspace(WorkspaceRowViewModel {
                active: false,
                ..other
            }),
            group(members(true)),
        ],
        cx,
    );
    let chip = format!("workspace-row-selection-{}", member_id(6).get()).leak();
    let shown_group = format!("workspace-group-{}", number()).leak();
    let mut cut = Vec::new();
    let mut outside = Vec::new();
    for _ in 0..12 {
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(16));
        cx.update(|window, cx| window.simulate_next_frame(cx));
        cx.run_until_parked();
        let (bounds, mask, _) = painted_quad(chip, cx).expect("the selection must paint");
        let shown = cx.debug_bounds(shown_group).unwrap();
        if !within(bounds, mask) {
            cut.push((bounds, mask));
        }
        if bounds.top() >= shown.top() && bounds.bottom() > shown.bottom() + px(0.5) {
            outside.push((bounds, shown));
        }
    }
    finish_slides(cx);

    assert!(
        cut.is_empty(),
        "the selection must paint whole on its way, got {cut:?}"
    );
    assert!(
        outside.is_empty(),
        "inside the Group the selection must stay within what has opened, got {outside:?}"
    );
    let inset =
        cx.update(|_, cx| crate::ui::appearance::chrome(cx).spacing(SIDEBAR_ROW_SELECTION_INSET_Y));
    assert_eq!(
        cx.debug_bounds(chip).map(|chip| chip.top()),
        Some(row(6, cx).top() + inset),
        "the selection must land on the member row"
    );
}

/// A Group that leaves while one of its member rows still grows in keeps drawing that row as far
/// as it had grown, rather than at its full height.
#[gpui::test]
fn a_group_leaving_mid_motion_should_keep_its_rows_as_drawn(cx: &mut TestAppContext) {
    let (sidebar, cx) = sidebar(cx);
    let other = SidebarItem::Workspace(workspace());
    items(
        &sidebar,
        vec![group(vec![member(1, None), member(2, None)]), other.clone()],
        cx,
    );
    finish_slides(cx);
    let resting = row(2, cx).size.height;
    cx.update(|_, cx| cx.set_global(AnimatePresence));

    // The third row starts growing in.
    items(
        &sidebar,
        vec![
            group(vec![member(1, None), member(2, None), member(3, None)]),
            other.clone(),
        ],
        cx,
    );
    cx.executor()
        .advance_clock(LEAVING_FADE + PRESENCE_DURATION / 8);
    cx.update(|window, cx| window.simulate_next_frame(cx));
    cx.run_until_parked();
    let shown = cx
        .debug_bounds(format!("workspace-group-{}", number()).leak())
        .unwrap();
    items(
        &sidebar,
        vec![SidebarItem::Workspace(WorkspaceRowViewModel {
            active: true,
            ..workspace()
        })],
        cx,
    );
    cx.update(|window, cx| window.simulate_next_frame(cx));
    cx.run_until_parked();
    let leaving = cx
        .debug_bounds(format!("workspace-group-leaving-{}", number()).leak())
        .expect("the leaving Group must keep drawing");
    let growing = cx
        .debug_bounds(format!("member-slot-leaving-{}-{}", number(), member_id(3).get()).leak())
        .expect("the growing row must keep drawing");

    assert!(
        growing.size.height < resting - px(1.0),
        "the row that was growing must keep the height it had grown to, got {growing:?}"
    );
    assert!(
        (leaving.size.height - shown.size.height).abs() <= px(1.0),
        "the leaving Group must keep the height it was drawn at, got {leaving:?} for {shown:?}"
    );
}

/// A Group that leaves while a removed member's place is closing keeps that place as tall as it
/// was drawn, so the row after it stays where it drew, inside its slot.
#[gpui::test]
fn a_group_leaving_as_a_member_place_closes_should_keep_the_place_as_drawn(
    cx: &mut TestAppContext,
) {
    let (sidebar, cx) = sidebar(cx);
    let other = SidebarItem::Workspace(workspace());
    items(
        &sidebar,
        vec![
            group(vec![member(1, None), member(2, None), member(3, None)]),
            other.clone(),
        ],
        cx,
    );
    finish_slides(cx);
    cx.update(|_, cx| cx.set_global(AnimatePresence));

    // The second row leaves, and its place has closed part way.
    items(
        &sidebar,
        vec![group(vec![member(1, None), member(3, None)]), other.clone()],
        cx,
    );
    cx.executor()
        .advance_clock(LEAVING_FADE + PRESENCE_DURATION / 8);
    cx.update(|window, cx| window.simulate_next_frame(cx));
    cx.run_until_parked();
    let survivor = row(3, cx);
    items(
        &sidebar,
        vec![SidebarItem::Workspace(WorkspaceRowViewModel {
            active: true,
            ..workspace()
        })],
        cx,
    );
    cx.update(|window, cx| window.simulate_next_frame(cx));
    cx.run_until_parked();
    let slot = cx
        .debug_bounds(format!("member-slot-leaving-{}-{}", number(), member_id(3).get()).leak())
        .expect("the surviving row must keep drawing as its Group leaves");
    let leaving = closing(3, cx).expect("the surviving row must keep drawing");

    assert!(
        (leaving.top() - survivor.top()).abs() <= px(1.0)
            && leaving.bottom() <= slot.bottom() + px(0.5),
        "the surviving row must stay where it drew, inside its slot, got {leaving:?} in \
         {slot:?} from {survivor:?}"
    );
}

/// Collapsing a Group turns its chevron and closes its member rows in one motion, and the
/// collapsed Group draws its own row alone.
#[gpui::test]
fn collapsing_a_group_should_close_its_members_in_one_motion(cx: &mut TestAppContext) {
    let (sidebar, cx) = sidebar(cx);
    let members = || vec![member(1, None), member(2, None)];
    present(&sidebar, members(), cx);
    finish_slides(cx);
    let disclosed = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| sidebar.read(cx).members_disclosed(GROUP))
            .expect("the Group is presented")
    };
    assert_eq!(disclosed(cx), 1.0);
    cx.update(|_, cx| cx.set_global(AnimatePresence));

    items(
        &sidebar,
        vec![SidebarItem::Group(GroupRowViewModel {
            group: GROUP,
            name: "app".into(),
            expanded: false,
            members: members(),
            edits_blocker: None,
            creates: true,
        })],
        cx,
    );
    cx.executor().advance_clock(PRESENCE_DURATION / 4);
    cx.update(|window, cx| window.simulate_next_frame(cx));
    cx.run_until_parked();
    let midway = disclosed(cx);
    let closing_rows = [1, 2].map(|id| closing(id, cx));
    finish_slides(cx);

    assert!(
        midway > 0.0 && midway < 1.0,
        "the chevron turns as the members close, got {midway}"
    );
    assert!(
        closing_rows.iter().all(Option::is_some),
        "the member rows keep drawing as they close, without input"
    );
    assert_eq!(disclosed(cx), 0.0);
    assert!(
        cx.debug_bounds(format!("group-row-{}-collapsed", number()).leak())
            .is_some()
    );
    assert!([1, 2].iter().all(|id| closing(*id, cx).is_none()));
}

/// A Group's member rows indent under its row, and every member's icon stands in one column.
#[gpui::test]
fn group_members_should_indent_with_their_icons_in_one_column(cx: &mut TestAppContext) {
    let (sidebar, cx) = sidebar(cx);
    items(
        &sidebar,
        vec![
            SidebarItem::Workspace(workspace()),
            group(vec![member(1, None), member(2, None)]),
        ],
        cx,
    );
    finish_slides(cx);
    let icon = |selector: String, cx: &mut VisualTestContext| {
        cx.debug_bounds(selector.leak())
            .expect("the row's icon")
            .origin
            .x
    };
    let standalone = icon("workspace-row-icon-2-scratch".into(), cx);
    let first = icon(
        format!("workspace-row-icon-{}-pinned", member_id(1).get()),
        cx,
    );
    let second = icon(
        format!("workspace-row-icon-{}-pinned", member_id(2).get()),
        cx,
    );
    assert!(first > standalone, "a member indents under its Group");
    assert_eq!(first, second, "members' icons share one column");
}
