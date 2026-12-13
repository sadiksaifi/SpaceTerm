use super::tests::{attach, command, host, size};
use super::*;
use crate::terminal::accessibility::{
    AccessibilityCell, AccessibilityRowUpdate, AccessibilitySelectionRefs, AccessibilityUpdate,
    TerminalAccessibilityState,
};
use pane::accessibility as wire;
use spaceterm_core::connection::outbox::{Outbox, SemanticEncoding, SemanticTicket, Semantics};
use spaceterm_core::protocol::frame::Assembler;
use spaceterm_core::protocol::{AccessibilityMessage, Channel, CoreMessage, RawFrame, limits};
use std::collections::HashMap;
use std::ops::Range;
use std::time::Instant;

/// One row as a client retains it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Row {
    revision: u64,
    soft_wrapped: bool,
    text: String,
    /// Each cell's columns and byte range in `text`.
    cells: Vec<(Range<u16>, Range<usize>)>,
}

/// A row identity as a map key.
type Key = (bool, u64, u64, u16);

fn key(id: &wire::RowId) -> Key {
    (
        id.screen == wire::Screen::Alternate,
        id.screen_generation,
        id.node_serial,
        id.page_row,
    )
}

/// A client's view of one channel's semantics, applied from pushed messages as ADR 0062 says a
/// client applies them, with the checks a client makes.
#[derive(Clone, Debug, Default)]
struct Client {
    applied: Option<u64>,
    screen: Option<(wire::Screen, u64)>,
    topology: Vec<wire::RowId>,
    rows: HashMap<Key, Row>,
    tail: Option<wire::Tail>,
    staged: Option<Box<Staged>>,
}

/// A revision a client stages until its tail: its header, the document it builds and the row
/// fragment that continues into the next message.
#[derive(Clone, Debug)]
struct Staged {
    header: wire::Header,
    document: Client,
    fragment: Option<(u32, Row)>,
    /// The revision's messages and splices so far.
    messages: usize,
    splices: usize,
}

impl Client {
    /// Applies one message. Returns whether it completed a revision.
    fn apply(&mut self, update: wire::Update) -> bool {
        update.validate().expect("a message within its bounds");
        if self.staged.is_none() {
            let start = match update.header.base {
                None => Self::default(),
                Some(base) => {
                    assert_eq!(
                        Some(base),
                        self.applied,
                        "a delta applies to the applied revision"
                    );
                    self.clone()
                }
            };
            self.staged = Some(Box::new(Staged {
                header: update.header,
                document: start,
                fragment: None,
                messages: 0,
                splices: 0,
            }));
        }
        let Staged {
            header,
            document,
            fragment,
            messages,
            splices,
        } = &mut **self.staged.as_mut().expect("staged above");
        assert_eq!(*header, update.header, "every message repeats the header");
        *messages += 1;
        *splices += update.splices.len();
        assert!(
            *messages <= wire::MAX_REVISION_MESSAGES,
            "{messages} messages"
        );
        assert!(
            *splices <= wire::MAX_PLANNED_SPLICES + *messages,
            "{splices} splices in {messages} messages"
        );
        let header = *header;
        for splice in update.splices {
            let at = splice.at as usize;
            let ids = splice.insert.iter().flat_map(|run| {
                (0..run.count).map(move |offset| wire::RowId {
                    screen: header.screen,
                    screen_generation: header.screen_generation,
                    node_serial: run.node_serial,
                    page_row: run.page_row + offset,
                })
            });
            document
                .topology
                .splice(at..at + splice.remove as usize, ids.collect::<Vec<_>>());
            assert!(
                document.topology.len() <= wire::MAX_TOPOLOGY_ROWS as usize,
                "{} rows after a splice",
                document.topology.len()
            );
        }
        for row in update.rows {
            let mut whole = match fragment.take() {
                Some((line, mut joined)) => {
                    assert_eq!(line, row.line, "a fragment continues its line");
                    let offset = joined.text.len();
                    joined.text.push_str(&row.text);
                    joined.cells.extend(row.cells().map(|(columns, bytes)| {
                        (columns, bytes.start + offset..bytes.end + offset)
                    }));
                    joined
                }
                None => Row {
                    revision: row.revision,
                    soft_wrapped: row.soft_wrapped,
                    text: row.text.clone(),
                    cells: row.cells().collect(),
                },
            };
            whole.revision = row.revision;
            if row.continues {
                *fragment = Some((row.line, whole));
            } else {
                let id = key(&document.topology[row.line as usize]);
                document.rows.insert(id, whole);
            }
        }
        let Some(tail) = update.tail else {
            return false;
        };
        assert!(fragment.is_none(), "no fragment continues past the tail");
        let mut document = std::mem::take(document);
        let present: std::collections::HashSet<_> = document.topology.iter().map(key).collect();
        document.rows.retain(|id, _| present.contains(id));
        assert_eq!(
            document.rows.len(),
            document.topology.len(),
            "every row of the topology has contents"
        );
        let lines = document.topology.len() as u32;
        assert!(tail.visible_lines.end <= lines);
        assert!(tail.cursor.is_none_or(|cursor| cursor.line < lines));
        document.applied = Some(header.revision);
        document.screen = Some((header.screen, header.screen_generation));
        document.tail = Some(tail);
        document.staged = None;
        *self = document;
        true
    }

    /// Applies every message of one revision.
    fn revision(&mut self, updates: Vec<wire::Update>) {
        let count = updates.len();
        for (index, update) in updates.into_iter().enumerate() {
            assert_eq!(self.apply(update), index + 1 == count);
        }
    }

    fn texts(&self) -> impl Iterator<Item = &str> {
        self.topology
            .iter()
            .map(|id| self.rows[&key(id)].text.as_str())
    }

    fn line(&self, text: &str) -> Option<usize> {
        self.texts().position(|row| row.contains(text))
    }

