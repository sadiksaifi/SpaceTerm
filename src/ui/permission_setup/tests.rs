//! Permission Setup driven through a scripted capability and a scripted System Settings window.

use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    AnyWindowHandle, Bounds, DisplayId, Entity, ExternalDragPayload, FileDragIcon, Modifiers,
    MouseButton, Pixels, TestAppContext, VisualTestContext, WindowHandle, bounds, point, px, size,
};

use super::{
    AUTHORIZATION_INTERVALS, AppAccess, COVERED_TRACKING_INTERVAL, MESSAGE_ANSWER_TIMEOUT,
    MESSAGE_INTERVAL, MESSAGE_TIMEOUT, OPENING_SETTLE, OPENING_TIMEOUT, PermissionSetup,
    PermissionSetupFailure, PermissionSetupStatus, SetupGuide, SetupStep, SetupTask,
    TRACKING_INTERVAL,
};
use crate::appearance::Appearance;
use crate::platform::appearance::testing::RecordingAppearancePlatform;
use crate::platform::permission_access::testing::{ScriptedPermissionAccess, TEST_BUNDLE};
use crate::platform::permission_access::{
    AccessibilityNaming, AccessibilityScope, PermissionAccessError, PermissionAuthorization,
    PermissionHolder, SystemPermission,
};
use crate::platform::setup_guide_host::testing::ScriptedSetupGuideHost;
use crate::platform::setup_guide_host::{
    SetupGuideHost as _, SystemSettingsFrames, SystemSettingsWindow,
};
use crate::settings::SettingsDocument;
use crate::settings::storage::testing::MemoryStorage;
use crate::ui::appearance_runtime;

use PermissionAuthorization::{Granted, NotGranted};
use SystemPermission::{Accessibility, ScreenRecording};

struct Fixture {
    access: Rc<ScriptedPermissionAccess>,
    host: Arc<ScriptedSetupGuideHost>,
    setup: Entity<PermissionSetup>,
    display: DisplayId,
}

fn install(
    screen_recording: PermissionAuthorization,
    accessibility: PermissionAuthorization,
    cx: &mut TestAppContext,
) -> Fixture {
    let settings =
        crate::settings::Settings::load(MemoryStorage::with_document(&SettingsDocument::default()));
    let platform = RecordingAppearancePlatform::default();
    platform.set_system_appearance(Some(Appearance::Light));
    let access = ScriptedPermissionAccess::new(Ok(screen_recording), Ok(accessibility));
    let host = ScriptedSetupGuideHost::new();
    let (setup, display) = cx.update(|cx| {
        appearance_runtime::install(settings, Rc::new(platform), cx)
            .expect("appearance runtime should install");
        crate::ui::init(cx).expect("UI initialization should succeed");
        let setup = PermissionSetup::create(access.clone(), host.clone(), cx);
        let display = cx.primary_display().expect("a display").id();
        (setup, display)
    });
    Fixture {
        access,
        host,
        setup,
        display,
    }
}

impl Fixture {
    fn start(&self, permissions: &[SystemPermission], cx: &mut TestAppContext) {
        self.setup
            .update(cx, |setup, cx| setup.start(permissions, cx));
        cx.run_until_parked();
    }

    fn current(&self, cx: &mut TestAppContext) -> Option<(SystemPermission, SetupStep)> {
        self.setup.read_with(cx, |setup, _| setup.current())
    }

    fn status(
        &self,
        permission: SystemPermission,
        cx: &mut TestAppContext,
    ) -> PermissionSetupStatus {
        self.setup
            .read_with(cx, |setup, _| setup.status(permission))
    }

    /// Shows System Settings in front at `frame` and lets the setup follow it once.
    fn show_settings(&self, frame: Bounds<Pixels>, cx: &mut TestAppContext) {
        self.host.set_window(SystemSettingsWindow::Frontmost {
            display: self.display,
            content: frame,
        });
        tick(cx);
    }

    fn set_window(&self, window: SystemSettingsWindow, cx: &mut TestAppContext) {
        self.host.set_window(window);
        tick(cx);
    }
}

fn settings_frame() -> Bounds<Pixels> {
    bounds(point(px(400.0), px(100.0)), size(px(715.0), px(560.0)))
}

/// Lets the setup look at System Settings at least once, however it last found it, and lets a
/// newly opened list settle.
fn tick(cx: &mut TestAppContext) {
    cx.executor()
        .advance_clock(COVERED_TRACKING_INTERVAL.max(OPENING_SETTLE) + TRACKING_INTERVAL);
    cx.run_until_parked();
}

fn guide(cx: &mut TestAppContext) -> Option<WindowHandle<SetupGuide>> {
    cx.update(|cx| {
        cx.windows()
            .into_iter()
            .find_map(|window| window.downcast::<SetupGuide>())
    })
}

fn guide_context(cx: &mut TestAppContext) -> &mut VisualTestContext {
    let handle: AnyWindowHandle = guide(cx).expect("the guide is open").into();
    let cx = VisualTestContext::from_window(handle, cx).into_mut();
    cx.run_until_parked();
    cx
}

fn click(selector: &'static str, cx: &mut VisualTestContext) {
    let position = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} was not rendered"))
        .center();
    cx.simulate_mouse_move(position, None, Modifiers::none());
    cx.simulate_click(position, Modifiers::none());
    cx.run_until_parked();
}

