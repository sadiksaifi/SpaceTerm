//! Workspace rows entering and leaving the sidebar.

use gpui::{Entity, TestAppContext, VisualTestContext};

use super::*;
use crate::ui::drag_and_drop::{AnimatePresence, LEAVING_FADE, PRESENCE_DURATION, finish_slides};

fn workspace(id: u64) -> WorkspaceRowViewModel {
    let path: SharedString = format!("/srv/app-{id}").into();
    WorkspaceRowViewModel {
        workspace_id: WorkspaceId::new(id),
        name: format!("app-{id}").into(),
        tooltip: path.clone(),
        path,
        machine: None,
        pinned: true,
        remote_connection_phase: None,
        unpins: true,
        active: false,
        binding: None,
    }
}

fn sidebar(cx: &mut TestAppContext) -> (Entity<WorkspaceSidebar>, &mut VisualTestContext) {
    cx.update(crate::ui::init)
        .expect("UI initialization should succeed");
    let (sidebar, cx) = cx.add_window_view(|window, cx| WorkspaceSidebar::new(true, window, cx));
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    (sidebar, cx)
}

fn present(
    sidebar: &Entity<WorkspaceSidebar>,
    rows: Vec<WorkspaceRowViewModel>,
    cx: &mut VisualTestContext,
) {
    cx.update(|_, cx| sidebar.update(cx, |sidebar, cx| sidebar.set_rows(rows, cx)));
    cx.run_until_parked();
}

/// A row that draws while its place closes, or `None`.
fn closing(id: u64, cx: &mut VisualTestContext) -> Option<gpui::Bounds<Pixels>> {
    ["active", "inactive"]
        .into_iter()
        .find_map(|state| cx.debug_bounds(format!("workspace-row-leaving-{}-{state}", id).leak()))
}

fn row(id: u64, cx: &mut VisualTestContext) -> gpui::Bounds<Pixels> {
    ["active", "inactive"]
        .into_iter()
        .find_map(|state| cx.debug_bounds(format!("workspace-row-{}-{state}", id).leak()))
        .unwrap_or_else(|| panic!("Workspace row {id} was not rendered"))
}

/// When the row that carries a closing gap leaves too, the row that left first keeps what showed
/// of it, so the second row keeps its place as both close.
#[gpui::test]
fn removing_the_row_below_a_closing_gap_should_keep_both_rows_where_they_draw(
    cx: &mut TestAppContext,
) {
    let (sidebar, cx) = sidebar(cx);
    let rows = |ids: &[u64]| ids.iter().map(|id| workspace(*id)).collect::<Vec<_>>();
    present(&sidebar, rows(&[1, 2, 3, 4]), cx);
    finish_slides(cx);
    cx.update(|_, cx| cx.set_global(AnimatePresence));

    present(&sidebar, rows(&[1, 3, 4]), cx);
    cx.executor()
        .advance_clock(LEAVING_FADE + PRESENCE_DURATION / 4);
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
    let rows = |ids: &[u64]| ids.iter().map(|id| workspace(*id)).collect::<Vec<_>>();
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
    let rows = |ids: &[u64]| ids.iter().map(|id| workspace(*id)).collect::<Vec<_>>();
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

#[gpui::test]
fn workspace_row_aligns_its_machine_and_directory_at_the_trailing_edge(cx: &mut TestAppContext) {
    let (sidebar, cx) = sidebar(cx);
    present(
        &sidebar,
        vec![WorkspaceRowViewModel {
            machine: Some("Studio".into()),
            ..workspace(1)
        }],
        cx,
    );
    finish_slides(cx);

    let name = cx.debug_bounds("workspace-row-name-1").unwrap();
    let machine = cx.debug_bounds("workspace-machine-1").unwrap();
    let path = cx.debug_bounds("workspace-row-path-1").unwrap();
    let icon = cx.debug_bounds("workspace-row-icon-1-pinned").unwrap();
    assert!((name.center().y - machine.center().y).abs() <= px(1.0));
    assert!(name.bottom() < path.top());
    assert!((name.left() - path.left()).abs() <= px(1.0));
    assert!((machine.right() - path.right()).abs() <= px(1.0));
    assert!(icon.right() < path.left());
    assert!(name.center().y < icon.center().y && icon.center().y < path.center().y);
}
