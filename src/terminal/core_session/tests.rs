use super::link::{ActiveInput, present};
use super::*;

#[derive(Default)]
struct ProbeGate {
    released: Mutex<bool>,
    changed: std::sync::Condvar,
}
impl ProbeGate {
    fn release(&self) {
        *self.released.lock().unwrap() = true;
        self.changed.notify_all();
    }
    fn wait(&self) {
        let (released, _) = self
            .changed
            .wait_timeout_while(
                self.released.lock().unwrap(),
                Duration::from_secs(10),
                |released| !*released,
            )
            .unwrap();
        assert!(*released, "the test did not release its connection probe");
    }
}
struct ReleaseProbe(Arc<ProbeGate>);
impl Drop for ReleaseProbe {
    fn drop(&mut self) {
        self.0.release();
    }
}

struct PairedProbe {
    calls: Mutex<Vec<std::time::Instant>>,
    entered: mpsc::Sender<usize>,
    hold: usize,
    gate: Arc<ProbeGate>,
}
impl spaceterm_core::direct::DirectConnector for PairedProbe {
    fn connect(&self) -> Result<spaceterm_core::direct::DirectConnection, DirectError> {
        let count = {
            let mut calls = self.calls.lock().unwrap();
            calls.push(std::time::Instant::now());
            calls.len()
        };
        self.entered.send(count).unwrap();
        if count == self.hold {
            self.gate.wait();
        }
        Err(DirectError::Transport)
    }
}
impl PairedProbe {
    fn new(hold: usize) -> (Arc<Self>, mpsc::Receiver<usize>) {
        let (entered, attempts) = mpsc::channel();
        (
            Arc::new(Self {
                calls: Mutex::default(),
                entered,
                hold,
                gate: Arc::default(),
            }),
            attempts,
        )
    }
}

fn paired_pane(
    core: MachineConnection,
    controls: &PaneControls,
    id: u8,
) -> (StartedTerminalSession, Arc<CorePaneState>) {
    let (factory, state) = CoreSessionFactory::for_pane(
        core,
        controls,
        crate::platform::runtime_local_filesystem(),
        [id; 32],
        Arc::default(),
    );
    // A real retry intent marks when the worker consumes its initial connection request.
    state.retry();
    let started = factory
        .start(
            *Adapter::new().handle.geometry.lock().unwrap(),
            TerminalAppearanceUpdate::builtin().unwrap(),
        )
        .unwrap();
    (started, state)
}