#[gpui::test]
fn a_setup_opens_system_settings_and_docks_the_guide_inside_it(cx: &mut TestAppContext) {
    let fixture = install(NotGranted, NotGranted, cx);

    fixture.start(&[ScreenRecording], cx);

    assert_eq!(*fixture.access.prepared.borrow(), [ScreenRecording]);
    assert_eq!(*fixture.access.opened.borrow(), [ScreenRecording]);
    assert_eq!(
        fixture.current(cx),
        Some((ScreenRecording, SetupStep::Opening))
    );
    assert_eq!(
        fixture.status(ScreenRecording, cx),
        PermissionSetupStatus::Running
    );
    assert_eq!(
        fixture.status(Accessibility, cx),
        PermissionSetupStatus::Idle
    );
    // System Settings is still launching, so nothing is presented yet.
    tick(cx);
    assert!(guide(cx).is_none());

    fixture.show_settings(settings_frame(), cx);

    assert_eq!(
        fixture.current(cx),
        Some((ScreenRecording, SetupStep::Guiding))
    );
    let handle = guide(cx).expect("the guide opens on System Settings");
    let frame = cx
        .update(|cx| handle.update(cx, |_, window, _| window.bounds()))
        .expect("the guide is open");
    assert_eq!(frame.bottom(), settings_frame().bottom() - px(12.0));
    // The instruction, the bundle's row and its caption line.
    assert_eq!(frame.size.height, px(122.0));
    assert!(frame.left() > settings_frame().left() && frame.right() < settings_frame().right());
    assert_eq!(fixture.host.glass_requests(), 1);
}

#[gpui::test]
fn the_guide_follows_system_settings_and_hides_while_it_is_covered(cx: &mut TestAppContext) {
    let fixture = install(NotGranted, NotGranted, cx);
    fixture.start(&[Accessibility], cx);
    fixture.show_settings(settings_frame(), cx);
    let handle: AnyWindowHandle = guide(cx).expect("the guide is open").into();

    let moved = bounds(point(px(200.0), px(140.0)), settings_frame().size);
    fixture.show_settings(moved, cx);

    let (requested, display) = *cx
        .window_bounds_requests(handle)
        .last()
        .expect("the guide moved with System Settings");
    assert_eq!(requested.bottom(), moved.bottom() - px(12.0));
    assert_eq!(display, Some(fixture.display));
    // An unchanged frame asks for no move.
    let requests = cx.window_bounds_requests(handle).len();
    fixture.show_settings(moved, cx);
    assert_eq!(cx.window_bounds_requests(handle).len(), requests);

    fixture.set_window(SystemSettingsWindow::Covered, cx);
    assert!(guide(cx).is_none());
    assert_eq!(
        fixture.current(cx),
        Some((Accessibility, SetupStep::Guiding))
    );

    fixture.show_settings(moved, cx);
    assert!(guide(cx).is_some());

    // Closing System Settings ends the setup without a failure.
    fixture.set_window(SystemSettingsWindow::Closed, cx);
    assert!(guide(cx).is_none());
    assert_eq!(fixture.current(cx), None);
    assert_eq!(
        fixture.status(Accessibility, cx),
        PermissionSetupStatus::Idle
    );
}

#[gpui::test]
fn polling_reports_grant_and_final_guide_close_releases_setup(cx: &mut TestAppContext) {
    let fixture = install(NotGranted, NotGranted, cx);
    fixture.start(&[ScreenRecording], cx);
    fixture.show_settings(settings_frame(), cx);
    assert_eq!(fixture.access.observers(), 1);

    // Screen Recording reports no change, so the setup reads it on its own schedule.
    fixture.access.set(ScreenRecording, Ok(Granted));
    for _ in 0..AUTHORIZATION_INTERVALS {
        tick(cx);
    }

    assert_eq!(
        fixture.current(cx),
        Some((ScreenRecording, SetupStep::Granted))
    );
    // Nothing waits, so the guide offers no Continue and closing it finishes the setup.
    let guide = guide_context(cx);
    assert!(guide.debug_bounds("setup-guide-continue").is_none());

    click("setup-guide-close", guide);

    assert_eq!(fixture.current(cx), None);
    assert!(self::guide(cx).is_none());
    assert_eq!(fixture.access.observers(), 0);
}

#[gpui::test]
fn authorization_notification_reports_granted_step_without_waiting_for_poll(
    cx: &mut TestAppContext,
) {
    let fixture = install(NotGranted, NotGranted, cx);
    fixture.start(&[Accessibility], cx);
    fixture.show_settings(settings_frame(), cx);

    fixture.access.set(Accessibility, Ok(Granted));
    fixture.access.report_change();
    cx.run_until_parked();

    assert_eq!(
        fixture.current(cx),
        Some((Accessibility, SetupStep::Granted))
    );
}

#[gpui::test]
fn a_setup_skips_a_granted_permission_and_continues_to_the_next(cx: &mut TestAppContext) {
    let fixture = install(Granted, NotGranted, cx);

    fixture.start(&[ScreenRecording, Accessibility, ScreenRecording], cx);

    assert_eq!(
        *fixture.access.prepared.borrow(),
        [ScreenRecording, Accessibility]
    );
    assert_eq!(*fixture.access.opened.borrow(), [Accessibility]);
    assert_eq!(
        fixture.current(cx),
        Some((Accessibility, SetupStep::Opening))
    );
}

#[gpui::test]
fn a_granted_permission_continues_to_the_next_only_when_asked(cx: &mut TestAppContext) {
    let fixture = install(NotGranted, NotGranted, cx);
    fixture.start(&[Accessibility, ScreenRecording], cx);
    fixture.show_settings(settings_frame(), cx);
    {
        // While guiding, the drag and its alternative are the only actions besides closing.
        let guide = guide_context(cx);
        assert!(guide.debug_bounds("setup-guide-bundle").is_some());
        assert!(guide.debug_bounds("setup-guide-list").is_some());
        assert!(guide.debug_bounds("setup-guide-continue").is_none());
    }

    fixture.access.set(Accessibility, Ok(Granted));
    fixture.access.report_change();
    cx.run_until_parked();
    assert_eq!(*fixture.access.opened.borrow(), [Accessibility]);

    let guide = guide_context(cx);
    click("setup-guide-continue", guide);

    assert_eq!(
        *fixture.access.prepared.borrow(),
        [Accessibility, ScreenRecording]
    );
    assert_eq!(
        *fixture.access.opened.borrow(),
        [Accessibility, ScreenRecording]
    );
    assert_eq!(
        fixture.current(cx),
        Some((ScreenRecording, SetupStep::Opening))
    );
    // The guide returns once System Settings shows the next list.
    assert!(self::guide(cx).is_none());
    fixture.show_settings(settings_frame(), cx);
    assert!(self::guide(cx).is_some());
}