    /// Asserts that this client presents exactly `model`.
    fn assert_presents(&self, model: &TerminalAccessibilityModel) {
        let rows: Vec<_> = model.rows().collect();
        assert_eq!(self.topology.len(), rows.len(), "row count");
        for (line, (id, row)) in self.topology.iter().zip(&rows).enumerate() {
            assert_eq!(*id, wire_id(row.id), "row id at line {line}");
            let held = &self.rows[&key(id)];
            assert_eq!(held.revision, row.revision, "revision at line {line}");
            assert_eq!(held.soft_wrapped, row.soft_wrapped, "wrap at line {line}");
            assert_eq!(held.text, row.text, "text at line {line}");
            let mut offset = 0;
            let cells: Vec<_> = row
                .cells()
                .map(|cell| {
                    let start = offset;
                    offset += cell.text.len();
                    (cell.columns, start..offset)
                })
                .collect();
            assert_eq!(held.cells, cells, "cells at line {line}");
        }
        assert_eq!(self.tail, Some(accessibility_tail(model)));
    }
}

fn wire_id(id: AccessibilityRowId) -> wire::RowId {
    wire::RowId {
        screen: match id.screen {
            AccessibilityScreen::Primary => wire::Screen::Primary,
            AccessibilityScreen::Alternate => wire::Screen::Alternate,
        },
        screen_generation: id.screen_generation as u64,
        node_serial: id.node_serial,
        page_row: id.page_row,
    }
}

/// The tail a client expects for `model`, from the row identities its Selection names.
fn accessibility_tail(model: &TerminalAccessibilityModel) -> wire::Tail {
    let line_of = |reference: AccessibilityCellRef| {
        model
            .rows()
            .position(|row| row.id == reference.row)
            .map(|line| wire::Point {
                line: line as u32,
                column: reference.column,
            })
    };
    let visible = model.visible_lines();
    wire::Tail {
        visible_lines: visible.start as u32..visible.end as u32,
        cursor: model.cursor_cell().map(|(line, column)| wire::Point {
            line: line as u32,
            column,
        }),
        selection: model.selection_refs().map(|refs| wire::Selection {
            start: line_of(refs.start).unwrap(),
            end: line_of(refs.end).unwrap(),
            rectangle: refs.rectangle,
        }),
        origin: model.origin().map(|origin| wire::Origin {
            epoch: origin.epoch,
            first: origin.first,
        }),
    }
}

fn ticket(revision: u64, base: Option<u64>) -> SemanticTicket {
    SemanticTicket {
        demand_generation: 1,
        revision,
        base,
    }
}

/// Every message of `model` encoded as one revision against `base`.
fn encode(model: &Arc<dyn Semantics>, base: Option<&Arc<dyn Semantics>>) -> Vec<wire::Update> {
    let ticket = ticket(model.revision(), base.map(|base| base.revision()));
    let Some(mut encoding) = Arc::clone(model).encode(ticket, base.cloned()) else {
        return Vec::new();
    };
    let mut updates = Vec::new();
    loop {
        let update = encoding.next();
        let last = update.tail.is_some();
        updates.push(update);
        if last {
            return updates;
        }
    }
}

/// The wire bytes of a revision's messages on channel `u32::MAX`, the widest.
fn wire_bytes(updates: &[wire::Update]) -> usize {
    updates
        .iter()
        .map(|update| {
            let message = CoreMessage::Accessibility(Box::new(AccessibilityMessage {
                channel: Channel(u32::MAX),
                update: update.clone(),
            }));
            spaceterm_core::protocol::frame::encode_core(&message)
                .unwrap()
                .bytes()
        })
        .sum()
}

/// A Pane's revisions as its channel is handed them, one per model.
struct Revisions(accessibility::Accessibility);

impl Revisions {
    fn new() -> Self {
        let mut state = accessibility::Accessibility::new(Arc::default());
        state.start();
        Self(state)
    }

    /// The model as the channel's next revision, or `None` when it did not advance it.
    fn next(&mut self, model: Arc<TerminalAccessibilityModel>) -> Option<Arc<dyn Semantics>> {
        self.0.update(model);
        self.0.take_changed()
    }
}

/// Builds models the way the Terminal Session does, from emulator deltas.
struct Terminal {
    state: TerminalAccessibilityState,
    revision: u64,
}

fn row_id(line: usize) -> AccessibilityRowId {
    // A page node holds 100 rows, so a topology is a few runs.
    AccessibilityRowId {
        screen: AccessibilityScreen::Primary,
        screen_generation: 0,
        node_serial: line as u64 / 100 + 1,
        page_row: (line % 100) as u16,
    }
}

fn ascii(id: AccessibilityRowId, revision: u64, text: &str) -> AccessibilityRowUpdate {
    AccessibilityRowUpdate {
        id,
        revision,
        soft_wrapped: false,
        cells: text
            .chars()
            .enumerate()
            .map(|(column, character)| {
                AccessibilityCell::at_column(character.to_string(), column as u16, 1)
            })
            .collect(),
    }
}

impl Terminal {
    fn new() -> Self {
        Self {
            state: TerminalAccessibilityState::default(),
            revision: 0,
        }
    }

    /// Applies a complete delta and returns the model it publishes.
    fn apply(
        &mut self,
        topology: Option<Vec<AccessibilityRowId>>,
        changed_rows: Vec<AccessibilityRowUpdate>,
        visible_lines: Range<usize>,
        cursor: Option<AccessibilityCellRef>,
        selection: Option<AccessibilitySelectionRefs>,
    ) -> Arc<TerminalAccessibilityModel> {
        self.revision += 1;
        self.state
            .apply(
                AccessibilityUpdate {
                    revision: self.revision,
                    screen: AccessibilityScreen::Primary,
                    screen_generation: 0,
                    complete: true,
                    more: false,
                    topology,
                    visible_lines,
                    cursor,
                    selection,
                    changed_rows,
                },
                PresentationGeneration::default(),
            )
            .expect("the delta changes the model")
    }