#[test]
fn eight_paired_panes_share_the_route_owners_reachability_probes() {
    let (probe, _entered) = PairedProbe::new(usize::MAX);
    let core = super::push_tests::paired_connection(probe.clone());
    // The owner probes once per backoff step. Panes may only follow the resulting link.
    assert_eq!(
        core.refresh(),
        Err(CoreError::Direct(DirectError::Transport))
    );
    let controls = PaneControls::default();
    let panes: Vec<_> = (1..=8)
        .map(|id| paired_pane(core.clone(), &controls, id))
        .collect();
    for _ in 0..3 {
        std::thread::sleep(Duration::from_secs(1));
        assert_eq!(
            core.refresh(),
            Err(CoreError::Direct(DirectError::Transport))
        );
    }
    let until = std::time::Instant::now() + Duration::from_secs(5);
    while panes
        .iter()
        .any(|(_, state)| !matches!(state.status(), CorePaneStatus::Failed(_)))
    {
        assert!(
            std::time::Instant::now() < until,
            "the Pane recovery episode did not end"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    drop(panes);
    let calls = probe.calls.lock().unwrap();
    assert_eq!(
        calls.len(),
        4,
        "eight Panes multiplied the owner's four probes"
    );
    assert!(
        calls
            .windows(2)
            .all(|pair| pair[1].duration_since(pair[0]) >= Duration::from_secs(1))
    );
}

#[test]
fn closing_panes_cancels_recovery_while_the_route_owner_is_probing() {
    let (probe, entered) = PairedProbe::new(3);
    let release = ReleaseProbe(Arc::clone(&probe.gate));
    let core = super::push_tests::paired_connection(probe.clone());
    for _ in 0..2 {
        assert_eq!(
            core.refresh(),
            Err(CoreError::Direct(DirectError::Transport))
        );
        entered.recv_timeout(Duration::from_secs(5)).unwrap();
    }
    let owner = std::thread::spawn({
        let core = core.clone();
        move || core.refresh()
    });
    assert_eq!(entered.recv_timeout(Duration::from_secs(5)).unwrap(), 3);
    // A slow owner holds the shared-link mutex. Pane recovery must neither wait behind it
    // nor leave another dial queued after the presentations are dropped.
    let controls = PaneControls::default();
    let panes: Vec<_> = (1..=2)
        .map(|id| paired_pane(core.clone(), &controls, id))
        .collect();
    let states: Vec<_> = panes
        .iter()
        .map(|(_, state)| Arc::downgrade(state))
        .collect();
    let started_by = std::time::Instant::now() + Duration::from_secs(5);
    while panes
        .iter()
        .any(|(_, state)| state.retry.load(Ordering::Acquire))
    {
        assert!(
            std::time::Instant::now() < started_by,
            "Pane workers did not consume their retry requests"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    drop(panes);
    let released_by = std::time::Instant::now() + Duration::from_secs(2);
    while states.iter().any(|state| state.strong_count() > 0)
        && std::time::Instant::now() < released_by
    {
        std::thread::sleep(Duration::from_millis(5));
    }
    let released_before_owner = states.iter().all(|state| state.strong_count() == 0);
    drop(release);
    assert_eq!(
        owner.join().unwrap(),
        Err(CoreError::Direct(DirectError::Transport))
    );
    let until = std::time::Instant::now() + Duration::from_secs(5);
    while states.iter().any(|state| state.strong_count() > 0) {
        assert!(
            std::time::Instant::now() < until,
            "closed Pane workers did not finish"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    let count = probe.calls.lock().unwrap().len();
    assert!(
        released_before_owner,
        "closed Panes waited for the owner and made {count} probes"
    );
    assert_eq!(count, 3, "closed Panes started another connection");
}

#[test]
fn paired_panes_have_no_local_file_authority_even_with_local_composition() {
    struct Route;
    impl spaceterm_core::direct::DirectConnector for Route {
        fn connect(
            &self,
        ) -> Result<spaceterm_core::direct::DirectConnection, spaceterm_core::direct::DirectError>
        {
            panic!("factory construction must not connect");
        }
    }
    let core = MachineConnection::direct(
        "spaceterm-development",
        [4; 32],
        spaceterm_core::direct::PairedDevice {
            pin: spaceterm_core::direct::MachinePin {
                build: "spaceterm-development".into(),
                core: [9; 32],
                public_key: [2; 32],
                certificate: [3; 32],
            },
            pairing: [5; 32],
            client: [6; 32],
        },
        Arc::new(Route),
    )
    .unwrap();
    let (factory, _) = CoreSessionFactory::for_pane(
        core,
        &PaneControls::default(),
        crate::platform::runtime_local_filesystem(),
        [8; 32],
        Arc::default(),
    );
    assert!(!factory.allows_local_file_insertion());
    assert!(factory.local_file_authority().is_none());
}

/// Whether a Pane takes a file drop as an upload: only on another Machine, and only while its
/// connection selected a work version with Transfers.
#[test]
fn only_a_paired_pane_whose_core_takes_transfers_accepts_uploads() {
    use spaceterm_core::connection::loopback::Loopback;
    use spaceterm_core::protocol::version::{ProtocolVersion, WORK};

    struct Route;
    impl spaceterm_core::direct::DirectConnector for Route {
        fn connect(
            &self,
        ) -> Result<spaceterm_core::direct::DirectConnection, spaceterm_core::direct::DirectError>
        {
            panic!("asking never connects");
        }
    }
    // Handles of one route share its link, so each case is a route of its own.
    let paired = |route: u8, work: Option<ProtocolVersion>| {
        let core = MachineConnection::direct(
            "spaceterm-development",
            [route; 32],
            spaceterm_core::direct::PairedDevice {
                pin: spaceterm_core::direct::MachinePin {
                    build: "spaceterm-development".into(),
                    core: [9; 32],
                    public_key: [2; 32],
                    certificate: [3; 32],
                },
                pairing: [5; 32],
                client: [6; 32],
            },
            Arc::new(Route),
        )
        .unwrap();
        // The Core's end stays open and silent, so the link stays live.
        let core_end = work.map(|work| {
            let (client_end, core_end) = Loopback::pair(8).unwrap();
            let link = spaceterm_client::work::AdmittedWork {
                carrier: Box::new(client_end),
                selected: work,
            }
            .start(Arc::new(|_| {}))
            .unwrap();
            core.adopt(link.clone());
            // An adopted link counts as this build's work version until told otherwise.
            link.select_work(work);
            core_end
        });
        let (factory, _) = CoreSessionFactory::for_remote_pane(
            core,
            &PaneControls::default(),
            "Studio".into(),
            [8; 32],
            Arc::default(),
        );
        (factory, core_end)
    };

    let (current, _core) = paired(41, Some(WORK));
    assert!(current.accepts_uploads());
    assert!(current.remote_uploads().is_some());
    assert!(!current.allows_local_file_insertion());

    let (older, _core) = paired(42, Some(ProtocolVersion { major: 3, minor: 1 }));
    assert!(!older.accepts_uploads());
    assert!(older.remote_uploads().is_none());

    let (disconnected, _) = paired(43, None);
    assert!(!disconnected.accepts_uploads());

    // This computer's own Pane pastes local paths, whatever its Core takes.
    let (local, _) = CoreSessionFactory::for_pane(
        MachineConnection::for_identity("spaceterm-development").unwrap(),
        &PaneControls::default(),
        crate::platform::runtime_local_filesystem(),
        [8; 32],
        Arc::default(),
    );
    assert!(local.allows_local_file_insertion());
    assert!(!local.accepts_uploads());
    assert!(local.remote_uploads().is_none());
}

#[test]
fn a_closed_windows_view_returns_with_the_next_presentation_of_the_same_session() {
    use super::super::pointer_input::*;
    struct Route;
    impl spaceterm_core::direct::DirectConnector for Route {
        fn connect(
            &self,
        ) -> Result<spaceterm_core::direct::DirectConnection, spaceterm_core::direct::DirectError>
        {
            panic!("factory construction must not connect");
        }
    }
    let core = MachineConnection::direct(
        "spaceterm-development",
        [4; 32],
        spaceterm_core::direct::PairedDevice {
            pin: spaceterm_core::direct::MachinePin {
                build: "spaceterm-development".into(),
                core: [9; 32],
                public_key: [2; 32],
                certificate: [3; 32],
            },
            pairing: [5; 32],
            client: [6; 32],
        },
        Arc::new(Route),
    )
    .unwrap();
    let controls = PaneControls::default();
    let present = || {
        CoreSessionFactory::for_pane(
            core.clone(),
            &controls,
            crate::platform::runtime_local_filesystem(),
            [8; 32],
            Arc::default(),
        )
        .1
    };

    // The closing window scrolled back and selected rows of Terminal Session [2; 32].
    let adapter = Adapter::new();
    let mapping = adapter.frame(40);
    adapter.handle.scroll_scrollback(ScrollbackMovement::Top);
    let pointer = |phase, y| PointerInput {
        generation: mapping.local,
        phase,
        button: Some(PointerButton::Left),
        position: SurfacePosition { x: 1.0, y },
        modifiers: Default::default(),
        shift_selection: ShiftSelectionPolicy::ReportToApplication,
    };
    adapter.handle.pointer(pointer(PointerPhase::Press, 1.0));
    adapter.handle.pointer(pointer(PointerPhase::Motion, 41.0));
    adapter.handle.pointer(pointer(PointerPhase::Release, 41.0));
    // The closing window's connection asked for the rows above the screen.
    let asked = adapter
        .handle
        .state
        .reading
        .lock()
        .unwrap()
        .scrollback
        .requests();
    assert!(!asked.is_empty());
    let closing = present();
    std::mem::swap(
        &mut *closing.reading.lock().unwrap(),
        &mut *adapter.handle.state.reading.lock().unwrap(),
    );
    closing.retain_view();
    assert!(
        closing.reading.lock().unwrap().scrollback.following(),
        "the closing presentation keeps nothing"
    );

    let reopened = present();
    let mut reading = reopened.reading.lock().unwrap();
    reading.scrollback.attach([2; 32]);
    assert!(!reading.scrollback.following());
    assert!(reading.scrollback.selection_present());
    let span = |requests: &[super::scrollback::PageRequest]| {
        let start = requests.iter().map(|request| request.start).min();
        let end = requests
            .iter()
            .map(|request| request.start + u64::from(request.rows))
            .max();
        start.zip(end)
    };
    assert_eq!(
        span(&reading.scrollback.requests()),
        span(&asked),
        "the next connection asks again for rows the ended one never received"
    );
    drop(reading);
    // The view returns once.
    assert!(present().reading.lock().unwrap().scrollback.following());

    // After a server restart the Pane has a new Terminal Session, which starts at its screen.
    let closing = present();
    std::mem::swap(
        &mut *closing.reading.lock().unwrap(),
        &mut *reopened.reading.lock().unwrap(),
    );
    closing.retain_view();
    let restarted = present();
    let mut reading = restarted.reading.lock().unwrap();
    reading.scrollback.attach([7; 32]);
    assert!(reading.scrollback.following());
    assert!(!reading.scrollback.selection_present());
}

#[test]
fn clear_screen_and_scrollback_uses_the_current_epoch_and_exact_lease_without_focus() {
    let mut adapter = Adapter::new();
    adapter.handle.interactive_focus(false, false);
    adapter.handle.clear_screen_and_scrollback();
    let mut cleared = Vec::new();
    adapter
        .drain(|request| {
            match request {
                Request::ClearScreenAndScrollback { lease } => cleared.push(*lease),
                Request::Focus { .. } => {}
                _ => panic!("unexpected request: {request:?}"),
            }
            Ok(Reply::Unchanged)
        })
        .unwrap();
    assert_eq!(cleared, vec![adapter.active.lease]);

    adapter.handle.clear_screen_and_scrollback();
    adapter.handle.state.invalidate();
    adapter
        .drain(|_| panic!("clear from a retired epoch was replayed"))
        .unwrap();
    adapter.handle.clear_screen_and_scrollback();
    assert!(
        adapter.input.try_recv().is_err(),
        "disconnected clear was queued"
    );
}

#[test]
fn scrolling_reads_the_cache_without_input_focus_or_a_core_message() {
    let adapter = Adapter::new();
    adapter.frame(40);
    adapter.handle.interactive_focus(false, true);
    adapter.handle.scroll_scrollback(ScrollbackMovement::Top);
    assert!(adapter.input.try_recv().is_err(), "scrolling sends nothing");
    let shown = adapter.shown();
    assert_eq!(shown.viewport.offset_rows, 0);
    assert!(shown.scrollbar.total_rows > shown.scrollbar.visible_rows);
}

#[test]
fn copy_with_a_selection_is_local_and_without_one_forwards_through_the_fenced_input_path() {
    use super::super::pointer_input::*;
    let mut adapter = Adapter::new();
    let mapping = adapter.frame(0);
    let modifiers = InputModifiers {
        platform: true,
        ..Default::default()
    };
    assert!(adapter.handle.copy_or_forward(modifiers).unwrap().is_none());
    let mut forwarded = 0;
    adapter
        .drain(|request| {
            if matches!(
                request,
                Request::Input {
                    input: pane::InteractiveInput::CopyOrForward { modifiers: 8 },
                    ..
                }
            ) {
                forwarded += 1;
            }
            Ok(Reply::Unchanged)
        })
        .unwrap();
    assert_eq!(
        forwarded, 1,
        "the program decides what Copy without a Selection does"
    );
    let pointer = |phase, x| PointerInput {
        generation: mapping.local,
        phase,
        button: Some(PointerButton::Left),
        position: SurfacePosition { x, y: 1.0 },
        modifiers: Default::default(),
        shift_selection: ShiftSelectionPolicy::ReportToApplication,
    };
    adapter.handle.pointer(pointer(PointerPhase::Press, 1.0));
    adapter.handle.pointer(pointer(PointerPhase::Motion, 45.0));
    let copy = adapter
        .handle
        .pointer_and_copy_selection(pointer(PointerPhase::Release, 45.0))
        .unwrap()
        .expect("a visible Selection copies at once");
    assert_eq!(copy.plain_text.as_ref(), "line");
    assert!(
        matches!(
            adapter.input.try_recv().map(|submitted| submitted.command),
            Ok(Input::Activate)
        ),
        "selecting makes this client Active and sends nothing else"
    );
    assert!(
        adapter.input.try_recv().is_err(),
        "selecting sends no input"
    );
    let copied = adapter.handle.copy_or_forward(modifiers).unwrap().unwrap();
    assert_eq!(copied.plain_text, copy.plain_text);
    assert!(
        adapter.input.try_recv().is_err(),
        "Copy of a Selection forwards nothing"
    );
    // Typing clears the Selection, as in a local terminal.
    adapter.handle.key(KeyInput {
        action: KeyAction::Press,
        physical_key: PhysicalKey::A,
        native_key_code: None,
        logical_key: "a".into(),
        text: Some("a".into()),
        unshifted_codepoint: Some('a'),
        modifiers: InputModifiers::default(),
        consumed_modifiers: InputModifiers::default(),
        option_as_alt: OptionAsAltPolicy::default(),
    });
    assert!(adapter.handle.copy_selection().unwrap().is_none());
}

#[test]
fn a_wheel_measured_against_an_earlier_paint_of_the_same_grid_still_scrolls() {
    use super::super::pointer_input::*;
    let adapter = Adapter::new();
    let painted = adapter.frame(40);
    // Output arrives between the paint and the wheel.
    let current = ScreenMapping {
        local: PresentationGeneration::from_counter(5),
        wire: 18,
        ..painted
    };
    adapter
        .handle
        .state
        .connected(adapter.active.epoch, current, false)
        .unwrap();
    adapter.handle.wheel(WheelInput {
        generation: painted.local,
        horizontal_steps: 0,
        vertical_steps: 3,
        phase: WheelPhase::GestureChanged,
        position: SurfacePosition { x: 1.0, y: 1.0 },
        modifiers: InputModifiers::default(),
        shift_selection: ShiftSelectionPolicy::ReportToApplication,
    });
    let shown = adapter.shown();
    assert_eq!(
        shown.viewport.offset_rows + 3,
        shown.scrollbar.total_rows - shown.scrollbar.visible_rows
    );
    assert!(
        matches!(
            adapter.input.try_recv().map(|submitted| submitted.command),
            Ok(Input::Activate)
        ),
        "scrolling this client's view makes it Active"
    );
    assert!(adapter.input.try_recv().is_err());
}

#[test]
fn a_copy_waiting_for_rows_wakes_the_worker_to_request_them() {
    use super::super::pointer_input::*;
    let adapter = Adapter::new();
    let mapping = adapter.frame(40);
    adapter.handle.scroll_scrollback(ScrollbackMovement::Top);
    let pointer = |phase, y| PointerInput {
        generation: mapping.local,
        phase,
        button: Some(PointerButton::Left),
        position: SurfacePosition { x: 1.0, y },
        modifiers: Default::default(),
        shift_selection: ShiftSelectionPolicy::ReportToApplication,
    };
    adapter.handle.pointer(pointer(PointerPhase::Press, 1.0));
    adapter.handle.pointer(pointer(PointerPhase::Motion, 61.0));
    adapter.handle.pointer(pointer(PointerPhase::Release, 61.0));
    // Consume the wakes the gesture caused.
    adapter
        .handle
        .state
        .wake
        .wait(Some(std::time::Instant::now()));
    assert!(
        adapter.handle.copy_selection().unwrap().is_none(),
        "no row is cached yet"
    );
    let started = std::time::Instant::now();
    adapter
        .handle
        .state
        .wake
        .wait(Some(started + Duration::from_secs(5)));
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "the worker was not woken to request the selected rows"
    );
    assert!(
        !adapter
            .handle
            .state
            .reading
            .lock()
            .unwrap()
            .scrollback
            .requests()
            .is_empty()
    );
}

#[test]
fn scrollback_copy_readiness_and_page_decoding() {
    use super::super::pointer_input::*;
    let adapter = Adapter::new();
    let mapping = adapter.frame(40);
    adapter.handle.scroll_scrollback(ScrollbackMovement::Top);
    let pointer = |phase, y| PointerInput {
        generation: mapping.local,
        phase,
        button: Some(PointerButton::Left),
        position: SurfacePosition { x: 1.0, y },
        modifiers: Default::default(),
        shift_selection: ShiftSelectionPolicy::ReportToApplication,
    };
    adapter.handle.pointer(pointer(PointerPhase::Press, 1.0));
    adapter.handle.pointer(pointer(PointerPhase::Motion, 61.0));
    adapter.handle.pointer(pointer(PointerPhase::Release, 61.0));
    let state = &adapter.handle.state;
    state
        .reading
        .lock()
        .unwrap()
        .turn(std::time::Instant::now());
    assert!(
        !adapter.handle.selection_copy_ready(),
        "the selected rows are not cached"
    );
    // The worker answers the pages: it decodes them without the lock, then adds them.
    let requests = state.reading.lock().unwrap().scrollback.requests();
    assert!(!requests.is_empty());
    let history = mapping_history(&adapter);
    for request in requests {
        let rows: Vec<RowSnapshot> = (request.start..request.start + u64::from(request.rows))
            .filter(|line| *line < history.total)
            .map(|_| {
                let cells = vec![blank_test_cell("line"); usize::from(mapping.size.columns)];
                Arc::from(cells)
            })
            .collect();
        let page = crate::runtime::screen_encoder::encode_page(
            history.epoch,
            request.start,
            rows.iter().map(|row| (row.as_ref(), false)),
            true,
        );
        state.reading.lock().unwrap().page(request, Some(page));
    }
    let pages = state.reading.lock().unwrap().take_pages();
    let decoded = reading::decode_pages(pages, mapping.size.columns, None);
    assert!(decoded.iter().all(|(_, rows)| rows.is_some()));
    state.reading.lock().unwrap().settle_pages(decoded);
    state
        .reading
        .lock()
        .unwrap()
        .turn(std::time::Instant::now());
    assert!(adapter.handle.selection_copy_ready());
}

fn mapping_history(adapter: &Adapter) -> crate::terminal::emulator::HistorySnapshot {
    adapter
        .handle
        .state
        .reading
        .lock()
        .unwrap()
        .scrollback
        .present(PresentationGeneration::from_counter(1))
        .unwrap()
        .history
}

/// A cell in the default style holding the first character of `text`.
fn blank_test_cell(text: &str) -> CellSnapshot {
    CellSnapshot {
        text: text.chars().next().unwrap().to_string().into(),
        foreground_source: TerminalColor::Default,
        background_source: TerminalColor::Default,
        inverse: false,
        bold: false,
        faint: false,
        italic: false,
        blinking: false,
        invisible: false,
        underline: TerminalUnderlineSnapshot::None,
        underline_source: TerminalColor::Default,
        strikethrough: false,
        overline: false,
        selected: false,
        spacer_tail: false,
        spacer_head: false,
        semantic_content: CellSemanticSnapshot::Output,
        hyperlink: None,
    }
}

pub(super) struct Adapter {
    pub(super) handle: PresentationHandle,
    pub(super) input: mpsc::Receiver<SubmittedInput>,
    pub(super) active: ActiveInput,
    unconfirmed: bool,
}

#[test]
fn enter_stays_pending_until_the_pane_worker_hands_off_its_keys() {
    let mut adapter = Adapter::new();
    adapter.handle.key(KeyInput::text_input("\r"));
    let line = adapter
        .handle
        .state
        .submitting_line()
        .expect("queued Enter");
    let mut handed_off = false;
    adapter
        .drain_rounds(1, |request| {
            if matches!(request, Request::Keys { .. }) {
                assert!(!line.is_closed(), "the batch is still being handed off");
                handed_off = true;
            }
            Ok(Reply::Unchanged)
        })
        .unwrap();
    assert!(handed_off, "the worker sent the queued Enter");
    assert!(line.is_closed());
}
impl Adapter {
    pub(super) fn new() -> Self {
        Self::with_epoch(|state| Ok(state.invalidate())).unwrap()
    }
    /// A presentation attached through the client's control record for its Pane.
    fn attached(presenter: &control::Presenter) -> Result<Self, CoreError> {
        Self::with_epoch(|state| state.attach(presenter))
    }
    fn with_epoch(
        attach: impl FnOnce(&CorePaneState) -> Result<u64, CoreError>,
    ) -> Result<Self, CoreError> {
        use super::super::geometry::{BackingScale, CellGridSize, LogicalCellSize};
        let geometry = TerminalGeometry::from_grid(
            CellGridSize::new(20, 6),
            LogicalCellSize::new(10.0, 20.0),
            BackingScale::ONE,
        );
        let state = Arc::new(CorePaneState::new());
        let epoch = attach(&state)?;
        state.set(CorePaneStatus::Connected);
        state.interaction.lock().unwrap().interactive = true;
        state.interaction.lock().unwrap().reading = true;
        let (sender, input) = mpsc::sync_channel(512);
        let handle = PresentationHandle {
            input: sender,
            state,
            alive: Arc::new(AtomicBool::new(true)),
            size: Arc::new(Mutex::new(pane_size(geometry))),
            appearance: Arc::new(Mutex::new(TerminalAppearanceUpdate::builtin().unwrap())),
            geometry: Mutex::new(geometry),
        };
        handle.interactive_focus(true, true);
        Ok(Self {
            handle,
            input,
            active: ActiveInput {
                epoch,
                lease: Lease {
                    core: [1; 32],
                    session: [2; 32],
                    control: [3; 32],
                    connection: [4; 32],
                },
                focus_sent: None,
            },
            unconfirmed: false,
        })
    }
    pub(super) fn drain(
        &mut self,
        mut exchange: impl FnMut(&Request) -> Result<Reply, CoreError>,
    ) -> Result<(), CoreError> {
        while let Ok(input) = self.input.try_recv() {
            self.active.process(
                &self.handle.state,
                input,
                &mut exchange,
                &mut self.unconfirmed,
            )?;
        }
        Ok(())
    }
    /// Sends queued input as the worker does, in `rounds` bounded drains. A drain with
    /// nothing queued sends nothing.
    pub(super) fn drain_rounds(
        &mut self,
        rounds: usize,
        mut exchange: impl FnMut(&Request) -> Result<Reply, CoreError>,
    ) -> Result<(), CoreError> {
        for _ in 0..rounds {
            self.active.drain(
                &self.handle.state,
                &self.input,
                &mut exchange,
                &mut self.unconfirmed,
            )?;
        }
        Ok(())
    }
    fn tracking_screen(&self, local: u64, wire: u64, mouse_tracking: bool) -> ScreenMapping {
        let mapping = ScreenMapping {
            epoch: self.active.epoch,
            local: PresentationGeneration::from_counter(local),
            wire,
            size: *self.handle.size.lock().unwrap(),
            mouse_tracking,
            alternate: false,
            alternate_scroll: false,
        };
        self.handle
            .state
            .connected(self.active.epoch, mapping, false)
            .unwrap();
        mapping
    }
    /// Applies a frame of a real terminal that printed `history + 6` numbered lines, as the
    /// worker applies frames, and returns its mapping.
    fn frame(&self, history: u64) -> ScreenMapping {
        use super::super::geometry::{BackingScale, CellGridSize, LogicalCellSize};
        let mut emulator =
            crate::terminal::emulator::TerminalEmulator::new(TerminalGeometry::from_grid(
                CellGridSize::new(20, 6),
                LogicalCellSize::new(10.0, 20.0),
                BackingScale::ONE,
            ))
            .unwrap();
        emulator.snapshot().unwrap();
        for _ in 0..history + 5 {
            emulator.feed(b"line\r\n");
        }
        emulator.feed(b"line");
        let screen = emulator.snapshot().unwrap().unwrap();
        let mapping = self.tracking_screen(4, 17, false);
        let mut reading = self.handle.state.reading.lock().unwrap();
        reading.attach(self.active.lease.session);
        reading.scrollback.screen(screen);
        mapping
    }
    /// What the worker presents now.
    fn shown(&self) -> Arc<ScreenSnapshot> {
        self.handle
            .state
            .reading
            .lock()
            .unwrap()
            .scrollback
            .present(PresentationGeneration::from_counter(99))
            .unwrap()
    }
    fn confirmation(&mut self) -> super::super::paste::PasteConfirmation {
        let reply = self
            .handle
            .request_paste(super::super::PastePayload::from("one\ntwo".to_owned()));
        self.drain(|request| {
            Ok(
                if matches!(
                    request,
                    Request::Input {
                        input: pane::InteractiveInput::Paste { .. },
                        ..
                    }
                ) {
                    Reply::Paste(pane::PasteOutcome::ConfirmationRequired(
                        pane::PasteConfirmation {
                            id: 17,
                            byte_len: 7,
                            line_count: 2,
                            multiline: true,
                            control_bytes: false,
                            closing_fence: false,
                        },
                    ))
                } else {
                    Reply::Unchanged
                },
            )
        })
        .unwrap();
        let Ok(Ok(super::super::PasteRequestOutcome::ConfirmationRequired(confirmation))) =
            reply.try_recv()
        else {
            panic!("expected paste confirmation")
        };
        confirmation
    }
}

fn presenter_for(control: &Arc<control::PaneControl>) -> control::Presenter {
    control.reserve().activate(&AtomicBool::new(true))
}

/// The server's focus rule for one Pane on one connection, stated independently.
#[derive(Default)]
struct FocusCore {
    generation: u64,
    target: Option<pane::FocusTarget>,
    keys: Vec<u64>,
    visible: Option<bool>,
}
impl FocusCore {
    fn handle(&mut self, request: &Request) -> Result<Reply, CoreError> {
        match request {
            Request::Focus {
                generation, target, ..
            } => {
                if *generation == self.generation && Some(*target) == self.target {
                    return Ok(Reply::Unchanged);
                }
                if *generation <= self.generation {
                    return Err(CoreError::StaleControl);
                }
                self.generation = *generation;
                self.target = Some(*target);
                Ok(Reply::Unchanged)
            }
            Request::Input {
                generation,
                input: pane::InteractiveInput::Key(_),
                ..
            } => {
                if *generation != self.generation
                    || self.target != Some(pane::FocusTarget::Terminal)
                {
                    return Err(CoreError::StaleControl);
                }
                self.keys.push(*generation);
                Ok(Reply::Unchanged)
            }
            Request::View { visible, .. } => {
                self.visible = Some(*visible);
                Ok(Reply::Unchanged)
            }
            _ => Ok(Reply::Unchanged),
        }
    }
}

#[test]
fn a_reopened_presentation_is_interactive_at_once_after_many_focus_changes() {
    let controls = PaneControls::default();
    let mut core = FocusCore::default();
    for changes in [0, 1, 15, 100] {
        let presenter = presenter_for(&controls.pane([7; 32]));
        let mut old = Adapter::attached(&presenter).unwrap();
        for change in 0..changes {
            old.handle.interactive_focus(change % 2 == 1, true);
            old.active
                .sync_focus(&old.handle.state, &mut |request| {
                    presenter.send(request, |request| core.handle(request))
                })
                .unwrap();
        }
        // Command-Q closes the window; the same client reopens a new one.
        presenter.retire(old.active.lease, |request| core.handle(request));
        // Closing every window leaves the Pane unfocused and without visual demand.
        assert_eq!(core.target, Some(pane::FocusTarget::Unfocused));
        assert_eq!(core.visible, Some(false));
        let successor = presenter_for(&controls.pane([7; 32]));
        let mut new = Adapter::attached(&successor).unwrap();
        new.handle.key(KeyInput::text_input("x"));
        new.drain(|request| successor.send(request, |request| core.handle(request)))
            .unwrap_or_else(|error| {
                panic!("after {changes} focus changes the first focus was refused: {error:?}")
            });
        assert_eq!(core.target, Some(pane::FocusTarget::Terminal));
        assert_eq!(core.keys.last(), Some(&core.generation));
    }
}

#[test]
fn a_dismissed_presentations_paused_input_cannot_follow_its_successors_focus() {
    let controls = PaneControls::default();
    let mut core = FocusCore::default();
    let presenter = presenter_for(&controls.pane([7; 32]));
    let mut old = Adapter::attached(&presenter).unwrap();
    old.handle.key(KeyInput::text_input("old"));
    let successor = presenter_for(&controls.pane([7; 32]));
    let mut new = Adapter::attached(&successor).unwrap();
    new.drain(|request| successor.send(request, |request| core.handle(request)))
        .unwrap();
    let acknowledged = (core.generation, core.target);
    // The predecessor resumes its paused admission after the successor's focus barrier.
    let mut reached = 0;
    let _ = old.drain(|request| {
        presenter.send(request, |request| {
            reached += 1;
            core.handle(request)
        })
    });
    presenter.retire(old.active.lease, |request| {
        reached += 1;
        core.handle(request)
    });
    assert_eq!(reached, 0, "a retired presenter reaches no server");
    assert!(core.keys.is_empty());
    assert_eq!((core.generation, core.target), acknowledged);
}

#[test]
fn a_dismissed_window_whose_worker_starts_late_cannot_revoke_its_reopened_successor() {
    let controls = PaneControls::default();
    let (old, _) = CoreSessionFactory::for_pane(
        MachineConnection::for_identity("spaceterm-development").unwrap(),
        &controls,
        crate::platform::runtime_local_filesystem(),
        [7; 32],
        Arc::default(),
    );
    // The old window was created first and closed before its worker ran.
    let reservation = old.control.reserve();
    let successor = presenter_for(&controls.pane([7; 32]));
    let focus = Request::Focus {
        lease: Adapter::new().active.lease,
        generation: 10,
        target: pane::FocusTarget::Terminal,
    };
    successor.send(&focus, |_| Ok(Reply::Unchanged)).unwrap();
    let (_, input) = mpsc::sync_channel(1);
    let (events, _output) = async_channel::bounded(2);
    let (semantics, _semantics) = async_channel::bounded(1);
    let (effects, _clipboard) = ClientEffects::new(Arc::new(|| {}));
    // The dismissed worker's production entry point. Its view is gone, so it connects to
    // nothing.
    present(
        old,
        (reservation, Arc::new(AtomicBool::new(false))),
        input,
        (events, semantics),
        Arc::new(Mutex::new(PaneSize {
            columns: 20,
            rows: 6,
            cell_width: 10,
            cell_height: 20,
        })),
        Arc::new(Mutex::new(TerminalAppearanceUpdate::builtin().unwrap())),
        (effects, 60),
    );
    assert!(
        successor.send(&focus, |_| Ok(Reply::Unchanged)).is_ok(),
        "the reopened window keeps its Pane"
    );
}

#[test]
fn an_exhausted_focus_sequence_fails_closed_instead_of_reusing_a_generation() {
    let controls = PaneControls::default();
    let presenter = presenter_for(&controls.pane([7; 32]));
    presenter
        .send(
            &Request::Focus {
                lease: Adapter::new().active.lease,
                generation: u64::MAX,
                target: pane::FocusTarget::Unfocused,
            },
            |_| Ok(Reply::Unchanged),
        )
        .unwrap();
    let successor = presenter_for(&controls.pane([7; 32]));
    assert!(matches!(
        Adapter::attached(&successor),
        Err(CoreError::Unsupported)
    ));
}

#[test]
fn queued_key_is_discarded_when_focus_moves_to_its_paste_confirmation() {
    let mut adapter = Adapter::new();
    let confirmation = adapter.confirmation();
    adapter.handle.key(KeyInput::text_input("queued"));
    adapter.handle.focus_paste_confirmation(confirmation.id);
    let mut written = false;
    adapter
        .drain(|request| {
            written |= matches!(
                request,
                Request::Input {
                    input: pane::InteractiveInput::Key(_),
                    ..
                }
            );
            Ok(Reply::Unchanged)
        })
        .unwrap();
    assert!(
        !written,
        "a queued key must not enter the terminal after modal focus transfer"
    );
}

#[test]
fn blur_and_refocus_discard_queued_keys_but_allow_current_input_method_text() {
    let mut adapter = Adapter::new();
    adapter.handle.key(KeyInput::text_input("stale"));
    adapter.handle.interactive_focus(false, false);
    adapter.handle.interactive_focus(false, true);
    adapter.handle.key(KeyInput::text_input("not-focused"));
    adapter.handle.key(KeyInput::input_method_commit("日本語"));
    let mut text = Vec::new();
    adapter
        .drain(|request| {
            if let Request::Input {
                input: pane::InteractiveInput::Key(key),
                ..
            } = request
            {
                text.push(key.text.clone());
            }
            Ok(Reply::Unchanged)
        })
        .unwrap();
    assert_eq!(text, vec![Some("日本語".into())]);
}

/// A paste bound to a Terminal Session reaches it, and never the Session the Pane attached to
/// after the caller last looked: not one admitted under the new lease, and not one queued under
/// the old lease that the new one would otherwise send.
#[test]
fn a_paste_bound_to_a_terminal_session_never_reaches_the_next() {
    let mut adapter = Adapter::new();
    let old = adapter.active.lease.session;
    adapter.handle.state.attached_to(old);
    let queued = adapter
        .handle
        .request_paste_into(super::super::PastePayload::from("queued".to_owned()), old);
    // The connection attaches to Session 9 under a new lease and epoch.
    let next = [9; 32];
    adapter.handle.state.attached_to(next);
    adapter.active.epoch = adapter.handle.state.invalidate();
    adapter.active.lease.session = next;
    adapter.handle.state.set(CorePaneStatus::Connected);
    {
        let mut interaction = adapter.handle.state.interaction.lock().unwrap();
        interaction.interactive = true;
        interaction.reading = true;
    }
    adapter.handle.interactive_focus(true, true);
    let stale = adapter
        .handle
        .request_paste_into(super::super::PastePayload::from("stale".to_owned()), old);
    assert_eq!(
        stale.try_recv().unwrap().unwrap(),
        super::super::PasteRequestOutcome::Rejected(
            super::super::paste::PasteRejection::TerminalSessionChanged
        )
    );
    let current = adapter
        .handle
        .request_paste_into(super::super::PastePayload::from("current".to_owned()), next);
    let mut pasted = Vec::new();
    adapter
        .drain(|request| match request {
            Request::Input {
                lease,
                input: pane::InteractiveInput::Paste { text },
                ..
            } => {
                pasted.push((lease.session, text.clone()));
                Ok(Reply::Paste(pane::PasteOutcome::Written))
            }
            _ => Ok(Reply::Unchanged),
        })
        .unwrap();
    assert_eq!(pasted, [(next, "current".to_owned())]);
    assert_eq!(
        current.try_recv().unwrap().unwrap(),
        super::super::PasteRequestOutcome::Written
    );
    assert_eq!(
        queued.try_recv().unwrap().unwrap(),
        super::super::PasteRequestOutcome::Rejected(
            super::super::paste::PasteRejection::TerminalUnfocused
        ),
        "the old lease's paste was never sent"
    );
}

/// A wait for this client's paste to settle ends once the Core answers it, and not before, so
/// a paste refused behind it asks again exactly then.
#[test]
fn a_paste_settles_when_the_core_answers_it() {
    let mut adapter = Adapter::new();
    adapter.handle.interactive_focus(true, true);
    let _first = adapter
        .handle
        .request_paste(super::super::PastePayload::from("one".to_owned()));
    let settled = adapter.handle.paste_settled();
    assert!(
        settled.try_recv().is_err(),
        "the paste is still with the Core"
    );
    adapter
        .drain(|request| match request {
            Request::Input {
                input: pane::InteractiveInput::Paste { .. },
                ..
            } => Ok(Reply::Paste(pane::PasteOutcome::Written)),
            _ => Ok(Reply::Unchanged),
        })
        .unwrap();
    assert!(settled.try_recv().is_ok());
    assert!(
        adapter.handle.paste_settled().try_recv().is_ok(),
        "with no paste held, a wait ends at once"
    );
}

/// A confirmation the Pane cancels holds this client's paste until the Core answers the
/// cancellation, then a wait for the paste to settle ends.
#[test]
fn a_cancelled_confirmation_settles_when_the_core_answers_it() {
    let mut adapter = Adapter::new();
    let confirmation = adapter.confirmation();
    let settled = adapter.handle.paste_settled();
    assert!(settled.try_recv().is_err(), "the confirmation is open");
    let _cancelled = adapter
        .handle
        .resolve_paste(confirmation.id, super::super::PasteDecision::Cancel);
    assert!(
        settled.try_recv().is_err(),
        "the cancellation is with the Core"
    );
    adapter
        .drain(|request| match request {
            Request::Input {
                input: pane::InteractiveInput::ResolvePaste { confirm: false, .. },
                ..
            } => Ok(Reply::Paste(pane::PasteOutcome::Cancelled)),
            _ => Ok(Reply::Unchanged),
        })
        .unwrap();
    assert!(settled.try_recv().is_ok());
}

/// A paste behind this client's own earlier paste, still unanswered, is refused for that reason,
/// not as one waiting on a confirmation the person could answer.
#[test]
fn a_paste_behind_this_clients_unsettled_paste_is_refused_as_such() {
    let adapter = Adapter::new();
    let _first = adapter
        .handle
        .request_paste(super::super::PastePayload::from("one".to_owned()));
    let second = adapter
        .handle
        .request_paste(super::super::PastePayload::from("two".to_owned()));
    assert_eq!(
        second.try_recv().unwrap().unwrap(),
        super::super::PasteRequestOutcome::Rejected(
            super::super::paste::PasteRejection::EarlierPasteUnsettled
        )
    );
}

#[test]
fn an_inflight_paste_confirmation_is_cancelled_after_local_focus_loss() {
    let mut adapter = Adapter::new();
    let response = adapter
        .handle
        .request_paste(super::super::PastePayload::from("one\ntwo".to_owned()));
    let state = Arc::clone(&adapter.handle.state);
    let mut cancelled = Vec::new();
    adapter
        .drain(|request| match request {
            Request::Input {
                input: pane::InteractiveInput::Paste { .. },
                ..
            } => {
                state
                    .interaction
                    .lock()
                    .unwrap()
                    .focus(pane::FocusTarget::Unfocused);
                Ok(Reply::Paste(pane::PasteOutcome::ConfirmationRequired(
                    pane::PasteConfirmation {
                        id: 42,
                        byte_len: 7,
                        line_count: 2,
                        multiline: true,
                        control_bytes: false,
                        closing_fence: false,
                    },
                )))
            }
            Request::Input {
                input: pane::InteractiveInput::ResolvePaste { id, confirm },
                ..
            } => {
                cancelled.push((*id, *confirm));
                Ok(Reply::Paste(pane::PasteOutcome::Cancelled))
            }
            _ => Ok(Reply::Unchanged),
        })
        .unwrap();
    assert_eq!(cancelled, vec![(42, false)]);
    assert_eq!(
        response.try_recv().unwrap().unwrap(),
        super::super::PasteRequestOutcome::Rejected(
            super::super::paste::PasteRejection::TerminalUnfocused
        )
    );
    assert!(
        adapter
            .handle
            .state
            .interaction
            .lock()
            .unwrap()
            .pending
            .is_none()
    );
}

#[test]
fn a_confirmation_queued_before_reconnection_cannot_authorize_the_replacement_lease() {
    let mut adapter = Adapter::new();
    let confirmation = adapter.confirmation();
    adapter.handle.focus_paste_confirmation(confirmation.id);
    let response = adapter
        .handle
        .resolve_paste(confirmation.id, super::super::PasteDecision::Confirm);
    let previous_generation = adapter.handle.input_generation();
    let epoch = adapter.handle.state.invalidate();
    adapter.handle.state.set(CorePaneStatus::Connected);
    adapter.handle.state.interaction.lock().unwrap().interactive = true;
    adapter.handle.interactive_focus(true, true);
    adapter.active.epoch = epoch;
    adapter.active.lease.connection = [9; 32];
    adapter.active.focus_sent = None;
    adapter
        .drain(|_| panic!("stale approval reached the replacement connection"))
        .unwrap();
    assert_ne!(adapter.handle.input_generation(), previous_generation);
    assert_eq!(
        response.try_recv().unwrap().unwrap(),
        super::super::PasteResolution::Stale
    );
}

#[test]
fn modal_paste_is_single_use_and_lost_confirmation_reply_is_typed_as_uncertain() {
    for acknowledgement in [
        Err(CoreError::Protocol),
        Ok(Reply::Unchanged),
        Ok(Reply::Paste(pane::PasteOutcome::Rejected(
            pane::PasteRejection::Empty,
        ))),
    ] {
        let mut adapter = Adapter::new();
        let confirmation = adapter.confirmation();
        adapter.handle.focus_paste_confirmation(confirmation.id);
        let response = adapter
            .handle
            .resolve_paste(confirmation.id, super::super::PasteDecision::Confirm);
        let expected_lease = adapter.active.lease;
        let result = adapter.drain(|request| match request {
            Request::Input {
                lease,
                input:
                    pane::InteractiveInput::ResolvePaste {
                        id: 17,
                        confirm: true,
                    },
                ..
            } => {
                assert_eq!(*lease, expected_lease);
                acknowledgement.clone()
            }
            _ => Ok(Reply::Unchanged),
        });
        assert_eq!(result, Err(CoreError::Protocol));
        assert_eq!(
            response.try_recv().unwrap().unwrap(),
            super::super::PasteResolution::Unconfirmed
        );
        assert!(adapter.unconfirmed);
        let duplicate = adapter
            .handle
            .resolve_paste(confirmation.id, super::super::PasteDecision::Confirm);
        assert_eq!(
            duplicate.try_recv().unwrap().unwrap(),
            super::super::PasteResolution::Stale
        );

        // Reconnection retains the outcome until the UI takes its warning once.
        let epoch = adapter.handle.state.invalidate();
        let mapping = ScreenMapping {
            epoch,
            local: PresentationGeneration::from_counter(10),
            wire: 3,
            size: *adapter.handle.size.lock().unwrap(),
            mouse_tracking: false,
            alternate: false,
            alternate_scroll: false,
        };
        adapter
            .handle
            .state
            .connected(epoch, mapping, true)
            .unwrap();
        assert!(
            adapter.handle.take_paste_unconfirmed(),
            "reconnection lost the retained paste warning"
        );
        assert!(
            !adapter.handle.take_paste_unconfirmed(),
            "warning was delivered twice"
        );

        adapter
            .handle
            .state
            .connected(epoch, mapping, true)
            .unwrap();
        adapter.handle.state.invalidate();
        assert!(
            !adapter.handle.take_paste_unconfirmed(),
            "a stale warning crossed a connection epoch"
        );
    }
}

#[test]
fn incompatible_paste_request_acknowledgements_do_not_claim_that_nothing_was_written() {
    for acknowledgement in [
        Reply::Unchanged,
        Reply::Paste(pane::PasteOutcome::Cancelled),
    ] {
        let mut adapter = Adapter::new();
        let response = adapter
            .handle
            .request_paste(super::super::PastePayload::from("safe".to_owned()));
        let result = adapter.drain(|request| {
            Ok(
                if matches!(
                    request,
                    Request::Input {
                        input: pane::InteractiveInput::Paste { .. },
                        ..
                    }
                ) {
                    acknowledgement.clone()
                } else {
                    Reply::Unchanged
                },
            )
        });
        assert_eq!(result, Err(CoreError::Protocol));
        assert_eq!(
            response.try_recv().unwrap().unwrap(),
            super::super::PasteRequestOutcome::Unconfirmed
        );
        assert!(adapter.unconfirmed);
    }
}

#[test]
fn modal_dismissal_restores_focus_after_the_already_approved_paste() {
    let mut adapter = Adapter::new();
    let confirmation = adapter.confirmation();
    adapter.handle.focus_paste_confirmation(confirmation.id);
    let response = adapter
        .handle
        .resolve_paste(confirmation.id, super::super::PasteDecision::Confirm);
    adapter.handle.interactive_focus(true, true);
    // A paste made before the Core acknowledges the answer waits on this client, not on a
    // dialog the person already closed.
    let next = adapter
        .handle
        .request_paste(super::super::PastePayload::from("next".to_owned()));
    assert_eq!(
        next.try_recv().unwrap().unwrap(),
        super::super::PasteRequestOutcome::Rejected(
            super::super::paste::PasteRejection::EarlierPasteUnsettled
        )
    );
    adapter.handle.key(KeyInput::text_input("after"));
    let mut order = Vec::new();
    adapter
        .drain(|request| match request {
            Request::Input {
                input: pane::InteractiveInput::ResolvePaste { confirm: true, .. },
                ..
            } => {
                order.push("paste");
                Ok(Reply::Paste(pane::PasteOutcome::Written))
            }
            Request::Input {
                input: pane::InteractiveInput::Key(_),
                ..
            } => {
                order.push("key");
                Ok(Reply::Unchanged)
            }
            Request::Focus {
                target: pane::FocusTarget::Terminal,
                ..
            } => {
                order.push("focus");
                Ok(Reply::Unchanged)
            }
            _ => Ok(Reply::Unchanged),
        })
        .unwrap();
    assert_eq!(order, vec!["paste", "focus", "key"]);
    assert_eq!(
        response.try_recv().unwrap().unwrap(),
        super::super::PasteResolution::Written
    );
}

#[test]
fn leaving_the_pane_cancels_an_approval_even_after_modal_focus_restoration() {
    let mut adapter = Adapter::new();
    let confirmation = adapter.confirmation();
    adapter.handle.focus_paste_confirmation(confirmation.id);
    let response = adapter
        .handle
        .resolve_paste(confirmation.id, super::super::PasteDecision::Confirm);
    adapter.handle.interactive_focus(true, true);
    adapter.handle.interactive_focus(false, false);
    adapter.handle.interactive_focus(true, true);
    adapter
        .drain(|request| {
            assert!(
                !matches!(request, Request::Input { .. }),
                "an approval crossed unrelated focus loss"
            );
            Ok(Reply::Unchanged)
        })
        .unwrap();
    assert_eq!(
        response.try_recv().unwrap().unwrap(),
        super::super::PasteResolution::Stale
    );
}

#[test]
fn an_unsupported_refusal_drops_only_that_message() {
    let mut adapter = Adapter::new();
    adapter.handle.key(KeyInput::text_input("before"));
    adapter
        .drain(|request| {
            if matches!(request, Request::Input { .. }) {
                Err(CoreError::Unsupported)
            } else {
                Ok(Reply::Unchanged)
            }
        })
        .unwrap();
    assert!(adapter.handle.interactive_input_available());
    assert_eq!(adapter.handle.state.status(), CorePaneStatus::Connected);
    adapter.handle.key(KeyInput::input_method_commit("after"));
    let mut sent = 0;
    adapter
        .drain(|request| {
            sent += usize::from(matches!(request, Request::Input { .. }));
            Ok(Reply::Unchanged)
        })
        .unwrap();
    assert_eq!(sent, 1, "input after the refusal still reaches the server");
}

fn assert_tracked_continuation_after_output(tracking_after_output: bool) {
    use super::super::pointer_input::*;
    let mut adapter = Adapter::new();
    let press_screen = adapter.tracking_screen(8, 91, true);
    let pointer = PointerInput {
        generation: press_screen.local,
        phase: PointerPhase::Press,
        button: Some(PointerButton::Left),
        position: SurfacePosition { x: 15.0, y: 50.0 },
        modifiers: InputModifiers::default(),
        shift_selection: ShiftSelectionPolicy::ReportToApplication,
    };
    let mut delivered = Vec::new();
    let lease = adapter.active.lease;
    let mut core = |request: &Request| {
        // A wheel needs only its grid, so output arriving after the paint never drops it.
        if let Request::Input {
            input: pane::InteractiveInput::Wheel(wheel),
            ..
        } = request
        {
            delivered.push(("wheel", wheel.screen_generation));
        }
        if let Request::Input {
            lease: actual,
            input: pane::InteractiveInput::Pointer(pointer),
            ..
        } = request
        {
            assert_eq!(*actual, lease);
            delivered.push((
                match pointer.phase {
                    pane::PointerPhase::Press => "press",
                    pane::PointerPhase::Motion => "motion",
                    pane::PointerPhase::Release => "release",
                },
                pointer.screen_generation,
            ));
        }
        Ok(Reply::Unchanged)
    };
    adapter.handle.pointer(pointer);
    adapter.drain(&mut core).unwrap();
    let next_screen = adapter.tracking_screen(9, 92, tracking_after_output);
    // Starts and buttonless motion must not borrow the continuation range.
    adapter.handle.pointer(pointer);
    adapter.handle.pointer(PointerInput {
        phase: PointerPhase::Motion,
        button: None,
        ..pointer
    });
    adapter.handle.wheel(WheelInput {
        generation: pointer.generation,
        horizontal_steps: 0,
        vertical_steps: 1,
        phase: WheelPhase::GestureChanged,
        position: pointer.position,
        modifiers: pointer.modifiers,
        shift_selection: pointer.shift_selection,
    });
    let continuation = PointerInput {
        generation: if tracking_after_output {
            pointer.generation
        } else {
            next_screen.local
        },
        ..pointer
    };
    adapter.handle.pointer(PointerInput {
        phase: PointerPhase::Motion,
        ..continuation
    });
    adapter.handle.pointer(PointerInput {
        phase: PointerPhase::Release,
        ..continuation
    });
    adapter.drain(&mut core).unwrap();
    let clickable = if tracking_after_output {
        next_screen
    } else {
        adapter.tracking_screen(10, 93, true)
    };
    adapter.handle.pointer(PointerInput {
        generation: clickable.local,
        ..pointer
    });
    adapter.drain(&mut core).unwrap();
    let mut expected = vec![("press", 91)];
    // The program receives the wheel only while it tracks the mouse; otherwise it scrolls this
    // client's view.
    if tracking_after_output {
        expected.push(("wheel", 92));
    }
    expected.extend([("motion", 92), ("release", 92), ("press", clickable.wire)]);
    assert_eq!(
        delivered, expected,
        "tracking after output: {tracking_after_output}"
    );
}

#[test]
fn tracked_continuations_survive_a_newer_screen() {
    assert_tracked_continuation_after_output(true);
}

#[test]
fn tracked_continuations_survive_tracking_exit() {
    assert_tracked_continuation_after_output(false);
}

#[test]
fn continuations_never_retag_a_previous_epoch() {
    use super::super::pointer_input::*;
    {
        let mut adapter = Adapter::new();
        let old_screen = adapter.tracking_screen(8, 91, true);
        let pointer = PointerInput {
            generation: old_screen.local,
            phase: PointerPhase::Press,
            button: Some(PointerButton::Left),
            position: SurfacePosition { x: 15.0, y: 50.0 },
            modifiers: InputModifiers::default(),
            shift_selection: ShiftSelectionPolicy::ReportToApplication,
        };
        adapter.handle.pointer(pointer);
        adapter.drain(|_| Ok(Reply::Unchanged)).unwrap();
        adapter.active.epoch = adapter.handle.state.invalidate();
        adapter.active.lease.connection = [9; 32];
        adapter.active.focus_sent = None;
        adapter.handle.state.interaction.lock().unwrap().interactive = true;
        let replacement = adapter.tracking_screen(9, 92, true);
        adapter.handle.pointer(PointerInput {
            phase: PointerPhase::Release,
            ..pointer
        });
        adapter.handle.pointer(PointerInput {
            phase: PointerPhase::Motion,
            ..pointer
        });
        adapter.handle.pointer(PointerInput {
            generation: replacement.local,
            ..pointer
        });
        let mut delivered = Vec::new();
        adapter
            .drain(|request| {
                if let Request::Input {
                    input: pane::InteractiveInput::Pointer(pointer),
                    ..
                } = request
                {
                    delivered.push((
                        matches!(pointer.phase, pane::PointerPhase::Press),
                        pointer.screen_generation,
                    ));
                }
                Ok(Reply::Unchanged)
            })
            .unwrap();
        assert_eq!(delivered, vec![(true, 92)]);
    }
}

#[test]
fn same_wire_size_resize_keeps_quiet_pointer_and_wheel_input_at_the_new_fitted_cells() {
    use super::super::{
        geometry::{BackingScale, CellGridSize, LogicalCellSize, LogicalPosition, LogicalSize},
        pointer_input::*,
    };
    let mut adapter = Adapter::new();
    let geometry = |width| {
        TerminalGeometry::from_viewport(
            LogicalSize::new(width, 432.0),
            LogicalCellSize::new(8.0, 18.0),
            BackingScale::ONE,
            CellGridSize::new(2, 2),
        )
    };
    let original = geometry(640.0);
    adapter.handle.resize(original);
    adapter.drain(|_| Ok(Reply::Unchanged)).unwrap();
    adapter
        .handle
        .state
        .connected(
            adapter.active.epoch,
            ScreenMapping {
                epoch: adapter.active.epoch,
                local: PresentationGeneration::from_counter(8),
                wire: 91,
                size: pane_size(original),
                mouse_tracking: true,
                alternate: false,
                alternate_scroll: false,
            },
            false,
        )
        .unwrap();
    let resized = geometry(641.0);
    assert_eq!(pane_size(original), pane_size(resized));
    adapter.handle.resize(resized);
    // A quiet server acknowledges this unchanged wire size without a Screen.
    adapter.drain(|_| Ok(Reply::Unchanged)).unwrap();
    let cell = resized.logical_cell_size();
    let position =
        resized.to_backing_position(LogicalPosition::new(cell.width * 10.5, cell.height * 5.5));
    let position = SurfacePosition {
        x: position.x,
        y: position.y,
    };
    adapter.handle.pointer(PointerInput {
        generation: PresentationGeneration::from_counter(8),
        phase: PointerPhase::Press,
        button: Some(PointerButton::Left),
        position,
        modifiers: InputModifiers::default(),
        shift_selection: ShiftSelectionPolicy::ReportToApplication,
    });
    adapter.handle.wheel(WheelInput {
        generation: PresentationGeneration::from_counter(8),
        horizontal_steps: 0,
        vertical_steps: 1,
        phase: WheelPhase::GestureChanged,
        position,
        modifiers: InputModifiers::default(),
        shift_selection: ShiftSelectionPolicy::ReportToApplication,
    });
    let mut delivered = Vec::new();
    let lease = adapter.active.lease;
    adapter
        .drain(|request| {
            if let Request::Input {
                lease: actual,
                input,
                ..
            } = request
            {
                assert_eq!(*actual, lease);
                match input {
                    pane::InteractiveInput::Pointer(pointer) => {
                        delivered.push(("pointer", pointer.screen_generation, pointer.x, pointer.y))
                    }
                    pane::InteractiveInput::Wheel(wheel) => {
                        delivered.push(("wheel", wheel.screen_generation, wheel.x, wheel.y))
                    }
                    _ => panic!("unexpected interactive input"),
                }
            }
            Ok(Reply::Unchanged)
        })
        .unwrap();
    assert_eq!(
        delivered.len(),
        2,
        "same-grid resize disabled quiet application mouse input"
    );
    assert_eq!((delivered[0].0, delivered[0].1), ("pointer", 91));
    assert_eq!((delivered[1].0, delivered[1].1), ("wheel", 91));
    for (_, _, x, y) in delivered {
        assert!(
            (x - 84.0).abs() < 0.001,
            "pointer mapping used the old fitted width: {x}"
        );
        assert!((y - 99.0).abs() < 0.001);
    }
}

/// Another client's size can shape the screen this client shows, so pointer input maps onto the
/// screen the Core last sent, whatever its size, and onto its replacement once that arrives.
#[test]
fn a_screen_of_another_size_maps_pointer_input_as_it_is_shown() {
    use super::super::{
        geometry::{BackingScale, CellGridSize, LogicalCellSize},
        pointer_input::*,
    };
    let mut adapter = Adapter::new();
    let original = *adapter.handle.size.lock().unwrap();
    let mapping = ScreenMapping {
        epoch: adapter.active.epoch,
        local: PresentationGeneration::from_counter(8),
        wire: 91,
        size: original,
        mouse_tracking: true,
        alternate: false,
        alternate_scroll: false,
    };
    adapter
        .handle
        .state
        .connected(adapter.active.epoch, mapping, false)
        .unwrap();
    let resized = TerminalGeometry::from_grid(
        CellGridSize::new(21, 6),
        LogicalCellSize::new(10.0, 20.0),
        BackingScale::ONE,
    );
    adapter.handle.resize(resized);
    adapter.drain(|_| Ok(Reply::Unchanged)).unwrap();
    // Initial readiness can receive the old Screen before its resize is applied.
    adapter
        .handle
        .state
        .connected(adapter.active.epoch, mapping, false)
        .unwrap();
    let pointer = PointerInput {
        generation: mapping.local,
        phase: PointerPhase::Press,
        button: Some(PointerButton::Left),
        position: SurfacePosition { x: 15.0, y: 50.0 },
        modifiers: InputModifiers::default(),
        shift_selection: ShiftSelectionPolicy::ReportToApplication,
    };
    adapter.handle.pointer(pointer);
    let mut shown = Vec::new();
    adapter
        .drain(|request| {
            if let Request::Input {
                input: pane::InteractiveInput::Pointer(pointer),
                ..
            } = request
            {
                shown.push(pointer.screen_generation);
            }
            Ok(Reply::Unchanged)
        })
        .unwrap();
    assert_eq!(shown, vec![91], "the screen shown now takes the pointer");
    // The resize itself publishes this authoritative replacement, without shell output.
    let replacement = ScreenMapping {
        local: PresentationGeneration::from_counter(9),
        wire: 92,
        size: pane_size(resized),
        ..mapping
    };
    adapter
        .handle
        .state
        .connected(adapter.active.epoch, replacement, false)
        .unwrap();
    adapter.handle.pointer(PointerInput {
        generation: replacement.local,
        ..pointer
    });
    let mut delivered = Vec::new();
    adapter
        .drain(|request| {
            if let Request::Input {
                input: pane::InteractiveInput::Pointer(pointer),
                ..
            } = request
            {
                delivered.push((pointer.screen_generation, pointer.x, pointer.y));
            }
            Ok(Reply::Unchanged)
        })
        .unwrap();
    assert_eq!(delivered, vec![(92, 15.0, 50.0)]);
}

#[test]
fn pointer_coordinates_use_fitted_cells_and_the_authoritative_screen_revision() {
    use super::super::{
        geometry::{BackingScale, CellGridSize, LogicalCellSize, LogicalPosition, LogicalSize},
        pointer_input::*,
    };
    let mut adapter = Adapter::new();
    let geometry = TerminalGeometry::from_viewport(
        LogicalSize::new(201.0, 122.0),
        LogicalCellSize::new(10.0, 20.0),
        BackingScale::new(1.5).unwrap(),
        CellGridSize::new(2, 2),
    );
    adapter.handle.resize(geometry);
    adapter.drain(|_| Ok(Reply::Unchanged)).unwrap();
    adapter.handle.state.interaction.lock().unwrap().screen = Some(ScreenMapping {
        epoch: adapter.active.epoch,
        local: PresentationGeneration::from_counter(8),
        wire: 91,
        size: pane_size(geometry),
        mouse_tracking: true,
        alternate: false,
        alternate_scroll: false,
    });
    let cell = geometry.logical_cell_size();
    let position =
        geometry.to_backing_position(LogicalPosition::new(cell.width * 1.5, cell.height * 2.5));
    let input = PointerInput {
        generation: PresentationGeneration::from_counter(8),
        phase: PointerPhase::Press,
        button: Some(PointerButton::Left),
        position: SurfacePosition {
            x: position.x,
            y: position.y,
        },
        modifiers: InputModifiers::default(),
        shift_selection: ShiftSelectionPolicy::ReportToApplication,
    };
    adapter.handle.pointer(PointerInput {
        generation: PresentationGeneration::from_counter(7),
        ..input
    });
    adapter.handle.pointer(input);
    let mut coordinates = Vec::new();
    adapter
        .drain(|request| {
            if let Request::Input {
                input: pane::InteractiveInput::Pointer(pointer),
                ..
            } = request
            {
                coordinates.push((pointer.screen_generation, pointer.x, pointer.y));
            }
            Ok(Reply::Unchanged)
        })
        .unwrap();
    assert_eq!(
        coordinates.len(),
        1,
        "stale presentation input must be discarded"
    );
    assert_eq!(coordinates[0].0, 91);
    assert!(
        (coordinates[0].1 - 22.5).abs() < 0.001,
        "wrong fitted-cell x: {:?}",
        coordinates[0]
    );
    assert!(
        (coordinates[0].2 - 75.0).abs() < 0.001,
        "wrong fitted-cell y: {:?}",
        coordinates[0]
    );
}

#[test]
fn only_an_interactive_connection_accepts_input() {
    use crate::terminal::InteractiveInput;
    let state = CorePaneState::new();
    assert_eq!(
        state.interactive_input(),
        InteractiveInput::Pending,
        "a Pane still attaching takes no input yet"
    );
    state.interaction.lock().unwrap().interactive = true;
    state.set(CorePaneStatus::Connected);
    assert_eq!(state.interactive_input(), InteractiveInput::Accepted);
    state.invalidate();
    assert_eq!(
        state.interactive_input(),
        InteractiveInput::Pending,
        "an interrupted connection takes no input until it is interactive again"
    );
    state.set(CorePaneStatus::Connected);
    assert_eq!(state.interactive_input(), InteractiveInput::Pending);
}

#[test]
fn a_resolving_update_keeps_the_pane_reconnecting_and_retains_a_waiting_start() {
    let state = CorePaneState::new();
    state.start_restored.store(true, Ordering::Release);
    assert!(state.connection_failed(CoreError::ActivationUnresolved));
    assert_eq!(state.status(), CorePaneStatus::Reconnecting);
    // Start Session waits for a new observation.
    assert!(state.start_waiting());
    // A deliberate Stop and permanent refusals still wait for the person.
    for error in [
        CoreError::Stopped,
        CoreError::AuthenticationRefused,
        CoreError::IncompatibleProtocol(
            spaceterm_core::protocol::version::Incompatible::ListenerTooOld,
        ),
    ] {
        let state = CorePaneState::new();
        assert!(!state.connection_failed(error), "{error:?}");
        assert_eq!(state.status(), CorePaneStatus::Failed(error));
    }
}

#[test]
fn persistent_protocol_failure_stops_after_three_automatic_reconnections() {
    let state = CorePaneState::new();
    for _ in 0..3 {
        assert!(state.connection_failed(CoreError::Protocol));
    }
    assert!(!state.connection_failed(CoreError::Protocol));
    assert_eq!(state.status(), CorePaneStatus::Failed(CoreError::Protocol));
}

#[test]
fn a_brief_screen_between_protocol_failures_does_not_renew_automatic_retries() {
    let adapter = Adapter::new();
    let state = &adapter.handle.state;
    for sequence in 1..=3 {
        assert!(state.connection_failed(CoreError::Protocol));
        adapter.tracking_screen(sequence, sequence, false);
    }
    assert!(!state.connection_failed(CoreError::Protocol));
    assert_eq!(state.status(), CorePaneStatus::Failed(CoreError::Protocol));
    state.retry();
    assert!(state.connection_failed(CoreError::Protocol));
}

#[test]
fn an_outage_during_protocol_recovery_retains_the_original_failure() {
    let state = CorePaneState::new();
    assert!(state.connection_failed(CoreError::Protocol));
    assert!(state.connection_failed(CoreError::NotRunning));
    assert!(state.connection_failed(CoreError::NotRunning));
    assert!(!state.connection_failed(CoreError::NotRunning));
    assert_eq!(state.status(), CorePaneStatus::Failed(CoreError::Protocol));
}

#[test]
fn paired_reachability_does_not_renew_protocol_recovery_or_identity_refusals() {
    use spaceterm_core::direct::DirectError;
    {
        for refusal in [
            DirectError::PinMismatch,
            DirectError::Revoked,
            DirectError::AuthenticationRefused,
            DirectError::CredentialUnavailable,
            DirectError::InteractionRequired,
            DirectError::IncompatibleProtocol,
        ] {
            let state = CorePaneState::new();
            assert!(state.connection_failed(CoreError::Direct(DirectError::Transport)));
            assert!(!state.connection_failed(CoreError::Direct(refusal)));
            state.core_reachable();
            assert!(!state.retry.load(Ordering::Acquire));
        }

        let state = CorePaneState::new();
        assert!(state.connection_failed(CoreError::Direct(DirectError::Transport)));
        assert!(state.connection_failed(CoreError::Protocol));
        for retryable in [true, false] {
            state.core_reachable();
            assert!(!state.retry.load(Ordering::Acquire));
            assert_eq!(
                state.connection_failed(CoreError::Direct(DirectError::Transport)),
                retryable
            );
        }
        assert_eq!(state.status(), CorePaneStatus::Failed(CoreError::Protocol));
    }
}

/// Selecting a Pane whose Session ended in this server run, by focus, Tab opening or a click,
/// queues nothing: only Start Session starts its shell.
#[test]
fn selecting_an_ended_pane_queues_no_start() {
    let ended = CorePaneState::new();
    ended.set(CorePaneStatus::SessionEnded(pane::SessionEnd::Exited {
        code: 1,
    }));
    ended.set_session_end(Some(pane::SessionEnd::Exited { code: 1 }));
    ended.select();
    assert!(!ended.selected.load(Ordering::Acquire));

    // A Pane retained across a server restart still starts on first use.
    let restored = CorePaneState::new();
    restored.set(CorePaneStatus::Restored);
    restored.select();
    assert!(restored.selected.load(Ordering::Acquire));
}

use spaceterm_core::connection::link::{ChannelEvent, ChannelSink as _};
use spaceterm_core::protocol::PaneEvent;

/// A Pane worker's pushed side for semantic tests: a real terminal, its server encoder, the
/// worker's inbox, its frame receiver and its semantic state, with the view's one-model channel.
struct PushedPane {
    adapter: Adapter,
    emulator: crate::terminal::emulator::TerminalEmulator,
    encoder: crate::runtime::screen_encoder::ScreenEncoder,
    inbox: Arc<super::inbox::Inbox>,
    screens: screen::ScreenReceiver<'static>,
    graphics: graphics::Graphics,
    predictor: prediction::Predictor,
    shown: Option<screen::Shown>,
    generation: PresentationGeneration,
    mapping: Option<ScreenMapping>,
    semantic: accessibility::Semantics,
    events: (
        async_channel::Sender<TerminalSessionEvent>,
        async_channel::Receiver<TerminalSessionEvent>,
    ),
    semantics: (
        async_channel::Sender<Arc<crate::terminal::accessibility::TerminalAccessibilityModel>>,
        async_channel::Receiver<Arc<crate::terminal::accessibility::TerminalAccessibilityModel>>,
    ),
    frame: u64,
    screen_generation: u64,
}

impl PushedPane {
    /// A demanded Pane whose terminal printed `history + 6` lines on a 20 by 6 grid.
    fn new(history: u64) -> Self {
        use super::super::geometry::{BackingScale, CellGridSize, LogicalCellSize};
        let adapter = Adapter::new();
        adapter
            .handle
            .state
            .reading
            .lock()
            .unwrap()
            .attach(adapter.active.lease.session);
        let mut emulator =
            crate::terminal::emulator::TerminalEmulator::new(TerminalGeometry::from_grid(
                CellGridSize::new(20, 6),
                LogicalCellSize::new(10.0, 20.0),
                BackingScale::ONE,
            ))
            .unwrap();
        for _ in 0..history + 5 {
            emulator.feed(b"line\r\n");
        }
        emulator.feed(b"line");
        let inbox = super::inbox::Inbox::new(Arc::new(|| {}));
        let mut semantic = accessibility::Semantics::new(Arc::default());
        // The link declares each demand to the inbox as it sends it.
        semantic
            .follow(true, |demand| {
                let pane::accessibility::Demand::Start { generation } = demand else {
                    panic!("demand starts")
                };
                inbox.demand(Some(generation));
                Ok(())
            })
            .unwrap();
        Self {
            adapter,
            emulator,
            encoder: Default::default(),
            inbox,
            screens: screen::ScreenReceiver::new(None, None, Arc::default()),
            graphics: Default::default(),
            predictor: Default::default(),
            shown: None,
            generation: PresentationGeneration::default(),
            mapping: None,
            semantic,
            events: async_channel::unbounded(),
            semantics: async_channel::bounded(1),
            frame: 0,
            screen_generation: 0,
        }
    }

    /// Pushes the terminal's current screen as the channel's next frame.
    fn push_frame(&mut self) {
        let screen = self.emulator.snapshot().unwrap().unwrap();
        self.screen_generation += 1;
        let capture = crate::runtime::screen_encoder::ScreenCapture {
            screen,
            generation: self.screen_generation,
            accessibility_revision: 0,
        };
        let base = (self.frame > 0).then_some(self.frame);
        self.frame += 1;
        let update = self.encoder.encode(&capture, self.frame, base).unwrap();
        self.inbox.deliver(ChannelEvent::Frame(Box::new(
            spaceterm_core::protocol::Frame {
                channel: spaceterm_core::protocol::Channel(1),
                frame: self.frame,
                base,
                input: 0,
                update,
            },
        )));
    }

    /// Pushes a revision as if the server captured it now: a tail without an origin gets the
    /// emulator's current one.
    fn push_semantics(&mut self, mut messages: Vec<pane::accessibility::Update>) {
        if let Some(tail) = messages.last_mut().and_then(|last| last.tail.as_mut())
            && tail.origin.is_none()
        {
            let origin = self.emulator.semantic_origin().unwrap();
            tail.origin = Some(pane::accessibility::Origin {
                epoch: origin.epoch,
                first: origin.first,
            });
        }
        for message in messages {
            self.inbox
                .deliver(ChannelEvent::Accessibility(Box::new(message)));
        }
    }

    fn push(&self, event: PaneEvent) {
        self.inbox.deliver(ChannelEvent::Pane(event));
    }

    /// One worker turn over everything pushed: the drain applies frames and stages semantics,
    /// each delivered screen is shown, and the drain's semantics publish after them, as
    /// `link::present` does. Returns the drain's flow and its Pane events.
    fn turn(&mut self) -> (super::inbox::Flow, Vec<PaneEvent>) {
        let state = &self.adapter.handle.state;
        let mut delivered = Vec::new();
        let flow = self
            .inbox
            .drain(
                &mut screen::Frames {
                    state,
                    screens: &mut self.screens,
                    epoch: self.adapter.active.epoch,
                    generation: &mut self.generation,
                    active_size: *self.adapter.handle.size.lock().unwrap(),
                    graphics: &mut self.graphics,
                    appearance: &self.adapter.handle.appearance,
                    semantic: &mut self.semantic,
                    shown: &mut self.shown,
                    predictor: &mut self.predictor,
                },
                |_| Ok::<_, CoreError>(()),
                |delivery| delivered.push(delivery),
            )
            .unwrap();
        let mut events = Vec::new();
        for delivery in delivered {
            match delivery {
                super::inbox::Delivery::Screen((screen, mapping)) => {
                    self.mapping = Some(
                        super::link::show(
                            state,
                            (&self.events.0, &self.semantics.0),
                            &mut self.semantic,
                            Some(screen),
                            (self.adapter.active.epoch, self.generation, mapping),
                            false,
                        )
                        .unwrap(),
                    );
                }
                super::inbox::Delivery::Pane(event) => events.push(event),
            }
        }
        if let Some(model) = self.semantic.publish(&state.accessibility, self.generation) {
            self.semantics.0.force_send(model).unwrap();
        }
        (flow, events)
    }

    /// The model the view holds now: the last one the worker sent.
    fn published(&self) -> Arc<crate::terminal::accessibility::TerminalAccessibilityModel> {
        self.semantics.1.try_recv().expect("a published model")
    }
}

/// A revision of `lines` rows numbered from 0, each holding "line", that inserts the rows from
/// `from` and shows the last 6.
fn semantic_lines(
    revision: u64,
    base: Option<u64>,
    from: u32,
    lines: u32,
) -> Vec<pane::accessibility::Update> {
    use pane::accessibility::{CellSpan, Header, Packer, RowUpdate, Run, Screen, Tail};
    let mut packer = Packer::new(Header {
        demand_generation: 1,
        revision,
        base,
        screen: Screen::Primary,
        screen_generation: 1,
    });
    let mut messages = packer.splice(
        from,
        0,
        vec![Run {
            node_serial: 7,
            page_row: from as u16,
            count: (lines - from) as u16,
        }],
    );
    for line in from..lines {
        messages.extend(packer.row(RowUpdate::new(
            line,
            revision,
            false,
            "line".into(),
            (0..4).map(|column| CellSpan {
                column,
                width: 1,
                bytes: 1,
            }),
        )));
    }
    messages.push(packer.finish(Tail {
        visible_lines: lines - 6..lines,
        cursor: None,
        selection: None,
        origin: None,
    }));
    messages
}

/// A bound paste, such as a dropped file's paths, returns the view to the screen only once its
/// Session takes it. An automatic attempt the Core refuses leaves the person's scrolled view.
#[test]
fn a_refused_bound_paste_leaves_the_view_where_the_person_put_it() {
    let mut pane = PushedPane::new(40);
    pane.push_frame();
    pane.turn();
    let session = pane.adapter.active.lease.session;
    pane.adapter.handle.state.attached_to(session);
    pane.adapter
        .handle
        .scroll_scrollback(ScrollbackMovement::Top);
    let following = |pane: &PushedPane| {
        pane.adapter
            .handle
            .state
            .reading
            .lock()
            .unwrap()
            .scrollback
            .following()
    };
    assert!(!following(&pane));
    for (outcome, follows) in [
        (
            pane::PasteOutcome::Rejected(pane::PasteRejection::ConfirmationPending),
            false,
        ),
        (pane::PasteOutcome::Written, true),
    ] {
        let _reply = pane.adapter.handle.request_paste_into(
            super::super::PastePayload::from("paths".to_owned()),
            session,
        );
        assert!(!following(&pane), "asking moves nothing");
        pane.adapter
            .drain(|request| match request {
                Request::Input {
                    input: pane::InteractiveInput::Paste { .. },
                    ..
                } => Ok(Reply::Paste(outcome)),
                _ => Ok(Reply::Unchanged),
            })
            .unwrap();
        assert_eq!(following(&pane), follows);
    }
}

/// A bound paste whose confirmation the client withdraws unseen, because focus moved while the
/// paste was with the Core, leaves the person's view and Selection alone.
#[test]
fn a_withdrawn_bound_confirmation_leaves_the_view_alone() {
    let mut pane = PushedPane::new(40);
    pane.push_frame();
    pane.turn();
    let session = pane.adapter.active.lease.session;
    pane.adapter.handle.state.attached_to(session);
    pane.adapter
        .handle
        .scroll_scrollback(ScrollbackMovement::Top);
    let _reply = pane
        .adapter
        .handle
        .request_paste_into(super::super::PastePayload::from("a\nb".to_owned()), session);
    let state = Arc::clone(&pane.adapter.handle.state);
    pane.adapter
        .drain(|request| match request {
            Request::Input {
                input: pane::InteractiveInput::Paste { .. },
                ..
            } => {
                // Focus moves while the paste is with the Core, so its confirmation would show
                // to no one.
                state.interaction.lock().unwrap().focus_generation += 1;
                Ok(Reply::Paste(pane::PasteOutcome::ConfirmationRequired(
                    pane::PasteConfirmation {
                        id: 3,
                        byte_len: 3,
                        line_count: 2,
                        multiline: true,
                        control_bytes: false,
                        closing_fence: false,
                    },
                )))
            }
            _ => Ok(Reply::Unchanged),
        })
        .unwrap();
    assert!(
        !pane
            .adapter
            .handle
            .state
            .reading
            .lock()
            .unwrap()
            .scrollback
            .following()
    );
}

/// Every screen the Pane receives names the Terminal Session its rows came from, so a drop is
/// for the shell the person saw, however many screens the Pane skipped.
#[test]
fn every_presented_screen_names_its_terminal_session() {
    let mut pane = PushedPane::new(4);
    let session = pane.adapter.active.lease.session;
    pane.push_frame();
    pane.turn();
    let named = std::iter::from_fn(|| pane.events.1.try_recv().ok())
        .filter_map(|event| match event {
            TerminalSessionEvent::Screen(screen) => Some(screen.terminal_session),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert!(!named.is_empty());
    assert!(named.iter().all(|named| *named == Some(session)));
}

#[test]
fn a_frame_then_a_semantic_tail_in_one_drain_publish_the_view_the_frame_moved() {
    let mut pane = PushedPane::new(40);
    pane.push_frame();
    pane.push_semantics(semantic_lines(1, None, 0, 46));
    pane.turn();
    pane.adapter
        .handle
        .scroll_scrollback(ScrollbackMovement::Top);
    pane.generation = pane.generation.next();
    let state = Arc::clone(&pane.adapter.handle.state);
    pane.mapping = Some(
        super::link::show(
            &state,
            (&pane.events.0, &pane.semantics.0),
            &mut pane.semantic,
            None,
            (
                pane.adapter.active.epoch,
                pane.generation,
                pane.mapping.unwrap(),
            ),
            false,
        )
        .unwrap(),
    );
    assert_eq!(
        pane.published().visible_lines(),
        0..6,
        "scrolled to the top of 40 history lines, the first 6 rows are shown"
    );

    // Output adds a history line while the view stays at the top, so the view's scrolled
    // offset grows from 40 to 41. Its frame and the revision that appends the line arrive
    // before the worker drains.
    pane.emulator.feed(b"\r\nline");
    pane.push_frame();
    pane.push_semantics(semantic_lines(2, Some(1), 46, 47));
    pane.turn();

    let model = pane.published();
    assert_eq!(model.rows().count(), 47, "revision 2 is published");
    assert_eq!(model.generation(), pane.generation);
    assert_eq!(
        model.visible_lines(),
        0..6,
        "the published model follows the view the frame moved, not the one before it"
    );
}

#[test]
fn a_semantic_tail_before_the_channels_end_publishes_the_ended_panes_document() {
    let mut pane = PushedPane::new(0);
    pane.push_frame();
    pane.push_semantics(semantic_lines(1, None, 0, 6));
    pane.turn();
    assert_eq!(pane.published().rows().count(), 6);

    let mut unfinished = semantic_lines(3, Some(2), 7, 8);
    unfinished.pop();
    pane.push_semantics(semantic_lines(2, Some(1), 6, 7));
    pane.push(PaneEvent::Ended);
    pane.push_semantics(unfinished);
    let (flow, events) = pane.turn();

    assert_eq!(flow, super::inbox::Flow::Ended);
    assert!(matches!(events.as_slice(), [PaneEvent::Ended]));
    let model = pane.published();
    assert_eq!(
        model.rows().count(),
        7,
        "the revision completed before the end is the final document"
    );
    assert!(pane.semantics.1.try_recv().is_err());
}

/// Assistive technology used to send its Selection to the server, which drew it in the Pane's
/// frames while Copy read only this client's Selection: Copy copied nothing, and a pointer
/// Selection drew a second one. The accessible Selection is now this client's Selection.
#[test]
fn an_accessible_selection_is_the_selection_copy_reads_and_the_pointer_replaces() {
    use super::super::pointer_input::*;
    let mut pane = PushedPane::new(40);
    pane.push_frame();
    pane.push_semantics(semantic_lines(1, None, 0, 46));
    pane.turn();
    let model = pane.published();
    assert_eq!(model.visible_lines(), 40..46);
    // From column 2 of the screen's fifth row to column 1 of its sixth.
    let start = model.range_for_line(44).unwrap().start + 2;
    let end = model.range_for_line(45).unwrap().start + 2;
    let request = model.selection_request(start..end).unwrap();
    pane.adapter
        .handle
        .accessibility_selection_sender()
        .expect("a server Pane accepts an accessible Selection")
        .request(request);

    let copy = pane
        .adapter
        .handle
        .copy_selection()
        .unwrap()
        .expect("Copy reads the accessible Selection");
    assert_eq!(copy.plain_text.as_ref(), "ne\nli");
    assert!(
        pane.adapter.input.try_recv().is_err(),
        "the Selection stays on this client"
    );
    let state = Arc::clone(&pane.adapter.handle.state);
    let mapping = pane.mapping.unwrap();
    let show = |pane: &mut PushedPane| {
        pane.generation = pane.generation.next();
        pane.mapping = Some(
            super::link::show(
                &state,
                (&pane.events.0, &pane.semantics.0),
                &mut pane.semantic,
                None,
                (pane.adapter.active.epoch, pane.generation, mapping),
                false,
            )
            .unwrap(),
        );
        pane.published()
    };
    let shown = show(&mut pane);
    assert_eq!(
        shown
            .text_for_range(shown.selection_range().unwrap())
            .unwrap(),
        "ne\nli",
        "assistive technology reads back the Selection it set"
    );

    // A click replaces it, as it replaces a pointer Selection.
    let presented = pane.mapping.unwrap().local;
    let pointer = |phase| PointerInput {
        generation: presented,
        phase,
        button: Some(PointerButton::Left),
        position: SurfacePosition { x: 1.0, y: 1.0 },
        modifiers: Default::default(),
        shift_selection: ShiftSelectionPolicy::ReportToApplication,
    };
    pane.adapter.handle.pointer(pointer(PointerPhase::Press));
    pane.adapter.handle.pointer(pointer(PointerPhase::Release));
    assert!(pane.adapter.handle.copy_selection().unwrap().is_none());
    assert!(show(&mut pane).selection_range().is_none());
}

/// Semantic endpoints used to be resolved relative to the revision's screen and placed against
/// the newest frame's screen. Output that scrolled before its revision arrived made Copy read
/// rows the request never named.
#[test]
fn an_accessible_selection_made_while_frames_are_ahead_of_semantics_copies_its_rows() {
    let mut pane = PushedPane::new(40);
    pane.push_frame();
    pane.push_semantics(semantic_lines(1, None, 0, 46));
    pane.turn();
    let model = pane.published();
    let start = model.range_for_line(44).unwrap().start + 2;
    let end = model.range_for_line(45).unwrap().start + 2;

    // Output scrolls the screen two rows; its frame arrives before its semantic revision.
    pane.emulator.feed(b"\r\nNEXT\r\nLAST");
    pane.push_frame();
    pane.turn();
    let current = pane.published();
    assert_eq!(
        current.visible_lines(),
        40..46,
        "the document is still revision 1"
    );
    pane.adapter
        .handle
        .accessibility_selection_sender()
        .unwrap()
        .request(current.selection_request(start..end).unwrap());

    let copy = pane
        .adapter
        .handle
        .copy_selection()
        .unwrap()
        .expect("Copy reads the accessible Selection");
    assert_eq!(
        copy.plain_text.as_ref(),
        "ne\nli",
        "the rows the request named, two rows higher on the screen now"
    );
}

/// Ghostty trims a whole page from a full Scrollback between the semantic capture and the frame
/// that shows it. The Selection still names the rows the capture named, because the revision
/// carries where its first line sat at capture.
#[test]
fn an_accessible_selection_copies_its_rows_after_scrollback_trims_a_page_before_the_frame() {
    use super::super::geometry::{BackingScale, CellGridSize, LogicalCellSize};
    // The 20 by 6 terminal of `PushedPane`, fed one line at a time: the lines after which
    // Ghostty first and next trimmed history.
    let mut probe = crate::terminal::emulator::TerminalEmulator::new(TerminalGeometry::from_grid(
        CellGridSize::new(20, 6),
        LogicalCellSize::new(10.0, 20.0),
        BackingScale::ONE,
    ))
    .unwrap();
    let mut trims = Vec::new();
    // The history rows Ghostty retained after each line.
    let mut retained = vec![0];
    let mut oldest = probe.semantic_origin().unwrap().first;
    for fed in 1..200_000_u64 {
        probe.feed(b"line\r\n");
        let history = probe.snapshot().unwrap().unwrap().history;
        retained.push(history.total - history.oldest);
        if history.oldest != oldest {
            trims.push(fed);
            if trims.len() == 2 {
                break;
            }
        }
        oldest = history.oldest;
    }
    let [_, trim] = trims[..] else {
        panic!("Ghostty trimmed history twice")
    };
    // Two lines before the second trim, so the output below trims a page.
    let mut pane = PushedPane::new(trim - 2 - 5);
    pane.push_frame();
    pane.turn();
    let captured = pane.emulator.semantic_origin().unwrap();
    // The document holds the retained history and the screen.
    let lines = (retained[trim as usize - 2] + 6) as u32;

    pane.emulator.feed(b"\r\nNEXT\r\nLAST");
    let trimmed = pane.emulator.semantic_origin().unwrap();
    assert!(
        trimmed.first > captured.first + 2,
        "Ghostty trimmed a page: {captured:?} then {trimmed:?}"
    );
    // The frame after the trim arrives with the revision captured before it.
    pane.push_frame();
    let mut messages = semantic_lines(1, None, 0, lines);
    messages.last_mut().unwrap().tail.as_mut().unwrap().origin =
        Some(pane::accessibility::Origin {
            epoch: captured.epoch,
            first: captured.first,
        });
    pane.push_semantics(messages);
    pane.turn();
    let model = pane.published();
    let start = model.range_for_line(lines as usize - 2).unwrap().start + 2;
    let end = model.range_for_line(lines as usize - 1).unwrap().start + 2;
    pane.adapter
        .handle
        .accessibility_selection_sender()
        .unwrap()
        .request(model.selection_request(start..end).unwrap());

    let copy = pane
        .adapter
        .handle
        .copy_selection()
        .unwrap()
        .expect("Copy reads the accessible Selection");
    assert_eq!(
        copy.plain_text.as_ref(),
        "ne\nli",
        "the rows the request named, two rows higher on the screen now"
    );
}

#[test]
fn hiding_a_pane_keeps_its_semantic_demand_and_document() {
    let mut pane = PushedPane::new(0);
    let handle = &pane.adapter.handle;
    handle
        .accessibility_demand_sender()
        .expect("a server Pane accepts semantic demand")
        .request();
    pane.push_frame();
    pane.push_semantics(semantic_lines(1, None, 0, 6));
    pane.turn();
    let before = pane.published();
    let request = before.selection_request(0..2).unwrap();
    let state = Arc::clone(&pane.adapter.handle.state);
    let resolved = state
        .accessibility
        .lock()
        .unwrap()
        .resolve_selection(&request);
    assert!(matches!(resolved, Some(Some(_))));

    pane.adapter.handle.set_presentable(false);
    assert!(
        state.accessibility_demand.load(Ordering::Acquire),
        "hiding a Pane must not end its semantic demand, or showing it would resend everything"
    );
    pane.adapter.handle.set_presentable(true);

    assert!(state.accessibility_demand.load(Ordering::Acquire));
    assert_eq!(
        state
            .accessibility
            .lock()
            .unwrap()
            .resolve_selection(&request),
        resolved,
        "native Selection still resolves against the document published before hiding"
    );
    let shown = pane
        .semantic
        .publish(&state.accessibility, pane.generation.next())
        .expect("the next presentation binds the kept document");
    assert!(shown.shares_document(&before));
    assert_eq!(
        shown
            .rows()
            .map(|row| (row.id, row.revision))
            .collect::<Vec<_>>(),
        before
            .rows()
            .map(|row| (row.id, row.revision))
            .collect::<Vec<_>>(),
        "the kept rows keep their identities"
    );
}

/// A shell this client started streams what its startup prints, while its name stays quiet.
#[test]
fn a_starting_shells_output_reaches_the_surface_while_its_name_is_quiet() {
    let mut pane = PushedPane::new(4);
    let state = Arc::clone(&pane.adapter.handle.state);
    while pane.events.1.try_recv().is_ok() {}
    state.set_startup_quiet(true);
    assert!(state.shell_starting(), "a quiet shell is still starting");
    pane.emulator.feed(b"startup banner\r\n");
    pane.push_frame();
    pane.turn();
    assert!(
        std::iter::from_fn(|| pane.events.1.try_recv().ok())
            .any(|event| matches!(event, TerminalSessionEvent::Screen(_))),
        "startup output streams to the surface"
    );
    assert!(state.shell_starting(), "its name is still quiet");
}