/// After a grant the person may return to SpaceTerm, which hides the guide. A request for another
/// permission then moves on at once instead of waiting for Continue in the hidden guide.
#[gpui::test]
fn a_request_after_a_grant_opens_the_next_list(cx: &mut TestAppContext) {
    let fixture = install(NotGranted, NotGranted, cx);
    fixture.start(&[ScreenRecording], cx);
    fixture.show_settings(settings_frame(), cx);
    fixture.access.set(ScreenRecording, Ok(Granted));
    fixture.access.report_change();
    cx.run_until_parked();
    fixture.set_window(SystemSettingsWindow::Covered, cx);
    assert!(guide(cx).is_none());

    fixture.start(&[Accessibility], cx);

    assert_eq!(
        *fixture.access.opened.borrow(),
        [ScreenRecording, Accessibility]
    );
    assert_eq!(
        fixture.current(cx),
        Some((Accessibility, SetupStep::Opening))
    );
}

/// A reset removes a grant the setup already reported, then asks for the same permission again.
/// The setup starts that permission over instead of keeping a guide that says it is allowed.
#[gpui::test]
fn a_permission_asked_for_again_after_its_grant_starts_over(cx: &mut TestAppContext) {
    let fixture = install(NotGranted, NotGranted, cx);
    fixture.start(&[Accessibility], cx);
    fixture.show_settings(settings_frame(), cx);
    fixture.access.set(Accessibility, Ok(Granted));
    fixture.access.report_change();
    cx.run_until_parked();
    assert_eq!(
        fixture.current(cx),
        Some((Accessibility, SetupStep::Granted))
    );

    fixture.access.set(Accessibility, Ok(NotGranted));
    fixture.start(&[Accessibility], cx);

    assert_eq!(
        *fixture.access.prepared.borrow(),
        [Accessibility, Accessibility]
    );
    assert_eq!(
        *fixture.access.opened.borrow(),
        [Accessibility, Accessibility]
    );
    assert_eq!(
        fixture.current(cx),
        Some((Accessibility, SetupStep::Opening))
    );
    // The guide that reported the grant is gone until System Settings shows the list again.
    assert!(guide(cx).is_none());
}

/// System Settings keeps showing the previous list for a moment after it is asked for another, so
/// the guide waits before pointing at "the list above".
#[gpui::test]
fn the_guide_waits_for_a_new_list_to_settle(cx: &mut TestAppContext) {
    let fixture = install(NotGranted, NotGranted, cx);
    fixture.start(&[ScreenRecording], cx);
    fixture.host.set_window(SystemSettingsWindow::Frontmost {
        display: fixture.display,
        content: settings_frame(),
    });

    cx.executor().advance_clock(TRACKING_INTERVAL);
    cx.run_until_parked();
    assert!(guide(cx).is_none());

    cx.executor().advance_clock(OPENING_SETTLE);
    cx.run_until_parked();
    assert!(guide(cx).is_some());
}

/// While System Settings is covered the person cannot change a grant, so the setup reads none and
/// starts no verification.
#[gpui::test]
fn a_covered_setup_reads_no_authorization(cx: &mut TestAppContext) {
    let fixture = install(NotGranted, NotGranted, cx);
    fixture.start(&[ScreenRecording], cx);
    fixture.show_settings(settings_frame(), cx);
    // Leaving System Settings reads once, so a grant made just before is found.
    let reads = fixture.access.reads();
    fixture.set_window(SystemSettingsWindow::Covered, cx);
    assert_eq!(fixture.access.reads(), reads + 1);

    for _ in 0..AUTHORIZATION_INTERVALS * 2 {
        tick(cx);
    }

    assert_eq!(fixture.access.reads(), reads + 1);
    assert_eq!(
        fixture.current(cx),
        Some((ScreenRecording, SetupStep::Guiding))
    );
}

#[gpui::test]
fn a_second_request_joins_the_running_setup(cx: &mut TestAppContext) {
    let fixture = install(NotGranted, NotGranted, cx);
    fixture.start(&[Accessibility], cx);
    fixture.show_settings(settings_frame(), cx);

    fixture.start(&[Accessibility, ScreenRecording], cx);

    // System Settings comes forward again at the current list, and the new permission waits.
    assert_eq!(
        *fixture.access.opened.borrow(),
        [Accessibility, Accessibility]
    );
    assert_eq!(
        fixture.current(cx),
        Some((Accessibility, SetupStep::Guiding))
    );
    assert_eq!(
        fixture.status(ScreenRecording, cx),
        PermissionSetupStatus::Running
    );
}

#[gpui::test]
fn closing_the_guide_cancels_and_leaves_system_settings_alone(cx: &mut TestAppContext) {
    let fixture = install(NotGranted, NotGranted, cx);
    fixture.start(&[ScreenRecording], cx);
    fixture.show_settings(settings_frame(), cx);

    let guide = guide_context(cx);
    click("setup-guide-close", guide);

    assert_eq!(fixture.current(cx), None);
    assert!(self::guide(cx).is_none());
    assert_eq!(
        fixture.status(ScreenRecording, cx),
        PermissionSetupStatus::Idle
    );
    assert_eq!(fixture.access.opened.borrow().len(), 1);
}