    /// `rows` rows of `columns` ASCII characters each.
    fn history(&mut self, rows: usize, columns: usize) -> Arc<TerminalAccessibilityModel> {
        let ids: Vec<_> = (0..rows).map(row_id).collect();
        let changed = ids
            .iter()
            .enumerate()
            .map(|(line, id)| {
                let text: String = format!("row {line:05} ")
                    .chars()
                    .cycle()
                    .take(columns)
                    .collect();
                ascii(*id, 1, &text)
            })
            .collect();
        self.apply(Some(ids), changed, rows - 24..rows, None, None)
    }
}

fn cell(id: AccessibilityRowId, column: u16) -> AccessibilityCellRef {
    AccessibilityCellRef {
        row: id,
        row_revision: 1,
        column,
    }
}

/// A cursor move, a Selection or a scroll each advance the revision, and each travels as a tail
/// alone, under 256 bytes at 10,000 rows on the widest channel.
#[test]
fn a_cursor_selection_or_scroll_only_revision_at_ten_thousand_rows_is_a_small_tail() {
    let mut terminal = Terminal::new();
    let mut revisions = Revisions::new();
    let history = terminal.history(10_000, 80);
    let base = revisions.next(history).unwrap();
    let mut client = Client::default();
    client.revision(encode(&base, None));

    let last = row_id(9_999);
    let moves = [
        (9_976..10_000, Some(cell(last, 7)), None),
        (
            9_976..10_000,
            Some(cell(last, 7)),
            Some(AccessibilitySelectionRefs {
                start: cell(row_id(17), 3),
                end: cell(row_id(9_998), 40),
                rectangle: false,
            }),
        ),
        (100..124, Some(cell(last, 7)), None),
    ];
    let mut base = base;
    for (visible, cursor, selection) in moves {
        let model = terminal.apply(None, Vec::new(), visible, cursor, selection);
        let revision = revisions
            .next(Arc::clone(&model))
            .expect("a tail-only change advances the revision");
        let updates = encode(&revision, Some(&base));
        assert_eq!(updates.len(), 1);
        assert!(updates[0].splices.is_empty(), "no topology");
        assert!(updates[0].rows.is_empty(), "no rows");
        let bytes = wire_bytes(&updates);
        assert!(bytes < 256, "{bytes} B");
        client.revision(updates);
        client.assert_presents(&model);
        base = revision;
    }
}

/// The threads a model's encoding ran on, against the thread that writes the connection.
struct Threads {
    io: std::thread::ThreadId,
    calls: std::sync::atomic::AtomicUsize,
    elsewhere: std::sync::atomic::AtomicUsize,
}

impl Threads {
    /// Watches encodings for the calling thread, which writes the connection.
    fn here() -> Arc<Self> {
        Arc::new(Self {
            io: std::thread::current().id(),
            calls: Default::default(),
            elsewhere: Default::default(),
        })
    }

    fn note(&self) {
        use std::sync::atomic::Ordering::Relaxed;
        self.calls.fetch_add(1, Relaxed);
        if std::thread::current().id() != self.io {
            self.elsewhere.fetch_add(1, Relaxed);
        }
    }

    /// Asserts that at least `steps` encoding steps ran, all on the writing thread.
    fn ran_on_the_writing_thread(&self, steps: usize) {
        use std::sync::atomic::Ordering::Relaxed;
        assert!(self.calls.load(Relaxed) >= steps);
        assert_eq!(
            self.elsewhere.load(Relaxed),
            0,
            "every encoding step runs on the writing thread"
        );
    }

    /// `model` as the outbox receives it, noting the thread of every encoding step.
    fn watch(self: &Arc<Self>, model: Arc<dyn Semantics>) -> Arc<dyn Semantics> {
        Arc::new(Watched {
            model,
            threads: Arc::clone(self),
        })
    }
}

struct Watched {
    model: Arc<dyn Semantics>,
    threads: Arc<Threads>,
}

impl Semantics for Watched {
    fn revision(&self) -> u64 {
        self.model.revision()
    }

    fn encode(
        self: Arc<Self>,
        ticket: SemanticTicket,
        base: Option<Arc<dyn Semantics>>,
    ) -> Option<Box<dyn SemanticEncoding>> {
        self.threads.note();
        let encoding = Arc::clone(&self.model).encode(ticket, base)?;
        Some(Box::new(WatchedEncoding {
            encoding,
            threads: Arc::clone(&self.threads),
        }))
    }
}

struct WatchedEncoding {
    encoding: Box<dyn SemanticEncoding>,
    threads: Arc<Threads>,
}

impl SemanticEncoding for WatchedEncoding {
    fn next(&mut self) -> wire::Update {
        self.threads.note();
        self.encoding.next()
    }
}

