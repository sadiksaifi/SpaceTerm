//! Settings uses the application Machine store's preview and current update state.

use super::super::machine_card::MENU_SELECTOR;
use super::super::machines::testing::{ScriptedCore, ScriptedService, connected, running, stopped};
use super::super::machines::{CoreServiceControl, LocalCoreControl, OfferedMachine, ServiceAction};
use super::super::{SettingsSectionId, SettingsWindow};
use super::{UPDATE_CANCEL_SELECTOR, UPDATE_CONFIRM_SELECTOR, UPDATE_SELECTOR};
use crate::ui::sidebar_window::SidebarOwner;
use crate::updates::machines::store::MachineUpdates;
use crate::updates::machines::testing::ScriptedMachines;
use crate::updates::machines::{MachineAction, MachineLink, MachineUpdate, MachineUpdatesEvent};
use gpui::accesskit::Action;
use gpui::{Entity, Modifiers, TestAppContext, VisualTestContext};
use spaceterm_core::protocol::capability::{Capabilities, Capability};
use spaceterm_core::update::facts::{
    PendingVersion, Platform, Protocols, UpdateCheck, UpdateFacts, Version,
};
use spaceterm_ui::a11y_testing::{A11yTree, perform};
use std::{rc::Rc, sync::Arc};

const MACHINE: [u8; 32] = [1; 32];

fn machine(pending: Option<&str>, sessions: u32) -> MachineUpdate {
    MachineUpdate {
        detailed: None,
        machine: MACHINE,
        name: "This Mac".into(),
        local: true,
        link: MachineLink::Connected,
        capabilities: Capabilities::fake(&Capability::ALL),
        push: None,
        bundled: None,
        failed_push: None,
        asked: None,
        facts: Some(UpdateFacts {
            revision: 1,
            platform: Platform::MacosArm64,
            running: Version::parse("1.4.0").unwrap(),
            sessions,
            operation: None,
            pending: pending.map(|to| PendingVersion {
                version: Version::parse(to).unwrap(),
                protocols: Protocols::CURRENT,
                breaking: false,
                installed_at: 1,
                overdue_since: None,
                stranded: Vec::new(),
            }),
            check: UpdateCheck::Never,
            skipped: None,
            last_failure: None,
        }),
        boot: None,
    }
}

fn open<'a>(
    cx: &'a mut TestAppContext,
    pending: Option<&str>,
) -> (
    Entity<SettingsWindow>,
    Rc<ScriptedMachines>,
    &'a mut VisualTestContext,
) {
    let (settings, adapter, _, visual) = open_with(
        cx,
        machine(pending, 3),
        ScriptedCore::new(Ok(connected(1))),
        ScriptedService::new(Ok(running())),
    );
    (settings, adapter, visual)
}

/// Settings for This Mac as `update` describes it, whose connection `core` checks and whose
/// service `service` reads.
fn open_with(
    cx: &mut TestAppContext,
    update: MachineUpdate,
    core: Arc<ScriptedCore>,
    service: Arc<ScriptedService>,
) -> (
    Entity<SettingsWindow>,
    Rc<ScriptedMachines>,
    Arc<ScriptedService>,
    &mut VisualTestContext,
) {
    let adapter = Rc::new(ScriptedMachines::default());
    cx.update(|cx| MachineUpdates::install(adapter.clone(), cx));
    adapter.emit(MachineUpdatesEvent::Machines(vec![update]));
    cx.run_until_parked();
    let scripted = Arc::clone(&service);
    let offered = OfferedMachine {
        connection: Ok(core as Arc<dyn LocalCoreControl>),
        service: Some(Ok(service as Arc<dyn CoreServiceControl>)),
        update: Some(super::testing::ScriptedUpdate::new(
            super::testing::available(),
        )),
        command_line_tool: None,
        removal: None,
    };
    let settings = crate::settings::Settings::load(
        crate::settings::storage::testing::MemoryStorage::with_document(&Default::default()),
    );
    cx.update(|cx| {
        crate::ui::appearance_runtime::install(
            settings,
            Rc::new(crate::platform::appearance::testing::RecordingAppearancePlatform::default()),
            cx,
        )
        .unwrap();
        crate::ui::init(cx).unwrap();
    });
    let (settings, visual) = cx.add_window_view(|window, cx| {
        SettingsWindow::new_with_capabilities(
            Rc::new(crate::platform::window_movement::RecordingOperatingSystemWindowDragPlatform::default()),
            crate::ui::settings_window::PermissionCapabilities::granted(cx), crate::theme_registry::testing::offline(), Some(offered), window, cx)
    });
    visual.update(|window, cx| {
        window.activate_window();
        settings.update(cx, |settings, cx| {
            settings.select_section(SettingsSectionId::Machines, cx)
        });
    });
    visual.run_until_parked();
    (settings, adapter, scripted, visual)
}