/// Cancel Setup stops a reset the preparation has not begun, so a person who changes their mind
/// while SpaceTerm reads the authorization leaves the entry as it was.
#[gpui::test]
fn cancelling_a_setup_cancels_its_preparation(cx: &mut TestAppContext) {
    let fixture = install(NotGranted, NotGranted, cx);
    fixture.start(&[ScreenRecording], cx);
    let cancelled = |fixture: &Fixture| {
        fixture
            .access
            .preparations
            .borrow()
            .iter()
            .map(|preparation| preparation.is_cancelled())
            .collect::<Vec<_>>()
    };
    assert_eq!(cancelled(&fixture), [false]);

    fixture.setup.update(cx, |setup, cx| setup.cancel(cx));

    assert_eq!(cancelled(&fixture), [true]);

    let pending = install(NotGranted, NotGranted, cx);
    pending.access.defer_preparation.set(true);
    pending.start(&[ScreenRecording], cx);
    assert_eq!(
        pending.current(cx),
        Some((ScreenRecording, SetupStep::Preparing))
    );
    assert_eq!(cancelled(&pending), [false]);
    assert!(pending.access.opened.borrow().is_empty());
    pending.setup.update(cx, |setup, cx| setup.cancel(cx));
    assert_eq!(cancelled(&pending), [true]);
    pending.access.take_preparation()(Ok(
        crate::platform::permission_access::PermissionSetupReadiness::Ready { cleared: true },
    ));
    cx.run_until_parked();
    assert!(pending.access.opened.borrow().is_empty());
    assert_eq!(pending.current(cx), None);
    assert!(pending.setup.read_with(cx, |setup, _| setup.run.is_none()));
    assert!(guide(cx).is_none());
}

#[gpui::test]
fn a_guide_busy_with_an_event_closes_after_it(cx: &mut TestAppContext) {
    let fixture = install(NotGranted, NotGranted, cx);
    fixture.start(&[ScreenRecording], cx);
    fixture.show_settings(settings_frame(), cx);
    let handle = guide(cx).expect("the guide is open");

    let setup = fixture.setup.clone();
    handle
        .update(cx, |_, _, cx| {
            setup.update(cx, |setup, cx| setup.cancel(cx))
        })
        .expect("the guide handles the event");
    cx.run_until_parked();

    assert!(guide(cx).is_none());
    assert_eq!(fixture.current(cx), None);
}

/// A guide busy with an event stays the one guide; tracking never opens a second.
#[gpui::test]
fn a_guide_busy_with_an_event_is_not_replaced(cx: &mut TestAppContext) {
    let fixture = install(NotGranted, NotGranted, cx);
    fixture.start(&[ScreenRecording], cx);
    fixture.show_settings(settings_frame(), cx);
    let handle = guide(cx).expect("the guide is open");

    let setup = fixture.setup.clone();
    let located = fixture.host.locate_system_settings();
    handle
        .update(cx, |_, _, cx| {
            setup.update(cx, |setup, cx| setup.follow(located, cx));
        })
        .expect("the guide handles the event");
    cx.run_until_parked();

    let guides = cx.update(|cx| {
        cx.windows()
            .into_iter()
            .filter(|window| window.downcast::<SetupGuide>().is_some())
            .count()
    });
    assert_eq!(guides, 1);
}

/// The guide says when the setup removed an earlier entry, and otherwise says to turn on an entry
/// the list may still hold.
#[gpui::test]
fn preparation_cleared_fact_reaches_guide_presentation(cx: &mut TestAppContext) {
    for resettable in [true, false] {
        let fixture = install(NotGranted, NotGranted, cx);
        fixture.access.resettable.set(resettable);
        fixture.start(&[ScreenRecording], cx);
        fixture.show_settings(settings_frame(), cx);

        let cleared = fixture.setup.read_with(cx, |setup, _| {
            setup.presentation().map(|shown| shown.cleared)
        });
        assert_eq!(cleared, Some(resettable));
        fixture.setup.update(cx, |setup, cx| setup.cancel(cx));
        cx.run_until_parked();
    }
}

#[gpui::test]
fn a_failed_open_ends_the_setup_with_a_failure(cx: &mut TestAppContext) {
    let fixture = install(NotGranted, NotGranted, cx);
    fixture
        .access
        .open_failure
        .set(Some(PermissionAccessError::PlatformRejected));

    fixture.start(&[ScreenRecording], cx);

    assert_eq!(fixture.current(cx), None);
    assert_eq!(
        fixture.status(ScreenRecording, cx),
        PermissionSetupStatus::Failed(PermissionSetupFailure::SettingsUnavailable)
    );
    assert_eq!(fixture.access.observers(), 0);

    // The next setup of the permission clears the failure.
    fixture.access.open_failure.set(None);
    fixture.start(&[ScreenRecording], cx);
    assert_eq!(
        fixture.status(ScreenRecording, cx),
        PermissionSetupStatus::Running
    );
}

#[gpui::test]
fn system_settings_that_never_comes_forward_ends_the_setup(cx: &mut TestAppContext) {
    let fixture = install(NotGranted, NotGranted, cx);
    fixture.start(&[Accessibility], cx);

    cx.executor().advance_clock(OPENING_TIMEOUT);
    cx.run_until_parked();

    assert_eq!(fixture.current(cx), None);
    assert_eq!(
        fixture.status(Accessibility, cx),
        PermissionSetupStatus::Failed(PermissionSetupFailure::SettingsNotShown)
    );
}