/// A complete 10,000 by 80 document leaves the outbox one bounded message per I/O turn, encoded
/// on the thread that writes it. The bytes that thread holds from the encoder, net of what it
/// frees, peak under twice the encoded size and fall back once each message is written, once the
/// revision is written, and once demand or the channel ends in the middle of a revision.
#[test]
fn a_complete_ten_thousand_by_eighty_document_is_written_one_bounded_message_per_turn() {
    use crate::terminal::testing::LiveBytes;
    let model = Terminal::new().history(10_000, 80);
    let mut revisions = Revisions::new();
    let threads = Threads::here();
    let channel = Channel(u32::MAX);
    let outbox = Outbox::new(Arc::new(|| {}), spaceterm_core::protocol::version::WORK);
    outbox.open(channel).unwrap();
    let mut io = LiveBytes::default();
    let mut demand = |io: &mut LiveBytes, generation| {
        revisions.0.start();
        let semantics = threads.watch(revisions.next(Arc::clone(&model)).unwrap());
        io.measure(|| {
            outbox.start_semantics(channel, generation).unwrap();
            outbox.semantics(channel, semantics).unwrap();
        });
    };
    // What a turn leaves behind: the revision's position, its packer's unfinished message and
    // the messages its last item completed, never a written one.
    let between_turns = 2 * wire::UPDATE_TARGET_BYTES as isize;

    demand(&mut io, 1);
    let mut assembler = Assembler::default();
    let mut client = Client::default();
    let (mut encoded, mut turns) = (0, 0);
    while let Some((frame, _)) = io.measure(|| outbox.next_frame()) {
        turns += 1;
        encoded += frame.len();
        assert!(frame.len() <= wire::UPDATE_TARGET_BYTES + limits::HEADER_BYTES);
        let Some(CoreMessage::Accessibility(message)) =
            assembler.core(RawFrame::parse(&frame).unwrap()).unwrap()
        else {
            panic!("one semantic message per frame")
        };
        io.measure(|| drop(frame));
        assert!(
            io.live() < between_turns,
            "{} B held after turn {turns}",
            io.live()
        );
        client.apply(message.update);
    }
    client.assert_presents(&model);
    threads.ran_on_the_writing_thread(turns);
    assert!(encoded < 1_200_000, "{encoded} B");
    assert!(turns > 20, "{turns} messages");
    assert!(
        io.peak() < 2 * encoded as isize,
        "peak {} B of {encoded} B",
        io.peak()
    );
    assert!(
        io.peak() < 8 * wire::UPDATE_TARGET_BYTES as isize,
        "peak {} B, whatever the document's size",
        io.peak()
    );
    // The revision waits for its acknowledgement holding its model, not its messages.
    let written = io.live();
    assert!(written < 4096, "{written} B held after the tail");

    // Ending demand, then closing the channel, in the middle of a revision.
    for (generation, end) in [
        (2, Outbox::end_semantics as fn(&Outbox, Channel)),
        (3, Outbox::close),
    ] {
        demand(&mut io, generation);
        for _ in 0..3 {
            let (frame, _) = io.measure(|| outbox.next_frame()).unwrap();
            io.measure(|| drop(frame));
        }
        assert!(
            io.live() > written + 512,
            "the unfinished revision holds its encoder"
        );
        io.measure(|| end(&outbox, channel));
        assert!(
            io.live() < written + 128,
            "{} B held after generation {generation} ended",
            io.live()
        );
    }

    threads.ran_on_the_writing_thread(turns);
}

/// Scrollback that trims at the top while output appends at the bottom sends two small splices
/// and the new and changed rows, not the history in between.
#[test]
fn scrolling_history_sends_only_trimmed_and_appended_rows() {
    let mut terminal = Terminal::new();
    let mut revisions = Revisions::new();
    let history = terminal.history(1_000, 80);
    let base = revisions.next(Arc::clone(&history)).unwrap();
    let mut client = Client::default();
    client.revision(encode(&base, None));

    let ids: Vec<_> = (5..1_005).map(row_id).collect();
    let mut changed: Vec<_> = (1_000..1_005)
        .map(|line| ascii(row_id(line), 1, &format!("appended {line}")))
        .collect();
    changed.push(ascii(row_id(999), 2, "the old last row, edited"));
    let scrolled = terminal.apply(Some(ids), changed, 976..1_000, None, None);
    let revision = revisions.next(Arc::clone(&scrolled)).unwrap();
    let updates = encode(&revision, Some(&base));

    let splices: Vec<_> = updates
        .iter()
        .flat_map(|update| &update.splices)
        .map(|splice| (splice.at, splice.remove, splice.insert.len()))
        .collect();
    assert_eq!(splices, [(0, 5, 0), (995, 0, 1)]);
    let lines: Vec<_> = updates
        .iter()
        .flat_map(|update| &update.rows)
        .map(|row| row.line)
        .collect();
    assert_eq!(lines, [994, 995, 996, 997, 998, 999]);
    client.revision(updates);
    client.assert_presents(&scrolled);
}

/// Rows that each sit alone in their page node, so every row is its own run.
fn scattered(lines: Range<usize>, node: u64) -> Vec<AccessibilityRowId> {
    lines
        .map(|line| AccessibilityRowId {
            screen: AccessibilityScreen::Primary,
            screen_generation: 0,
            node_serial: node + line as u64,
            page_row: 0,
        })
        .collect()
}

/// A complete document at the client's topology bound, and deltas whose plans take every kind of
/// splice the planner makes, each continuing across many messages because every row is its own
/// run, reach the client within its bounds on splices, messages and topology rows.
#[test]
fn revisions_at_the_planner_bounds_stay_within_the_clients_bounds() {
    let most = wire::MAX_TOPOLOGY_ROWS as usize;
    let mut terminal = Terminal::new();
    let mut revisions = Revisions::new();
    let mut client = Client::default();
    let mut deliver = |terminal: &mut Terminal,
                       client: &mut Client,
                       base: Option<&Arc<dyn Semantics>>,
                       ids: Vec<AccessibilityRowId>,
                       changed: Vec<AccessibilityRowUpdate>| {
        let rows = ids.len();
        let model = terminal.apply(Some(ids), changed, rows - 1..rows, None, None);
        let revision = revisions.next(Arc::clone(&model)).unwrap();
        let updates = encode(&revision, base);
        let splices = updates
            .iter()
            .map(|update| update.splices.len())
            .sum::<usize>();
        assert!(
            splices > 2 * updates.len().min(4),
            "{splices} splices in {} messages continue across messages",
            updates.len()
        );
        client.revision(updates);
        client.assert_presents(&model);
        revision
    };
    let row = |id, revision| ascii(id, revision, "x");

    let ids = scattered(0..most, 1);
    let changed = ids.iter().map(|id| row(*id, 1)).collect();
    let complete = deliver(&mut terminal, &mut client, None, ids.clone(), changed);

    // Scrollback trims a quarter at the top and new rows replace the rest below a kept stretch.
    let quarter = most / 4;
    let mut trimmed = ids[quarter..2 * quarter].to_vec();
    let fresh = scattered(0..most - trimmed.len(), 1 << 32);
    trimmed.extend(&fresh);
    let changed = fresh.iter().map(|id| row(*id, 1)).collect();
    let trim = deliver(
        &mut terminal,
        &mut client,
        Some(&complete),
        trimmed.clone(),
        changed,
    );

    // Rows join before the first old one, then new rows replace the rest. Inserting the joined
    // rows before removing the rest would pass the topology bound between the splices.
    let joined = scattered(0..quarter, 2 << 32);
    let mut grown = joined.clone();
    grown.extend(&trimmed[..quarter]);
    let replaced = scattered(0..most - grown.len(), 3 << 32);
    grown.extend(&replaced);
    let changed = joined
        .iter()
        .chain(&replaced)
        .map(|id| row(*id, 1))
        .collect();
    deliver(&mut terminal, &mut client, Some(&trim), grown, changed);
}

