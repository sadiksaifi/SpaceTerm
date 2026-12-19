//! Server Workspaces driven through the main Workspace interface.
//!
//! Every test here goes through the public surfaces a person uses: the Tab strip, the Pane
//! Caption, the Pane itself, and the server inventory the window reads. None of them reaches into
//! presentation state, so each one keeps holding as the implementation changes.

#[path = "interaction_tests.rs"]
mod interaction_tests;

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{Entity, Modifiers, TestAppContext, VisualTestContext};
use spaceterm_core::hierarchy::{
    Axis, CloseInventory, ConfirmedPane, Id, Inventory, Mutation, Outcome, Pane, Tab, Workspace,
};

use super::core_workspaces::CloseConsent;
use super::core_workspaces::testing::{ScriptedEdits, ScriptedPanes};
use super::core_workspaces::{
    WorkspaceDraft, WorkspaceEditSource, WorkspaceEditability, WorkspaceEdits, WorkspaceFacts,
    WorkspaceField, WorkspacePaneOpener, WorkspacePaneSessions, WorkspacePlan, WorkspaceRefusal,
    WorkspaceRefusalReason, WorkspaceSubmission, WorkspaceTabs, Workspaces,
};
use crate::terminal::core_session::CorePaneStatus;
use crate::terminal::{TerminalSessionFactory, WorkspaceTerminalSessionFactory};
use crate::ui::pane_lifecycle::PaneConstruction;
use crate::ui::tab_manager::TabManager;

pub(crate) const WORKSPACE: Id = [1; 32];
pub(crate) const ROOT_TAB: Id = [2; 32];
pub(crate) const ROOT_PANE: Id = [3; 32];
const SECOND_TAB: Id = [4; 32];
const SECOND_TAB_PANE: Id = [5; 32];
const SPLIT_PANE: Id = [6; 32];
const REPLACEMENT_PANE: Id = [7; 32];
const SECOND_REPLACEMENT_PANE: Id = [8; 32];

/// The first Workspace a collection owns, which every harness here binds the server Workspace to.
fn first_workspace_id() -> crate::domain::WorkspaceId {
    let mut workspaces = crate::domain::workspace_collection::WorkspaceCollection::empty();
    workspaces
        .create_workspace("Build".to_owned(), |_| ())
        .expect("an empty collection presents its first Workspace")
}

pub(crate) fn pane(id: Id, source: Option<Id>, axis: Axis) -> Pane {
    Pane {
        id,
        source,
        side: axis.into(),
        starting_directory: PathBuf::from("/server/work"),
        current_directory: None,
        repository_directory: None,
        presentation: None,
        activity: None,
        confirmed_directory: None,
        creator: None,
    }
}

pub(crate) fn tab(id: Id, panes: Vec<Pane>) -> Tab {
    Tab {
        id,
        root_pane: panes[0].id,
        panes,
    }
}

/// The server boot every published close fact here belongs to.
const BOOT: Id = [9; 32];

/// One server Workspace with `tabs`, whose Panes have no running shell yet.
pub(crate) fn inventory(revision: u64, tabs: Vec<Tab>) -> Inventory {
    let sessions = tabs
        .iter()
        .flat_map(|tab| &tab.panes)
        .map(|pane| ConfirmedPane {
            id: pane.id,
            session: None,
        })
        .collect();
    Inventory {
        repositories: None,
        revision,
        close: Some(CloseInventory {
            controls: Vec::new(),
            boot: BOOT,
            sessions,
        }),
        workspaces: vec![Workspace {
            id: WORKSPACE,
            name: "Build".to_owned(),
            name_version: 0,
            group: None,
            group_version: 0,
            split_from: None,
            pin_version: 0,
            pinned_directory: None,
            root_tab: ROOT_TAB,
            tabs,
        }],
    }
}

fn root_only() -> Inventory {
    inventory(
        1,
        vec![tab(ROOT_TAB, vec![pane(ROOT_PANE, None, Axis::Right)])],
    )
}

struct WorkspaceHarness {
    manager: Entity<TabManager>,
    edits: Rc<ScriptedEdits>,
    panes: Rc<ScriptedPanes>,
    /// The Terminal Sessions the Panes opened.
    records: crate::terminal::testing::TestTerminalSessionRecords,
}

/// A Tab strip presenting one server Workspace's Root Tab, as the Workspace Window binds it.
fn tab_manager(cx: &mut TestAppContext) -> (WorkspaceHarness, &mut VisualTestContext) {
    cx.update(crate::ui::init)
        .expect("UI initialization should succeed");
    let records = crate::terminal::testing::TestTerminalSessionRecords::default();
    let session_factory: Rc<dyn TerminalSessionFactory> = Rc::new(
        crate::terminal::testing::TestTerminalSessionFactory::new(records.clone())
            .with_reading_available(true),
    );
    let session_factory = WorkspaceTerminalSessionFactory::new_core(session_factory);
    let panes = ScriptedPanes::new(session_factory.clone());
    let sessions = WorkspacePaneSessions::with_opener(
        Rc::clone(&panes) as Rc<dyn WorkspacePaneOpener>,
        &PaneConstruction::testing(),
    );
    let edits = Rc::new(ScriptedEdits::new(Some(root_only())));
    let source = WorkspaceEditSource::new(Rc::clone(&edits) as Rc<dyn WorkspaceEdits>);
    let (_, state) = panes
        .open(ROOT_PANE)
        .expect("the Root Pane subscription must open");
    let (manager, cx) = cx.add_window_view(|window, cx| {
        TabManager::new(
            WorkspaceTabs::new(source, sessions, WORKSPACE),
            crate::ui::tab_manager::WorkspaceRoot {
                tab: ROOT_TAB,
                pane: ROOT_PANE,
                state,
            },
            session_factory.clone(),
            Rc::new(
                crate::platform::window_movement::RecordingOperatingSystemWindowDragPlatform::default(),
            ),
            window,
            cx,
        )
    });
    cx.update(|window, cx| {
        window.activate_window();
        manager.update(cx, |manager, cx| manager.focus(window, cx));
    });
    cx.run_until_parked();
    (
        WorkspaceHarness {
            manager,
            edits,
            panes,
            records,
        },
        cx,
    )
}

fn publish(harness: &WorkspaceHarness, inventory: Inventory, cx: &mut VisualTestContext) {
    let workspace = inventory.workspaces[0].clone();
    harness.edits.set_inventory(inventory);
    cx.update(|window, cx| {
        harness.manager.update(cx, |manager, cx| {
            manager.reconcile(
                &workspace,
                super::core_workspaces::WorkspaceRemoval::Published,
                window,
                cx,
            );
        });
    });
    cx.run_until_parked();
}

fn tab_count(harness: &WorkspaceHarness, cx: &mut VisualTestContext) -> usize {
    harness
        .manager
        .read_with(cx, |manager, _| manager.tab_ids().len())
}

fn pane_count(harness: &WorkspaceHarness, cx: &mut VisualTestContext) -> usize {
    harness.manager.read_with(cx, |manager, cx| {
        manager.active_tab_view().read(cx).pane_count()
    })
}

/// Lets every Pane read its connection and paints the frame that follows.
fn settle(_: &WorkspaceHarness, cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
}