/// A preparation that cannot verify the permission still opens System Settings, where the guide
/// explains how to turn on an existing entry.
#[gpui::test]
fn a_failed_preparation_still_guides(cx: &mut TestAppContext) {
    let fixture = install(NotGranted, NotGranted, cx);
    fixture
        .access
        .setup_failure
        .set(Some(PermissionAccessError::PlatformUnavailable));

    fixture.start(&[ScreenRecording], cx);

    assert_eq!(*fixture.access.opened.borrow(), [ScreenRecording]);
    assert_eq!(
        fixture.current(cx),
        Some((ScreenRecording, SetupStep::Opening))
    );
    fixture.show_settings(settings_frame(), cx);
    assert_eq!(
        fixture.current(cx),
        Some((ScreenRecording, SetupStep::Guiding))
    );
    assert!(guide(cx).is_some());
}

/// The setup names the Accessibility permission as System Settings does on the running system,
/// so the guide and every Pane send the person to a list they can find.
#[gpui::test]
fn the_setup_names_accessibility_as_the_system_does(cx: &mut TestAppContext) {
    for (naming, name, pane) in [
        (
            AccessibilityNaming::Accessibility,
            "Accessibility",
            "Accessibility",
        ),
        (
            AccessibilityNaming::DeviceControl,
            "Device Control",
            "Device Control and Data Access",
        ),
    ] {
        let access = ScriptedPermissionAccess::new(Ok(NotGranted), Ok(NotGranted));
        access.naming.set(naming);
        let setup = cx.update(|cx| {
            PermissionSetup::create(access.clone(), ScriptedSetupGuideHost::new(), cx)
        });
        setup.read_with(cx, |setup, _| {
            assert_eq!(setup.copy(Accessibility).name, name);
            assert_eq!(setup.copy(Accessibility).pane, pane);
            assert_eq!(setup.copy(ScreenRecording).name, "Screen Recording");
        });
    }
}

/// The guide never takes focus, so assistive technology reads its instruction, the server's
/// bundle to drag, and its caption as published text, and closes it through the same button.
#[gpui::test]
fn the_guide_publishes_its_instruction_and_the_bundle_to_drag(cx: &mut TestAppContext) {
    use gpui::accesskit::Action;
    use spaceterm_ui::a11y_testing::{A11yTree, perform};

    let fixture = install(NotGranted, NotGranted, cx);
    fixture.start(&[ScreenRecording], cx);
    fixture.show_settings(settings_frame(), cx);

    let guide = guide_context(cx);
    let tree = A11yTree::read(guide);
    tree.text("Drag SpaceTerm Development to the list above to allow Screen Recording.");
    let row = tree.node("SpaceTerm Development");
    assert_eq!(row["aria"]["role"], "Group");
    assert_eq!(row["aria"]["description"], "Drag to the list above");
    tree.text("SpaceTerm removed an earlier entry for SpaceTerm Development.");

    perform(guide, tree.node("Close"), Action::Click);
    guide.run_until_parked();
    assert_eq!(fixture.current(cx), None);
    assert!(self::guide(cx).is_none());
}

/// An application that holds the grants for its server has no bundle to offer, so the guide names
/// the entry to turn on instead.
#[gpui::test]
fn a_holder_without_a_bundle_is_named_to_turn_on(cx: &mut TestAppContext) {
    use spaceterm_ui::a11y_testing::A11yTree;

    let fixture = install(NotGranted, NotGranted, cx);
    *fixture.access.holder.borrow_mut() = PermissionHolder::Launcher;
    fixture.access.resettable.set(false);
    fixture.start(&[ScreenRecording], cx);
    fixture.show_settings(settings_frame(), cx);

    let guide = guide_context(cx);
    assert!(guide.debug_bounds("setup-guide-bundle").is_none());
    let tree = A11yTree::read(guide);
    tree.text("Turn on the app that started SpaceTerm Development to allow Screen Recording.");
}

/// A person who cannot drag asks the server to list its entry instead, and the guide then names
/// that entry to turn on. Assistive technology reaches the alternative as a button.
#[gpui::test]
fn listing_the_entry_instead_of_dragging_names_it_to_turn_on(cx: &mut TestAppContext) {
    use gpui::accesskit::Action;
    use spaceterm_ui::a11y_testing::{A11yTree, perform};

    let fixture = install(NotGranted, NotGranted, cx);
    fixture.start(&[ScreenRecording], cx);
    fixture.show_settings(settings_frame(), cx);

    let guide = guide_context(cx);
    let tree = A11yTree::read(guide);
    assert_eq!(tree.node("List Instead")["aria"]["role"], "Button");
    perform(guide, tree.node("List Instead"), Action::Click);
    guide.run_until_parked();
    cx.run_until_parked();

    assert_eq!(*fixture.access.listings.borrow(), [ScreenRecording]);
    let guide = guide_context(cx);
    assert!(guide.debug_bounds("setup-guide-list").is_none());
    let tree = A11yTree::read(guide);
    tree.text("Turn on SpaceTerm Development to allow Screen Recording.");
    tree.text("SpaceTerm listed SpaceTerm Development above, turned off.");
}

/// Dragging the bundle out of the guide hands it to the system, which is what a System Settings
/// list accepts, drawn as a copy of the row held where the pointer took it.
#[gpui::test]
fn dragging_the_bundle_out_of_the_guide_offers_it_to_the_list(cx: &mut TestAppContext) {
    let fixture = install(NotGranted, NotGranted, cx);
    fixture.start(&[ScreenRecording], cx);
    fixture.show_settings(settings_frame(), cx);
    let handle: AnyWindowHandle = guide(cx).expect("the guide is open").into();
    let row = {
        let guide = guide_context(cx);
        let row = guide
            .debug_bounds("setup-guide-bundle")
            .expect("the bundle is offered");
        let start = row.center();
        guide.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
        guide.simulate_mouse_move(
            start + point(px(10.0), px(0.0)),
            MouseButton::Left,
            Modifiers::none(),
        );
        guide.simulate_mouse_move(
            point(px(-1.0), start.y),
            MouseButton::Left,
            Modifiers::none(),
        );
        row
    };

    let drawn = fixture.host.drawn_rows();
    assert_eq!(drawn.len(), 1);
    assert_eq!(drawn[0].0, std::path::Path::new(TEST_BUNDLE));
    assert_eq!(drawn[0].1.size, row.size);
    assert_eq!(drawn[0].1.name, "SpaceTerm Development");
    let payloads = cx.external_drag_payloads(handle);
    let [ExternalDragPayload::Files(files)] = payloads.as_slice() else {
        panic!("one file drag");
    };
    assert_eq!(files.entries(), [(TEST_BUNDLE.into(), true)]);
    let FileDragIcon::Image {
        size,
        cursor_offset,
        ..
    } = files.icon()
    else {
        panic!("the drag shows the row");
    };
    assert_eq!(*size, row.size);
    assert!(
        Bounds::new(point(px(0.0), px(0.0)), row.size).contains(cursor_offset),
        "the pointer holds the row"
    );
}