/// Each kind of change reaches a client as a delta that reproduces the new model exactly: rows
/// inserted and removed in the middle, a row edited in place, wide and combining cells, the
/// longest graphemes, and a switch to another screen generation.
#[test]
fn deltas_reproduce_every_kind_of_change() {
    let mut terminal = Terminal::new();
    let mut revisions = Revisions::new();
    let first = terminal.history(300, 40);
    let mut base = revisions.next(Arc::clone(&first)).unwrap();
    let mut client = Client::default();
    client.revision(encode(&base, None));

    let longest = format!("e{}", "\u{0301}".repeat(64));
    let wide = |id, revision| AccessibilityRowUpdate {
        id,
        revision,
        soft_wrapped: true,
        cells: vec![
            AccessibilityCell::at_column("界", 0, 2),
            AccessibilityCell::at_column("A\u{301}", 2, 1),
            AccessibilityCell::at_column("😀", 3, 2),
            AccessibilityCell::at_column(longest.as_str(), 5, 1),
        ],
    };
    let inserted = AccessibilityRowId {
        node_serial: 900,
        ..row_id(0)
    };
    let mut middle: Vec<_> = (0..300).map(row_id).collect();
    middle.splice(120..130, [inserted]);
    let changes: Vec<(Option<Vec<AccessibilityRowId>>, Vec<AccessibilityRowUpdate>)> = vec![
        (Some(middle.clone()), vec![wide(inserted, 1)]),
        (None, vec![ascii(row_id(5), 2, "edited in place")]),
        (None, vec![wide(row_id(6), 2)]),
        (
            Some((0..300).map(row_id).collect()),
            (120..130)
                .map(|line| ascii(row_id(line), 3, "back again"))
                .collect(),
        ),
    ];
    for (topology, rows) in changes {
        let model = terminal.apply(topology, rows, 0..24, Some(cell(row_id(3), 1)), None);
        let revision = revisions.next(Arc::clone(&model)).unwrap();
        client.revision(encode(&revision, Some(&base)));
        client.assert_presents(&model);
        base = revision;
    }

    // Empty soft-wrapped rows all start at one UTF-16 offset, so only their identities tell them
    // apart. A Selection from the first of them keeps both endpoints.
    let empty = (10..15)
        .map(|line| AccessibilityRowUpdate {
            id: row_id(line),
            revision: 5,
            soft_wrapped: true,
            cells: Vec::new(),
        })
        .collect();
    let endpoint = |line, row_revision| AccessibilityCellRef {
        row: row_id(line),
        row_revision,
        column: 0,
    };
    let selected = AccessibilitySelectionRefs {
        start: endpoint(10, 5),
        end: endpoint(15, 1),
        rectangle: false,
    };
    let model = terminal.apply(None, empty, 0..24, None, Some(selected));
    assert!(
        model.selection_refs().is_some(),
        "the model keeps the Selection"
    );
    let revision = revisions.next(Arc::clone(&model)).unwrap();
    client.revision(encode(&revision, Some(&base)));
    client.assert_presents(&model);
    base = revision;

    // Long rows of the longest graphemes travel as fragments across messages, losslessly.
    let long: Vec<_> = (0..512)
        .map(|column| AccessibilityCell::at_column(longest.as_str(), column, 1))
        .collect();
    let model = terminal.apply(
        None,
        vec![AccessibilityRowUpdate {
            id: row_id(7),
            revision: 4,
            soft_wrapped: false,
            cells: long,
        }],
        0..24,
        None,
        None,
    );
    let revision = revisions.next(Arc::clone(&model)).unwrap();
    let updates = encode(&revision, Some(&base));
    assert!(updates.len() > 1, "the row crosses messages");
    client.revision(updates);
    client.assert_presents(&model);
    base = revision;

    // Another screen generation shares no row identity, so its document replaces the old.
    let mut alternate = TerminalAccessibilityState::default();
    let ids: Vec<_> = (0..30)
        .map(|line| AccessibilityRowId {
            screen: AccessibilityScreen::Alternate,
            screen_generation: 1,
            ..row_id(line)
        })
        .collect();
    let model = alternate
        .apply(
            AccessibilityUpdate {
                revision: 1,
                screen: AccessibilityScreen::Alternate,
                screen_generation: 1,
                complete: true,
                more: false,
                topology: Some(ids.clone()),
                visible_lines: 0..24,
                cursor: None,
                selection: None,
                changed_rows: ids.iter().map(|id| ascii(*id, 1, "alternate")).collect(),
            },
            PresentationGeneration::default(),
        )
        .unwrap();
    let revision = revisions.next(Arc::clone(&model)).unwrap();
    client.revision(encode(&revision, Some(&base)));
    client.assert_presents(&model);
}