fn click(selector: &'static str, cx: &mut VisualTestContext) {
    let bounds = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} is rendered"));
    cx.simulate_click(bounds.center(), Modifiers::none());
    cx.run_until_parked();
}
fn answer(selector: &str, cx: &mut VisualTestContext) {
    click(
        Box::leak(format!("modal-action-{selector}").into_boxed_str()),
        cx,
    );
}

#[gpui::test]
fn local_update_uses_the_shared_pending_version_and_cancel_preserves_sessions(
    cx: &mut TestAppContext,
) {
    let (_, adapter, cx) = open(cx, Some("1.6.0"));
    assert!(
        adapter.performed().is_empty(),
        "opening Settings stages nothing"
    );
    click(UPDATE_SELECTOR, cx);
    let tree = A11yTree::read(cx);
    tree.text("Restart SpaceTerm Core on This Mac?");
    tree.text(
        "SpaceTerm Core restarts from 1.4.0 to 1.6.0. This ends 3 Terminal Sessions. \
         Workspaces, Tabs and Panes stay.",
    );
    tree.node("Restart Core");
    assert!(adapter.executed().is_empty());
    answer(UPDATE_CANCEL_SELECTOR, cx);
    assert!(adapter.executed().is_empty());
}

#[gpui::test]
fn settings_restart_targets_the_pending_version_through_the_shared_preview(
    cx: &mut TestAppContext,
) {
    let (settings, adapter, cx) = open(cx, Some("1.6.0"));
    cx.update(|window, cx| {
        settings.update(cx, |settings, cx| {
            settings.request_core_service(ServiceAction::Restart, window, cx)
        })
    });
    cx.run_until_parked();
    A11yTree::read(cx).text("Restart SpaceTerm Core on This Mac?");
    answer(UPDATE_CONFIRM_SELECTOR, cx);
    assert_eq!(
        adapter.executed_actions(),
        [(MACHINE, MachineAction::Restart)]
    );
    assert_eq!(
        adapter.executed()[0].target,
        Some(Version::parse("1.6.0").unwrap())
    );
}

#[gpui::test]
fn settings_same_version_restart_names_the_machine_version_and_sessions(cx: &mut TestAppContext) {
    let (settings, adapter, cx) = open(cx, None);
    cx.update(|window, cx| {
        settings.update(cx, |settings, cx| {
            settings.request_core_service(ServiceAction::Restart, window, cx)
        })
    });
    cx.run_until_parked();
    let tree = A11yTree::read(cx);
    tree.text("Restart SpaceTerm Core on This Mac?");
    tree.text(
        "SpaceTerm Core 1.4.0 restarts without updating. This ends 3 Terminal Sessions. \
         Workspaces, Tabs and Panes stay.",
    );
    tree.node("Restart Core");
    assert!(adapter.executed().is_empty());
    answer(UPDATE_CONFIRM_SELECTOR, cx);
    assert_eq!(adapter.executed()[0].target, None);
}

