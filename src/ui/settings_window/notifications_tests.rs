//! The Notifications rows in the Privacy section, driven through a scripted capability.

use std::rc::Rc;

use gpui::{Entity, Modifiers, TestAppContext, VisualTestContext};

use crate::appearance::Appearance;
use crate::platform::appearance::testing::RecordingAppearancePlatform;
use crate::platform::notification_access::testing::ScriptedNotificationAccess;
use crate::platform::notification_access::{NotificationAccessError, NotificationAccessState};
use crate::platform::window_movement::RecordingOperatingSystemWindowDragPlatform;
use crate::settings::SettingsDocument;
use crate::settings::storage::testing::MemoryStorage;
use crate::ui::appearance_runtime;

use super::super::access_row::{AccessAction, AccessControl, CaptionKind};
use super::super::{PermissionCapabilities, SettingsSectionId, SettingsWindow};
use super::{NotificationAccessStatus, SELECTORS};

const CONTROL: &str = SELECTORS.control;
const ALLOW: &str = SELECTORS.allow;
const OPEN_SETTINGS: &str = SELECTORS.open_settings;
const CHECK_AGAIN: &str = SELECTORS.check_again;

fn open_privacy(
    access: Rc<ScriptedNotificationAccess>,
    cx: &mut TestAppContext,
) -> (Entity<SettingsWindow>, &mut VisualTestContext) {
    let settings =
        crate::settings::Settings::load(MemoryStorage::with_document(&SettingsDocument::default()));
    let platform = RecordingAppearancePlatform::default();
    platform.set_system_appearance(Some(Appearance::Dark));
    cx.update(|cx| {
        appearance_runtime::install(settings, Rc::new(platform), cx)
            .expect("appearance runtime should install");
        crate::ui::init(cx).expect("UI initialization should succeed");
    });
    let (window, cx) = cx.add_window_view(|window, cx| {
        SettingsWindow::new_with_capabilities(
            Rc::new(RecordingOperatingSystemWindowDragPlatform::default()),
            PermissionCapabilities {
                notifications: access,
                ..PermissionCapabilities::granted(cx)
            },
            crate::theme_registry::testing::offline(),
            None,
            window,
            cx,
        )
    });
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    click("settings-navigation-settings-section-privacy", cx);
    (window, cx)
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

fn status(window: &Entity<SettingsWindow>, cx: &mut VisualTestContext) -> NotificationAccessStatus {
    window.read_with(cx, |window, _| window.notification_access.status)
}

fn action(window: &Entity<SettingsWindow>, cx: &mut VisualTestContext) -> Option<AccessAction> {
    window.read_with(cx, |window, _| {
        match window.notification_access.presentation().control {
            AccessControl::Action(action) => Some(action),
            AccessControl::Status { .. } => None,
        }
    })
}

/// The state the row shows in place of a button, when it has no next step.
fn shown_state(
    window: &Entity<SettingsWindow>,
    cx: &mut VisualTestContext,
) -> Option<&'static str> {
    window.read_with(cx, |window, _| {
        match window.notification_access.presentation().control {
            AccessControl::Status { label, .. } => Some(label),
            AccessControl::Action(_) => None,
        }
    })
}

fn explanation(window: &Entity<SettingsWindow>, cx: &mut VisualTestContext) -> String {
    window.read_with(cx, |window, _| {
        window
            .notification_access
            .presentation()
            .caption
            .to_string()
    })
}

fn caption_kind(window: &Entity<SettingsWindow>, cx: &mut VisualTestContext) -> CaptionKind {
    window.read_with(cx, |window, _| {
        window.notification_access.presentation().caption_kind
    })
}

#[gpui::test]
fn privacy_section_presents_notifications_as_their_own_group(cx: &mut TestAppContext) {
    let access = ScriptedNotificationAccess::new(Ok(NotificationAccessState::NotDetermined));
    let (window, cx) = open_privacy(access, cx);

    assert_eq!(
        window.read_with(cx, |window, _| window.active_section),
        SettingsSectionId::Privacy
    );
    for selector in [
        "settings-section-privacy-group-notifications",
        "settings-row-notifications-access",
        CONTROL,
        ALLOW,
        "settings-row-terminal-attention-notifications",
        super::TERMINAL_ATTENTION,
    ] {
        assert!(cx.debug_bounds(selector).is_some(), "{selector} missing");
    }
}