/// A model equal to its base, sharing its document and tail, encodes as nothing, so the
/// channel's credit stays available.
#[test]
fn a_model_equal_to_its_base_encodes_nothing() {
    let model = Terminal::new().history(50, 10);
    let mut state = accessibility::Accessibility::new(Arc::default());
    state.start();
    state.update(Arc::clone(&model));
    let first = state.take_changed().unwrap();
    assert!(state.take_changed().is_none());
    // A new generation, while demand stands, hands the same revision unchanged.
    state.start();
    let again = state.take_changed().unwrap();
    assert_eq!(again.revision(), first.revision());
    assert!(encode(&again, Some(&first)).is_empty());
}

/// Ending demand drops the Pane's model and ignores models published after it, so a later start
/// hands only a model built after the end.
#[test]
fn ending_demand_drops_the_panes_model_and_ignores_late_ones() {
    let mut terminal = Terminal::new();
    let mut state = accessibility::Accessibility::new(Arc::default());
    state.start();
    let model = terminal.history(10_000, 80);
    let held = Arc::downgrade(&model);
    state.update(model);
    drop(state.take_changed().unwrap());
    state.end();
    assert!(held.upgrade().is_none(), "the Pane released its model");

    let late = terminal.history(30, 10);
    let held = Arc::downgrade(&late);
    state.update(late);
    assert!(
        held.upgrade().is_none(),
        "a model after the end is not kept"
    );
    state.start();
    assert!(
        state.take_changed().is_none(),
        "nothing is handed until a new model"
    );
    state.update(terminal.history(40, 10));
    assert!(state.take_changed().is_some());
}

#[test]
fn takeover_semantics_ignore_models_published_before_the_reading_reset() {
    let old = ScreenSnapshot::empty(crate::local_path::LocalPathSemantics::Posix);
    let mut reset = (*old).clone();
    reset.generation = PresentationGeneration::from_counter(2);
    let mut state = accessibility::Accessibility::new(Arc::default());
    state.start();
    state.update(Arc::new(TerminalAccessibilityModel::from_screen(&old)));
    state.reset();
    assert!(!state.demanded(), "a reset ends demand");
    state.start();
    state.bind_reset_screen(reset.generation);
    state.update(Arc::new(TerminalAccessibilityModel::from_screen(&old)));
    assert!(state.take_changed().is_none());
    state.update(Arc::new(TerminalAccessibilityModel::from_screen(&reset)));
    assert!(state.take_changed().is_some());
}