#[gpui::test]
fn settings_rebuilds_confirmation_when_the_pending_version_or_sessions_change(
    cx: &mut TestAppContext,
) {
    let (_, adapter, cx) = open(cx, Some("1.6.0"));
    click(UPDATE_SELECTOR, cx);
    adapter.emit(MachineUpdatesEvent::Changed(Box::new(machine(
        Some("1.7.0"),
        4,
    ))));
    cx.run_until_parked();
    answer(UPDATE_CONFIRM_SELECTOR, cx);
    assert!(
        adapter.executed().is_empty(),
        "the old approval ends no sessions"
    );
    A11yTree::read(cx).text(
        "SpaceTerm Core restarts from 1.4.0 to 1.7.0. This ends 4 Terminal Sessions. \
         Workspaces, Tabs and Panes stay.",
    );
    answer(UPDATE_CONFIRM_SELECTOR, cx);
    assert_eq!(adapter.executed().len(), 1);
    assert_eq!(
        adapter.executed()[0].target,
        Some(Version::parse("1.7.0").unwrap())
    );
    assert_eq!(adapter.executed()[0].sessions, 4);
}

#[gpui::test]
fn settings_tracks_the_shared_install_and_restart_without_starting_another(
    cx: &mut TestAppContext,
) {
    let (settings, adapter, cx) = open(cx, Some("1.6.0"));
    assert!(
        cx.debug_bounds(UPDATE_SELECTOR).is_some(),
        "the pending version offers Update until the work begins"
    );
    for (operation, status) in [
        (
            spaceterm_core::update::facts::Operation::Installing {
                version: Version::parse("1.6.0").unwrap(),
                received: 5,
                total: 10,
            },
            "1.4.0 \u{2192} 1.6.0 \u{b7} Downloading\u{2026}",
        ),
        (
            spaceterm_core::update::facts::Operation::Restarting {
                to: Version::parse("1.6.0").unwrap(),
            },
            "1.4.0 \u{2192} 1.6.0 \u{b7} Restarting\u{2026}",
        ),
    ] {
        let mut update = machine(Some("1.6.0"), 3);
        update.facts.as_mut().unwrap().operation = Some(operation);
        adapter.emit(MachineUpdatesEvent::Changed(Box::new(update)));
        cx.run_until_parked();
        let subtitle = settings.read_with(cx, |settings, cx| settings.core_subtitle(cx));
        assert!(subtitle.ends_with(status), "{subtitle}");
        assert!(cx.debug_bounds(UPDATE_SELECTOR).is_none());
    }
    assert!(adapter.performed().is_empty());
    assert!(adapter.executed().is_empty());
}

/// Settings stops a running SpaceTerm Core through the Core's own preview of the exact Terminal
/// Sessions that end, as the menu bar does, never through the service manager directly. The
/// Stop runs only once confirmed, and a confirmed Stop reads the service again.
#[gpui::test]
fn a_settings_stop_runs_on_the_cores_session_bound_preview(cx: &mut TestAppContext) {
    let (settings, adapter, cx) = open(cx, None);
    cx.update(|window, cx| {
        settings.update(cx, |settings, cx| {
            settings.request_core_service(ServiceAction::Stop, window, cx);
        });
    });
    cx.run_until_parked();
    assert_eq!(adapter.asked(), [(MACHINE, MachineAction::Stop)]);
    assert!(adapter.executed().is_empty(), "Stop waits for confirmation");
    answer(UPDATE_CONFIRM_SELECTOR, cx);
    assert_eq!(adapter.executed_actions(), [(MACHINE, MachineAction::Stop)]);
    // Another operation holds SpaceTerm Core, so the approved Stop waits and Settings says so.
    adapter.emit(MachineUpdatesEvent::Waiting {
        machine: MACHINE,
        action: MachineAction::Stop,
        request: adapter.last_request(),
        waiting: true,
    });
    cx.run_until_parked();
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(2));
    cx.run_until_parked();
    assert_eq!(
        settings
            .read_with(cx, |settings, cx| settings.core_subtitle(cx))
            .as_ref(),
        "Waiting for another SpaceTerm Core operation\u{2026}"
    );
    adapter.emit(MachineUpdatesEvent::Finished {
        machine: MACHINE,
        action: MachineAction::Stop,
        outcome: Ok(()),
        operation: None,
        request: None,
    });
    cx.run_until_parked();
    assert_eq!(adapter.executed_actions().len(), 1, "nothing stops twice");
}

