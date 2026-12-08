//! Deterministic tests for the Scrollback Cache and the reading that runs over it.
use super::*;
use crate::find::FindHighlightSpan;
use crate::snapshot::{CellSnapshot, RowSnapshot, ScreenSizeSnapshot, TerminalColor};
use std::time::Duration;

const SESSION: [u8; 32] = [7; 32];
const COLUMNS: u16 = 8;
const ROWS: u16 = 4;
const GRID: Grid = Grid {
    columns: COLUMNS,
    rows: ROWS,
    cell_width: 10.0,
    cell_height: 20.0,
};

fn wide(character: char) -> bool {
    matches!(character, '界' | '世' | '😀')
}

/// A row of `COLUMNS` cells. Wide characters take a cell and its spacer.
fn row(text: &str) -> RowSnapshot {
    let mut cells = Vec::new();
    for character in text.chars() {
        cells.push(CellSnapshot {
            text: character.to_string().into(),
            ..row::blank_cell()
        });
        if wide(character) {
            cells.push(CellSnapshot {
                spacer_tail: true,
                ..row::blank_cell()
            });
        }
    }
    cells.resize(usize::from(COLUMNS), row::blank_cell());
    cells.into()
}

fn screen_of(rows: &[(&str, bool)], alternate: bool) -> Arc<ScreenSnapshot> {
    let mut screen = ScreenSnapshot::default();
    screen.state.rows = rows.iter().map(|(text, _)| row(text)).collect();
    screen.state.row_soft_wrapped = rows.iter().map(|(_, wrapped)| *wrapped).collect();
    screen.state.size = ScreenSizeSnapshot {
        cols: COLUMNS,
        rows: rows.len() as u16,
    };
    screen.state.active_screen = if alternate {
        ActiveScreenSnapshot::Alternate
    } else {
        ActiveScreenSnapshot::Primary
    };
    Arc::new(screen)
}

fn screen(texts: &[&str], history: History) -> Arc<ScreenSnapshot> {
    let mut screen = Arc::unwrap_or_clone(screen_of(
        &texts.iter().map(|text| (*text, false)).collect::<Vec<_>>(),
        false,
    ));
    screen.state.history = history;
    Arc::new(screen)
}

/// A server's retained history: the text and soft wrap of each absolute position.
struct Core {
    epoch: u64,
    oldest: u64,
    rows: Vec<(String, bool)>,
}

impl Core {
    fn new(count: u64) -> Self {
        Self {
            epoch: 1,
            oldest: 0,
            rows: (0..count)
                .map(|line| (format!("line{line}"), false))
                .collect(),
        }
    }

    fn history(&self) -> History {
        History {
            epoch: self.epoch,
            oldest: self.oldest,
            total: self.rows.len() as u64,
        }
    }

    fn answer(&self, request: PageRequest) -> Option<DecodedPage> {
        let start = request.start.max(self.oldest);
        let end = (request.start + u64::from(request.rows)).min(self.rows.len() as u64);
        Some((
            self.epoch,
            start,
            (start..end)
                .map(|position| {
                    let (text, wrapped) = &self.rows[position as usize];
                    CachedRow::new(&row(text), *wrapped)
                })
                .collect(),
        ))
    }

    /// Answers every request until none remain, returning how many pages were sent.
    fn serve(&self, scrollback: &mut Scrollback) -> usize {
        let mut pages = 0;
        loop {
            let requests = scrollback.requests();
            if requests.is_empty() {
                return pages;
            }
            for request in requests {
                pages += 1;
                scrollback.page(request, self.answer(request));
            }
        }
    }
}

fn attached(core: &Core, live: &[&str]) -> Scrollback {
    let mut scrollback = Scrollback::default();
    scrollback.attach(SESSION);
    scrollback.screen(screen(live, core.history()));
    scrollback
}