/// Demands semantics for `lease` and returns the first complete document `until` accepts.
fn document(host: &mut CorePaneHost, lease: Lease, until: impl Fn(&Client) -> bool) -> Client {
    assert!(matches!(
        host.request(
            [1; 32],
            lease.connection,
            Request::AccessibilityDemand {
                lease,
                demand: wire::Demand::Start { generation: 1 },
            },
        ),
        Reply::Unchanged
    ));
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let Observed::Live(observation) = host.observe([1; 32], &lease) else {
            panic!("the Pane is live");
        };
        if let Some(model) = observation.accessibility {
            let mut client = Client::default();
            client.revision(encode(&model, None));
            if until(&client) {
                return client;
            }
        }
        assert!(Instant::now() < deadline, "no matching document");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn demand(host: &mut CorePaneHost, lease: Lease) -> Reply {
    host.request(
        [1; 32],
        lease.connection,
        Request::AccessibilityDemand {
            lease,
            demand: wire::Demand::Start { generation: 1 },
        },
    )
}

#[test]
fn core_semantics_push_history_and_refuse_a_disconnected_or_replaced_lease() {
    let mut host = host();
    let lease = attach(&mut host, 1, true);
    command(
        &mut host,
        1,
        lease,
        "stty -echo; printf '\\033[2J\\033[H'; i=0; while [ $i -lt 600 ]; do printf 'accessible-history-%04d\\r\\n' $i; i=$((i+1)); done",
    );
    let first = document(&mut host, lease, |client| {
        client.line("accessible-history-0599").is_some()
    });
    assert!(first.topology.len() > 600);
    assert!(
        first.tail.as_ref().unwrap().visible_lines.start > 0,
        "history must extend outside the viewport"
    );
    let id = first.topology[first.line("accessible-history-0001").unwrap()];
    host.disconnected(lease.connection);
    assert!(matches!(
        demand(&mut host, lease),
        Reply::Refused(Refusal::Stale)
    ));
    let resumed = attach(&mut host, 2, false);
    let after = document(&mut host, resumed, |_| true);
    assert!(
        after.topology.contains(&id),
        "reconnect must preserve retained row identities"
    );
    // Another client's selection makes it Active, so only its channel receives semantics.
    let Ok(Reply::Attached { lease: taken }) =
        host.select([2; 32], [3; 32], true, false, Some(size()), None)
    else {
        panic!("another client binds");
    };
    assert_ne!(taken.control, resumed.control);
    assert!(
        matches!(demand(&mut host, resumed), Reply::Unchanged),
        "demand waits until the client is Active again"
    );
    assert!(matches!(
        host.request(
            [1; 32],
            resumed.connection,
            Request::AccessibilitySelection {
                lease: resumed,
                focus_generation: 1,
                selection: None
            }
        ),
        Reply::Refused(Refusal::Stale)
    ));
    host.shutdown().unwrap();
}

/// The Pane's screen generation once no screen has published for half a second.
fn idle(host: &mut CorePaneHost, lease: Lease) -> u64 {
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut quiet = None;
    loop {
        let Observed::Live(observation) = host.observe([1; 32], &lease) else {
            panic!("the Pane is live");
        };
        let screen = observation.screen.map(|(screen, _)| screen.generation);
        match quiet {
            Some((generation, since)) if Some(generation) == screen => {
                if Instant::now().duration_since(since) > Duration::from_millis(500) {
                    return generation;
                }
            }
            _ => quiet = screen.map(|generation| (generation, Instant::now())),
        }
        assert!(Instant::now() < deadline, "the Pane never went idle");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn screen_generation(host: &mut CorePaneHost, lease: Lease) -> Option<u64> {
    let Observed::Live(observation) = host.observe([1; 32], &lease) else {
        panic!("the Pane is live");
    };
    observation.screen.map(|(screen, _)| screen.generation)
}

/// An idle Pane's first demand builds its complete document without publishing a screen.
#[test]
fn an_idle_panes_first_demand_delivers_a_complete_document_without_a_screen() {
    let mut host = host();
    let lease = attach(&mut host, 1, true);
    command(
        &mut host,
        1,
        lease,
        "stty -echo; printf 'idle-marker\\r\\n'",
    );
    let idle = idle(&mut host, lease);
    let client = document(&mut host, lease, |client| {
        client.line("idle-marker").is_some()
    });
    assert!(client.applied.is_some());
    assert_eq!(
        screen_generation(&mut host, lease),
        Some(idle),
        "demand published no screen"
    );
    host.shutdown().unwrap();
}

/// Ending demand releases the semantic store, and a later start on an idle Pane builds its
/// complete document again from the Terminal Session, without output or a screen.
#[test]
fn a_start_after_an_end_rebuilds_an_idle_panes_complete_document() {
    let mut host = host();
    let lease = attach(&mut host, 1, true);
    command(
        &mut host,
        1,
        lease,
        "stty -echo; printf 'released-marker\\r\\n'",
    );
    document(&mut host, lease, |client| {
        client.line("released-marker").is_some()
    });
    let idle = idle(&mut host, lease);
    assert!(matches!(
        host.request(
            [1; 32],
            lease.connection,
            Request::AccessibilityDemand {
                lease,
                demand: wire::Demand::End,
            },
        ),
        Reply::Unchanged
    ));
    let client = document(&mut host, lease, |client| {
        client.line("released-marker").is_some()
    });
    assert!(client.applied.is_some());
    assert_eq!(
        screen_generation(&mut host, lease),
        Some(idle),
        "the new start published no screen"
    );
    host.shutdown().unwrap();
}

/// A Terminal Session drops demand that reaches it before its subscription does: taking a
/// subscription clears the request, and so does a screen published to a closed one. The
/// subscription's own model still arrives, but later output reaches the Pane only because the
/// Pane asks again when it observes the new subscription. Neither needs another client request.
/// The worker is held while a closed subscription and the Pane's new one wait behind each other,
/// as they do when a Terminal Session starts.
#[test]
fn demand_that_reaches_the_session_before_its_subscription_still_delivers_a_document() {
    use std::sync::mpsc;
    let mut host = host();
    let lease = attach(&mut host, 1, true);
    command(
        &mut host,
        1,
        lease,
        "stty -echo; printf 'subscribed-marker\\r\\n'",
    );
    idle(&mut host, lease);
    let (entered, held) = mpsc::channel();
    let (release, released) = mpsc::channel::<()>();
    let (notify, notified) = mpsc::channel();
    let pane = host.pane.as_mut().unwrap();
    pane.runtime.read_scrollback(
        0,
        0,
        1,
        crate::terminal::session::ScrollbackReply::new(move |_| {
            let _ = entered.send(());
            let _ = released.recv();
        }),
    );
    held.recv_timeout(Duration::from_secs(10)).unwrap();
    drop(pane.runtime.subscribe());
    pane.subscription = pane.runtime.subscribe_notifying(Some(Arc::new(move || {
        let _ = notify.send(());
    })));
    assert!(matches!(demand(&mut host, lease), Reply::Unchanged));
    release.send(()).unwrap();

    // Every observation follows a notification from the Terminal Session.
    let next = |host: &mut CorePaneHost, marker: &str| {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            notified
                .recv_timeout(left)
                .unwrap_or_else(|_| panic!("no document with {marker}"));
            let Observed::Live(observation) = host.observe([1; 32], &lease) else {
                panic!("the Pane is live");
            };
            if let Some(model) = observation.accessibility {
                let mut client = Client::default();
                client.revision(encode(&model, None));
                if client.line(marker).is_some() {
                    return;
                }
            }
        }
    };
    next(&mut host, "subscribed-marker");
    // With echo off the output would follow the prompt on its row. The macOS login shell's
    // prompt holds the host name, and a long one wraps the marker across rows, so start a row.
    command(
        &mut host,
        1,
        lease,
        "printf '\\r\\nafter-subscription-marker\\r\\n'",
    );
    next(&mut host, "after-subscription-marker");
    host.shutdown().unwrap();
}

#[test]
fn machine_accessibility_selection_requires_current_focus_and_live_cell_revisions() {
    let mut host = host();
    let lease = attach(&mut host, 1, true);
    // Keep the shell prompt on the next row so it cannot invalidate the target's CellRefs.
    command(
        &mut host,
        1,
        lease,
        "stty -echo; printf '\\033[2J\\033[Hnative-selection-target\\r\\n'",
    );
    let client = document(&mut host, lease, |client| {
        client
            .texts()
            .any(|text| text.starts_with("native-selection-target"))
    });
    let line = client
        .texts()
        .position(|text| text.starts_with("native-selection-target"))
        .unwrap();
    let id = client.topology[line];
    let row = client.rows[&key(&id)].clone();
    let reference = |column| wire::CellRef {
        row: id,
        row_revision: row.revision,
        column,
    };
    let selection = wire::SelectionRefs {
        start: reference(0),
        end: reference(5),
        rectangle: false,
    };
    let selected = Some(wire::Selection {
        start: wire::Point {
            line: line as u32,
            column: 0,
        },
        end: wire::Point {
            line: line as u32,
            column: 5,
        },
        rectangle: false,
    });
    let select = |host: &mut CorePaneHost, selection| {
        host.request(
            [1; 32],
            lease.connection,
            Request::AccessibilitySelection {
                lease,
                focus_generation: 2,
                selection,
            },
        )
    };
    assert!(matches!(
        select(&mut host, Some(selection)),
        Reply::Refused(Refusal::Stale)
    ));
    assert!(matches!(
        host.request(
            [1; 32],
            lease.connection,
            Request::Focus {
                lease,
                generation: 2,
                target: FocusTarget::Terminal
            }
        ),
        Reply::Unchanged
    ));
    assert!(matches!(
        select(&mut host, Some(selection)),
        Reply::Unchanged
    ));
    document(&mut host, lease, |client| {
        client.tail.as_ref().unwrap().selection == selected
    });
    let rectangle = wire::SelectionRefs {
        rectangle: true,
        ..selection
    };
    assert!(matches!(
        select(&mut host, Some(rectangle)),
        Reply::Refused(Refusal::Unsupported)
    ));
    select(&mut host, None);
    document(&mut host, lease, |client| {
        client.tail.as_ref().unwrap().selection.is_none()
    });
    let stale = wire::SelectionRefs {
        start: wire::CellRef {
            row_revision: row.revision.wrapping_add(1),
            ..reference(0)
        },
        ..selection
    };
    select(&mut host, Some(stale));
    // The worker answers commands in order, so a page read's reply follows the selection.
    let (barrier, passed) = std::sync::mpsc::channel();
    host.pane.as_ref().unwrap().runtime.read_scrollback(
        0,
        0,
        1,
        crate::terminal::session::ScrollbackReply::new(move |_| {
            let _ = barrier.send(());
        }),
    );
    passed.recv_timeout(Duration::from_secs(10)).unwrap();
    let client = document(&mut host, lease, |_| true);
    assert!(client.tail.unwrap().selection.is_none());
    host.shutdown().unwrap();

    // Shape-only output changes must advance the wire revision, even with the same UTF-16 range.
    let refs = accessibility::decode_selection(selection).unwrap();
    let mut semantics = TerminalAccessibilityState::default();
    let mut update = AccessibilityUpdate {
        revision: 1,
        screen: refs.start.row.screen,
        screen_generation: refs.start.row.screen_generation,
        complete: true,
        more: false,
        topology: Some(vec![refs.start.row]),
        visible_lines: 0..1,
        cursor: None,
        selection: Some(refs),
        changed_rows: vec![AccessibilityRowUpdate {
            id: refs.start.row,
            revision: row.revision,
            soft_wrapped: row.soft_wrapped,
            cells: row
                .cells
                .iter()
                .map(|(columns, bytes)| {
                    AccessibilityCell::at_column(
                        &row.text[bytes.clone()],
                        columns.start,
                        columns.end - columns.start,
                    )
                })
                .collect(),
        }],
    };
    let generation = PresentationGeneration::default();
    let mut publication = accessibility::Accessibility::new(Arc::default());
    publication.start();
    let linear = semantics.apply(update.clone(), generation).unwrap();
    let range = linear.selection_range();
    publication.update(linear);
    let revision = publication.revision();
    update.changed_rows.clear();
    update.topology = None;
    update.selection.as_mut().unwrap().rectangle = true;
    let rectangle = semantics.apply(update, generation.next()).unwrap();
    assert_eq!(rectangle.selection_range(), range);
    publication.update(rectangle);
    assert!(publication.revision() > revision);
}

/// Output that changes one row of retained history sends that row only, and a captured model
/// keeps encoding the same revision while the terminal moves on.
#[test]
fn unchanged_history_is_not_resent() {
    use crate::terminal::emulator::TerminalEmulator;
    let mut emulator = TerminalEmulator::new(geometry(size())).unwrap();
    emulator.feed(b"retained row\r\nsecond row");
    fn complete(emulator: &mut TerminalEmulator) -> Arc<TerminalAccessibilityModel> {
        let mut first = true;
        loop {
            let (model, more) = emulator.accessibility_snapshot(first).unwrap();
            first = false;
            if !more {
                return model.unwrap();
            }
        }
    }
    let mut revisions = Revisions::new();
    let original = complete(&mut emulator);
    let base = revisions.next(Arc::clone(&original)).unwrap();
    let mut client = Client::default();
    client.revision(encode(&base, None));
    emulator.feed(b" appended");
    let updated = complete(&mut emulator);
    let revision = revisions.next(Arc::clone(&updated)).unwrap();
    let delta = encode(&revision, Some(&base));
    assert!(delta.iter().all(|update| update.splices.is_empty()));
    let rows: Vec<_> = delta.iter().flat_map(|update| &update.rows).collect();
    assert_eq!(rows.len(), 1, "unchanged history must not be retransmitted");
    assert!(rows[0].text.starts_with("second row appended"));
    client.revision(delta);
    client.assert_presents(&updated);
}

/// Each encoded revision counts once, with the bytes of all its messages.
#[test]
fn each_encoded_accessibility_revision_counts_once_with_its_bytes() {
    use crate::terminal::emulator::TerminalEmulator;
    use spaceterm_core::diagnostics::{TerminalCounterSnapshot, TerminalCounters};
    let counters = Arc::new(TerminalCounters::default());
    let mut emulator = TerminalEmulator::new(geometry(size())).unwrap();
    let mut state = accessibility::Accessibility::new(Arc::clone(&counters));
    state.start();
    let mut base: Option<Arc<dyn Semantics>> = None;
    let mut encoded = 0;
    for revision in 1..=4 {
        emulator.feed(format!("revision {revision}\r\n").as_bytes());
        let mut first = true;
        let model = loop {
            let (model, more) = emulator.accessibility_snapshot(first).unwrap();
            first = false;
            if !more {
                break model.unwrap();
            }
        };
        state.update(model);
        let semantics = state
            .take_changed()
            .expect("new output advances the revision");
        assert_eq!(semantics.revision(), revision);
        let updates = encode(&semantics, base.as_ref());
        encoded += updates.iter().map(wire::Update::encoded_len).sum::<usize>();
        base = Some(semantics);
    }

    assert_eq!(
        counters.snapshot(),
        TerminalCounterSnapshot {
            accessibility_revisions: 4,
            accessibility_revision_bytes: encoded as u64,
            ..Default::default()
        }
    );
}