#[gpui::test]
fn a_granted_guide_publishes_its_result_and_advice(cx: &mut TestAppContext) {
    let fixture = install(NotGranted, NotGranted, cx);
    fixture.start(&[Accessibility, ScreenRecording], cx);
    fixture.show_settings(settings_frame(), cx);
    fixture.access.set(Accessibility, Ok(Granted));
    fixture.access.report_change();
    cx.run_until_parked();

    let name = fixture
        .setup
        .read_with(cx, |setup, _| setup.copy(Accessibility).name);
    let tree = spaceterm_ui::a11y_testing::A11yTree::read(guide_context(cx));
    tree.text(&format!("{name} is allowed."));
    tree.text("Restart any tool already running.");
    assert_eq!(
        tree.node("Allow Screen Recording")["aria"]["role"],
        "Button"
    );
}

/// A setup on macOS 27.3, where the guide shows steps beside System Settings.
fn install_stepped(cx: &mut TestAppContext) -> Fixture {
    let fixture = install(NotGranted, NotGranted, cx);
    fixture.access.protect(None);
    fixture
}

impl Fixture {
    fn show_beside(&self, cx: &mut TestAppContext) {
        let window = bounds(point(px(20.0), px(100.0)), size(px(740.0), px(560.0)));
        let content = bounds(point(px(252.0), px(100.0)), size(px(508.0), px(560.0)));
        self.set_window(
            SystemSettingsWindow::FrontmostBeside {
                display: self.display,
                frames: SystemSettingsFrames {
                    window,
                    content,
                    panel: None,
                },
            },
            cx,
        );
    }

    fn grant(&self, scope: AccessibilityScope, cx: &mut TestAppContext) {
        self.access.protect(Some(scope));
        self.access.report_change();
        cx.run_until_parked();
    }
}

fn chosen() -> AccessibilityScope {
    AccessibilityScope::ChosenApps { always: None }
}

/// Reads what the guide publishes to assistive technology.
fn published(cx: &mut TestAppContext) -> spaceterm_ui::a11y_testing::A11yTree {
    spaceterm_ui::a11y_testing::A11yTree::read(guide_context(cx))
}

#[gpui::test]
fn the_stepped_guide_stands_beside_system_settings_at_its_own_height(cx: &mut TestAppContext) {
    let fixture = install_stepped(cx);
    fixture.start(&[Accessibility], cx);
    fixture.show_beside(cx);
    let handle: AnyWindowHandle = guide(cx).expect("the guide is open").into();
    guide_context(cx);

    fixture.show_beside(cx);

    let (placed, _) = *cx
        .window_bounds_requests(handle)
        .last()
        .expect("the guide took its measured height");
    assert_eq!(placed.left(), px(772.0));
    assert_eq!(placed.top(), px(100.0));
    assert_eq!(placed.size.width, px(300.0));
    let selected_apps = placed.size.height;

    // The other level has other steps, and the choice survives a covered System Settings.
    click("setup-guide-all-apps", guide_context(cx));
    fixture.set_window(SystemSettingsWindow::Covered, cx);
    fixture.show_beside(cx);
    let access = fixture
        .setup
        .read_with(cx, |setup, _| setup.run.as_ref().expect("a run").app_access);
    assert_eq!(access, AppAccess::All);
    guide_context(cx);
    fixture.show_beside(cx);
    let handle: AnyWindowHandle = guide(cx).expect("the guide is open").into();
    let height = cx
        .window_bounds_requests(handle)
        .last()
        .map(|(bounds, _)| bounds.size.height);
    assert_ne!(height, Some(selected_apps));
}

#[gpui::test]
fn the_guide_claims_only_the_scope_macos_reports(cx: &mut TestAppContext) {
    for (scope, expected) in [
        (chosen(), "App control is on for the apps you chose"),
        (
            AccessibilityScope::AllApps,
            "App control is on for all apps",
        ),
    ] {
        let fixture = install_stepped(cx);
        fixture.start(&[Accessibility], cx);
        fixture.show_beside(cx);
        // The steps led to chosen apps, and either answer in System Settings is accepted.
        fixture.grant(scope, cx);

        published(cx).text(expected);
        click("setup-guide-done", guide_context(cx));
        assert_eq!(fixture.current(cx), None);
        assert_eq!(
            fixture.status(Accessibility, cx),
            PermissionSetupStatus::Idle
        );
    }
}

#[gpui::test]
fn a_stepped_setup_left_early_stays_unfinished_until_it_starts_again(cx: &mut TestAppContext) {
    let fixture = install_stepped(cx);
    fixture.start(&[Accessibility, ScreenRecording], cx);
    fixture.show_beside(cx);
    published(cx).text("1 of 2");

    fixture.set_window(SystemSettingsWindow::Closed, cx);

    for permission in [Accessibility, ScreenRecording] {
        assert_eq!(
            fixture.status(permission, cx),
            PermissionSetupStatus::Unfinished
        );
    }
    fixture.start(&[Accessibility], cx);
    assert_eq!(
        fixture.status(Accessibility, cx),
        PermissionSetupStatus::Running
    );

    // Someone else granted it meanwhile, so nothing is left to finish.
    fixture.setup.update(cx, |setup, cx| setup.cancel(cx));
    fixture.access.set(Accessibility, Ok(Granted));
    fixture.start(&[Accessibility], cx);
    assert_eq!(
        fixture.status(Accessibility, cx),
        PermissionSetupStatus::Idle
    );
}