/// Opens a row's context menu, which leaves the selection and focus where they were.
fn right_click(selector: &'static str, cx: &mut VisualTestContext) {
    let position = cx
        .debug_bounds(selector)
        .map(|bounds| bounds.center())
        .unwrap_or_else(|| panic!("{selector} was not rendered"));
    cx.simulate_mouse_move(position, None, Modifiers::none());
    cx.simulate_mouse_down(position, gpui::MouseButton::Right, Modifiers::none());
    cx.simulate_mouse_up(position, gpui::MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
}

fn click(selector: &'static str, cx: &mut VisualTestContext) {
    let position = cx
        .debug_bounds(selector)
        .map(|bounds| bounds.center())
        .unwrap_or_else(|| panic!("{selector} was not rendered"));
    cx.simulate_mouse_move(position, None, Modifiers::none());
    cx.simulate_click(position, Modifiers::none());
    cx.run_until_parked();
}

#[gpui::test]
fn new_tab_should_present_provisionally_while_the_core_validates_it(cx: &mut TestAppContext) {
    let (harness, cx) = tab_manager(cx);
    assert_eq!(tab_count(&harness, cx), 1);
    let root = harness
        .manager
        .read_with(cx, |manager, cx| manager.active_terminal_identity(cx).0);

    click("create-tab-button", cx);
    let active = harness
        .manager
        .read_with(cx, |manager, cx| manager.active_terminal_identity(cx).0);

    assert_eq!(
        harness.edits.submitted(),
        vec![Mutation::CreateTab {
            workspace: WORKSPACE,
            source: Some(ROOT_PANE),
            position: None,
            control: spaceterm_core::hierarchy::CreateControl::Creator,
        }],
        "New Tab should ask the server"
    );
    assert_eq!(
        tab_count(&harness, cx),
        2,
        "the initiating interaction presents its provisional Tab at once"
    );
    assert_ne!(active, root, "the provisional Tab becomes the Active Tab");
}

#[gpui::test]
fn command_t_should_ask_the_core_for_a_tab_beside_the_active_one(cx: &mut TestAppContext) {
    let (harness, cx) = tab_manager(cx);

    cx.simulate_keystrokes("cmd-t");
    cx.run_until_parked();

    assert_eq!(
        harness.edits.submitted(),
        vec![Mutation::CreateTab {
            workspace: WORKSPACE,
            source: Some(ROOT_PANE),
            position: None,
            control: spaceterm_core::hierarchy::CreateControl::Creator,
        }],
    );
    assert_eq!(tab_count(&harness, cx), 2, "the earlier Tab stays");
}

#[gpui::test]
fn a_split_in_a_workspace_should_ask_the_core_for_the_pane(cx: &mut TestAppContext) {
    let (harness, cx) = tab_manager(cx);

    click("pane-split-down-1", cx);

    assert_eq!(
        harness.edits.submitted(),
        vec![Mutation::SplitPane {
            workspace: WORKSPACE,
            tab: ROOT_TAB,
            source: ROOT_PANE,
            axis: Axis::Down,
            control: spaceterm_core::hierarchy::CreateControl::Creator,
        }],
        "Split Down should ask the server"
    );
    assert_eq!(
        pane_count(&harness, cx),
        2,
        "the initiating interaction presents its provisional Pane at once"
    );
}

#[gpui::test]
fn edits_should_be_unavailable_offline_rather_than_queued(cx: &mut TestAppContext) {
    let (harness, cx) = tab_manager(cx);
    harness.edits.set_connected(false);
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();

    click("create-tab-button", cx);
    click("pane-split-right-1", cx);

    assert!(
        harness.edits.submitted().is_empty(),
        "an offline client should submit nothing and queue nothing"
    );
    assert_eq!(tab_count(&harness, cx), 1);
    assert_eq!(pane_count(&harness, cx), 1);
}

#[gpui::test]
fn a_pane_should_refuse_its_own_local_close(cx: &mut TestAppContext) {
    let (harness, cx) = tab_manager(cx);
    publish(
        &harness,
        inventory(
            2,
            vec![tab(
                ROOT_TAB,
                vec![
                    pane(ROOT_PANE, None, Axis::Right),
                    pane(SPLIT_PANE, Some(ROOT_PANE), Axis::Down),
                ],
            )],
        ),
        cx,
    );
    assert_eq!(pane_count(&harness, cx), 2);

    click("pane-close-1", cx);

    assert_eq!(
        pane_count(&harness, cx),
        2,
        "closing a Pane needs every client's confirmation, so it closes none locally"
    );
}

#[gpui::test]
fn removed_membership_should_leave_no_desktop_owned_remains(cx: &mut TestAppContext) {
    let (harness, cx) = tab_manager(cx);
    publish(
        &harness,
        inventory(
            2,
            vec![
                tab(ROOT_TAB, vec![pane(ROOT_PANE, None, Axis::Right)]),
                tab(SECOND_TAB, vec![pane(SECOND_TAB_PANE, None, Axis::Right)]),
            ],
        ),
        cx,
    );
    assert_eq!(tab_count(&harness, cx), 2);

    // The second Tab's Pane never connected, so only the published membership can remove it.
    publish(
        &harness,
        inventory(
            3,
            vec![tab(ROOT_TAB, vec![pane(ROOT_PANE, None, Axis::Right)])],
        ),
        cx,
    );

    assert_eq!(
        tab_count(&harness, cx),
        1,
        "a Tab the server removed should leave the strip"
    );
}

#[gpui::test]
fn a_publication_that_replaces_every_known_pane_should_keep_the_tab(cx: &mut TestAppContext) {
    let (harness, cx) = tab_manager(cx);
    assert_eq!(pane_count(&harness, cx), 1);

    // Between two readings the server split the Root Pane twice and the Root Pane's shell exited.
    // Removing it first names no Pane the replacements were split from, so the server clears
    // their creation links and the Tab would lose every Pane it has.
    publish(
        &harness,
        inventory(
            2,
            vec![tab(
                ROOT_TAB,
                vec![
                    pane(REPLACEMENT_PANE, None, Axis::Right),
                    pane(SECOND_REPLACEMENT_PANE, None, Axis::Down),
                ],
            )],
        ),
        cx,
    );

    assert_eq!(tab_count(&harness, cx), 1, "the server's Tab should remain");
    assert_eq!(
        pane_count(&harness, cx),
        2,
        "both published Panes should take their place beside this client's own Root Pane"
    );
}

#[gpui::test]
fn a_pane_whose_shell_exits_should_keep_its_place_until_the_core_publishes(
    cx: &mut TestAppContext,
) {
    let (harness, cx) = tab_manager(cx);

    let terminal = harness.manager.read_with(cx, |manager, cx| {
        manager
            .active_tab_view()
            .read(cx)
            .focused_terminal_for_test()
            .expect("the Root Pane presents a terminal")
    });
    let mut screen = crate::terminal::testing::text_screen(1, &["cargo build", "Finished"]);
    Arc::make_mut(&mut Arc::make_mut(&mut screen).metadata)
        .directory
        .path = Arc::from("/projects/build");
    let run = crate::ui::terminal_pane::CoreSessionRun {
        boot: [1; 32],
        session: [2; 32],
    };
    harness
        .records
        .last_event_sender()
        .expect("the Root Pane's Terminal Session is open")
        .try_send(crate::terminal::TerminalSessionEvent::Screen(Arc::clone(
            &screen,
        )))
        .expect("the Root Pane receives its screen");
    cx.run_until_parked();
    terminal.update(cx, |terminal, cx| {
        terminal.present_core_metadata(Some((run, Arc::clone(&screen.metadata))), cx);
    });
    let shown = terminal.read_with(cx, |terminal, _| (terminal.snapshot(), terminal.title()));
    assert_eq!(
        shown.1, "text preflight",
        "the Root Pane presents the shell's screen and title"
    );

    // The Terminal Session ends before the next reading of the inventory. The server may have
    // created a Pane this client has not seen, so membership waits for what the server publishes.
    harness.panes.pane(ROOT_PANE).set(CorePaneStatus::Ended);
    cx.update(|_, cx| {
        harness.manager.update(cx, |manager, cx| {
            manager.exit_pane_for_test(cx);
        });
    });
    cx.run_until_parked();

    assert_eq!(
        tab_count(&harness, cx),
        1,
        "an exit this client heard first must not close a Tab the server still has"
    );
    assert_eq!(pane_count(&harness, cx), 1);
    assert_eq!(
        terminal.read_with(cx, |terminal, _| (
            terminal.snapshot(),
            terminal.title(),
            terminal.caption().directory
        )),
        (shown.0, shown.1, "/projects/build".into()),
        "the ended shell's Pane keeps its screen, title and directory until the server removes it"
    );

    publish(
        &harness,
        inventory(
            2,
            vec![tab(
                ROOT_TAB,
                vec![pane(REPLACEMENT_PANE, None, Axis::Right)],
            )],
        ),
        cx,
    );

    assert_eq!(
        pane_count(&harness, cx),
        1,
        "the published inventory replaces the Pane that ended"
    );
    assert_eq!(tab_count(&harness, cx), 1);
}

#[gpui::test]
fn focus_a_pane_regains_should_not_ask_the_core_for_it(cx: &mut TestAppContext) {
    let (harness, cx) = tab_manager(cx);
    let selections = harness.panes.pane(ROOT_PANE).selections();

    // Window restoration refocuses the Pane's terminal, which notifies the Tab the same way a
    // person's click does. Only the click is an explicit selection.
    cx.update(|window, cx| {
        harness.manager.update(cx, |manager, cx| {
            manager.focus(window, cx);
        });
    });
    cx.run_until_parked();

    assert_eq!(
        harness.panes.pane(ROOT_PANE).selections(),
        selections,
        "focus the Pane regains must not start a retained shell"
    );
}

#[gpui::test]
fn opening_a_workspace_should_ask_the_core_for_its_focused_pane(cx: &mut TestAppContext) {
    let (harness, cx) = tab_manager(cx);
    publish(
        &harness,
        inventory(
            2,
            vec![tab(
                ROOT_TAB,
                vec![
                    pane(ROOT_PANE, None, Axis::Right),
                    pane(SPLIT_PANE, Some(ROOT_PANE), Axis::Down),
                ],
            )],
        ),
        cx,
    );
    assert_eq!(harness.panes.pane(ROOT_PANE).selections(), 0);
    assert_eq!(harness.panes.pane(SPLIT_PANE).selections(), 0);

    // Opening this Workspace from the sidebar or the switcher hands it the window the Workspace
    // before it had, which is an explicit opening of its Active Tab.
    cx.update(|window, cx| {
        harness.manager.update(cx, |manager, cx| {
            manager.deactivate(cx);
            manager.activate(window, cx);
        });
    });
    cx.run_until_parked();

    assert_eq!(
        harness.panes.pane(ROOT_PANE).selections(),
        1,
        "opening a Workspace should ask the server for its Focused Pane once"
    );
    assert_eq!(
        harness.panes.pane(SPLIT_PANE).selections(),
        0,
        "it should ask for no other Pane"
    );
}

#[gpui::test]
fn an_explicit_pane_press_should_ask_the_core_for_that_pane(cx: &mut TestAppContext) {
    let (harness, cx) = tab_manager(cx);
    publish(
        &harness,
        inventory(
            2,
            vec![tab(
                ROOT_TAB,
                vec![
                    pane(ROOT_PANE, None, Axis::Right),
                    pane(SPLIT_PANE, Some(ROOT_PANE), Axis::Down),
                ],
            )],
        ),
        cx,
    );
    assert_eq!(harness.panes.pane(SPLIT_PANE).selections(), 0);

    click("pane-surface-2", cx);

    assert_eq!(
        harness.panes.pane(SPLIT_PANE).selections(),
        1,
        "a press on a Pane should ask the server for that Pane"
    );
    assert_eq!(
        harness.panes.pane(ROOT_PANE).selections(),
        0,
        "it should ask for no other Pane"
    );
}

#[gpui::test]
fn an_offline_client_should_ask_the_core_for_no_pane(cx: &mut TestAppContext) {
    let (harness, cx) = tab_manager(cx);
    publish(
        &harness,
        inventory(
            2,
            vec![tab(
                ROOT_TAB,
                vec![
                    pane(ROOT_PANE, None, Axis::Right),
                    pane(SPLIT_PANE, Some(ROOT_PANE), Axis::Down),
                ],
            )],
        ),
        cx,
    );
    harness.edits.set_connected(false);

    click("pane-surface-2", cx);

    assert_eq!(
        harness.panes.pane(SPLIT_PANE).selections(),
        0,
        "an unreachable server is asked for nothing, including a retained shell"
    );
}

/// Each change to a Pane's connection hints the Tab, which shows it without a timer, including a
/// change that follows the Tab's previous reading.
#[gpui::test]
fn each_pane_change_should_show_without_a_timer(cx: &mut TestAppContext) {
    let (harness, cx) = tab_manager(cx);
    let pane = harness.panes.pane(ROOT_PANE);

    pane.set(CorePaneStatus::Restored);
    settle(&harness, cx);
    assert!(
        cx.debug_bounds("pane-restored-1").is_some(),
        "the first change shows"
    );

    pane.reconnect();
    settle(&harness, cx);
    assert!(
        cx.debug_bounds("pane-restored-1").is_none(),
        "a change after the Tab's reading shows too"
    );
}

/// Every client sees an ended Session the same way and starts nothing by presenting it.
/// Interrupted, the screen waits for reconnection.
#[gpui::test]
fn an_ended_pane_should_show_session_ended_without_starting_one(cx: &mut TestAppContext) {
    use spaceterm_core::pane::SessionEnd;
    use spaceterm_ui::a11y_testing::A11yTree;

    let (harness, cx) = tab_manager(cx);
    let pane = harness.panes.pane(ROOT_PANE);
    let end = SessionEnd::Exited { code: 1 };
    pane.set_session_end(Some(end));
    pane.set(CorePaneStatus::SessionEnded(end));
    settle(&harness, cx);

    let tree = A11yTree::read(cx);
    assert!(
        tree.find("Session Ended. The shell exited with code 1.")
            .is_some(),
        "the screen says why the shell ended"
    );
    assert!(cx.debug_bounds("pane-start-session-1").is_some());
    assert!(cx.debug_bounds("pane-close-pane-1").is_some());
    assert_eq!(pane.restored_starts(), 0, "presenting it starts nothing");

    pane.set(CorePaneStatus::Reconnecting);
    settle(&harness, cx);
    // Nothing explains the loss within its wait, so the Pane says it reconnects.
    cx.executor()
        .advance_clock(crate::ui::core_pane::CLASSIFY_LIMIT);
    settle(&harness, cx);
    assert_eq!(
        A11yTree::read(cx).node("Reconnecting…")["aria"]["description"],
        "Start Session waits for SpaceTerm Core to reconnect."
    );
}

/// The Session Ended view replaces the ended shell's screen in the update that shows it, so the
/// worker sends no empty screen ahead of it and the Pane never paints blank in between.
#[gpui::test]
fn session_ended_replaces_the_last_screen_in_the_update_that_shows_it(cx: &mut TestAppContext) {
    use spaceterm_core::pane::SessionEnd;
    use spaceterm_ui::a11y_testing::A11yTree;

    let (harness, cx) = tab_manager(cx);
    let terminal = harness.manager.read_with(cx, |manager, cx| {
        manager
            .active_tab_view()
            .read(cx)
            .focused_terminal_for_test()
            .expect("the Root Pane presents a terminal")
    });
    harness
        .records
        .last_event_sender()
        .expect("the Root Pane's Terminal Session is open")
        .try_send(crate::terminal::TerminalSessionEvent::Screen(
            crate::terminal::testing::text_screen(1, &["yes", "yes"]),
        ))
        .expect("the Root Pane receives its screen");
    cx.run_until_parked();
    assert_eq!(
        terminal.read_with(cx, |terminal, _| terminal.title()),
        "text preflight",
        "the Root Pane shows the shell's screen"
    );

    // The worker ended the channel after its screens through generation 2.
    let pane = harness.panes.pane(ROOT_PANE);
    let end = SessionEnd::Signaled;
    pane.end_screens(crate::terminal::PresentationGeneration::from_counter(2));
    pane.set_session_end(Some(end));
    pane.set(CorePaneStatus::SessionEnded(end));
    settle(&harness, cx);

    assert!(
        A11yTree::read(cx)
            .find("Session Ended. A signal ended the shell.")
            .is_some()
    );
    let title = || terminal.read_with(cx, |terminal, _| terminal.title());
    assert_ne!(
        title(),
        "text preflight",
        "the ended shell's screen and title leave with Session Ended"
    );

    // The ended channel's last screen reaches the Pane only after Session Ended did.
    let screens = harness
        .records
        .last_event_sender()
        .expect("the Root Pane's Terminal Session is open");
    let send = |generation| {
        screens
            .try_send(crate::terminal::TerminalSessionEvent::Screen(
                crate::terminal::testing::text_screen(generation, &["yes"]),
            ))
            .expect("the Root Pane receives its screen");
    };
    send(2);
    cx.run_until_parked();
    assert_ne!(
        title(),
        "text preflight",
        "a screen of the ended channel stays out"
    );
    send(3);
    cx.run_until_parked();
    assert_eq!(title(), "text preflight", "the next channel's screens show");
}

/// A restart that ended the Pane's Terminal Session while the person typed says the text wasn't
/// sent and offers it to copy. Copying puts it on the clipboard and sends or starts nothing,
/// because the text can hold Return.
#[gpui::test]
fn an_ended_pane_offers_what_the_person_typed_during_the_restart_to_copy(cx: &mut TestAppContext) {
    use crate::terminal::core_session::unsent::{Delivery, UnsentInput};
    use spaceterm_ui::a11y_testing::A11yTree;

    let (harness, cx) = tab_manager(cx);
    let pane = harness.panes.pane(ROOT_PANE);
    pane.set_running_version("0.11.0");
    pane.reconnect();
    settle(&harness, cx);
    pane.keep_unsent(Some(UnsentInput {
        delivery: Delivery::NotSent,
        text: "git push\n".into(),
    }));
    pane.reconnect_to(CorePaneStatus::Restored);
    settle(&harness, cx);

    let tree = A11yTree::read(cx);
    assert!(
        tree.find(
            "Terminal Session Ended. SpaceTerm Core restarted. What you typed during the restart \
             wasn\u{2019}t sent."
        )
        .is_some(),
        "the screen says the typed text wasn't sent"
    );
    click("pane-copy-typed-text-1", cx);
    assert_eq!(
        cx.read_from_clipboard().and_then(|item| item.text()),
        Some("git push\n".to_owned())
    );
    assert_eq!(pane.restored_starts(), 0, "copying starts nothing");
    assert!(cx.debug_bounds("pane-start-shell-1").is_some());

    // Input whose delivery is unknown is told apart, and nothing typed offers nothing to copy.
    pane.keep_unsent(Some(UnsentInput {
        delivery: Delivery::Unknown,
        text: String::new(),
    }));
    settle(&harness, cx);
    assert!(
        A11yTree::read(cx)
            .find(
                "Terminal Session Ended. SpaceTerm Core restarted. What you typed during the \
                 restart may not have been sent."
            )
            .is_some()
    );
    assert!(cx.debug_bounds("pane-copy-typed-text-1").is_none());
}

/// A loss that recovers and comes back inside the classification wait waits its own time, so an
/// earlier loss's timer never says Reconnecting for the later one.
#[gpui::test]
fn a_second_loss_waits_its_own_time_before_saying_reconnecting(cx: &mut TestAppContext) {
    use std::time::Duration;
    let (harness, cx) = tab_manager(cx);
    let pane = harness.panes.pane(ROOT_PANE);
    pane.set(CorePaneStatus::Reconnecting);
    settle(&harness, cx);
    cx.executor().advance_clock(Duration::from_millis(600));
    settle(&harness, cx);
    pane.reconnect();
    settle(&harness, cx);
    pane.set(CorePaneStatus::Reconnecting);
    settle(&harness, cx);
    // The first loss's wait would end now.
    cx.executor().advance_clock(Duration::from_millis(500));
    settle(&harness, cx);
    assert!(
        cx.debug_bounds("pane-notice-1").is_none(),
        "the second loss is still being read"
    );
    cx.executor().advance_clock(Duration::from_millis(500));
    settle(&harness, cx);
    assert!(cx.debug_bounds("pane-notice-1").is_some());
}

#[gpui::test]
fn an_interrupted_pane_should_offer_retry_until_its_screen_returns(cx: &mut TestAppContext) {
    let (harness, cx) = tab_manager(cx);
    harness
        .panes
        .pane(ROOT_PANE)
        .set(CorePaneStatus::Reconnecting);
    settle(&harness, cx);
    assert!(
        cx.debug_bounds("pane-notice-1").is_none(),
        "SpaceTerm first reads whether the loss was a Stop or a restart"
    );
    cx.executor()
        .advance_clock(crate::ui::core_pane::CLASSIFY_LIMIT);
    settle(&harness, cx);

    assert!(
        cx.debug_bounds("pane-notice-1").is_some(),
        "an interruption should say so over the Pane's frozen screen"
    );

    click("pane-retry-1", cx);

    assert_eq!(
        harness.panes.pane(ROOT_PANE).retries(),
        1,
        "Retry should ask for a connection attempt now"
    );

    harness.panes.pane(ROOT_PANE).reconnect();
    settle(&harness, cx);

    assert!(
        cx.debug_bounds("pane-notice-1").is_none(),
        "the notice should leave once the server publishes this client's screens again"
    );
}

#[gpui::test]
fn a_restored_pane_should_offer_start_new_shell_without_starting_one(cx: &mut TestAppContext) {
    let (harness, cx) = tab_manager(cx);
    harness.panes.pane(ROOT_PANE).set(CorePaneStatus::Restored);
    settle(&harness, cx);

    assert!(
        cx.debug_bounds("pane-restored-1").is_some(),
        "a Pane retained across a server restart should show its own screen"
    );
    assert_eq!(
        harness.panes.pane(ROOT_PANE).restored_starts(),
        0,
        "rendering the screen must not start a shell"
    );

    click("pane-start-shell-1", cx);

    assert_eq!(
        harness.panes.pane(ROOT_PANE).restored_starts(),
        1,
        "Start New Shell should ask the server once"
    );
}

#[gpui::test]
fn an_ended_pane_should_offer_start_session_without_starting_one(cx: &mut TestAppContext) {
    let (harness, cx) = tab_manager(cx);
    harness
        .panes
        .pane(ROOT_PANE)
        .set(CorePaneStatus::SessionEnded(
            spaceterm_core::pane::SessionEnd::EndAllSessions,
        ));
    settle(&harness, cx);

    assert!(
        cx.debug_bounds("pane-session-ended-1").is_some(),
        "a Pane whose Session End All Sessions ended should say so"
    );
    assert!(
        cx.debug_bounds("pane-restored-1").is_none(),
        "an ended Session is not a server restart"
    );
    // Repaints, reconnection, and focus restoration never start an ended Session.
    harness
        .panes
        .pane(ROOT_PANE)
        .reconnect_to(CorePaneStatus::SessionEnded(
            spaceterm_core::pane::SessionEnd::EndAllSessions,
        ));
    settle(&harness, cx);
    assert_eq!(
        harness.panes.pane(ROOT_PANE).restored_starts(),
        0,
        "presenting the ended Session must not start a shell"
    );

    click("pane-start-session-1", cx);

    assert_eq!(
        harness.panes.pane(ROOT_PANE).restored_starts(),
        1,
        "Start Session should ask the server once"
    );
    click("pane-start-session-1", cx);
    assert_eq!(
        harness.panes.pane(ROOT_PANE).restored_starts(),
        1,
        "a start awaiting its answer should not be asked for again"
    );
}

#[gpui::test]
fn an_unavailable_pane_offers_explicit_retry_and_keeps_terminal_content_hidden(
    cx: &mut TestAppContext,
) {
    let (harness, cx) = tab_manager(cx);
    harness.panes.pane(ROOT_PANE).set(CorePaneStatus::Failed(
        crate::machine_connection::CoreError::DirectoryUnavailable,
    ));
    settle(&harness, cx);
    assert!(cx.debug_bounds("pane-directory-unavailable-1").is_some());
    assert!(cx.debug_bounds("pane-directory-retry-1").is_some());
    assert!(cx.debug_bounds("pane-choose-directory-1").is_some());
    assert_eq!(harness.panes.pane(ROOT_PANE).restored_starts(), 0);
    click("pane-directory-retry-1", cx);
    assert_eq!(harness.panes.pane(ROOT_PANE).restored_starts(), 1);
    click("pane-directory-retry-1", cx);
    assert_eq!(harness.panes.pane(ROOT_PANE).restored_starts(), 1);
}

/// Two desktop clients presenting the same server Workspace, each through its own Tab strip.
/// Each one's arrangement and reading state is its own; the server owns only membership.
mod independent_views {
    use super::*;
    use crate::domain::{PaneId, ZoomState};
    use gpui::accesskit::{Action, ActionData};
    use spaceterm_ui::a11y_testing::{A11yTree, perform_with};

    const THIRD_TAB: Id = [10; 32];
    const THIRD_TAB_PANE: Id = [11; 32];
    const FOURTH_TAB: Id = [12; 32];
    const FOURTH_TAB_PANE: Id = [13; 32];

    /// The name a Layout description gives a server Pane.
    fn label(pane: Id) -> &'static str {
        match pane {
            ROOT_PANE => "root",
            SPLIT_PANE => "split",
            REPLACEMENT_PANE => "new",
            _ => "other",
        }
    }

    /// One Pane Layout signature, with every Pane named by its server identity and every Split
    /// by its axis and ratio, so two clients' layouts compare although their local Pane numbers
    /// differ.
    fn describe(signature: &str, core: impl Fn(PaneId) -> Option<Id>) -> String {
        let mut described = String::new();
        let mut rest = signature;
        while !rest.is_empty() {
            if let Some(after) = rest.strip_prefix("pane:") {
                let end = after.find([',', ')']).unwrap_or(after.len());
                let pane = PaneId::new(after[..end].parse().expect("a Pane number"));
                described.push_str(label(core(pane).expect("every Pane has a server identity")));
                rest = &after[end..];
            } else if let Some(after) = rest.strip_prefix("split:") {
                let end = after.find('(').expect("a Split lists its children");
                let mut fields = after[..end].split(':').skip(1);
                let axis = fields.next().expect("a Split axis");
                let ratio: f32 = fields
                    .next()
                    .and_then(|ratio| ratio.parse().ok())
                    .expect("a Split ratio");
                described.push_str(&format!("{axis} {ratio:.2}("));
                rest = &after[end + 1..];
            } else {
                described.push_str(&rest[..1]);
                rest = &rest[1..];
            }
        }
        described
    }

    /// One client's own arrangement: its Tab display order, and its Active Tab's Pane Layout.
    fn arrangement(harness: &WorkspaceHarness, cx: &mut VisualTestContext) -> (Vec<Id>, String) {
        harness.manager.read_with(cx, |manager, cx| {
            let order = manager
                .tab_ids()
                .into_iter()
                .map(|tab| {
                    manager
                        .core_tab(tab)
                        .expect("every Tab has a server identity")
                })
                .collect();
            let (active_tab, _) = manager.active_terminal_identity(cx);
            let layout = describe(
                &manager.active_tab_view().read(cx).layout_signature(),
                |pane| manager.core_pane(active_tab, pane, cx),
            );
            (order, layout)
        })
    }

    /// The Active Tab and its Focused Pane, as the server names them.
    fn view(harness: &WorkspaceHarness, cx: &mut VisualTestContext) -> (Id, Id) {
        harness.manager.read_with(cx, |manager, cx| {
            let (tab, pane) = manager.active_terminal_identity(cx);
            (
                manager.core_tab(tab).expect("a server Tab"),
                manager.core_pane(tab, pane, cx).expect("a server Pane"),
            )
        })
    }

    fn zoomed(harness: &WorkspaceHarness, cx: &mut VisualTestContext) -> Option<Id> {
        harness.manager.read_with(cx, |manager, cx| {
            let (tab, _) = manager.active_terminal_identity(cx);
            match manager.active_tab_view().read(cx).zoom_state() {
                ZoomState::Zoomed(pane) => manager.core_pane(tab, pane, cx),
                ZoomState::Restored => None,
            }
        })
    }

    fn keyboard_in_focused_pane(harness: &WorkspaceHarness, cx: &mut VisualTestContext) -> bool {
        cx.update(|window, cx| {
            harness
                .manager
                .read(cx)
                .focused_terminal_is_focused(window, cx)
        })
    }

    /// Both clients read the same publication.
    fn publish_to_both(
        clients: [(&WorkspaceHarness, &mut VisualTestContext); 2],
        inventory: &Inventory,
    ) {
        for (harness, cx) in clients {
            publish(harness, inventory.clone(), cx);
        }
    }

    /// Resizes the Active Tab's only Split to half its current offset through the action
    /// assistive technology performs.
    fn halve_split_accessibly(cx: &mut VisualTestContext) {
        let offset = A11yTree::read(cx).node("Resize Pane split")["aria"]["numeric_value"]
            .as_f64()
            .expect("the Split publishes its offset");
        let tree = A11yTree::read(cx);
        perform_with(
            cx,
            tree.node("Resize Pane split"),
            Action::SetValue,
            Some(ActionData::NumericValue(offset / 2.0)),
        );
        cx.run_until_parked();
    }

    /// Drags local Pane 1 by its caption onto the right edge of local Pane 2.
    fn move_first_pane_right_of_second(cx: &mut VisualTestContext) {
        let target = cx
            .debug_bounds("pane-surface-2")
            .expect("the second Pane was rendered");
        let caption = cx
            .debug_bounds("pane-caption-1-focused")
            .or_else(|| cx.debug_bounds("pane-caption-1-unfocused"))
            .expect("the first Pane's caption was rendered");
        let from = gpui::point(caption.left() + gpui::px(24.0), caption.center().y);
        let edge = gpui::point(target.right() - gpui::px(8.0), target.center().y);
        cx.simulate_mouse_move(from, None, Modifiers::none());
        cx.simulate_mouse_down(from, gpui::MouseButton::Left, Modifiers::none());
        for position in [edge, edge + gpui::point(gpui::px(-1.0), gpui::px(0.0))] {
            cx.simulate_mouse_move(position, Some(gpui::MouseButton::Left), Modifiers::none());
            cx.run_until_parked();
        }
        cx.simulate_mouse_up(edge, gpui::MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
    }

    /// The scenario in ADR 0042: Mac 1 and Mac 2 arrange the same Workspace differently, then
    /// another client creates and deletes Tabs and Panes. Each Mac keeps its own order, Pane
    /// placement, Split axes, and ratios for what survives, and the new work joins where the ADR
    /// says without moving either Mac's Active Tab or Focused Pane.
    #[gpui::test]
    fn two_clients_should_keep_their_own_arrangements_through_creation_and_deletion(
        mac_1: &mut TestAppContext,
        mac_2: &mut TestAppContext,
    ) {
        let (first, mac_1) = tab_manager(mac_1);
        let (second, mac_2) = tab_manager(mac_2);
        publish_to_both(
            [(&first, &mut *mac_1), (&second, &mut *mac_2)],
            &inventory(
                2,
                vec![
                    tab(
                        ROOT_TAB,
                        vec![
                            pane(ROOT_PANE, None, Axis::Right),
                            pane(SPLIT_PANE, Some(ROOT_PANE), Axis::Down),
                        ],
                    ),
                    tab(SECOND_TAB, vec![pane(SECOND_TAB_PANE, None, Axis::Right)]),
                    tab(THIRD_TAB, vec![pane(THIRD_TAB_PANE, None, Axis::Right)]),
                ],
            ),
        );
        let default = (
            vec![ROOT_TAB, SECOND_TAB, THIRD_TAB],
            "Vertical 0.50(root,split)".to_owned(),
        );
        assert_eq!(
            arrangement(&first, mac_1),
            default,
            "creation order by default"
        );
        assert_eq!(
            arrangement(&second, mac_2),
            default,
            "creation order by default"
        );

        // Mac 1 moves its Root Tab to the end and resizes the Split from assistive technology.
        mac_1.dispatch_action(crate::ui::MoveTabRight);
        mac_1.dispatch_action(crate::ui::MoveTabRight);
        mac_1.run_until_parked();
        halve_split_accessibly(mac_1);
        // Mac 2 moves its Root Pane beside the split one.
        move_first_pane_right_of_second(mac_2);

        assert_eq!(
            arrangement(&first, mac_1),
            (
                vec![SECOND_TAB, THIRD_TAB, ROOT_TAB],
                "Vertical 0.25(root,split)".to_owned()
            )
        );
        assert_eq!(
            arrangement(&second, mac_2),
            (
                vec![ROOT_TAB, SECOND_TAB, THIRD_TAB],
                "Horizontal 0.50(split,root)".to_owned()
            ),
            "Mac 1's rearrangement must leave Mac 2's arrangement alone, and Mac 2's own move \
             must leave Mac 1's alone"
        );
        assert!(
            first.edits.submitted().is_empty() && second.edits.submitted().is_empty(),
            "rearranging is a client's own view, so it asks the server for nothing and cannot \
             change its Root Tab or Root Pane"
        );
        let views = (view(&first, mac_1), view(&second, mac_2));

        // Another client deletes the second Tab, creates a fourth, and splits the split Pane.
        publish_to_both(
            [(&first, &mut *mac_1), (&second, &mut *mac_2)],
            &inventory(
                3,
                vec![
                    tab(
                        ROOT_TAB,
                        vec![
                            pane(ROOT_PANE, None, Axis::Right),
                            pane(SPLIT_PANE, Some(ROOT_PANE), Axis::Down),
                            pane(REPLACEMENT_PANE, Some(SPLIT_PANE), Axis::Right),
                        ],
                    ),
                    tab(THIRD_TAB, vec![pane(THIRD_TAB_PANE, None, Axis::Right)]),
                    tab(FOURTH_TAB, vec![pane(FOURTH_TAB_PANE, None, Axis::Right)]),
                ],
            ),
        );

        assert_eq!(
            arrangement(&first, mac_1),
            (
                vec![THIRD_TAB, ROOT_TAB, FOURTH_TAB],
                "Vertical 0.25(root,Horizontal 0.50(split,new))".to_owned()
            ),
            "the new Tab appends to Mac 1's own order, and the new Pane joins beside its source \
             in Mac 1's own layout"
        );
        assert_eq!(
            arrangement(&second, mac_2),
            (
                vec![ROOT_TAB, THIRD_TAB, FOURTH_TAB],
                "Horizontal 0.50(Horizontal 0.50(split,new),root)".to_owned()
            ),
            "the same creation joins Mac 2's different arrangement the same way"
        );

        // The Pane the new one was split from is deleted, and the server clears the link.
        publish_to_both(
            [(&first, &mut *mac_1), (&second, &mut *mac_2)],
            &inventory(
                4,
                vec![
                    tab(
                        ROOT_TAB,
                        vec![
                            pane(ROOT_PANE, None, Axis::Right),
                            pane(REPLACEMENT_PANE, None, Axis::Right),
                        ],
                    ),
                    tab(THIRD_TAB, vec![pane(THIRD_TAB_PANE, None, Axis::Right)]),
                    tab(FOURTH_TAB, vec![pane(FOURTH_TAB_PANE, None, Axis::Right)]),
                ],
            ),
        );

        assert_eq!(
            arrangement(&first, mac_1).1,
            "Vertical 0.25(root,new)",
            "Mac 1 keeps a valid layout of what survives, with its own ratio"
        );
        assert_eq!(
            arrangement(&second, mac_2).1,
            "Horizontal 0.50(new,root)",
            "Mac 2 keeps a valid layout of what survives, with its own placement"
        );
        assert_eq!(
            (view(&first, mac_1), view(&second, mac_2)),
            views,
            "another client's creation and deletion move neither Active Tab nor Focused Pane"
        );
        for (harness, pane) in [(&first, REPLACEMENT_PANE), (&second, REPLACEMENT_PANE)] {
            assert_eq!(
                harness.panes.pane(pane).selections(),
                0,
                "presenting another client's Pane must not ask the server for it"
            );
        }
        assert!(
            first.edits.submitted().is_empty() && second.edits.submitted().is_empty(),
            "reconciling publications submits nothing"
        );
    }

    /// One client zooms and another focuses a different Pane. Another client's split and Tab then
    /// join both without taking either client's zoom, Focused Pane, or keyboard.
    #[gpui::test]
    fn another_clients_creation_should_take_neither_clients_zoom_nor_focus(
        mac_1: &mut TestAppContext,
        mac_2: &mut TestAppContext,
    ) {
        let (first, mac_1) = tab_manager(mac_1);
        let (second, mac_2) = tab_manager(mac_2);
        let split = vec![
            pane(ROOT_PANE, None, Axis::Right),
            pane(SPLIT_PANE, Some(ROOT_PANE), Axis::Down),
        ];
        publish_to_both(
            [(&first, &mut *mac_1), (&second, &mut *mac_2)],
            &inventory(2, vec![tab(ROOT_TAB, split.clone())]),
        );

        // Mac 1 zooms its Root Pane; Mac 2 reads in the split Pane.
        mac_1.dispatch_action(crate::ui::TogglePaneZoom);
        mac_1.run_until_parked();
        click("pane-surface-2", mac_2);
        assert_eq!(zoomed(&first, mac_1), Some(ROOT_PANE));
        assert_eq!(zoomed(&second, mac_2), None, "zoom is Mac 1's own");
        assert_eq!(view(&first, mac_1), (ROOT_TAB, ROOT_PANE));
        assert_eq!(
            view(&second, mac_2),
            (ROOT_TAB, SPLIT_PANE),
            "focus is Mac 2's own"
        );

        // Another client splits the zoomed Pane and creates a Tab.
        let mut created = split.clone();
        created.push(pane(REPLACEMENT_PANE, Some(ROOT_PANE), Axis::Right));
        publish_to_both(
            [(&first, &mut *mac_1), (&second, &mut *mac_2)],
            &inventory(
                3,
                vec![
                    tab(ROOT_TAB, created),
                    tab(SECOND_TAB, vec![pane(SECOND_TAB_PANE, None, Axis::Right)]),
                ],
            ),
        );

        assert_eq!(
            zoomed(&first, mac_1),
            Some(ROOT_PANE),
            "a Pane split from the zoomed one must not end Mac 1's zoom"
        );
        assert_eq!(view(&first, mac_1), (ROOT_TAB, ROOT_PANE));
        assert!(
            keyboard_in_focused_pane(&first, mac_1),
            "Mac 1's keyboard stays in its Pane"
        );
        assert_eq!(zoomed(&second, mac_2), None);
        assert_eq!(view(&second, mac_2), (ROOT_TAB, SPLIT_PANE));
        assert!(
            keyboard_in_focused_pane(&second, mac_2),
            "Mac 2's keyboard stays in its Pane"
        );
        for harness in [&first, &second] {
            assert_eq!(harness.panes.pane(REPLACEMENT_PANE).selections(), 0);
            assert_eq!(harness.panes.pane(SECOND_TAB_PANE).selections(), 0);
        }
        for (harness, mac) in [(&first, &mut *mac_1), (&second, &mut *mac_2)] {
            assert_eq!(tab_count(harness, mac), 2, "the published Tab should join");
            assert_eq!(
                pane_count(harness, mac),
                3,
                "the published Pane should join"
            );
        }

        // Another client closes the split Pane, which only Mac 2 was reading.
        let mut closed = vec![pane(ROOT_PANE, None, Axis::Right)];
        closed.push(pane(REPLACEMENT_PANE, Some(ROOT_PANE), Axis::Right));
        let selections =
            [ROOT_PANE, REPLACEMENT_PANE].map(|pane| second.panes.pane(pane).selections());
        publish_to_both(
            [(&first, &mut *mac_1), (&second, &mut *mac_2)],
            &inventory(
                4,
                vec![
                    tab(ROOT_TAB, closed),
                    tab(SECOND_TAB, vec![pane(SECOND_TAB_PANE, None, Axis::Right)]),
                ],
            ),
        );

        assert_eq!(
            zoomed(&first, mac_1),
            Some(ROOT_PANE),
            "closing another Pane must not end Mac 1's zoom"
        );
        assert!(keyboard_in_focused_pane(&first, mac_1));
        let (tab, focused) = view(&second, mac_2);
        assert!(
            tab == ROOT_TAB && [ROOT_PANE, REPLACEMENT_PANE].contains(&focused),
            "Mac 2's Focused Pane left, so its own layout chooses a surviving Pane"
        );
        assert!(
            keyboard_in_focused_pane(&second, mac_2),
            "the keyboard that was in the closed Pane rests in the Pane that follows"
        );
        assert_eq!(
            [ROOT_PANE, REPLACEMENT_PANE].map(|pane| second.panes.pane(pane).selections()),
            selections,
            "nobody on Mac 2 selected a Pane, so the server is asked for nothing"
        );
    }
}

/// The edit state a person reads, independent of any window.
mod edits {
    use super::*;
    use crate::domain::WorkspaceId;
    use crate::ui::pane_lifecycle::PaneConstruction;

    fn binding(inventory: Option<Inventory>) -> (Workspaces, Rc<ScriptedEdits>) {
        let edits = Rc::new(ScriptedEdits::new(inventory));
        (reader(&edits), edits)
    }

    /// A reading of `edits` in a new process.
    fn reader(edits: &Rc<ScriptedEdits>) -> Workspaces {
        window(WorkspaceEditSource::new(
            Rc::clone(edits) as Rc<dyn WorkspaceEdits>
        ))
    }

    /// A Workspace Window's reading of `source`, which every window of one process shares.
    fn window(source: WorkspaceEditSource) -> Workspaces {
        let session_factory: Rc<dyn TerminalSessionFactory> = Rc::new(
            crate::terminal::testing::TestTerminalSessionFactory::new(
                crate::terminal::testing::TestTerminalSessionRecords::default(),
            )
            .with_reading_available(true),
        );
        let session_factory = WorkspaceTerminalSessionFactory::new_core(session_factory);
        let sessions = WorkspacePaneSessions::with_opener(
            ScriptedPanes::new(session_factory) as Rc<dyn WorkspacePaneOpener>,
            &PaneConstruction::testing(),
        );
        Workspaces::new(source, sessions)
    }

    fn renamed(name: &str, version: u64) -> Inventory {
        let mut inventory = root_only();
        inventory.revision = 2;
        inventory.workspaces[0].name = name.to_owned();
        inventory.workspaces[0].name_version = version;
        inventory
    }

    /// The local Workspace a test binds the server Workspace to.
    fn local() -> WorkspaceId {
        first_workspace_id()
    }

    fn bind(binding: &mut Workspaces, inventory: &Inventory) {
        binding.register(local(), WorkspaceFacts::from_core(&inventory.workspaces[0]));
    }

    #[test]
    fn an_offline_client_should_refuse_an_edit_without_submitting_it() {
        let (mut binding, edits) = binding(Some(root_only()));
        bind(&mut binding, &root_only());
        edits.set_connected(false);

        assert_eq!(binding.editability(), WorkspaceEditability::Offline);
        assert_eq!(
            binding.rename(local(), "Logs".to_owned(), Some(0)),
            WorkspaceSubmission::Refused(WorkspaceRefusalReason::Offline)
        );
        assert!(edits.submitted().is_empty());
    }

    #[test]
    fn a_connected_client_should_keep_distinct_edits_ordered_while_an_answer_waits() {
        let (mut binding, edits) = binding(Some(root_only()));
        bind(&mut binding, &root_only());

        assert_eq!(
            binding.rename(local(), "Logs".to_owned(), Some(0)),
            WorkspaceSubmission::Submitted
        );
        assert_eq!(binding.editability(), WorkspaceEditability::Available);
        assert_eq!(
            binding.rename(local(), "Notes".to_owned(), Some(0)),
            WorkspaceSubmission::Submitted
        );
        assert_eq!(edits.submitted().len(), 1, "only the first edit is sent");

        edits.answer(Outcome::Accepted { target: WORKSPACE });
        binding.poll();
        let rename = |name: &str| Mutation::RenameWorkspace {
            workspace: WORKSPACE,
            version: 0,
            name: name.to_owned(),
        };
        assert_eq!(
            edits.submitted(),
            [rename("Logs"), rename("Notes")],
            "the waiting edit follows the first answer"
        );
    }

    #[test]
    fn a_conflicting_rename_should_keep_the_draft_and_name_the_value_from_the_same_snapshot() {
        let (mut binding, edits) = binding(Some(root_only()));
        bind(&mut binding, &root_only());
        binding.rename(local(), "Mine".to_owned(), Some(0));

        // Another client's rename reached the server first, so this answer and the inventory that
        // carries its value arrive together.
        edits.set_inventory(renamed("Theirs", 1));
        edits.answer(Outcome::Conflict);
        let poll = binding.poll();

        let conflict = binding.take_conflict().expect("the draft should be kept");
        assert_eq!(conflict.workspace, local());
        assert_eq!(conflict.field, WorkspaceField::Name);
        assert_eq!(conflict.draft, WorkspaceDraft::Name("Mine".to_owned()));
        assert_eq!(
            conflict.authoritative.to_string(),
            "Theirs",
            "the conflict should name the value the server holds in the same snapshot"
        );
        assert!(poll.accepted.is_none(), "a refused edit opens nothing");
    }

    #[test]
    fn an_answer_must_reach_the_ui_before_another_edit_can_replace_it() {
        let (mut binding, edits) = binding(Some(root_only()));
        bind(&mut binding, &root_only());
        binding.rename(local(), "Mine".to_owned(), Some(0));
        edits.set_inventory(renamed("Theirs", 1));
        edits.answer(Outcome::Conflict);

        assert_eq!(
            binding.create_workspace("Logs".to_owned(), None, None),
            WorkspaceSubmission::Submitted,
            "a later connected interaction must retain the earlier conflict beside its snapshot"
        );
        binding.poll();
        assert_eq!(
            binding.take_conflict().expect("unread conflict").draft,
            WorkspaceDraft::Name("Mine".to_owned())
        );
        assert_eq!(
            binding.create_workspace("Logs".to_owned(), None, None),
            WorkspaceSubmission::Submitted
        );
    }

    #[test]
    fn asking_again_after_reviewing_a_conflict_should_use_the_version_it_reviewed() {
        let (mut binding, edits) = binding(Some(root_only()));
        bind(&mut binding, &root_only());
        binding.rename(local(), "Mine".to_owned(), Some(0));
        edits.set_inventory(renamed("Theirs", 1));
        edits.answer(Outcome::Conflict);
        let poll = binding.poll();
        bind(&mut binding, poll.inventory.as_ref().expect("inventory"));
        let conflict = binding.take_conflict().expect("conflict");

        // The dialog still shows "Theirs" while another accepted edit arrives.
        let mut newer = renamed("Latest", 2);
        newer.revision = 3;
        edits.set_inventory(newer);
        let poll = binding.poll();
        bind(
            &mut binding,
            poll.inventory.as_ref().expect("newer inventory"),
        );

        assert_eq!(binding.ask_again(&conflict), WorkspaceSubmission::Submitted);

        assert_eq!(
            edits.submitted().last(),
            Some(&Mutation::RenameWorkspace {
                workspace: WORKSPACE,
                version: 1,
                name: "Mine".to_owned(),
            }),
            "a person who read the server's value beside their draft asks again at that value"
        );
    }

    #[test]
    fn a_conflict_recovered_before_any_binding_should_keep_its_draft_until_the_projection() {
        // A relaunch finds a retained answer this process never submitted, and no local Workspace
        // exists yet.
        let (mut binding, edits) = binding(Some(root_only()));
        edits.submit_for_recovery(Mutation::RenameWorkspace {
            workspace: WORKSPACE,
            version: 0,
            name: "Recovered".to_owned(),
        });
        edits.set_inventory(renamed("Theirs", 1));
        edits.answer(Outcome::Conflict);

        let poll = binding.poll();
        assert!(
            binding.take_conflict().is_none(),
            "the draft waits rather than resolving to an unknown Workspace"
        );
        bind(&mut binding, poll.inventory.as_ref().expect("inventory"));

        let conflict = binding
            .take_conflict()
            .expect("the recovered draft should survive the projection");
        assert_eq!(conflict.draft, WorkspaceDraft::Name("Recovered".to_owned()));
        assert_eq!(conflict.authoritative.to_string(), "Theirs");
    }

    /// A Worktree removal that this client asked for and the server refused.
    fn refused_removal() -> spaceterm_core::worktree::Operation {
        spaceterm_core::worktree::Operation::Remove {
            root: "/srv/app".into(),
            path: "/srv/app-feature".into(),
            boot: [8; 32],
            confirmation: [9; 32],
        }
    }

    /// A refused rename waits behind an open dialog while a later Worktree removal fails, and
    /// the process ends before either is presented. The relaunched process presents both, and
    /// neither reaches the person again after that.
    #[test]
    fn a_relaunch_should_present_each_unseen_answer_once_whatever_finished_after_it() {
        let (mut first, edits) = binding(Some(root_only()));
        edits.submit_for_recovery(Mutation::RenameWorkspace {
            workspace: WORKSPACE,
            version: 0,
            name: "Mine".to_owned(),
        });
        edits.set_inventory(renamed("Theirs", 1));
        edits.answer(Outcome::Conflict);
        let poll = first.poll();
        bind(&mut first, poll.inventory.as_ref().expect("inventory"));
        let waiting = first.next_conflict().map(|(conflict, _)| conflict.draft);
        edits.submit_for_recovery(Mutation::Worktree(refused_removal()));
        edits.answer(Outcome::WorktreeFailed(
            spaceterm_core::worktree::Error::Changed,
        ));
        first.poll();
        drop(first);

        let relaunched = Rc::new(edits.relaunched());
        let mut second = reader(&relaunched);
        let poll = second.poll();
        bind(&mut second, poll.inventory.as_ref().expect("inventory"));
        let reviewed = second.next_conflict().map(|(conflict, notice)| {
            notice.acknowledge();
            conflict.draft
        });
        let _ = second.take_conflict();
        let alerted = second.next_worktree_failure().map(|(failure, notice)| {
            notice.acknowledge();
            failure.operation
        });
        let _ = second.take_worktree_failure();
        drop(second);
        let later = Rc::new(relaunched.relaunched());
        let mut third = reader(&later);
        let poll = third.poll();
        bind(&mut third, poll.inventory.as_ref().expect("inventory"));

        let mine = Some(WorkspaceDraft::Name("Mine".to_owned()));
        assert_eq!(waiting, mine, "draft review waits behind the dialog");
        assert_eq!(reviewed, mine);
        assert_eq!(alerted, Some(refused_removal()));
        assert!(third.next_conflict().is_none());
        assert!(third.next_worktree_failure().is_none());
        assert!(later.unseen().is_empty());
    }

    /// Draft review that a window closed before it opened leaves the refused rename for the
    /// next window, which presents it once.
    #[test]
    fn a_review_that_never_opened_should_reach_the_next_window() {
        let (mut first, edits) = binding(Some(root_only()));
        edits.submit_for_recovery(Mutation::RenameWorkspace {
            workspace: WORKSPACE,
            version: 0,
            name: "Mine".to_owned(),
        });
        edits.set_inventory(renamed("Theirs", 1));
        edits.answer(Outcome::Conflict);
        let poll = first.poll();
        bind(&mut first, poll.inventory.as_ref().expect("inventory"));
        let queued = first.take_conflict().map(|conflict| conflict.draft);
        let source = first.edits();
        drop(first);

        let mut reopened = window(source.clone());
        let poll = reopened.poll();
        bind(&mut reopened, poll.inventory.as_ref().expect("inventory"));
        let reviewed = reopened.next_conflict().map(|(conflict, notice)| {
            notice.acknowledge();
            conflict.draft
        });
        let _ = reopened.take_conflict();
        drop(reopened);
        let mut later = window(source);
        let poll = later.poll();
        bind(&mut later, poll.inventory.as_ref().expect("inventory"));

        let mine = Some(WorkspaceDraft::Name("Mine".to_owned()));
        assert_eq!(queued, mine);
        assert_eq!(reviewed, mine);
        assert!(later.next_conflict().is_none());
    }

    /// A paired route disconnects after its draft review was admitted and before the person
    /// answered it. The answer reaches the reconnected route, so it never presents the draft
    /// again.
    #[test]
    fn a_presentation_while_disconnected_should_reach_the_reconnected_route() {
        let (mut first, edits) = binding(Some(root_only()));
        edits.submit_for_recovery(Mutation::RenameWorkspace {
            workspace: WORKSPACE,
            version: 0,
            name: "Mine".to_owned(),
        });
        edits.set_inventory(renamed("Theirs", 1));
        edits.answer(Outcome::Conflict);
        let poll = first.poll();
        bind(&mut first, poll.inventory.as_ref().expect("inventory"));
        let (_, notice) = first.next_conflict().expect("draft review");
        let _ = first.take_conflict();
        let source = first.edits();
        source.replace_transport(Rc::new(super::super::UnavailableEdits::default()));
        notice.acknowledge();
        source.replace_transport(Rc::clone(&edits) as Rc<dyn WorkspaceEdits>);
        drop(first);

        let mut reopened = window(source);
        let poll = reopened.poll();
        bind(&mut reopened, poll.inventory.as_ref().expect("inventory"));

        assert!(edits.unseen().is_empty());
        assert!(reopened.next_conflict().is_none());
    }

    const JOURNAL_CORE: Id = [61; 32];
    const JOURNAL_CLIENT: Id = [62; 32];
    const ROUTE: [u8; 32] = [63; 32];

    /// A route's journal in a directory of its own, opened with the same lock the route's
    /// storage takes.
    struct JournalAt(PathBuf);

    impl JournalAt {
        fn open(&self) -> spaceterm_core::hierarchy::ClientJournal {
            spaceterm_core::hierarchy::open_client_journal_in(&self.0, JOURNAL_CORE, JOURNAL_CLIENT)
                .expect("the journal opens")
        }
    }

    impl Drop for JournalAt {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    impl super::super::PresentationRecord for JournalAt {
        fn presented(&self, sequence: u64) -> Result<(), spaceterm_core::CoreError> {
            spaceterm_core::hierarchy::open_client_journal_in(
                &self.0,
                JOURNAL_CORE,
                JOURNAL_CLIENT,
            )?
            .presented(sequence)
        }

        fn forgotten_presented(&self, total: u64) -> Result<(), spaceterm_core::CoreError> {
            spaceterm_core::hierarchy::open_client_journal_in(
                &self.0,
                JOURNAL_CORE,
                JOURNAL_CLIENT,
            )?
            .forgotten_presented(total)
        }
    }

    /// A journal holding one refused rename, with the lock the route's previous edit loop holds
    /// until it exits.
    fn held_journal() -> (
        std::sync::Arc<JournalAt>,
        spaceterm_core::hierarchy::ClientJournal,
    ) {
        let mut name = [0; 8];
        getrandom::fill(&mut name).expect("random");
        let journal = std::sync::Arc::new(JournalAt(
            std::env::temp_dir()
                .canonicalize()
                .expect("a temporary directory")
                .join(format!("st-presented-{:x}", u64::from_be_bytes(name))),
        ));
        let mut held = journal.open();
        let refused = Mutation::RenameWorkspace {
            workspace: WORKSPACE,
            version: 0,
            name: "Mine".to_owned(),
        };
        held.submit(5, refused.clone()).expect("submitted");
        held.retire(spaceterm_core::hierarchy::RetainedOutcome {
            sequence: 5,
            mutation: refused,
            outcome: Outcome::Conflict,
        })
        .expect("retired");
        (journal, held)
    }

    /// A disconnected route's Workspace Window presenting through `journal`.
    fn disconnected(
        journal: &std::sync::Arc<JournalAt>,
        retries: &super::super::PresentationRetries,
    ) -> WorkspaceEditSource {
        WorkspaceEditSource::new(Rc::new(super::super::UnavailableEdits::recording(
            ROUTE,
            std::sync::Arc::clone(journal) as std::sync::Arc<dyn super::super::PresentationRecord>,
            retries.clone(),
        )))
    }

    /// The person answers draft review on a disconnected route while its previous edit loop
    /// still holds the journal, then closes the window. The answer is written once that loop
    /// lets the journal go, and nothing keeps retrying after that.
    #[test]
    fn a_contended_journal_should_record_an_answer_after_the_window_closed() {
        let (journal, held) = held_journal();
        let retries = super::super::PresentationRetries::default();
        let source = disconnected(&journal, &retries);

        source.presented(5);
        drop(source);
        let waiting = !retries.is_empty();
        drop(held);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !retries.is_empty() {
            assert!(
                std::time::Instant::now() < deadline,
                "the answer is written"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }

        assert!(waiting, "the held journal refused the first write");
        assert!(journal.open().unseen().is_empty());
    }

    /// The route connects again while an answer still waits for its journal. The new connection
    /// takes it, because its own edit loop holds that journal from then on.
    #[test]
    fn a_waiting_answer_should_go_to_the_next_connection() {
        let (journal, held) = held_journal();
        let retries = super::super::PresentationRetries::default();
        let source = disconnected(&journal, &retries);
        source.presented(5);
        drop(source);

        let taken = retries.take(&ROUTE);
        drop(held);

        assert_eq!(
            taken,
            Some(super::super::direct_route::WaitingPresentations {
                sequences: vec![5],
                forgotten: 0,
            })
        );
        assert!(retries.is_empty());
    }

    /// A relaunch recovers a rename the server refused after another client removed its
    /// Workspace. The person learns that the change could not be applied, once.
    #[test]
    fn a_recovered_conflict_for_a_removed_workspace_should_present_its_refusal() {
        let (mut binding, edits) = binding(Some(root_only()));
        edits.submit_for_recovery(Mutation::RenameWorkspace {
            workspace: WORKSPACE,
            version: 0,
            name: "Mine".to_owned(),
        });
        let mut removed = root_only();
        removed.revision = 2;
        removed.workspaces.clear();
        edits.set_inventory(removed);
        edits.answer(Outcome::Conflict);

        binding.poll();
        let unseen_before = edits.unseen().len();
        let refusal = binding.next_refusal().map(|(refusal, notice)| {
            notice.acknowledge();
            refusal
        });
        let _ = binding.take_refusal();

        assert_eq!(
            unseen_before, 1,
            "nothing is presented until the refusal is"
        );
        assert_eq!(refusal, Some(WorkspaceRefusal::Missing));
        assert!(edits.unseen().is_empty());
    }

    /// Two edits are refused for different reasons. Each reason reaches the person, and each
    /// notice records only the outcomes it stands for.
    #[test]
    fn refusals_for_different_reasons_should_each_be_presented() {
        let (mut binding, edits) = binding(Some(root_only()));
        let missing_tab = Mutation::CreateTab {
            workspace: [9; 32],
            source: None,
            position: None,
            control: spaceterm_core::hierarchy::CreateControl::Creator,
        };
        edits.submit_for_recovery(missing_tab.clone());
        edits.answer(Outcome::Missing);
        edits.submit_for_recovery(missing_tab);
        edits.answer(Outcome::Limit);

        binding.poll();
        let first = binding.next_refusal().map(|(refusal, notice)| {
            notice.acknowledge();
            refusal
        });
        let _ = binding.take_refusal();
        let unseen_between = edits.unseen().len();
        let second = binding.next_refusal().map(|(refusal, notice)| {
            notice.acknowledge();
            refusal
        });
        let _ = binding.take_refusal();

        assert_eq!(first, Some(WorkspaceRefusal::Missing));
        assert_eq!(unseen_between, 1, "the Limit refusal is still unseen");
        assert_eq!(second, Some(WorkspaceRefusal::Limit));
        assert!(edits.unseen().is_empty());
        assert!(binding.next_refusal().is_none());
    }

    /// The journal forgot unseen outcomes beyond its bound. One notice says so, and once a
    /// window has shown it, no later window shows it again.
    #[test]
    fn forgotten_outcomes_should_be_noticed_once() {
        let (mut first, edits) = binding(Some(root_only()));
        edits.forget(2);
        first.poll();
        let noticed = first.next_forgotten().map(|notice| notice.acknowledge());
        let _ = first.take_forgotten();
        drop(first);
        let mut later = reader(&edits);
        later.poll();

        assert!(
            noticed.is_some(),
            "the window says some outcomes went unseen"
        );
        assert_eq!(edits.forgotten_unsaid(), 0);
        assert!(later.next_forgotten().is_none());
    }

    #[test]
    fn an_answer_recovered_from_an_earlier_run_should_open_nothing() {
        let (mut binding, edits) = binding(Some(root_only()));
        bind(&mut binding, &root_only());
        edits.submit_for_recovery(Mutation::CreateTab {
            workspace: WORKSPACE,
            source: None,
            position: None,
            control: spaceterm_core::hierarchy::CreateControl::Creator,
        });
        edits.answer(Outcome::Accepted { target: SECOND_TAB });

        let poll = binding.poll();

        assert!(
            poll.accepted.is_none(),
            "nobody asked for this in this session, so nothing opens"
        );
    }

    #[test]
    fn a_recovered_worktree_removal_keeps_its_target_and_offline_status() {
        use spaceterm_core::worktree::Operation;
        let (mut binding, edits) = binding(Some(root_only()));
        let path = std::path::PathBuf::from("/fixture/linked");
        edits.submit_for_recovery(Mutation::Worktree(Operation::Remove {
            root: "/fixture".into(),
            path,
            boot: BOOT,
            confirmation: [9; 32],
        }));
        binding.poll();
        assert_eq!(
            binding.worktree_status(WORKSPACE, Some(std::path::Path::new("/fixture"))),
            Some("Removing Worktree…")
        );
        assert_eq!(
            binding.row_status([10; 32], Some(std::path::Path::new("/other-repository"))),
            None,
            "an unrelated Workspace's row says nothing about another row's edit"
        );
        edits.set_connected(false);
        edits.set_error(spaceterm_core::CoreError::NotRunning);
        binding.poll();
        assert_eq!(
            binding
                .row_status(WORKSPACE, Some(std::path::Path::new("/fixture")))
                .map(|status| (status.text, status.warning)),
            Some(("Not connected", true)),
            "the Workspace row must show its offline status"
        );
    }

    #[test]
    fn an_accepted_creation_this_client_asked_for_should_open_once() {
        let (mut binding, edits) = binding(Some(root_only()));
        bind(&mut binding, &root_only());
        binding.create_workspace("Logs".to_owned(), None, None);
        edits.answer(Outcome::Accepted { target: WORKSPACE });

        let accepted = binding.poll().accepted.expect("the creator opens its own");
        assert_eq!(accepted.target, WORKSPACE);
        assert!(
            matches!(accepted.mutation, Mutation::CreateWorkspace { .. }),
            "the acceptance should name the edit it answers"
        );
        assert!(
            binding.poll().accepted.is_none(),
            "one answer opens its creation once"
        );
    }

    #[test]
    fn an_accepted_workspace_creation_retains_its_authoritative_attachment() {
        let (mut binding, edits) = binding(Some(root_only()));
        binding.poll();
        bind(&mut binding, &root_only());
        binding.create_workspace("Logs".to_owned(), None, None);
        binding.poll();
        let mut published = root_only();
        let mut created = published.workspaces[0].clone();
        let target = [21; 32];
        created.id = target;
        created.root_tab = [22; 32];
        created.tabs[0].id = [22; 32];
        created.tabs[0].root_pane = [23; 32];
        created.tabs[0].panes[0].id = [23; 32];
        published.revision += 1;
        published.workspaces.push(created);
        edits.set_inventory(published);
        edits.answer(Outcome::Accepted { target });
        let poll = binding.poll();
        assert!(
            binding
                .plan(poll.inventory.as_ref().expect("accepted inventory"))
                .iter()
                .any(|step| {
                    matches!(step, WorkspacePlan::Create { facts } if facts.core == target)
                }),
            "the accepted Workspace remains attached after provisional binding"
        );
    }

    /// New Worktree waits for its own answer, and the Workspace its Core accepted is still
    /// attached and opened, as a created Workspace is.
    #[test]
    fn an_accepted_worktree_creation_attaches_and_opens_its_workspace() {
        use spaceterm_core::worktree::Operation;
        let (mut binding, edits) = binding(Some(root_only()));
        binding.poll();
        bind(&mut binding, &root_only());
        let source = binding.edits();
        let owner = source.owner();
        let _answer = source
            .submit_owned(
                Mutation::Worktree(Operation::Create {
                    workspace: WORKSPACE,
                    root: "/fixture".into(),
                    path: "/fixture-feature".into(),
                    branch: spaceterm_core::worktree::Branch::Existing {
                        name: "feature".into(),
                    },
                    control: spaceterm_core::hierarchy::CreateControl::Creator,
                }),
                owner.ticket(),
            )
            .expect("the Core takes the edit");
        binding.poll();
        let mut published = root_only();
        let mut created = published.workspaces[0].clone();
        let target = [21; 32];
        created.id = target;
        created.root_tab = [22; 32];
        created.tabs[0].id = [22; 32];
        created.tabs[0].root_pane = [23; 32];
        created.tabs[0].panes[0].id = [23; 32];
        created.pinned_directory = Some("/fixture-feature".into());
        published.revision += 1;
        published.workspaces.push(created);
        edits.set_inventory(published);
        edits.answer(Outcome::Accepted { target });

        let poll = binding.poll();

        assert_eq!(
            poll.accepted.map(|accepted| accepted.target),
            Some(target),
            "the client that asked opens the new Workspace"
        );
        assert!(
            binding
                .plan(poll.inventory.as_ref().expect("accepted inventory"))
                .iter()
                .any(|step| {
                    matches!(step, WorkspacePlan::Create { facts } if facts.core == target)
                }),
            "the new Workspace is attached, so the sidebar presents it"
        );
    }

    #[test]
    fn a_draft_started_before_a_publication_should_submit_the_version_it_began_with() {
        let (mut binding, edits) = binding(Some(root_only()));
        bind(&mut binding, &root_only());
        // A person starts editing the name while the Workspace sits at name version 0.
        let draft = binding.facts(local()).expect("facts").name_version;

        // Another client's rename reaches the server while that draft is still open, and this
        // client reads it.
        edits.set_inventory(renamed("Theirs", 1));
        let poll = binding.poll();
        bind(&mut binding, poll.inventory.as_ref().expect("inventory"));

        binding.rename(local(), "Mine".to_owned(), Some(draft));

        assert_eq!(
            edits.submitted().last(),
            Some(&Mutation::RenameWorkspace {
                workspace: WORKSPACE,
                version: 0,
                name: "Mine".to_owned(),
            }),
            "the draft must stay fenced to the version it began at, so the server refuses it \
             instead of overwriting the other client"
        );
    }

    #[test]
    fn a_pin_chooser_opened_before_a_publication_should_submit_the_version_it_opened_at() {
        let (mut binding, edits) = binding(Some(root_only()));
        bind(&mut binding, &root_only());
        // A person opens the chooser while the Workspace sits at pin version 0.
        let draft = binding.pin_version(local()).expect("pin version");

        let mut published = root_only();
        published.revision = 2;
        published.workspaces[0].pinned_directory = Some(PathBuf::from("/server/theirs"));
        published.workspaces[0].pin_version = 1;
        edits.set_inventory(published);
        let poll = binding.poll();
        bind(&mut binding, poll.inventory.as_ref().expect("inventory"));

        binding.pin(local(), Some(PathBuf::from("/server/mine")), Some(draft));

        assert_eq!(
            edits.submitted().last(),
            Some(&Mutation::PinWorkspace {
                workspace: WORKSPACE,
                version: 0,
                directory: Some(PathBuf::from("/server/mine")),
            }),
            "the chooser's draft must stay fenced to the pin version it opened at"
        );
    }

    #[test]
    fn a_draft_started_after_a_publication_should_submit_the_version_it_can_see() {
        let (mut binding, edits) = binding(Some(root_only()));
        bind(&mut binding, &root_only());
        edits.set_inventory(renamed("Theirs", 1));
        let poll = binding.poll();
        bind(&mut binding, poll.inventory.as_ref().expect("inventory"));

        // The person starts editing after reading the published name.
        let draft = binding.facts(local()).expect("facts").name_version;
        binding.rename(local(), "Mine".to_owned(), Some(draft));

        assert_eq!(
            edits.submitted().last(),
            Some(&Mutation::RenameWorkspace {
                workspace: WORKSPACE,
                version: 1,
                name: "Mine".to_owned(),
            }),
            "a draft started on the published value is fenced to that value"
        );
    }

    #[test]
    fn detached_workspace_keeps_its_latest_arrangement_while_other_views_are_saved() {
        use spaceterm_core::client_view::{ClientView, Layout, LayoutNode, TabView, WorkspaceView};
        let (mut binding, _) = binding(Some(root_only()));
        binding.poll();
        bind(&mut binding, &root_only());
        let personal = WorkspaceView {
            workspace: WORKSPACE,
            tabs: vec![TabView {
                tab: ROOT_TAB,
                layout: Layout {
                    nodes: vec![LayoutNode::Pane(ROOT_PANE)],
                },
            }],
        };
        binding.save_arrangements(ClientView {
            workspaces: vec![personal.clone()],
        });
        binding.detach(local()).unwrap();
        binding.forget(local());
        binding.save_arrangements(ClientView::default());
        binding.attach(WORKSPACE).unwrap();
        assert_eq!(
            binding.saved_arrangement(&root_only().workspaces[0]),
            Some(personal)
        );
    }

    /// The upgrade to Workspace Groups moved the second Tab to a new Workspace. This client
    /// saved its split under the old Workspace. The first reading that shows the move moves the
    /// saved Layout to the new Workspace by the Tab's identity, ratio and all, so saving the old
    /// Workspace's own arrangement first, as attaching it before the new one does, keeps it.
    #[test]
    fn a_tab_moved_to_another_workspace_keeps_its_saved_layout() {
        use spaceterm_core::client_view::{ClientView, Layout, LayoutNode, TabView, WorkspaceView};
        let second_tab = || {
            tab(
                SECOND_TAB,
                vec![
                    pane(SECOND_TAB_PANE, None, Axis::Right),
                    pane(SPLIT_PANE, Some(SECOND_TAB_PANE), Axis::Right),
                ],
            )
        };
        let mut before = root_only();
        before.workspaces[0].tabs.push(second_tab());
        let (mut binding, edits) = binding(Some(before.clone()));
        binding.poll();
        bind(&mut binding, &before);
        let root = TabView {
            tab: ROOT_TAB,
            layout: Layout {
                nodes: vec![LayoutNode::Pane(ROOT_PANE)],
            },
        };
        let split = TabView {
            tab: SECOND_TAB,
            layout: Layout {
                nodes: vec![
                    LayoutNode::Split {
                        axis: Axis::Right,
                        ratio: 0.3,
                        first: 1,
                        second: 2,
                    },
                    LayoutNode::Pane(SPLIT_PANE),
                    LayoutNode::Pane(SECOND_TAB_PANE),
                ],
            },
        };
        binding.save_arrangements(ClientView {
            workspaces: vec![WorkspaceView {
                workspace: WORKSPACE,
                tabs: vec![root.clone(), split.clone()],
            }],
        });
        let moved = Workspace {
            id: [30; 32],
            root_tab: SECOND_TAB,
            tabs: vec![second_tab()],
            ..root_only().workspaces[0].clone()
        };
        let mut after = root_only();
        after.revision = 2;
        after.workspaces.push(moved.clone());
        edits.set_inventory(after.clone());
        binding.poll();

        // Only the old Workspace is presented, so only its own Tab is in the saved view.
        binding.save_arrangements(ClientView {
            workspaces: vec![WorkspaceView {
                workspace: WORKSPACE,
                tabs: vec![root.clone()],
            }],
        });

        let saved = binding
            .saved_arrangement(&moved)
            .expect("the moved Tab's layout moved with it");
        assert_eq!(saved.reconcile(&moved).tabs, [split]);
        assert_eq!(
            binding
                .saved_arrangement(&after.workspaces[0])
                .map(|view| view.tabs),
            Some(vec![root])
        );
    }

    /// This client saved the split of a Tab while offline, before the upgrade to Workspace
    /// Groups moved the Tab to a new Workspace. The first live reading moves the saved Layout
    /// and writes it, so a later offline launch, which presents the retained copy that already
    /// shows the move, still finds it.
    #[test]
    fn a_tab_view_moved_after_an_offline_save_is_written_for_the_next_offline_launch() {
        use spaceterm_core::client_view::{ClientView, Layout, LayoutNode, TabView, WorkspaceView};
        let second_tab = || {
            tab(
                SECOND_TAB,
                vec![
                    pane(SECOND_TAB_PANE, None, Axis::Right),
                    pane(SPLIT_PANE, Some(SECOND_TAB_PANE), Axis::Right),
                ],
            )
        };
        let mut before = root_only();
        before.workspaces[0].tabs.push(second_tab());
        let moved = Workspace {
            id: [30; 32],
            root_tab: SECOND_TAB,
            tabs: vec![second_tab()],
            ..root_only().workspaces[0].clone()
        };
        let mut after = root_only();
        after.revision = 2;
        after.workspaces.push(moved.clone());
        let offline = |copy: &Inventory| {
            let edits = Rc::new(ScriptedEdits::new(None));
            edits.set_connected(false);
            let source = WorkspaceEditSource::new(Rc::clone(&edits) as Rc<dyn WorkspaceEdits>);
            source.stand_in(Some(copy.clone()));
            (window(source), edits)
        };
        let root = TabView {
            tab: ROOT_TAB,
            layout: Layout {
                nodes: vec![LayoutNode::Pane(ROOT_PANE)],
            },
        };
        let split = TabView {
            tab: SECOND_TAB,
            layout: Layout {
                nodes: vec![
                    LayoutNode::Split {
                        axis: Axis::Right,
                        ratio: 0.3,
                        first: 1,
                        second: 2,
                    },
                    LayoutNode::Pane(SPLIT_PANE),
                    LayoutNode::Pane(SECOND_TAB_PANE),
                ],
            },
        };

        let (mut binding, edits) = offline(&before);
        binding.poll();
        bind(&mut binding, &before);
        binding.save_arrangements(ClientView {
            workspaces: vec![WorkspaceView {
                workspace: WORKSPACE,
                tabs: vec![root.clone(), split.clone()],
            }],
        });
        edits.set_inventory(after.clone());
        edits.reconnect();
        binding.poll();
        // Only the old Workspace is presented, so only its own Tab is in the saved view.
        binding.save_arrangements(ClientView {
            workspaces: vec![WorkspaceView {
                workspace: WORKSPACE,
                tabs: vec![root],
            }],
        });
        let written = binding.written_view().cloned().expect("a view was written");

        let (mut relaunched, _) = offline(&after);
        relaunched.read_saved_view_for_test(written);
        relaunched.poll();
        let saved = relaunched
            .saved_arrangement(&moved)
            .expect("the offline launch finds the moved Tab's layout");
        assert_eq!(saved.reconcile(&moved).tabs, [split]);
    }

    #[test]
    fn offline_detach_survives_publication_and_reattach_never_submits_creation() {
        let (mut binding, edits) = binding(Some(root_only()));
        binding.poll();
        bind(&mut binding, &root_only());
        edits.set_connected(false);
        binding.poll();
        binding.detach(local()).unwrap();
        binding.forget(local());
        assert!(binding.plan(&root_only()).is_empty());
        assert!(
            binding.available_workspaces().is_empty(),
            "detached work needs a connected server to be offered"
        );
        assert!(binding.attach(WORKSPACE).is_err());
        edits.set_connected(true);
        binding.poll();
        assert_eq!(binding.available_workspaces().len(), 1);
        binding.attach(WORKSPACE).unwrap();
        assert!(matches!(
            binding.plan(&root_only()).as_slice(),
            [WorkspacePlan::Create { .. }]
        ));
        let mut gone = root_only();
        gone.revision += 1;
        gone.workspaces.clear();
        edits.set_inventory(gone);
        binding.poll();
        assert!(
            binding.attach(WORKSPACE).is_err(),
            "killed work is never recreated by a saved attachment"
        );
        assert!(edits.submitted().is_empty());
    }

    #[test]
    fn a_plan_should_create_update_and_remove_against_the_published_inventory() {
        let (mut binding, _) = binding(Some(root_only()));
        binding.poll();
        let plan = binding.plan(&root_only());
        assert!(matches!(plan.as_slice(), [WorkspacePlan::Create { .. }]));

        bind(&mut binding, &root_only());
        let plan = binding.plan(&renamed("Theirs", 1));
        match plan.as_slice() {
            [
                WorkspacePlan::Update {
                    local: bound,
                    facts,
                },
            ] => {
                assert_eq!(*bound, local());
                assert_eq!(facts.name, "Theirs");
            }
            other => panic!("expected one update, got {} steps", other.len()),
        }

        let gone = Inventory {
            repositories: None,
            revision: 3,
            workspaces: Vec::new(),
            close: None,
        };
        assert!(matches!(
            binding.plan(&gone).as_slice(),
            [WorkspacePlan::Removed { local: bound }] if *bound == local()
        ));
    }

    #[test]
    fn a_waiting_draft_for_a_removed_workspace_should_report_the_removal() {
        let (mut binding, edits) = binding(Some(root_only()));
        edits.submit_for_recovery(Mutation::RenameWorkspace {
            workspace: WORKSPACE,
            version: 0,
            name: "Recovered".to_owned(),
        });
        edits.set_inventory(renamed("Theirs", 1));
        edits.answer(Outcome::Conflict);
        binding.poll();

        edits.set_inventory(Inventory {
            repositories: None,
            revision: 9,
            workspaces: Vec::new(),
            close: None,
        });
        binding.poll();

        assert!(binding.take_conflict().is_none());
        assert!(
            binding.take_refusal().is_some(),
            "a draft whose Workspace is gone reports the removal instead of waiting"
        );
    }
}

/// What a shared close confirmation captures, says, and asks the server to end.
mod close {
    use super::*;
    use crate::close_confirmation::CloseTarget as LocalCloseTarget;
    use crate::domain::TabId;
    use crate::ui::pane_lifecycle::PaneConstruction;
    use crate::ui::workspaces::{WorkspaceCloseState, WorkspaceCloseUnavailable};
    use spaceterm_core::hierarchy::{CloseConfirmation, CloseTarget};

    fn binding(inventory: Inventory) -> (Workspaces, Rc<ScriptedEdits>) {
        let edits = Rc::new(ScriptedEdits::new(Some(inventory)));
        let source = WorkspaceEditSource::new(Rc::clone(&edits) as Rc<dyn WorkspaceEdits>);
        let session_factory = WorkspaceTerminalSessionFactory::new_core(Rc::new(
            crate::terminal::testing::TestTerminalSessionFactory::new(
                crate::terminal::testing::TestTerminalSessionRecords::default(),
            )
            .with_reading_available(true),
        ));
        let sessions = WorkspacePaneSessions::with_opener(
            ScriptedPanes::new(session_factory) as Rc<dyn WorkspacePaneOpener>,
            &PaneConstruction::testing(),
        );
        let mut binding = Workspaces::new(source, sessions);
        binding.poll();
        (binding, edits)
    }

    /// A Root Tab split in two, beside a second Tab.
    fn split_beside_second_tab() -> Inventory {
        inventory(
            2,
            vec![
                tab(
                    ROOT_TAB,
                    vec![
                        pane(ROOT_PANE, None, Axis::Right),
                        pane(SPLIT_PANE, Some(ROOT_PANE), Axis::Down),
                    ],
                ),
                tab(SECOND_TAB, vec![pane(SECOND_TAB_PANE, None, Axis::Right)]),
            ],
        )
    }

    fn with_session(mut inventory: Inventory, pane: Id, session: Id) -> Inventory {
        let facts = inventory.close.as_mut().expect("close facts");
        for confirmed in &mut facts.sessions {
            if confirmed.id == pane {
                confirmed.session = Some(session);
            }
        }
        inventory
    }

    const ROOT_TAB_TARGET: CloseTarget = CloseTarget::Tab {
        workspace: WORKSPACE,
        tab: ROOT_TAB,
    };

    #[test]
    fn a_workspace_close_approval_survives_tab_reorder() {
        let mut published = with_session(split_beside_second_tab(), SPLIT_PANE, [40; 32]);
        let (mut binding, edits) = binding(published.clone());
        let target = CloseTarget::KillWorkspace {
            workspace: WORKSPACE,
        };
        let approval = binding.close_approval(target).unwrap();
        published.workspaces[0].tabs.reverse();
        published.revision += 1;
        edits.set_inventory(published);
        binding.poll();
        assert_eq!(binding.close_state(&approval), WorkspaceCloseState::Current);
    }

    fn local_tab() -> LocalCloseTarget {
        LocalCloseTarget::Tab {
            workspace_id: first_workspace_id(),
            tab_id: TabId::new(1),
        }
    }

    #[test]
    fn a_confirmed_close_should_ask_the_core_to_end_exactly_what_it_showed() {
        let published = with_session(split_beside_second_tab(), SPLIT_PANE, [40; 32]);
        let (mut binding, edits) = binding(published.clone());

        let approval = binding
            .close_approval(ROOT_TAB_TARGET)
            .expect("the published Tab can be reviewed");
        assert_eq!(binding.close_state(&approval), WorkspaceCloseState::Current);
        assert_eq!(
            binding.close(approval, local_tab(), CloseConsent::Confirmed),
            WorkspaceSubmission::Submitted
        );

        assert_eq!(
            edits.submitted(),
            vec![Mutation::Close {
                target: ROOT_TAB_TARGET,
                confirmation: CloseConfirmation {
                    own_controls: None,
                    boot: BOOT,
                    panes: vec![
                        ConfirmedPane {
                            id: ROOT_PANE,
                            session: None,
                        },
                        ConfirmedPane {
                            id: SPLIT_PANE,
                            session: Some([40; 32]),
                        },
                    ],
                    removes_tab: true,
                    removes_workspace: false,
                },
            }],
            "the request names both Panes and the Session the person saw, and nothing in the \
             second Tab"
        );
    }

    #[test]
    fn a_session_that_starts_after_the_review_should_make_it_stale_without_a_new_revision() {
        let (mut binding, edits) = binding(split_beside_second_tab());
        let approval = binding
            .close_approval(ROOT_TAB_TARGET)
            .expect("the published Tab can be reviewed");

        // Another client starts the restored shell. Membership and its revision stay the same.
        edits.set_inventory(with_session(split_beside_second_tab(), ROOT_PANE, [41; 32]));
        binding.poll();

        assert_eq!(binding.close_state(&approval), WorkspaceCloseState::Changed);
        assert!(edits.submitted().is_empty());
    }

    /// Another client closes the split beside the reviewed Pane. The Pane and its Session stay
    /// the same, but closing it now also closes its Tab, which the person never reviewed.
    #[test]
    fn a_sibling_close_that_makes_the_pane_its_tabs_last_should_require_a_fresh_review() {
        const ROOT_PANE_TARGET: CloseTarget = CloseTarget::Pane {
            workspace: WORKSPACE,
            tab: ROOT_TAB,
            pane: ROOT_PANE,
        };
        let (mut binding, edits) = binding(split_beside_second_tab());
        let approval = binding
            .close_approval(ROOT_PANE_TARGET)
            .expect("the published Pane can be reviewed");
        assert_eq!(
            approval.message(),
            "The Pane closes for every client. No Terminal Session is running in it."
        );
        let local_pane = LocalCloseTarget::Pane {
            workspace_id: first_workspace_id(),
            tab_id: TabId::new(1),
            pane_id: crate::domain::PaneId::new(1),
        };
        let (mut initial, initial_edits) = self::binding(split_beside_second_tab());
        assert_eq!(
            initial.close(approval.clone(), local_pane, CloseConsent::Confirmed),
            WorkspaceSubmission::Submitted
        );
        assert!(matches!(
            initial_edits.submitted().as_slice(),
            [Mutation::Close {
                confirmation: CloseConfirmation {
                    removes_tab: false,
                    ..
                },
                ..
            }]
        ));

        edits.set_inventory(inventory(
            3,
            vec![
                tab(ROOT_TAB, vec![pane(ROOT_PANE, None, Axis::Right)]),
                tab(SECOND_TAB, vec![pane(SECOND_TAB_PANE, None, Axis::Right)]),
            ],
        ));
        binding.poll();

        assert_eq!(
            binding.close_state(&approval),
            WorkspaceCloseState::Changed,
            "the reviewed close no longer says its Tab closes too"
        );
        let fresh = binding
            .close_approval(ROOT_PANE_TARGET)
            .expect("the Pane can be reviewed again");
        assert_eq!(
            fresh.message(),
            "This is the only Pane in its Tab, so the Tab closes for every client. No Terminal \
             Session is running in it."
        );
        assert_eq!(fresh.detail(), None, "the Workspace keeps its second Tab");
        assert!(edits.submitted().is_empty());
        assert_eq!(
            binding.close(fresh, local_pane, CloseConsent::Confirmed),
            WorkspaceSubmission::Submitted
        );
        assert!(matches!(
            edits.submitted().as_slice(),
            [Mutation::Close {
                confirmation: CloseConfirmation {
                    removes_tab: true,
                    removes_workspace: false,
                    ..
                },
                ..
            }]
        ));
    }

    #[test]
    fn a_target_another_client_removed_should_be_missing_rather_than_changed() {
        let (mut binding, edits) = binding(split_beside_second_tab());
        let approval = binding
            .close_approval(ROOT_TAB_TARGET)
            .expect("the published Tab can be reviewed");

        edits.set_inventory(inventory(
            3,
            vec![tab(
                SECOND_TAB,
                vec![pane(SECOND_TAB_PANE, None, Axis::Right)],
            )],
        ));
        binding.poll();

        assert_eq!(binding.close_state(&approval), WorkspaceCloseState::Missing);
        assert_eq!(
            binding.close_approval(ROOT_TAB_TARGET),
            Err(WorkspaceCloseUnavailable::Missing)
        );
    }

    #[test]
    fn a_close_without_reported_sessions_should_not_be_offered_for_review() {
        let mut unreported = split_beside_second_tab();
        unreported.close = None;
        let (binding, _) = binding(unreported);

        assert_eq!(
            binding.close_approval(ROOT_TAB_TARGET),
            Err(WorkspaceCloseUnavailable::Unreported),
            "a person cannot approve Sessions the server has not reported"
        );
    }

    #[test]
    fn an_offline_client_should_offer_no_close_review() {
        let (binding, edits) = binding(split_beside_second_tab());
        edits.set_connected(false);

        assert_eq!(
            binding.close_approval(ROOT_TAB_TARGET),
            Err(WorkspaceCloseUnavailable::Edits(
                WorkspaceRefusalReason::Offline
            ))
        );
    }

    #[test]
    fn a_stale_answer_should_name_the_local_target_only_for_the_client_that_asked() {
        let (mut asked, edits) = binding(split_beside_second_tab());
        let approval = asked
            .close_approval(ROOT_TAB_TARGET)
            .expect("the published Tab can be reviewed");
        asked.close(approval, local_tab(), CloseConsent::Confirmed);
        edits.answer(Outcome::StaleConfirmation);
        asked.poll();

        assert_eq!(
            asked.take_stale_close(),
            Some((ROOT_TAB_TARGET, Some(local_tab())))
        );
        assert_eq!(asked.take_stale_close(), None, "one answer is read once");
        assert_eq!(
            edits.submitted().len(),
            1,
            "a stale approval is never retried on its own"
        );

        // An answer recovered after a relaunch belongs to no review this process opened.
        let (mut recovered, edits) = binding(split_beside_second_tab());
        edits.submit_for_recovery(Mutation::Close {
            target: ROOT_TAB_TARGET,
            confirmation: CloseConfirmation {
                own_controls: None,
                boot: BOOT,
                panes: Vec::new(),
                removes_tab: true,
                removes_workspace: false,
            },
        });
        edits.answer(Outcome::StaleConfirmation);
        recovered.poll();
        assert_eq!(recovered.take_stale_close(), Some((ROOT_TAB_TARGET, None)));
    }

    #[test]
    fn each_confirmation_should_state_what_ends_for_every_client() {
        // Both Root Tab Panes run a shell; the second Tab's Pane has not started one yet.
        let published = with_session(
            with_session(split_beside_second_tab(), ROOT_PANE, [40; 32]),
            SPLIT_PANE,
            [41; 32],
        );
        let (binding, _) = binding(published);
        let tab = binding
            .close_approval(ROOT_TAB_TARGET)
            .expect("the published Tab can be reviewed");
        assert_eq!(
            tab.message(),
            "The Tab and its 2 Panes close for every client. This ends 2 Terminal Sessions."
        );
        assert_eq!(tab.detail(), None, "the Workspace keeps its second Tab");

        let unstarted = binding
            .close_approval(CloseTarget::Pane {
                workspace: WORKSPACE,
                tab: SECOND_TAB,
                pane: SECOND_TAB_PANE,
            })
            .expect("the published Pane can be reviewed");
        assert_eq!(
            unstarted.message(),
            "This is the only Pane in its Tab, so the Tab closes for every client. No Terminal \
             Session is running in it.",
            "a retained Pane without a shell ends no Session"
        );

        let running = binding
            .close_approval(CloseTarget::Pane {
                workspace: WORKSPACE,
                tab: ROOT_TAB,
                pane: SPLIT_PANE,
            })
            .expect("the published Pane can be reviewed");
        assert_eq!(
            running.message(),
            "This ends 1 Terminal Session for every client."
        );

        let kill = binding
            .close_approval(CloseTarget::KillWorkspace {
                workspace: WORKSPACE,
            })
            .expect("the published Workspace can be reviewed");
        assert_eq!(kill.title(), "Kill Workspace \u{201C}Build\u{201D}?");
        assert_eq!(kill.confirm_label(), "Kill Workspace");
        assert_eq!(
            kill.message(),
            "Its 2 Tabs and 2 Terminal Sessions end for every client. This can\u{2019}t be undone.",
            "Kill counts live Sessions, not Panes"
        );
        assert_eq!(
            kill.detail(),
            Some("Repository files and Worktrees stay on disk.")
        );
    }

    #[test]
    fn closing_a_workspaces_only_pane_should_say_the_workspace_is_removed() {
        let (binding, _) = binding(with_session(root_only(), ROOT_PANE, [42; 32]));
        let only = binding
            .close_approval(CloseTarget::Pane {
                workspace: WORKSPACE,
                tab: ROOT_TAB,
                pane: ROOT_PANE,
            })
            .expect("the published Pane can be reviewed");

        assert_eq!(
            only.title(),
            "Kill Workspace \u{201C}Build\u{201D}?",
            "the final Pane requires Workspace-level review"
        );
        assert_eq!(only.confirm_label(), "Kill Workspace");
        assert_eq!(
            only.message(),
            "This is the only Pane in \u{201C}Build\u{201D}, so the Workspace is removed for every client. This ends 1 Terminal Session."
        );
        assert_eq!(
            only.detail(),
            Some("Repository files and Worktrees stay on disk. This can\u{2019}t be undone.")
        );
    }
}

/// The draft a person types, and the field version it stays fenced to.
mod draft {
    use std::cell::RefCell;

    use super::*;
    use crate::ui::workspace_sidebar::{
        SidebarEvent, SidebarItem, WorkspaceRow, WorkspaceRowViewModel, WorkspaceSidebar,
    };

    /// One Workspace row at `name_version`, as the Workspace Window publishes it.
    fn row(name: &str, name_version: u64) -> WorkspaceRowViewModel {
        WorkspaceRowViewModel {
            workspace_id: first_workspace_id(),
            name: name.to_owned().into(),
            path: "~/work".into(),
            machine: None,
            tooltip: "SpaceTerm Core: /server/work".into(),
            pinned: false,
            remote_connection_phase: None,
            repository: None,
            creates_worktrees: false,
            worktree_removal: None,
            unpins: false,
            group: None,
            active: true,
            binding: Some(WorkspaceRow {
                detaches: true,
                name_version,
                edits: true,
                edits_reason: "",
                batch_kill_blocked: None,
                status: None,
                stopped: false,
            }),
        }
    }

    type Renames = Rc<RefCell<Vec<SidebarEvent>>>;

    fn sidebar(
        cx: &mut TestAppContext,
    ) -> (Entity<WorkspaceSidebar>, Renames, &mut VisualTestContext) {
        cx.update(crate::ui::init)
            .expect("UI initialization should succeed");
        let (sidebar, cx) =
            cx.add_window_view(|window, cx| WorkspaceSidebar::new(true, window, cx));
        let events: Renames = Rc::new(RefCell::new(Vec::new()));
        let collected = Rc::clone(&events);
        cx.update(|window, cx| {
            window.activate_window();
            cx.subscribe(&sidebar, move |_, event: &SidebarEvent, _| {
                collected.borrow_mut().push(event.clone());
            })
            .detach();
        });
        cx.run_until_parked();
        (sidebar, events, cx)
    }

    fn publish(
        sidebar: &Entity<WorkspaceSidebar>,
        row: WorkspaceRowViewModel,
        cx: &mut VisualTestContext,
    ) {
        cx.update(|_, cx| {
            sidebar.update(cx, |sidebar, cx| {
                sidebar.set_items(vec![SidebarItem::Workspace(row)], cx)
            });
        });
        cx.run_until_parked();
    }

    fn submitted_rename(events: &Renames) -> (String, Option<u64>) {
        events
            .borrow()
            .iter()
            .find_map(|event| match event {
                SidebarEvent::Rename { name, version, .. } => Some((name.clone(), *version)),
                _ => None,
            })
            .expect("the inline editor should have submitted its draft")
    }

    #[gpui::test]
    fn republishing_the_same_rows_should_not_redraw_the_sidebar(cx: &mut TestAppContext) {
        let (sidebar, _events, cx) = sidebar(cx);
        publish(&sidebar, row("Build", 0), cx);
        let notifications = std::rc::Rc::new(std::cell::Cell::new(0));
        cx.update(|_, cx| {
            let notifications = notifications.clone();
            cx.observe(&sidebar, move |_, _| {
                notifications.set(notifications.get() + 1)
            })
            .detach();
        });
        let set = |row: WorkspaceRowViewModel, cx: &mut VisualTestContext| {
            cx.update(|_, cx| {
                sidebar.update(cx, |sidebar, cx| {
                    sidebar.set_items(vec![SidebarItem::Workspace(row)], cx)
                })
            })
        };

        assert!(!set(row("Build", 0), cx));
        cx.run_until_parked();
        assert_eq!(notifications.get(), 0);
        assert!(set(row("Theirs", 1), cx));
        cx.run_until_parked();
        assert_eq!(notifications.get(), 1);
    }

    #[gpui::test]
    fn a_rename_published_while_the_editor_is_open_should_not_overwrite_it(
        cx: &mut TestAppContext,
    ) {
        let (sidebar, events, cx) = sidebar(cx);
        publish(&sidebar, row("Build", 0), cx);

        right_click("workspace-row-1-active", cx);
        click("workspace-menu-row-rename", cx);
        assert!(
            cx.debug_bounds("workspace-rename-input").is_some(),
            "the inline editor should be open on the row"
        );

        // Another client renames the Workspace while this draft is still being typed.
        publish(&sidebar, row("Theirs", 1), cx);
        cx.simulate_keystrokes("cmd-a M i n e enter");
        cx.run_until_parked();

        assert_eq!(
            submitted_rename(&events),
            ("Mine".to_owned(), Some(0)),
            "the draft should carry the version the editor opened on, so the server refuses it \
             instead of overwriting the other client"
        );
    }

    #[gpui::test]
    fn a_rename_started_after_a_publication_should_carry_the_published_version(
        cx: &mut TestAppContext,
    ) {
        let (sidebar, events, cx) = sidebar(cx);
        publish(&sidebar, row("Build", 0), cx);
        publish(&sidebar, row("Theirs", 1), cx);

        right_click("workspace-row-1-active", cx);
        click("workspace-menu-row-rename", cx);
        cx.simulate_keystrokes("cmd-a M i n e enter");
        cx.run_until_parked();

        assert_eq!(
            submitted_rename(&events),
            ("Mine".to_owned(), Some(1)),
            "a draft started on the published name is fenced to that name"
        );
    }
}

#[path = "retention_tests.rs"]
mod retention_tests;

#[path = "optimistic_tests.rs"]
mod optimistic;

/// A paired machine that reports no name still gives its Panes a machine to name.
#[test]
fn an_unnamed_paired_machine_names_its_panes_origin_as_a_machine() {
    struct Unnamed(crate::ui::workspaces::DirectMachine);
    impl WorkspacePaneOpener for Unnamed {
        fn open(&self, _: [u8; 32]) -> Option<crate::ui::workspaces::WorkspacePaneSubscription> {
            None
        }
        fn placeholder(&self) -> WorkspaceTerminalSessionFactory {
            WorkspaceTerminalSessionFactory::pending()
        }
        fn direct_route(&self) -> Option<&crate::ui::workspaces::DirectMachine> {
            Some(&self.0)
        }
    }
    for name in ["", " \t "] {
        let opener = Unnamed(crate::ui::workspaces::DirectMachine {
            route: [7; 32],
            name: name.into(),
        });
        assert_eq!(
            opener.remote_display().as_deref(),
            Some("Machine"),
            "{name:?}"
        );
    }
}