#[gpui::test]
fn a_failed_settings_preview_explains_the_failure(cx: &mut TestAppContext) {
    let (_, adapter, cx) = open(cx, Some("1.6.0"));
    adapter.hold_previews();
    click(UPDATE_SELECTOR, cx);
    adapter.answer_preview(|_, _| Err(crate::updates::machines::ActionFailure::Unreachable));
    cx.run_until_parked();
    // Nothing ran, so the explanation offers Try Again.
    assert!(
        cx.debug_bounds("modal-action-settings-update-explanation-proceed")
            .is_some(),
        "the failure is explained"
    );
    assert!(adapter.executed().is_empty());
}

/// An approved restart whose answer was lost offers Check Status, never Try Again, so nothing
/// can run it twice.
#[gpui::test]
fn an_unconfirmed_settings_restart_offers_check_status(cx: &mut TestAppContext) {
    let (_, adapter, cx) = open(cx, Some("1.6.0"));
    click(UPDATE_SELECTOR, cx);
    answer(UPDATE_CONFIRM_SELECTOR, cx);
    assert_eq!(adapter.executed().len(), 1);
    // The restart was executed, and nothing confirmed what became of it.
    adapter.emit(MachineUpdatesEvent::Finished {
        machine: MACHINE,
        action: MachineAction::Restart,
        outcome: Err(crate::updates::machines::ActionFailure::Unconfirmed),
        operation: Some(crate::updates::machines::ServiceOperation::new("restart-1")),
        request: None,
    });
    cx.run_until_parked();
    A11yTree::read(cx).text("SpaceTerm Can\u{2019}t Confirm the Restart on This Mac");
    answer("settings-update-explanation-proceed", cx);
    assert_eq!(adapter.executed().len(), 1, "checking runs no restart");
    assert_eq!(
        adapter.performed(),
        [(
            MACHINE,
            MachineAction::CheckStatus(
                crate::updates::machines::Checked::Restart,
                crate::updates::machines::ServiceOperation::new("restart-1"),
            )
        )],
        "Check Status reads the original restart's receipt"
    );
}

/// An approved restart the Core refuses without running it opens D5 at once, because the
/// person waits on that click (design 4.6).
#[gpui::test]
fn a_refused_approved_settings_restart_opens_d5(cx: &mut TestAppContext) {
    let (_, adapter, cx) = open(cx, Some("1.6.0"));
    click(UPDATE_SELECTOR, cx);
    answer(UPDATE_CONFIRM_SELECTOR, cx);
    assert_eq!(adapter.executed().len(), 1);
    adapter.emit(MachineUpdatesEvent::Finished {
        machine: MACHINE,
        action: MachineAction::Restart,
        outcome: Err(crate::updates::machines::ActionFailure::Busy),
        operation: None,
        request: None,
    });
    cx.run_until_parked();
    A11yTree::read(cx).text(
        "SpaceTerm Core on This Mac is busy with another operation. Try again when it finishes.",
    );
    assert_eq!(adapter.executed().len(), 1, "no restart runs again");
}