fn presented(scrollback: &mut Scrollback) -> Vec<String> {
    let screen = scrollback
        .present(PresentationGeneration::from_counter(1))
        .expect("a frame was applied");
    screen
        .screen
        .state
        .rows
        .iter()
        .map(|row| {
            row.iter()
                .filter(|cell| !cell.spacer_tail)
                .map(|cell| cell.text.as_str())
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect()
}

fn ready(outcome: CopyOutcome) -> SelectionCopy {
    match outcome {
        CopyOutcome::Ready(copy) => copy,
        other => panic!("expected a prepared copy, got {other:?}"),
    }
}

fn press(scrollback: &mut Scrollback, x: f32, y: f32, at: Instant) {
    scrollback.pointer(PointerEvent::Press { x, y }, GRID, at);
}

#[test]
fn a_cached_row_presents_its_cells_again_including_styled_trailing_blanks() {
    let mut cells = row("a界b").to_vec();
    cells[1].bold = true;
    for cell in &mut cells[5..] {
        cell.background_source = TerminalColor::Palette(4);
    }
    let original: RowSnapshot = cells.into();
    assert_eq!(CachedRow::new(&original, true).snapshot(), original);
    let blank = row("");
    assert_eq!(CachedRow::new(&blank, false).snapshot(), blank);
}

#[test]
fn pages_start_small_continue_at_full_size_and_stay_within_four_in_flight() {
    let core = Core::new(3000);
    let mut scrollback = attached(&core, &["$", "", "", ""]);
    let [warm] = scrollback.requests().try_into().unwrap();
    assert_eq!(
        (warm.epoch, warm.start, warm.rows),
        (1, 2800, 200),
        "the rows just above the screen come first, in a small page"
    );
    scrollback.page(warm, core.answer(warm));
    scrollback.set_find_query(FindQueryGeneration::from_counter(1), "line".into());
    let find = scrollback.requests();
    assert_eq!(find.len(), 4, "at most four pages are in flight");
    assert!(find.iter().all(|request| request.rows == 500));
    assert_eq!(
        find.iter().map(|request| request.start).collect::<Vec<_>>(),
        vec![2300, 1800, 1300, 800],
        "pages nearest the view come first"
    );
    assert!(
        scrollback.requests().is_empty(),
        "nothing more until a page settles"
    );
    scrollback.page(find[0], core.answer(find[0]));
    let [next] = scrollback.requests().try_into().unwrap();
    assert_eq!((next.epoch, next.start, next.rows), (1, 300, 500));
}

#[test]
fn wheel_scrolling_within_cached_history_needs_no_page() {
    let core = Core::new(150);
    let mut scrollback = attached(&core, &["$ a", "", "", ""]);
    core.serve(&mut scrollback);
    for step in 1..=10 {
        assert!(scrollback.wheel(1));
        assert!(
            scrollback.requests().is_empty(),
            "step {step} reads cached rows only"
        );
    }
    assert_eq!(
        presented(&mut scrollback),
        ["line140", "line141", "line142", "line143"]
    );
    let shown = scrollback
        .present(PresentationGeneration::from_counter(2))
        .unwrap()
        .screen;
    assert_eq!(shown.state.scrollbar.total_rows, 154);
    assert_eq!(shown.state.scrollbar.offset_rows, 140);
    assert_eq!(
        shown.cursor.position, None,
        "the cursor row is below the view"
    );
    assert!(scrollback.wheel(-7));
    assert_eq!(
        presented(&mut scrollback),
        ["line147", "line148", "line149", "$ a"]
    );
    assert!(scrollback.wheel(-100));
    assert_eq!(presented(&mut scrollback), ["$ a", "", "", ""]);
    assert!(!scrollback.wheel(-1), "the view already follows the screen");
}

#[test]
fn scroll_commands_move_by_pages_and_to_either_end() {
    let core = Core::new(50);
    let mut scrollback = attached(&core, &["$", "", "", ""]);
    core.serve(&mut scrollback);
    assert!(scrollback.scroll(ScrollbackMovement::PageUp));
    assert_eq!(presented(&mut scrollback)[0], "line46");
    assert!(scrollback.scroll(ScrollbackMovement::Top));
    assert_eq!(presented(&mut scrollback)[0], "line0");
    assert!(scrollback.scroll(ScrollbackMovement::PageDown));
    assert_eq!(presented(&mut scrollback)[0], "line4");
    assert!(scrollback.scroll_to(20));
    assert_eq!(presented(&mut scrollback)[0], "line20");
    assert!(scrollback.scroll(ScrollbackMovement::Bottom));
    assert_eq!(presented(&mut scrollback)[0], "$");
}

#[test]
fn an_uncached_view_shows_blank_rows_until_its_page_arrives() {
    let core = Core::new(5000);
    let mut scrollback = attached(&core, &["$", "", "", ""]);
    scrollback.requests();
    assert!(scrollback.scroll(ScrollbackMovement::Top));
    assert_eq!(presented(&mut scrollback), ["", "", "", ""]);
    let requests = scrollback.requests();
    assert_eq!(requests[0].start, 0, "the view's own rows come first");
    scrollback.page(requests[0], core.answer(requests[0]));
    assert_eq!(
        presented(&mut scrollback),
        ["line0", "line1", "line2", "line3"]
    );
}

#[test]
fn a_scrolled_view_stays_on_its_rows_while_output_continues() {
    let mut core = Core::new(100);
    let mut scrollback = attached(&core, &["a", "b", "c", "$"]);
    core.serve(&mut scrollback);
    scrollback.wheel(3);
    assert_eq!(
        presented(&mut scrollback),
        ["line97", "line98", "line99", "a"]
    );
    // Two rows scroll into history. Until their page arrives, the view shows them as the last
    // frame did, never blank.
    core.rows.push(("a".into(), false));
    core.rows.push(("b".into(), false));
    scrollback.screen(screen(&["c", "$ ls", "x", "y"], core.history()));
    assert_eq!(
        presented(&mut scrollback),
        ["line97", "line98", "line99", "a"]
    );
    scrollback.set_find_query(FindQueryGeneration::from_counter(1), "b".into());
    let find = scrollback
        .present(PresentationGeneration::from_counter(1))
        .unwrap()
        .screen
        .state
        .find
        .clone()
        .unwrap();
    assert_eq!(find.total_matches, 0, "a placeholder is not searched");
    scrollback.end_find(FindQueryGeneration::from_counter(1));
    core.serve(&mut scrollback);
    assert_eq!(
        presented(&mut scrollback),
        ["line97", "line98", "line99", "a"]
    );
    assert!(scrollback.wheel(-5));
    assert_eq!(presented(&mut scrollback), ["c", "$ ls", "x", "y"]);
}

#[test]
fn discarded_history_leaves_the_cache_and_positions_stay_absolute() {
    let mut core = Core::new(20);
    let mut scrollback = attached(&core, &["$", "", "", ""]);
    core.serve(&mut scrollback);
    scrollback.scroll(ScrollbackMovement::Top);
    assert_eq!(presented(&mut scrollback)[0], "line0");
    // The server discards its oldest ten rows while ten new rows enter history.
    core.oldest = 10;
    for line in 20..30 {
        core.rows.push((format!("line{line}"), false));
    }
    scrollback.screen(screen(&["$", "", "", ""], core.history()));
    assert_eq!(
        presented(&mut scrollback),
        ["line10", "line11", "line12", "line13"],
        "the view keeps to the oldest retained row"
    );
    assert!(scrollback.cache.get(9).is_none());
    assert_eq!(
        scrollback
            .present(PresentationGeneration::from_counter(3))
            .unwrap()
            .screen
            .state
            .scrollbar
            .total_rows,
        24
    );
    core.serve(&mut scrollback);
    scrollback.scroll(ScrollbackMovement::PageDown);
    scrollback.scroll(ScrollbackMovement::PageDown);
    scrollback.scroll(ScrollbackMovement::PageDown);
    assert_eq!(presented(&mut scrollback)[0], "line22");
}

#[test]
fn the_cache_survives_a_reconnect_only_with_the_same_session_and_epoch() {
    let core = Core::new(300);
    let mut scrollback = attached(&core, &["$", "", "", ""]);
    scrollback.wheel(10);
    core.serve(&mut scrollback);
    // The connection ends and the same Terminal Session is presented again.
    scrollback.attach(SESSION);
    scrollback.screen(screen(&["$", "", "", ""], core.history()));
    assert!(
        scrollback.requests().is_empty(),
        "every row is still cached"
    );
    assert_eq!(
        presented(&mut scrollback)[0],
        "line290",
        "the view is kept too"
    );

    // A cleared Scrollback starts a new epoch.
    let mut cleared = Core::new(0);
    cleared.epoch = 2;
    scrollback.attach(SESSION);
    scrollback.screen(screen(&["$", "", "", ""], cleared.history()));
    assert!(scrollback.cache.get(0).is_none());
    assert_eq!(presented(&mut scrollback)[0], "$");

    // Another Terminal Session never reuses rows, even with a matching epoch.
    let mut other = Scrollback::default();
    other.attach(SESSION);
    other.screen(screen(&["$"], core.history()));
    core.serve(&mut other);
    other.attach([8; 32]);
    assert!(other.cache.get(299).is_none());
}

#[test]
fn a_new_session_cannot_show_rows_from_the_previous_session() {
    let mut old = Core::new(1);
    old.rows[0].0 = "old page".into();
    let mut scrollback = attached(&old, &["old gone", "", "", ""]);
    old.serve(&mut scrollback);
    old.rows.push(("old late".into(), false));
    scrollback.screen(screen(&["old live", "", "", ""], old.history()));
    scrollback.scroll(ScrollbackMovement::Top);
    let [old_request] = scrollback.requests().try_into().unwrap();
    assert_eq!(
        presented(&mut scrollback)[..3],
        ["old page", "old gone", "old live"]
    );

    let new = Core::new(3);
    scrollback.attach([8; 32]);
    let between_sessions = scrollback.present(PresentationGeneration::from_counter(2));
    let between_view = scrollback.accessibility_view();
    scrollback.screen(screen(&["new live", "", "", ""], new.history()));
    scrollback.scroll(ScrollbackMovement::Top);
    let before_reply = presented(&mut scrollback);
    let new_requests = scrollback.requests();
    scrollback.page(old_request, old.answer(old_request));
    let after_reply = presented(&mut scrollback);

    assert_eq!(
        (before_reply, after_reply),
        (
            ["", "", "", "new live"].map(String::from).to_vec(),
            ["", "", "", "new live"].map(String::from).to_vec(),
        )
    );
    assert!(between_sessions.is_none());
    assert_eq!(between_view, AccessibilityView::default());
    let [new_request] = new_requests.try_into().unwrap();
    scrollback.page(new_request, new.answer(new_request));
    assert_eq!(
        presented(&mut scrollback),
        ["line0", "line1", "line2", "new live"]
    );
}

#[test]
fn the_cache_keeps_the_rows_nearest_the_view_when_full() {
    let core = Core::new(12_000);
    let mut scrollback = attached(&core, &["$", "", "", ""]);
    scrollback.set_find_query(FindQueryGeneration::from_counter(1), "line".into());
    core.serve(&mut scrollback);
    assert!(scrollback.cache.get(11_999).is_some());
    assert!(scrollback.cache.get(2000).is_some());
    assert!(
        scrollback.cache.get(1999).is_none(),
        "rows farthest from the view leave first"
    );
}

#[test]
fn an_oversized_find_query_retires_the_previous_search() {
    let core = Core::new(1000);
    let mut scrollback = attached(&core, &["line", "", "", ""]);
    assert_eq!(core.serve(&mut scrollback), 1);
    let first = FindQueryGeneration::from_counter(1);
    assert!(scrollback.set_find_query(first, "line".into()));
    let generation = PresentationGeneration::from_counter(1);
    assert!(
        scrollback
            .present(generation)
            .unwrap()
            .screen
            .state
            .find
            .is_some()
    );

    let oversized = "é".repeat(crate::find::MAX_QUERY_BYTES / 2 + 1);
    assert!(scrollback.set_find_query(FindQueryGeneration::from_counter(2), oversized));
    assert!(
        scrollback
            .present(generation)
            .unwrap()
            .screen
            .state
            .find
            .is_none()
    );
    assert!(scrollback.requests().is_empty());
}

#[test]
fn find_matches_across_page_boundaries_and_soft_wraps() {
    let mut core = Core::new(1000);
    // "needle" is soft-wrapped across positions 799 and 800, the boundary of two pages.
    core.rows[799] = ("xx nee".into(), true);
    core.rows[800] = ("dle yy".into(), false);
    core.rows[10] = ("NEEDLE".into(), false);
    let mut scrollback = attached(&core, &["$", "", "", ""]);
    scrollback.set_find_query(FindQueryGeneration::from_counter(1), "needle".into());
    // Pages arrive one at a time, newest first; each match appears once its rows are cached.
    let requests = scrollback.requests();
    assert_eq!(
        requests
            .iter()
            .map(|request| (request.start, request.rows))
            .collect::<Vec<_>>(),
        [(800, 200), (300, 500), (0, 300)],
        "the soft-wrapped line straddles two pages"
    );
    let mut totals = Vec::new();
    for request in requests {
        scrollback.page(request, core.answer(request));
        let shown = scrollback
            .present(PresentationGeneration::from_counter(1))
            .unwrap()
            .screen;
        totals.push(shown.state.find.as_ref().unwrap().total_matches);
    }
    assert_eq!(totals, [0, 1, 2], "including the case-folded match");
    assert!(scrollback.requests().is_empty());

    assert!(scrollback.navigate_find(
        FindQueryGeneration::from_counter(1),
        FindDirection::Previous
    ));
    let shown = scrollback
        .present(PresentationGeneration::from_counter(2))
        .unwrap()
        .screen;
    let find = shown.state.find.clone().unwrap();
    assert_eq!(find.current_match, Some(2));
    assert_eq!(
        shown.state.viewport.offset_rows, 799,
        "the view moved to the match"
    );
    assert_eq!(
        find.visible_spans.as_ref(),
        [
            FindHighlightSpan {
                row: 0,
                start_column: 3,
                end_column: 7,
                current: true
            },
            FindHighlightSpan {
                row: 1,
                start_column: 0,
                end_column: 2,
                current: true
            },
        ]
    );
    assert!(scrollback.navigate_find(FindQueryGeneration::from_counter(1), FindDirection::Next));
    let shown = scrollback
        .present(PresentationGeneration::from_counter(3))
        .unwrap()
        .screen;
    assert_eq!(shown.state.find.as_ref().unwrap().current_match, Some(1));
    assert_eq!(shown.state.viewport.offset_rows, 10);
}

#[test]
fn find_spans_cover_wide_characters_whole() {
    let mut core = Core::new(10);
    core.rows[5] = ("a界b世".into(), false);
    let mut scrollback = attached(&core, &["界", "", "", ""]);
    scrollback.set_find_query(FindQueryGeneration::from_counter(1), "b世".into());
    core.serve(&mut scrollback);
    scrollback.navigate_find(FindQueryGeneration::from_counter(1), FindDirection::Next);
    let shown = scrollback
        .present(PresentationGeneration::from_counter(1))
        .unwrap()
        .screen;
    let find = shown.state.find.clone().unwrap();
    assert_eq!(find.total_matches, 1);
    assert_eq!(
        find.visible_spans.as_ref(),
        [FindHighlightSpan {
            row: 0,
            start_column: 3,
            end_column: 5,
            current: true
        }]
    );
    scrollback.set_find_query(FindQueryGeneration::from_counter(2), "界".into());
    let find = scrollback
        .present(PresentationGeneration::from_counter(2))
        .unwrap()
        .screen
        .state
        .find
        .clone()
        .unwrap();
    assert_eq!(
        find.total_matches, 2,
        "one in history and one on the screen"
    );
    assert!(
        !scrollback.end_find(FindQueryGeneration::from_counter(1)),
        "an older query ends nothing"
    );
    assert!(scrollback.end_find(FindQueryGeneration::from_counter(2)));
    assert!(
        scrollback
            .present(PresentationGeneration::from_counter(3))
            .unwrap()
            .screen
            .state
            .find
            .is_none()
    );
}

#[test]
fn a_selection_across_uncached_rows_copies_once_their_pages_arrive() {
    let core = Core::new(2000);
    let mut scrollback = attached(&core, &["$ end", "", "", ""]);
    let warm = scrollback.requests();
    for request in warm {
        scrollback.page(request, core.answer(request));
    }
    // Select from the screen up through history, then jump to the top while dragging.
    let start = Instant::now();
    press(&mut scrollback, 25.0, 5.0, start);
    scrollback.scroll(ScrollbackMovement::Top);
    for request in scrollback.requests() {
        scrollback.page(request, core.answer(request));
    }
    scrollback.pointer(PointerEvent::Drag { x: 0.0, y: 25.0 }, GRID, start);
    scrollback.pointer(PointerEvent::Release, GRID, start);
    assert_eq!(
        scrollback.copy(SelectionCopyOptions::default()),
        CopyOutcome::Pending,
        "rows between the view and the screen are not cached"
    );
    assert!(!scrollback.copy_settled());
    let pages = core.serve(&mut scrollback);
    assert!(pages >= 3);
    assert!(scrollback.copy_settled());
    let copy = ready(scrollback.copy(SelectionCopyOptions::default()));
    let text = copy.plain_text.as_ref();
    assert!(text.starts_with("line1\nline2\n"));
    assert!(text.ends_with("line1999\n$"), "{text:?}");
    assert_eq!(text.lines().count(), 2000);
}

#[test]
fn words_and_lines_select_whole_wide_characters_and_soft_wrapped_lines() {
    let mut core = Core::new(3);
    core.rows[0] = ("ab 界世c".into(), true);
    core.rows[1] = ("de f".into(), false);
    let mut scrollback = attached(&core, &["$", "", "", ""]);
    core.serve(&mut scrollback);
    scrollback.scroll(ScrollbackMovement::Top);
    let start = Instant::now();
    // Double-click on the spacer of 界 selects the wide word across the soft wrap.
    press(&mut scrollback, 45.0, 5.0, start);
    scrollback.pointer(PointerEvent::Release, GRID, start);
    press(
        &mut scrollback,
        45.0,
        5.0,
        start + Duration::from_millis(100),
    );
    scrollback.pointer(PointerEvent::Release, GRID, start);
    let copy = ready(scrollback.copy(SelectionCopyOptions::default()));
    assert_eq!(copy.plain_text.as_ref(), "界世cde");
    let shown = scrollback
        .present(PresentationGeneration::from_counter(1))
        .unwrap()
        .screen;
    assert!(
        shown.state.rows[0][3].selected && shown.state.rows[0][4].selected,
        "the spacer too"
    );
    assert!(!shown.state.rows[0][2].selected);
    // A third click selects the logical line.
    press(
        &mut scrollback,
        45.0,
        5.0,
        start + Duration::from_millis(200),
    );
    let copy = ready(scrollback.copy(SelectionCopyOptions::default()));
    assert_eq!(copy.plain_text.as_ref(), "ab 界世cde f");
    // A late click starts over and clears the Selection.
    scrollback.pointer(PointerEvent::Release, GRID, start);
    press(&mut scrollback, 45.0, 5.0, start + Duration::from_secs(2));
    assert_eq!(
        scrollback.copy(SelectionCopyOptions::default()),
        CopyOutcome::Nothing
    );
}

#[test]
fn a_cell_drag_follows_ghosttys_threshold_and_copies_plain_text_and_html() {
    let mut core = Core::new(2);
    core.rows[0] = ("<b>&'\"".into(), false);
    core.rows[1] = ("é  x".into(), false);
    let mut scrollback = attached(&core, &["$", "", "", ""]);
    core.serve(&mut scrollback);
    scrollback.scroll(ScrollbackMovement::Top);
    let start = Instant::now();
    // Pressing past 60% of the first cell excludes it.
    press(&mut scrollback, 7.0, 5.0, start);
    scrollback.pointer(PointerEvent::Drag { x: 8.0, y: 5.0 }, GRID, start);
    assert!(
        !scrollback.selection_present(),
        "the drag has not crossed a threshold"
    );
    scrollback.pointer(PointerEvent::Drag { x: 36.0, y: 25.0 }, GRID, start);
    scrollback.pointer(PointerEvent::Release, GRID, start);
    let copy = ready(scrollback.copy(SelectionCopyOptions::default()));
    assert_eq!(copy.plain_text.as_ref(), "b>&'\"\né  x");
    assert_eq!(
        copy.html.as_deref(),
        Some(
            "<div style=\"font-family: monospace; white-space: pre;\">\
             b&gt;&amp;&#39;&quot;\n&#233;  x</div>"
        )
    );
    // Typing returns to the screen and clears the Selection.
    assert!(scrollback.input());
    assert!(!scrollback.selection_present());
    assert_eq!(presented(&mut scrollback)[0], "$");
}

#[test]
fn a_selection_stays_on_its_content_while_output_scrolls() {
    let mut core = Core::new(0);
    let mut scrollback = attached(&core, &["one", "two", "three", "$"]);
    let start = Instant::now();
    press(&mut scrollback, 0.0, 25.0, start);
    scrollback.pointer(PointerEvent::Drag { x: 79.0, y: 45.0 }, GRID, start);
    scrollback.pointer(PointerEvent::Release, GRID, start);
    core.rows.push(("one".into(), false));
    core.rows.push(("two".into(), false));
    scrollback.screen(screen(&["three", "$ ls", "", ""], core.history()));
    assert_eq!(
        scrollback.copy(SelectionCopyOptions::default()),
        CopyOutcome::Pending,
        "the selected row that scrolled into history arrives by page"
    );
    core.serve(&mut scrollback);
    let copy = ready(scrollback.copy(SelectionCopyOptions::default()));
    assert_eq!(copy.plain_text.as_ref(), "two\nthree");
    let shown = scrollback
        .present(PresentationGeneration::from_counter(1))
        .unwrap()
        .screen;
    assert!(shown.state.rows[0][0].selected);
    assert!(!shown.state.rows[1][0].selected);
}

#[test]
fn dragging_past_the_top_edge_autoscrolls_and_extends_the_selection() {
    let core = Core::new(10);
    let mut scrollback = attached(&core, &["a", "b", "c", "$"]);
    core.serve(&mut scrollback);
    let start = Instant::now();
    press(&mut scrollback, 15.0, 45.0, start);
    scrollback.pointer(PointerEvent::Drag { x: 0.0, y: 0.0 }, GRID, start);
    assert!(scrollback.autoscrolling());
    assert!(scrollback.autoscroll(GRID));
    assert!(scrollback.autoscroll(GRID));
    assert_eq!(presented(&mut scrollback)[0], "line8");
    scrollback.pointer(PointerEvent::Release, GRID, start);
    assert!(!scrollback.autoscrolling());
    let copy = ready(scrollback.copy(SelectionCopyOptions::default()));
    assert_eq!(copy.plain_text.as_ref(), "line8\nline9\na\nb\nc");
}

#[test]
fn the_alternate_screen_has_no_scrollback_to_read() {
    let core = Core::new(100);
    let mut scrollback = attached(&core, &["$", "", "", ""]);
    core.serve(&mut scrollback);
    scrollback.wheel(5);
    let mut alternate = Arc::unwrap_or_clone(screen_of(
        &[("vim", false), ("", false), ("", false), ("", false)],
        true,
    ));
    alternate.state.history = core.history();
    scrollback.screen(Arc::new(alternate));
    assert!(!scrollback.wheel(1));
    assert!(!scrollback.scroll(ScrollbackMovement::Top));
    assert_eq!(presented(&mut scrollback)[0], "vim");
    let shown = scrollback
        .present(PresentationGeneration::from_counter(1))
        .unwrap()
        .screen;
    assert_eq!(shown.state.scrollbar.total_rows, 4);
    scrollback.set_find_query(FindQueryGeneration::from_counter(1), "line".into());
    assert!(scrollback.requests().is_empty());
    let find = scrollback
        .present(PresentationGeneration::from_counter(2))
        .unwrap()
        .screen
        .state
        .find
        .clone()
        .unwrap();
    assert_eq!(
        find.total_matches, 0,
        "history is not searched behind the alternate screen"
    );
}

#[test]
fn an_alternate_screen_width_shrink_revalidates_the_selection_and_drag_anchor() {
    let core = Core::new(2);
    let mut scrollback = attached(&core, &["$", "", "", ""]);
    let mut wide = Arc::unwrap_or_clone(screen_of(
        &[
            ("abcdefgh", false),
            ("ijklmnop", false),
            ("", false),
            ("", false),
        ],
        true,
    ));
    wide.state.history = core.history();
    let mut narrow = wide.clone();
    narrow.state.size.cols = 4;
    narrow.state.rows = wide.state.rows.iter().map(|row| row[..4].into()).collect();
    let wide = Arc::new(wide);
    let narrow = Arc::new(narrow);
    let narrow_grid = Grid { columns: 4, ..GRID };
    let now = Instant::now();

    for already_dragging in [true, false] {
        scrollback.screen(Arc::clone(&wide));
        press(&mut scrollback, 61.0, 5.0, now);
        if already_dragging {
            assert!(scrollback.pointer(PointerEvent::Drag { x: 66.0, y: 25.0 }, GRID, now));
        }
        scrollback.screen(Arc::clone(&narrow));
        let presented = scrollback
            .present(PresentationGeneration::from_counter(2))
            .unwrap()
            .screen;
        assert!(
            !presented
                .state
                .rows
                .iter()
                .flat_map(|row| row.iter())
                .any(|cell| cell.selected)
        );
        assert_eq!(scrollback.accessibility_view().selection, None);
        assert!(!scrollback.pointer(PointerEvent::Drag { x: 15.0, y: 25.0 }, narrow_grid, now));
        assert!(!scrollback.selection_present());
        scrollback.pointer(PointerEvent::Release, narrow_grid, now);
    }
}

#[test]
fn a_refused_or_shortened_page_is_not_asked_for_again_until_history_changes() {
    let mut core = Core::new(1000);
    let mut scrollback = attached(&core, &["$", "", "", ""]);
    scrollback.scroll(ScrollbackMovement::Top);
    let requests = scrollback.requests();
    assert!(!requests.is_empty());
    // The server refuses every page, as for an ended epoch.
    for request in requests {
        scrollback.page(request, None);
    }
    // A hidden Pane receives no frames, so nothing may ask again however often it wakes.
    for _ in 0..10 {
        let again = scrollback.requests();
        assert!(
            again.iter().all(|request| request.start >= 1000 - 200),
            "refused rows were asked for again: {again:?}"
        );
        for request in again {
            scrollback.page(request, None);
        }
    }
    assert!(scrollback.requests().is_empty());
    // Output continues, and the server discarded the oldest rows before the frame reports it:
    // a page starts later than asked.
    core.rows.push(("line1000".into(), false));
    core.oldest = 300;
    scrollback.screen(screen(
        &["$", "", "", ""],
        History {
            oldest: 0,
            ..core.history()
        },
    ));
    let requests = scrollback.requests();
    assert_eq!(requests[0].start, 0, "a new frame allows asking again");
    for request in requests {
        scrollback.page(request, core.answer(request));
    }
    assert_eq!(
        scrollback.cache.history().oldest,
        300,
        "a later page start shows where history begins"
    );
    assert_eq!(presented(&mut scrollback)[0], "line300");
    assert!(
        scrollback
            .requests()
            .iter()
            .all(|request| request.start >= 300),
        "discarded rows are never asked for"
    );
}

#[test]
fn pages_of_an_earlier_connection_count_until_their_replies_settle_them() {
    let core = Core::new(5000);
    let mut scrollback = attached(&core, &["$", "", "", ""]);
    scrollback.set_find_query(FindQueryGeneration::from_counter(1), "line".into());
    let first = scrollback.requests();
    assert_eq!(first.len(), 4);
    // The connection ends and the same Session is presented again.
    scrollback.attach(SESSION);
    scrollback.screen(screen(&["$", "", "", ""], core.history()));
    assert!(
        scrollback.requests().is_empty(),
        "unanswered pages still count toward the limit"
    );
    // The ended link fails each pending request.
    for request in first {
        scrollback.page(request, None);
    }
    assert_eq!(scrollback.requests().len(), 4);
}

#[test]
fn a_copy_survives_unrelated_output_and_follows_rewritten_selected_text() {
    let core = Core::new(0);
    let mut scrollback = attached(&core, &["selected", "other", "", "$"]);
    let start = Instant::now();
    press(&mut scrollback, 0.0, 5.0, start);
    scrollback.pointer(PointerEvent::Drag { x: 79.0, y: 5.0 }, GRID, start);
    scrollback.pointer(PointerEvent::Release, GRID, start);
    let first = ready(scrollback.copy(SelectionCopyOptions::default()));
    assert_eq!(first.plain_text.as_ref(), "selected");
    // Output elsewhere keeps the prepared text.
    scrollback.screen(screen(&["selected", "changed", "", "$"], core.history()));
    let unchanged = ready(scrollback.copy(SelectionCopyOptions::default()));
    assert!(Arc::ptr_eq(&first.plain_text, &unchanged.plain_text));
    // A program rewrites the selected row.
    scrollback.screen(screen(&["replaced", "changed", "", "$"], core.history()));
    let replaced = ready(scrollback.copy(SelectionCopyOptions::default()));
    assert_eq!(replaced.plain_text.as_ref(), "replaced");
}

#[test]
fn requests_the_link_did_not_send_leave_the_in_flight_count_and_are_asked_again() {
    let core = Core::new(5000);
    let mut scrollback = attached(&core, &["$", "", "", ""]);
    scrollback.set_find_query(FindQueryGeneration::from_counter(1), "line".into());
    let first = scrollback.requests();
    assert_eq!(first.len(), 4);
    // The link took the first two and was busy for the rest.
    scrollback.unsent(&first[2..]);
    assert_eq!(
        scrollback.requests(),
        first[2..],
        "unsent rows are asked for again, within the limit"
    );
    // The link closed before taking any of them.
    scrollback.unsent(&first);
    let again = scrollback.requests();
    assert_eq!(again.len(), 4, "no unsent request stays counted");
    assert_eq!(
        again[0].start + u64::from(again[0].rows),
        5000,
        "the rows nearest the screen are asked for again first"
    );
}

#[test]
fn a_scrolled_view_keeps_each_cached_rows_snapshot_between_presents() {
    let mut core = Core::new(100);
    let mut scrollback = attached(&core, &["a", "b", "c", "$"]);
    core.serve(&mut scrollback);
    scrollback.wheel(10);
    let before = scrollback
        .present(PresentationGeneration::from_counter(1))
        .unwrap()
        .screen;
    // Output continues below the view.
    core.rows.push(("a".into(), false));
    scrollback.screen(screen(&["b", "c", "$", "x"], core.history()));
    let after = scrollback
        .present(PresentationGeneration::from_counter(2))
        .unwrap()
        .screen;
    for (old, new) in before.state.rows.iter().zip(after.state.rows.iter()) {
        assert!(Arc::ptr_eq(old, new), "an unchanged row is rebuilt");
    }
    // A Selection marks its rows anew, once.
    let start = Instant::now();
    press(&mut scrollback, 0.0, 5.0, start);
    scrollback.pointer(PointerEvent::Drag { x: 79.0, y: 5.0 }, GRID, start);
    scrollback.pointer(PointerEvent::Release, GRID, start);
    let selected = scrollback
        .present(PresentationGeneration::from_counter(3))
        .unwrap()
        .screen;
    assert!(selected.state.rows[0][0].selected);
    assert!(Arc::ptr_eq(&selected.state.rows[1], &after.state.rows[1]));
    let again = scrollback
        .present(PresentationGeneration::from_counter(4))
        .unwrap()
        .screen;
    assert!(Arc::ptr_eq(&selected.state.rows[0], &again.state.rows[0]));
}

/// Answers requests until none remain, with `answer` deciding each reply, and checks that the
/// cache stays within its limit. Panics when the requests never end.
fn serve_with(
    scrollback: &mut Scrollback,
    mut answer: impl FnMut(PageRequest) -> Option<DecodedPage>,
) -> usize {
    let mut pages = 0;
    for _ in 0..1000 {
        let requests = scrollback.requests();
        if requests.is_empty() {
            return pages;
        }
        for request in requests {
            pages += 1;
            scrollback.page(request, answer(request));
            assert!(scrollback.cache.len() <= MAX_CACHED_ROWS);
        }
    }
    panic!("the requests never settle");
}

#[test]
fn a_copy_larger_than_the_room_left_completes_while_the_view_and_find_need_rows() {
    let core = Core::new(30_000);
    let mut scrollback = attached(&core, &["$ end", "", "", ""]);
    // The view at the oldest row and an open Find take room the copy would need.
    scrollback.scroll(ScrollbackMovement::Top);
    scrollback.set_find_query(FindQueryGeneration::from_counter(1), "line".into());
    serve_with(&mut scrollback, |request| core.answer(request));
    assert!(scrollback.cache.get(0).is_some());
    // Every row copying reads: the newest 10,000 history rows and the screen.
    assert!(scrollback.select(Some(EpochSelection {
        epoch: 1,
        start: (20_000, 0),
        end: (30_000, 4),
    })));
    let mut outcome = scrollback.copy(SelectionCopyOptions::default());
    let pages = serve_with(&mut scrollback, |request| core.answer(request));
    assert!(
        pages > 0,
        "the copy needs rows the cache dropped or never held"
    );
    if outcome == CopyOutcome::Pending {
        assert!(scrollback.copy_settled());
        outcome = scrollback.copy(SelectionCopyOptions::default());
    }
    let copy = ready(outcome);
    let text = copy.plain_text.as_ref();
    // Rows are eight columns wide, so `line20000` reads `line2000`.
    let lines = text.lines().collect::<Vec<_>>();
    assert_eq!(lines.len(), 10_001);
    assert_eq!(lines[..2], ["line2000", "line2000"]);
    assert_eq!(lines[9_999..], ["line2999", "$ end"]);
    // The rows on and next to the view stayed through the copy.
    for line in 0..u64::from(MAX_PAGE_ROWS) + u64::from(ROWS) {
        assert!(
            scrollback.cache.get(line).is_some(),
            "line {line} left the cache"
        );
    }
}

#[test]
fn rows_the_cache_dropped_are_asked_for_again_when_the_view_returns() {
    let core = Core::new(30_000);
    let mut scrollback = attached(&core, &["$", "", "", ""]);
    scrollback.set_find_query(FindQueryGeneration::from_counter(1), "line".into());
    assert!(scrollback.scroll_to(15_000));
    serve_with(&mut scrollback, |request| core.answer(request));
    assert!(scrollback.cache.get(15_000).is_some());
    // Find follows the view to the newest rows and fills the cache, dropping the old view's.
    scrollback.scroll(ScrollbackMovement::Bottom);
    assert!(scrollback.scroll_to(29_000));
    serve_with(&mut scrollback, |request| core.answer(request));
    assert!(scrollback.cache.get(15_000).is_none());
    assert!(scrollback.scroll_to(15_000));
    let requests = scrollback.requests();
    assert!(
        requests.iter().any(
            |request| (request.start..request.start + u64::from(request.rows)).contains(&15_000)
        ),
        "a dropped row in view is asked for again: {requests:?}"
    );
    for request in requests {
        scrollback.page(request, core.answer(request));
    }
    serve_with(&mut scrollback, |request| core.answer(request));
    assert_eq!(presented(&mut scrollback)[0], "line1500");
}

#[test]
fn a_copy_whose_rows_the_server_refuses_fails_and_the_next_copy_asks_again() {
    let core = Core::new(2000);
    let mut scrollback = attached(&core, &["$", "", "", ""]);
    assert!(scrollback.select(Some(EpochSelection {
        epoch: 1,
        start: (100, 0),
        end: (2000, 0),
    })));
    assert_eq!(
        scrollback.copy(SelectionCopyOptions::default()),
        CopyOutcome::Pending
    );
    // The server refuses the first page the copy needs.
    let mut refused = false;
    serve_with(&mut scrollback, |request| {
        if request.start == 100 {
            refused = true;
            None
        } else {
            core.answer(request)
        }
    });
    assert!(refused);
    assert!(scrollback.copy_settled());
    assert_eq!(scrollback.take_settled_copy(), CopyOutcome::Failed);
    // Copying again starts over and asks for the refused rows once more.
    assert_eq!(
        scrollback.copy(SelectionCopyOptions::default()),
        CopyOutcome::Pending
    );
    serve_with(&mut scrollback, |request| core.answer(request));
    assert!(scrollback.copy_settled());
    let copy = ready(scrollback.copy(SelectionCopyOptions::default()));
    assert!(copy.plain_text.starts_with("line100\nline101\n"));
}

/// A soft-wrapped row of seven narrow characters whose wide character did not fit, so its last
/// cell is a spacer head, and the row the character wrapped to.
fn wrapped_wide(first: &str, second: &str) -> (RowSnapshot, RowSnapshot) {
    let mut cells = row(first).to_vec();
    cells[usize::from(COLUMNS) - 1].spacer_head = true;
    (cells.into(), row(second))
}

#[test]
fn a_wide_character_that_wrapped_copies_and_finds_without_a_space() {
    let (head, tail) = wrapped_wide("abcdefg", "界x");
    let mut screen = Arc::unwrap_or_clone(screen_of(
        &[("", true), ("", false), ("", false), ("$", false)],
        false,
    ));
    screen.state.rows = vec![head.clone(), tail.clone(), row(""), row("$")].into();
    let core = Core::new(0);
    screen.state.history = core.history();
    let mut scrollback = Scrollback::default();
    scrollback.attach(SESSION);
    scrollback.screen(Arc::new(screen));
    assert!(scrollback.select(Some(EpochSelection {
        epoch: 1,
        start: (0, 0),
        end: (1, 2),
    })));
    let copy = ready(scrollback.copy(SelectionCopyOptions::default()));
    assert_eq!(copy.plain_text.as_ref(), "abcdefg界x");
    let kept = ready(scrollback.copy(SelectionCopyOptions {
        unwrap_soft_wraps: false,
        ..SelectionCopyOptions::default()
    }));
    assert_eq!(kept.plain_text.as_ref(), "abcdefg\n界x");
    // A cached row keeps its spacer head.
    assert_eq!(CachedRow::new(&head, true).snapshot(), head);
    scrollback.set_find_query(FindQueryGeneration::from_counter(1), "g界".into());
    let find = scrollback
        .present(PresentationGeneration::from_counter(1))
        .unwrap()
        .screen
        .state
        .find
        .clone()
        .unwrap();
    assert_eq!(find.total_matches, 1);
}

#[test]
fn a_pending_copy_fails_when_the_server_discards_rows_it_has_not_read() {
    let mut core = Core::new(2000);
    let mut scrollback = attached(&core, &["$", "", "", ""]);
    assert!(scrollback.select(Some(EpochSelection {
        epoch: 1,
        start: (100, 0),
        end: (160, 0),
    })));
    assert_eq!(
        scrollback.copy(SelectionCopyOptions::default()),
        CopyOutcome::Pending
    );
    // The server discarded rows before 150, so its page starts later than asked.
    core.oldest = 150;
    serve_with(&mut scrollback, |request| core.answer(request));
    assert!(scrollback.copy_settled());
    assert_eq!(scrollback.take_settled_copy(), CopyOutcome::Failed);
    // The next copy reads the Selection as it is now.
    let copy = ready(scrollback.copy(SelectionCopyOptions::default()));
    assert!(copy.plain_text.starts_with("line150\n"));
}

#[test]
fn a_copy_reads_retained_rows_older_than_the_newest_ten_thousand() {
    let core = Core::new(15_000);
    let mut scrollback = attached(&core, &["$", "", "", ""]);
    assert!(scrollback.select(Some(EpochSelection {
        epoch: 1,
        start: (100, 0),
        end: (160, 7),
    })));
    assert_eq!(
        scrollback.copy(SelectionCopyOptions::default()),
        CopyOutcome::Pending
    );
    assert!(serve_with(&mut scrollback, |request| core.answer(request)) > 0);
    assert!(scrollback.copy_settled());
    let copy = ready(scrollback.take_settled_copy());
    assert_eq!(copy.plain_text.lines().count(), 61);
    assert!(copy.plain_text.starts_with("line100\n"));
}

#[test]
fn the_page_above_the_live_screen_stays_while_the_view_shows_the_oldest_rows() {
    let core = Core::new(15_000);
    let mut scrollback = attached(&core, &["$", "", "", ""]);
    serve_with(&mut scrollback, |request| core.answer(request));
    assert!(scrollback.cache.get(14_999).is_some());
    scrollback.scroll(ScrollbackMovement::Top);
    scrollback.set_find_query(FindQueryGeneration::from_counter(1), "line".into());
    serve_with(&mut scrollback, |request| core.answer(request));
    for line in 15_000 - u64::from(MAX_PAGE_ROWS)..15_000 {
        assert!(
            scrollback.cache.get(line).is_some(),
            "line {line} left the cache"
        );
    }
    assert!(scrollback.cache.get(0).is_some());
}

#[test]
fn a_settled_copy_belongs_to_the_selection_it_was_asked_for() {
    let core = Core::new(2000);
    let select = |scrollback: &mut Scrollback, start: u64, end: (u64, u16)| {
        assert!(scrollback.select(Some(EpochSelection {
            epoch: 1,
            start: (start, 0),
            end,
        })));
    };
    // A Selection made before the copy settles ends it with nothing to copy.
    let mut scrollback = attached(&core, &["$ end", "", "", ""]);
    select(&mut scrollback, 100, (110, 7));
    assert_eq!(
        scrollback.copy(SelectionCopyOptions::default()),
        CopyOutcome::Pending
    );
    select(&mut scrollback, 2000, (2000, 4));
    assert!(scrollback.copy_settled());
    assert_eq!(scrollback.take_settled_copy(), CopyOutcome::Nothing);
    assert!(
        scrollback
            .requests()
            .iter()
            .all(|request| request.start >= 1000)
    );

    // Once settled, the copy is taken as it completed, whatever changes after.
    let mut scrollback = attached(&core, &["$ end", "", "", ""]);
    select(&mut scrollback, 100, (110, 7));
    assert_eq!(
        scrollback.copy(SelectionCopyOptions::default()),
        CopyOutcome::Pending
    );
    serve_with(&mut scrollback, |request| core.answer(request));
    assert!(scrollback.copy_settled());
    select(&mut scrollback, 2000, (2000, 4));
    let copy = ready(scrollback.take_settled_copy());
    assert!(copy.plain_text.starts_with("line100\n"));
    assert_eq!(scrollback.take_settled_copy(), CopyOutcome::Nothing);
}

#[test]
fn a_pending_copy_of_blank_rows_settles_with_nothing_to_copy() {
    let mut core = Core::new(200);
    for row in &mut core.rows[50..60] {
        row.0.clear();
    }
    let mut scrollback = attached(&core, &["$", "", "", ""]);
    assert!(scrollback.select(Some(EpochSelection {
        epoch: 1,
        start: (50, 0),
        end: (59, 7),
    })));
    assert_eq!(
        scrollback.copy(SelectionCopyOptions::default()),
        CopyOutcome::Pending
    );
    serve_with(&mut scrollback, |request| core.answer(request));
    assert!(scrollback.copy_settled());
    assert_eq!(scrollback.take_settled_copy(), CopyOutcome::Nothing);
}

#[test]
fn a_fresh_copy_reads_the_selection_as_narrowed_after_rows_left() {
    let mut core = Core::new(2000);
    let mut scrollback = attached(&core, &["$", "", "", ""]);
    assert!(scrollback.select(Some(EpochSelection {
        epoch: 1,
        start: (100, 0),
        end: (160, 7),
    })));
    assert_eq!(
        scrollback.copy(SelectionCopyOptions::default()),
        CopyOutcome::Pending
    );
    serve_with(&mut scrollback, |request| core.answer(request));
    assert!(scrollback.copy_settled());
    assert!(
        ready(scrollback.take_settled_copy())
            .plain_text
            .starts_with("line100\n")
    );
    // Core discards rows before 150; the next frame narrows the Selection.
    core.oldest = 150;
    scrollback.screen(screen(&["$", "", "", ""], core.history()));
    let copy = ready(scrollback.copy(SelectionCopyOptions::default()));
    assert!(
        copy.plain_text.starts_with("line150\n"),
        "{:?}",
        copy.plain_text
    );
}

#[test]
fn a_pending_copy_fails_when_its_history_ends() {
    let core = Core::new(2000);
    let mut scrollback = attached(&core, &["$", "", "", ""]);
    assert!(scrollback.select(Some(EpochSelection {
        epoch: 1,
        start: (100, 0),
        end: (2000, 0),
    })));
    assert_eq!(
        scrollback.copy(SelectionCopyOptions::default()),
        CopyOutcome::Pending
    );
    let mut history = core.history();
    history.epoch += 1;
    scrollback.screen(screen(&["$", "", "", ""], history));
    assert!(scrollback.copy_settled());
    assert_eq!(scrollback.take_settled_copy(), CopyOutcome::Failed);
    assert!(!scrollback.copy_settled());
}

#[test]
fn a_settled_copy_survives_a_new_history_before_it_is_taken() {
    let core = Core::new(2000);
    let mut scrollback = attached(&core, &["$", "", "", ""]);
    assert!(scrollback.select(Some(EpochSelection {
        epoch: 1,
        start: (100, 0),
        end: (110, 7),
    })));
    assert_eq!(
        scrollback.copy(SelectionCopyOptions::default()),
        CopyOutcome::Pending
    );
    serve_with(&mut scrollback, |request| core.answer(request));
    assert!(scrollback.copy_settled());
    let mut history = core.history();
    history.epoch += 1;
    scrollback.screen(screen(&["$", "", "", ""], history));
    let copy = ready(scrollback.take_settled_copy());
    assert!(copy.plain_text.starts_with("line100\n"));
}

#[test]
fn a_copy_after_a_reconnect_asks_the_new_connection_for_its_rows() {
    let core = Core::new(2000);
    let mut scrollback = attached(&core, &["$", "", "", ""]);
    assert!(scrollback.select(Some(EpochSelection {
        epoch: 1,
        start: (100, 0),
        end: (110, 7),
    })));
    assert_eq!(
        scrollback.copy(SelectionCopyOptions::default()),
        CopyOutcome::Pending
    );
    let abandoned = scrollback.requests();
    assert!(!abandoned.is_empty());
    // The link ends; its pending requests fail as their replies settle.
    scrollback.disconnect();
    for request in abandoned {
        scrollback.page(request, None);
    }
    assert!(!scrollback.copy_settled());
    scrollback.attach(SESSION);
    scrollback.screen(screen(&["$", "", "", ""], core.history()));
    assert_eq!(
        scrollback.copy(SelectionCopyOptions::default()),
        CopyOutcome::Pending
    );
    let requests = scrollback.requests();
    assert!(
        requests
            .iter()
            .any(|request| request.start <= 100 && 100 < request.start + u64::from(request.rows)),
        "the rows the ended link left are asked for again"
    );
    for request in requests {
        scrollback.page(request, core.answer(request));
    }
    serve_with(&mut scrollback, |request| core.answer(request));
    assert!(scrollback.copy_settled());
    assert!(
        ready(scrollback.take_settled_copy())
            .plain_text
            .starts_with("line100\n")
    );
}

#[test]
fn a_refusal_fails_a_pending_copy_even_when_new_history_follows() {
    let mut core = Core::new(2000);
    let mut scrollback = attached(&core, &["$", "", "", ""]);
    assert!(scrollback.select(Some(EpochSelection {
        epoch: 1,
        start: (100, 0),
        end: (110, 7),
    })));
    assert_eq!(
        scrollback.copy(SelectionCopyOptions::default()),
        CopyOutcome::Pending
    );
    for request in scrollback.requests() {
        let refuse = request.start <= 100 && 100 < request.start + u64::from(request.rows);
        scrollback.page(request, (!refuse).then(|| core.answer(request)).flatten());
    }
    // Output arrives before the worker asks whether the copy settled.
    core.rows.push(("more".into(), false));
    scrollback.screen(screen(&["$", "", "", ""], core.history()));
    assert!(scrollback.copy_settled());
    assert_eq!(scrollback.take_settled_copy(), CopyOutcome::Failed);
}

#[test]
fn the_rows_in_view_are_asked_for_before_a_pending_copys() {
    let core = Core::new(30_000);
    let mut scrollback = attached(&core, &["$", "", "", ""]);
    assert!(scrollback.select(Some(EpochSelection {
        epoch: 1,
        start: (20_000, 0),
        end: (29_999, 7),
    })));
    assert_eq!(
        scrollback.copy(SelectionCopyOptions::default()),
        CopyOutcome::Pending
    );
    assert!(scrollback.scroll_to(5_000));
    let requests = scrollback.requests();
    assert!(
        requests.iter().any(
            |request| (request.start..request.start + u64::from(request.rows)).contains(&5_000)
        ),
        "{requests:?}"
    );
}

#[test]
fn a_new_copy_request_drops_a_settled_copy_nobody_took() {
    let core = Core::new(2000);
    let mut scrollback = attached(&core, &["$", "", "", ""]);
    assert!(scrollback.select(Some(EpochSelection {
        epoch: 1,
        start: (100, 0),
        end: (110, 7),
    })));
    assert_eq!(
        scrollback.copy(SelectionCopyOptions::default()),
        CopyOutcome::Pending
    );
    serve_with(&mut scrollback, |request| core.answer(request));
    assert!(scrollback.copy_settled());
    assert!(scrollback.select(None));
    assert_eq!(
        scrollback.copy(SelectionCopyOptions::default()),
        CopyOutcome::Nothing
    );
    assert_eq!(scrollback.take_settled_copy(), CopyOutcome::Nothing);
}