#[gpui::test]
fn a_holder_missing_from_the_menu_is_asked_for_again_then_added_by_path(cx: &mut TestAppContext) {
    let fixture = install_stepped(cx);
    fixture.start(&[Accessibility], cx);
    fixture.show_beside(cx);

    // The guide grows to its new steps the next time it follows System Settings.
    let press = |selector, cx: &mut TestAppContext| {
        guide_context(cx);
        fixture.show_beside(cx);
        let handle: AnyWindowHandle = guide(cx).expect("the guide is open").into();
        let requested = cx.window_bounds_requests(handle);
        let (bounds, _) = requested.last().expect("the guide took its height");
        guide_context(cx).simulate_resize(bounds.size);
        click(selector, guide_context(cx));
    };
    press("setup-guide-missing", cx);
    press("setup-guide-ask-again", cx);

    tick(cx);
    assert_eq!(*fixture.access.listings.borrow(), [Accessibility]);
    assert_eq!(
        *fixture.access.opened.borrow(),
        [Accessibility, ScreenRecording, Accessibility],
        "the list opens again, because an open page keeps its menu"
    );
    press("setup-guide-still-missing", cx);
    press("setup-guide-copy-path", cx);
    let copied = cx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(copied.as_deref(), Some(TEST_BUNDLE));

    // The file panel leaves metadata beside the bundle, which an earlier Core refuses.
    fixture.access.accepts_added_path.set(false);
    fixture.show_beside(cx);
    guide_context(cx);
    fixture.show_beside(cx);
    published(cx).text("Update SpaceTerm Core, then set this up again.");
    let cx = guide_context(cx);
    assert!(cx.debug_bounds("setup-guide-copy-path").is_none());
    assert!(cx.debug_bounds("setup-guide-update-settings").is_some());
}

/// The result shows beside System Settings, where the person can take the access back.
#[gpui::test]
fn a_grant_taken_back_returns_the_guide_to_its_steps(cx: &mut TestAppContext) {
    let fixture = install_stepped(cx);
    fixture.start(&[Accessibility], cx);
    fixture.show_beside(cx);
    fixture.grant(chosen(), cx);
    assert_eq!(
        fixture.current(cx),
        Some((Accessibility, SetupStep::Granted))
    );

    fixture.access.protect(None);
    cx.executor()
        .advance_clock(TRACKING_INTERVAL * (AUTHORIZATION_INTERVALS + 1));
    cx.run_until_parked();

    assert_eq!(
        fixture.current(cx),
        Some((Accessibility, SetupStep::Guiding))
    );
    assert!(guide(cx).is_some());
}

/// The person finished in System Settings what they left in the guide, so a later removal starts
/// from nothing.
#[gpui::test]
fn a_grant_made_elsewhere_ends_an_unfinished_setup(cx: &mut TestAppContext) {
    let fixture = install_stepped(cx);
    fixture.start(&[Accessibility], cx);
    fixture
        .setup
        .update(cx, |setup, cx| setup.choose_access(AppAccess::All, cx));
    fixture.setup.update(cx, |setup, cx| setup.cancel(cx));
    assert_eq!(
        fixture.status(Accessibility, cx),
        PermissionSetupStatus::Unfinished
    );

    fixture.grant(chosen(), cx);
    fixture.access.protect(None);

    assert_eq!(
        fixture.status(Accessibility, cx),
        PermissionSetupStatus::Idle
    );
}

/// System Settings cannot switch a grant between levels, so the setup removes it first, and leaves
/// it alone when the removal fails.
#[gpui::test]
fn switching_access_removes_the_grant_before_it_guides(cx: &mut TestAppContext) {
    let fixture = install_stepped(cx);
    fixture.access.protect(Some(chosen()));
    let switch = |cx: &mut TestAppContext| {
        fixture.setup.update(cx, |setup, cx| {
            setup.switch_access(AppAccess::All, None, cx)
        });
        cx.run_until_parked();
        assert!(fixture.access.prepared.borrow().is_empty());
    };

    switch(cx);
    fixture.access.take_reset()(Err(PermissionAccessError::PlatformRejected));
    cx.run_until_parked();
    assert_eq!(
        fixture.status(Accessibility, cx),
        PermissionSetupStatus::Failed(PermissionSetupFailure::AccessNotRemoved)
    );
    assert!(fixture.access.opened.borrow().is_empty());

    switch(cx);
    fixture.access.protect(None);
    fixture.access.take_reset()(Ok(()));
    cx.run_until_parked();
    assert_eq!(*fixture.access.prepared.borrow(), [Accessibility]);
    fixture.show_beside(cx);
    let access = fixture
        .setup
        .read_with(cx, |setup, _| setup.run.as_ref().expect("a run").app_access);
    assert_eq!(access, AppAccess::All);
}