/// D3f from the Machine card: OK dismisses the title bar's failure step on this desktop, and
/// the row keeps the failure (design 4.6).
#[gpui::test]
fn ok_on_how_to_update_in_settings_dismisses_the_step(cx: &mut TestAppContext) {
    let (_, adapter, cx) = open(cx, None);
    let mut stone = machine(None, 3);
    stone.facts.as_mut().unwrap().check = UpdateCheck::Failing {
        since: crate::updates::now(),
        last_success: None,
        reason: spaceterm_core::update::facts::CheckFailure::SteppingStoneSkipped,
    };
    adapter.emit(MachineUpdatesEvent::Changed(Box::new(stone)));
    cx.run_until_parked();
    assert!(
        cx.update(|_, cx| crate::updates::state::current(cx).step)
            .is_some()
    );
    click(UPDATE_SELECTOR, cx);
    answer("settings-update-explanation-ok", cx);
    assert_eq!(
        cx.update(|_, cx| crate::updates::state::current(cx).step),
        None
    );
    A11yTree::read(cx).text("1.4.0 \u{b7} Required update failed");
}

/// I7 for the Machine card: its subtitle is the row's version and status, and its one button is
/// the row's action, which asks this Machine's Core for the restart it names.
#[gpui::test]
fn the_card_shows_its_row_and_its_button_asks_for_that_restart(cx: &mut TestAppContext) {
    let (_, adapter, cx) = open(cx, Some("1.6.0"));
    let tree = A11yTree::read(cx);
    assert!(
        tree.find_text("1.4.0 \u{2192} 1.6.0").is_some(),
        "the card reads as the shared row"
    );
    tree.node("Restart Core\u{2026}");
    click(UPDATE_SELECTOR, cx);
    assert_eq!(adapter.asked(), [(MACHINE, MachineAction::Restart)]);
    assert!(adapter.executed().is_empty(), "it asks before it restarts");
}

/// The card's ⋯ menu offers a same-version restart only while no Pending Version waits; while
/// one waits, the card's button is the only restart.
#[gpui::test]
fn the_card_menu_offers_a_same_version_restart_only_without_a_pending_version(
    cx: &mut TestAppContext,
) {
    let (_, _, cx) = open(cx, Some("1.6.0"));
    click(MENU_SELECTOR, cx);
    let tree = A11yTree::read(cx);
    assert!(tree.find("Stop SpaceTerm Core\u{2026}").is_some());
    assert!(
        tree.find("Restart SpaceTerm Core\u{2026}").is_none(),
        "no second restart while 1.6.0 waits"
    );
}

#[gpui::test]
fn the_card_menu_offers_a_same_version_restart_with_nothing_waiting(cx: &mut TestAppContext) {
    let (_, adapter, cx) = open(cx, None);
    click(MENU_SELECTOR, cx);
    let tree = A11yTree::read(cx);
    perform(
        cx,
        tree.node("Restart SpaceTerm Core\u{2026}"),
        Action::Click,
    );
    cx.run_until_parked();
    assert_eq!(adapter.asked(), [(MACHINE, MachineAction::Restart)]);
    assert!(adapter.executed().is_empty(), "it asks before it restarts");
}

/// The card's Check Now asks this Machine's SpaceTerm Core to check.
#[gpui::test]
fn the_cards_check_now_asks_its_core_to_check(cx: &mut TestAppContext) {
    let (_, adapter, cx) = open(cx, None);
    click(MENU_SELECTOR, cx);
    let tree = A11yTree::read(cx);
    perform(cx, tree.node("Check Now"), Action::Click);
    cx.run_until_parked();
    assert_eq!(adapter.performed(), [(MACHINE, MachineAction::CheckAgain)]);
}

/// SpaceTerm Core was started outside every SpaceTerm surface, as by the CLI, while Settings
/// stayed open on a stopped This Mac. Once this client's link to the Core comes back, the same
/// Settings window reads the service again and shows This Mac running.
#[gpui::test]
fn a_start_outside_spaceterm_reaches_open_settings_when_the_link_returns(cx: &mut TestAppContext) {
    let mut down = machine(None, 0);
    down.link = MachineLink::Stopped;
    let (settings, adapter, service, cx) = open_with(
        cx,
        down,
        ScriptedCore::new(Ok(connected(1))),
        ScriptedService::new(Ok(stopped())),
    );
    assert_eq!(local_state(&settings, cx), "Stopped");

    service.report(Ok(running()));
    adapter.emit(MachineUpdatesEvent::Machines(vec![machine(None, 2)]));
    cx.run_until_parked();

    assert_eq!(local_state(&settings, cx), "Running");
}