#[gpui::test]
fn request_access_asks_once_and_presents_the_decision_read_afterwards(cx: &mut TestAppContext) {
    let access = ScriptedNotificationAccess::new(Ok(NotificationAccessState::NotDetermined));
    let (window, cx) = open_privacy(access.clone(), cx);

    click(ALLOW, cx);
    assert_eq!(status(&window, cx), NotificationAccessStatus::Requesting);
    assert_eq!(action(&window, cx), None);
    assert_eq!(shown_state(&window, cx), Some("Waiting"));
    assert_eq!(caption_kind(&window, cx), CaptionKind::Waiting);
    // The prompt activates and deactivates the window; that read cannot replace the request.
    let reads = access.reads.get();
    cx.deactivate_window();
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    assert_eq!(access.reads.get(), reads);
    window.update(cx, |settings, cx| settings.request_notification_access(cx));
    assert_eq!(access.requests.get(), 1);

    access.state.set(Ok(NotificationAccessState::Allowed));
    access.take_request()(Ok(()));
    cx.run_until_parked();

    assert_eq!(
        status(&window, cx),
        NotificationAccessStatus::State(NotificationAccessState::Allowed)
    );
    assert_eq!(action(&window, cx), None);
    assert_eq!(shown_state(&window, cx), Some("Allowed"));
}

#[gpui::test]
fn a_failed_request_offers_check_again(cx: &mut TestAppContext) {
    let access = ScriptedNotificationAccess::new(Ok(NotificationAccessState::NotDetermined));
    let (window, cx) = open_privacy(access.clone(), cx);

    click(ALLOW, cx);
    access.take_request()(Err(NotificationAccessError::Rejected));
    cx.run_until_parked();

    assert_eq!(
        status(&window, cx),
        NotificationAccessStatus::Failed(NotificationAccessError::Rejected)
    );
    assert_eq!(explanation(&window, cx), "Notification request failed.");
    assert_eq!(caption_kind(&window, cx), CaptionKind::Error);
    assert_eq!(action(&window, cx), Some(AccessAction::CheckAgain));
}

#[gpui::test]
fn each_state_that_hides_notifications_opens_system_settings(cx: &mut TestAppContext) {
    let access = ScriptedNotificationAccess::new(Ok(NotificationAccessState::Denied));
    let (window, cx) = open_privacy(access.clone(), cx);

    for state in [
        NotificationAccessState::Denied,
        NotificationAccessState::Quiet,
        NotificationAccessState::Hidden,
    ] {
        access.state.set(Ok(state));
        window.update(cx, |settings, cx| settings.refresh_notification_access(cx));
        cx.run_until_parked();
        assert_eq!(
            action(&window, cx),
            Some(AccessAction::OpenSettings),
            "{state:?}"
        );
    }
    click(OPEN_SETTINGS, cx);
    assert_eq!(access.opened.get(), 1);
    assert_eq!(access.requests.get(), 0);
}

#[gpui::test]
fn a_system_settings_failure_names_where_to_allow_notifications(cx: &mut TestAppContext) {
    let access = ScriptedNotificationAccess::new(Ok(NotificationAccessState::Denied));
    access
        .open_failure
        .set(Some(NotificationAccessError::Rejected));
    let (window, cx) = open_privacy(access.clone(), cx);

    click(OPEN_SETTINGS, cx);
    let open_failed = format!(
        "Open System Settings and allow {} in Notifications.",
        crate::application_identity::ApplicationIdentity::current().display_name()
    );
    assert_eq!(explanation(&window, cx), open_failed);

    // A state the failure did not try to fix retires it.
    for state in [
        NotificationAccessState::Allowed,
        NotificationAccessState::Denied,
    ] {
        access.state.set(Ok(state));
        window.update(cx, |settings, cx| settings.refresh_notification_access(cx));
        cx.run_until_parked();
    }
    assert_ne!(explanation(&window, cx), open_failed);
}

#[gpui::test]
fn returning_to_settings_reads_authorization_changed_in_system_settings(cx: &mut TestAppContext) {
    let access = ScriptedNotificationAccess::new(Ok(NotificationAccessState::Denied));
    let (window, cx) = open_privacy(access.clone(), cx);

    access.state.set(Ok(NotificationAccessState::Allowed));
    cx.deactivate_window();
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();

    assert_eq!(
        status(&window, cx),
        NotificationAccessStatus::State(NotificationAccessState::Allowed)
    );
}

#[gpui::test]
fn a_failed_read_offers_check_again_which_reads_again(cx: &mut TestAppContext) {
    let access = ScriptedNotificationAccess::new(Err(NotificationAccessError::Unavailable));
    let (window, cx) = open_privacy(access.clone(), cx);

    assert_eq!(
        explanation(&window, cx),
        "Couldn\u{2019}t check notifications."
    );
    assert_eq!(action(&window, cx), Some(AccessAction::CheckAgain));
    access.state.set(Ok(NotificationAccessState::Allowed));
    click(CHECK_AGAIN, cx);

    assert_eq!(
        status(&window, cx),
        NotificationAccessStatus::State(NotificationAccessState::Allowed)
    );
}