/// The system's own message opens System Settings, so opening it as well would cover the message.
#[gpui::test]
fn the_screen_recording_message_is_answered_before_system_settings_opens(cx: &mut TestAppContext) {
    let shows_message = |fixture: &Fixture, shows| {
        fixture
            .host
            .message
            .store(shows, std::sync::atomic::Ordering::Relaxed);
    };
    let wait = |duration, cx: &mut TestAppContext| {
        cx.executor().advance_clock(duration);
        cx.run_until_parked();
    };
    let ask = |cx: &mut TestAppContext| {
        let fixture = install_stepped(cx);
        shows_message(&fixture, true);
        fixture.start(&[ScreenRecording], cx);
        // The person may read the message for as long as they like.
        wait(OPENING_TIMEOUT * 3, cx);
        assert_eq!(
            fixture.current(cx),
            Some((ScreenRecording, SetupStep::Asking))
        );
        shows_message(&fixture, false);
        wait(MESSAGE_INTERVAL, cx);
        fixture
    };

    let opened = ask(cx);
    opened.show_beside(cx);
    assert!(guide(cx).is_some());
    wait(MESSAGE_ANSWER_TIMEOUT, cx);
    assert_eq!(
        opened.current(cx),
        Some((ScreenRecording, SetupStep::Guiding))
    );
    assert!(opened.access.opened.borrow().is_empty());

    let denied = ask(cx);
    wait(MESSAGE_ANSWER_TIMEOUT, cx);
    assert_eq!(
        denied.status(ScreenRecording, cx),
        PermissionSetupStatus::Unfinished
    );
    assert!(denied.access.opened.borrow().is_empty());

    // System Settings can already show another list, so SpaceTerm opens the right one.
    let elsewhere = install_stepped(cx);
    shows_message(&elsewhere, true);
    elsewhere.show_beside(cx);
    elsewhere.start(&[ScreenRecording], cx);
    wait(MESSAGE_TIMEOUT, cx);
    assert!(elsewhere.access.opened.borrow().is_empty());
    shows_message(&elsewhere, false);
    wait(MESSAGE_INTERVAL + TRACKING_INTERVAL, cx);
    assert_eq!(*elsewhere.access.opened.borrow(), [ScreenRecording]);

    let behind = install_stepped(cx);
    shows_message(&behind, true);
    behind.set_window(SystemSettingsWindow::Covered, cx);
    behind.start(&[ScreenRecording], cx);
    wait(MESSAGE_TIMEOUT, cx);
    shows_message(&behind, false);
    wait(MESSAGE_INTERVAL + MESSAGE_ANSWER_TIMEOUT, cx);
    assert_eq!(
        behind.status(ScreenRecording, cx),
        PermissionSetupStatus::Unfinished
    );
    assert!(behind.access.opened.borrow().is_empty());

    let silent = install_stepped(cx);
    silent.start(&[ScreenRecording], cx);
    assert!(silent.access.opened.borrow().is_empty());
    wait(MESSAGE_TIMEOUT + MESSAGE_INTERVAL, cx);
    assert_eq!(*silent.access.opened.borrow(), [ScreenRecording]);
}

/// The chosen level outlives a setup the person leaves, even one left before macOS removed the old
/// access, and nothing else changes that access meanwhile.
#[gpui::test]
fn a_switch_left_early_resumes_the_chosen_level(cx: &mut TestAppContext) {
    let fixture = install_stepped(cx);
    fixture.access.protect(Some(chosen()));
    let level = |cx: &mut TestAppContext| {
        fixture
            .setup
            .read_with(cx, |setup, _| setup.run.as_ref().map(|run| run.app_access))
    };
    fixture.setup.update(cx, |setup, cx| {
        setup.switch_access(AppAccess::All, None, cx);
        setup.cancel(cx);
        setup.change(SetupTask::AddApp, None, cx);
        setup.remove_access(cx);
        setup.start(&[Accessibility], cx);
    });
    cx.run_until_parked();
    assert_eq!(*fixture.access.resets.borrow(), [Accessibility]);
    assert_eq!(level(cx), None);
    assert_eq!(
        fixture.status(Accessibility, cx),
        PermissionSetupStatus::Removing
    );

    fixture.access.protect(None);
    fixture.access.take_reset()(Ok(()));
    cx.run_until_parked();
    for _ in 0..2 {
        assert_eq!(
            fixture.status(Accessibility, cx),
            PermissionSetupStatus::Unfinished
        );
        fixture.start(&[Accessibility], cx);
        assert_eq!(level(cx), Some(AppAccess::All));
        fixture.setup.update(cx, |setup, cx| setup.cancel(cx));
    }
}

/// One of the two resets can fail after the other turned App control off.
#[gpui::test]
fn a_removal_that_failed_in_part_keeps_the_chosen_level(cx: &mut TestAppContext) {
    let fixture = install_stepped(cx);
    fixture.access.protect(Some(chosen()));
    fixture.setup.update(cx, |setup, cx| {
        setup.switch_access(AppAccess::All, None, cx);
        setup.cancel(cx);
    });
    fixture.access.protect(None);
    fixture.access.take_reset()(Err(PermissionAccessError::PlatformRejected));
    cx.run_until_parked();

    assert_eq!(
        fixture.status(Accessibility, cx),
        PermissionSetupStatus::Unfinished
    );
    fixture.start(&[Accessibility], cx);
    let access = fixture
        .setup
        .read_with(cx, |setup, _| setup.run.as_ref().map(|run| run.app_access));
    assert_eq!(access, Some(AppAccess::All));
}

/// The permission is granted already, so a change to its apps waits for no grant.
#[gpui::test]
fn changing_apps_guides_a_granted_permission(cx: &mut TestAppContext) {
    let fixture = install_stepped(cx);
    fixture.access.protect(Some(chosen()));

    fixture
        .setup
        .update(cx, |setup, cx| setup.change(SetupTask::AddApp, None, cx));
    cx.run_until_parked();
    fixture.show_beside(cx);

    assert!(fixture.access.prepared.borrow().is_empty());
    assert_eq!(
        fixture.current(cx),
        Some((Accessibility, SetupStep::Guiding))
    );
    click("setup-guide-done", guide_context(cx));
    assert_eq!(
        fixture.status(Accessibility, cx),
        PermissionSetupStatus::Idle
    );
}