/// How This Mac's Server row reads now.
fn local_state(settings: &Entity<SettingsWindow>, cx: &mut VisualTestContext) -> String {
    settings.read_with(cx, |settings, _| {
        settings
            .core_state(&super::super::machine_list::MachineChoice::Local)
            .state
            .to_string()
    })
}

/// SpaceTerm Core was stopped outside every SpaceTerm surface, as by the CLI, while Settings
/// stayed open on a running This Mac. Once this client's link to the Core goes down, the same
/// Settings window reads the service and the connection again and shows This Mac stopped.
#[gpui::test]
fn a_stop_outside_spaceterm_reaches_open_settings_when_the_link_goes_down(cx: &mut TestAppContext) {
    let core = ScriptedCore::new(Ok(connected(1)));
    let (settings, adapter, service, cx) = open_with(
        cx,
        machine(None, 44),
        core.clone(),
        ScriptedService::new(Ok(running())),
    );
    assert_eq!(local_state(&settings, cx), "Running");
    let checks = core.refreshes();

    service.report(Ok(stopped()));
    core.answer_refresh(Err(crate::machine_connection::CoreError::Stopped));
    let mut down = machine(None, 44);
    down.link = MachineLink::Stopped;
    down.facts = None;
    adapter.emit(MachineUpdatesEvent::Machines(vec![down]));
    cx.run_until_parked();

    assert_eq!(local_state(&settings, cx), "Stopped");
    assert_eq!(
        core.refreshes(),
        checks + 1,
        "the connection is checked again"
    );
}

/// Settings showed This Mac stopped, and SpaceTerm Core was started outside every SpaceTerm
/// surface, as by the CLI. A connection check that began while the Core was still starting
/// answers that it is stopped only after the link returned, so Settings sets that answer aside
/// and checks again, and the same window shows This Mac running and live.
#[gpui::test]
fn a_connection_check_from_before_the_link_returned_is_checked_again(cx: &mut TestAppContext) {
    use crate::machine_connection::CoreError;
    let core = ScriptedCore::new(Err(CoreError::Stopped));
    let mut down = machine(None, 0);
    down.link = MachineLink::Stopped;
    down.facts = None;
    let (settings, adapter, service, cx) =
        open_with(cx, down, core.clone(), ScriptedService::new(Ok(stopped())));
    assert_eq!(local_state(&settings, cx), "Stopped");
    let checks = core.refreshes();

    // The CLI starts the Core. Its service reads running before its lane answers.
    let held = core.hold_refresh();
    service.report(Ok(running()));
    let mut starting = machine(None, 0);
    starting.link = MachineLink::Offline { since: 1 };
    starting.facts = None;
    adapter.emit(MachineUpdatesEvent::Machines(vec![starting]));
    cx.run_until_parked();
    assert_eq!(core.refreshes(), checks + 1);

    // The link returns while that check still waits, then the check answers from before.
    core.answer_refresh(Ok(connected(1)));
    adapter.emit(MachineUpdatesEvent::Machines(vec![machine(None, 1)]));
    cx.run_until_parked();
    held.release(Err(CoreError::Stopped));
    cx.run_until_parked();

    assert_eq!(
        core.refreshes(),
        checks + 2,
        "the connection is checked again"
    );
    assert_eq!(local_state(&settings, cx), "Running");
    assert!(
        settings.read_with(cx, |settings, _| settings
            .core_state(&super::super::machine_list::MachineChoice::Local)
            .live),
        "This Mac's rows are live again"
    );
}
