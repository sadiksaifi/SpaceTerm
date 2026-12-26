//! The App Control dialog and its row, driven through a scripted capability on macOS 27.3.

use std::rc::Rc;

use gpui::{TestAppContext, VisualTestContext};
use spaceterm_ui::a11y_testing::A11yTree;

use super::super::permission_access::ACCESSIBILITY;
use super::super::permission_access::tests::{click, click_modal_action, open_privacy};
use super::*;
use crate::platform::permission_access::PermissionAuthorization::{Granted, NotGranted};
use crate::platform::permission_access::SystemPermission::Accessibility;
use crate::platform::permission_access::testing::ScriptedPermissionAccess;

const MANAGE: &str = ACCESSIBILITY.row.allow;

fn app(name: &str) -> AllowedApp {
    AllowedApp {
        identifier: format!("test.{}", name.to_lowercase()),
        name: name.to_owned(),
        path: format!("/Applications/{name}.app").into(),
    }
}

fn scripted(scope: Option<AccessibilityScope>) -> Rc<ScriptedPermissionAccess> {
    let access = ScriptedPermissionAccess::new(Ok(Granted), Ok(NotGranted));
    access.protect(scope);
    access
}

fn chosen(names: &[&str]) -> Option<AccessibilityScope> {
    Some(AccessibilityScope::ChosenApps {
        always: Some(names.iter().map(|name| app(name)).collect()),
    })
}

fn shows_dialog(cx: &mut VisualTestContext) -> bool {
    cx.run_until_parked();
    cx.debug_bounds(MODAL_ID).is_some()
}

fn listed(cx: &mut VisualTestContext) -> Vec<String> {
    A11yTree::read(cx)
        .with_role("ListItem")
        .into_iter()
        .filter(|node| node["aria"]["description"] == "Can be used at any time")
        .filter_map(|node| node["aria"]["label"].as_str().map(str::to_owned))
        .collect()
}

#[gpui::test]
fn the_dialog_lists_and_searches_the_apps_usable_at_any_time(cx: &mut TestAppContext) {
    let access = scripted(chosen(&["Safari", "calendar", "Mail"]));
    let (_, cx) = open_privacy(&access, cx);
    assert!(cx.debug_bounds(ACCESSIBILITY.row.status).is_none());
    access.report_change();
    cx.run_until_parked();
    assert_eq!(access.app_reads.get(), 0, "only the dialog lists the apps");

    click(MANAGE, cx);
    assert_eq!(listed(cx), ["calendar", "Mail", "Safari"]);

    cx.simulate_input("mai");
    assert_eq!(listed(cx), ["Mail"]);
    cx.simulate_input("zzz");
    assert!(listed(cx).is_empty());
    assert!(
        cx.debug_bounds("settings-app-control-no-results").is_some(),
        "a search without a match says how to allow another app"
    );

    // Adding one leads to System Settings, with the grant left alone.
    click(ADD_SELECTOR, cx);
    assert!(!shows_dialog(cx));
    assert_eq!(*access.opened.borrow(), [Accessibility]);
    assert!(access.prepared.borrow().is_empty() && access.resets.borrow().is_empty());
}

/// Ask First is the default, and macOS does not report it, so this is the common dialog.
#[gpui::test]
fn chosen_apps_without_one_usable_at_any_time_offer_system_settings(cx: &mut TestAppContext) {
    let access = scripted(chosen(&[]));
    let (_, cx) = open_privacy(&access, cx);

    click(MANAGE, cx);

    assert!(cx.debug_bounds(SEARCH_SELECTOR).is_none());
    assert!(cx.debug_bounds(ADD_SELECTOR).is_some());
    click(VIEW_SELECTOR, cx);
    assert!(!shows_dialog(cx));
    assert_eq!(*access.opened.borrow(), [Accessibility]);
}

#[gpui::test]
fn removing_access_asks_first_and_starts_no_setup(cx: &mut TestAppContext) {
    let access = scripted(chosen(&["Mail"]));
    let (_, cx) = open_privacy(&access, cx);

    click(MANAGE, cx);
    click_modal_action(REMOVE_SELECTOR, cx);
    assert!(!shows_dialog(cx), "one modal shows at a time");
    click_modal_action("settings-app-control-remove-cancel", cx);
    assert!(shows_dialog(cx), "Cancel returns to the dialog");
    assert!(access.resets.borrow().is_empty());

    click_modal_action(REMOVE_SELECTOR, cx);
    click_modal_action(REMOVE_CONFIRM_SELECTOR, cx);
    assert_eq!(*access.resets.borrow(), [Accessibility]);
    access.protect(None);
    access.take_reset()(Ok(()));
    cx.run_until_parked();

    assert!(!shows_dialog(cx));
    assert!(access.prepared.borrow().is_empty());
    assert!(access.opened.borrow().is_empty());
}

#[gpui::test]
fn choosing_apps_instead_of_all_replaces_the_grant(cx: &mut TestAppContext) {
    let access = scripted(Some(AccessibilityScope::AllApps));
    let (_, cx) = open_privacy(&access, cx);

    click(MANAGE, cx);
    assert!(
        cx.debug_bounds(format!("modal-action-{ALL_APPS_SELECTOR}").leak())
            .is_none()
    );
    click(CHOOSE_SELECTOR, cx);
    click_modal_action("app-control-switch-confirm", cx);

    assert_eq!(*access.resets.borrow(), [Accessibility]);
    access.protect(None);
    access.take_reset()(Ok(()));
    cx.run_until_parked();
    assert_eq!(*access.prepared.borrow(), [Accessibility]);
    assert_eq!(*access.opened.borrow(), [Accessibility]);
}

#[gpui::test]
fn a_change_begun_in_the_dialog_returns_to_it_while_access_is_on(cx: &mut TestAppContext) {
    let access = scripted(chosen(&["Mail"]));
    let (window, cx) = open_privacy(&access, cx);
    let setup = window.read_with(cx, |window, _| window.permission_access.setup().clone());

    click(MANAGE, cx);
    click(ADD_SELECTOR, cx);
    assert!(!shows_dialog(cx));
    access.protect(chosen(&["Mail", "Safari"]));
    setup.update(cx, |setup, cx| setup.leave(cx));
    assert!(shows_dialog(cx));
    assert_eq!(listed(cx), ["Mail", "Safari"]);

    click(ADD_SELECTOR, cx);
    setup.update(cx, |setup, cx| setup.cancel(cx));
    assert!(!shows_dialog(cx), "closing the guide leads nowhere");
}

/// A Core from before macOS 27.3 reports the grant without its level.
#[gpui::test]
fn an_earlier_core_leads_to_system_settings(cx: &mut TestAppContext) {
    let access = scripted(chosen(&[]));
    *access.scope.borrow_mut() = None;
    let (window, cx) = open_privacy(&access, cx);

    click(ACCESSIBILITY.row.open_settings, cx);

    assert_eq!(*access.opened.borrow(), [Accessibility]);
    let shown = window.read_with(cx, |window, _| {
        window.permission_access.row(Accessibility).presentation()
    });
    assert_eq!(
        shown.caption,
        "Update SpaceTerm Core to manage App control here."
    );
}

/// Nothing read is not nothing allowed, and names read before may have changed.
#[gpui::test]
fn apps_that_cannot_be_read_are_read_again(cx: &mut TestAppContext) {
    let access = scripted(chosen(&["Mail"]));
    access.app_read_fails.set(true);
    let (_, cx) = open_privacy(&access, cx);

    click(MANAGE, cx);
    assert!(shows_dialog(cx));
    A11yTree::read(cx).text("Couldn\u{2019}t read your allowed apps");
    access.app_read_fails.set(false);
    click(TRY_AGAIN_SELECTOR, cx);
    assert_eq!(listed(cx), ["Mail"]);

    access.app_read_fails.set(true);
    access.report_change();
    cx.run_until_parked();
    assert!(listed(cx).is_empty());
    A11yTree::read(cx).text("Couldn\u{2019}t read your allowed apps");
}

/// The application that started SpaceTerm Core holds the grant, which SpaceTerm can't remove.
#[gpui::test]
fn all_apps_held_by_another_application_lead_to_system_settings(cx: &mut TestAppContext) {
    let access = scripted(Some(AccessibilityScope::AllApps));
    access.resettable.set(false);
    let (_, cx) = open_privacy(&access, cx);

    click(MANAGE, cx);
    assert!(cx.debug_bounds(CHOOSE_SELECTOR).is_none());
    click(OPEN_SETTINGS_SELECTOR, cx);

    assert!(!shows_dialog(cx));
    assert_eq!(*access.opened.borrow(), [Accessibility]);
}

#[gpui::test]
fn the_dialog_closes_when_its_access_ends_elsewhere(cx: &mut TestAppContext) {
    let access = scripted(chosen(&["Mail"]));
    let (_, cx) = open_privacy(&access, cx);
    click(MANAGE, cx);
    assert!(shows_dialog(cx));

    // Another allowed app only changes the list.
    access.protect(chosen(&["Mail", "Safari"]));
    access.report_change();
    assert!(shows_dialog(cx));
    assert_eq!(listed(cx), ["Mail", "Safari"]);

    access.protect(None);
    access.report_change();
    assert!(!shows_dialog(cx));
}

/// Leaving a setup early keeps the row's next step, and the person resumes where they stopped.
#[gpui::test]
fn a_setup_left_early_offers_to_continue(cx: &mut TestAppContext) {
    let access = scripted(None);
    let (window, cx) = open_privacy(&access, cx);
    let shown = |cx: &mut VisualTestContext| {
        window.read_with(cx, |window, _| {
            window.permission_access.row(Accessibility).presentation()
        })
    };
    assert_eq!(
        shown(cx).caption,
        "Lets terminal programs read and use other apps."
    );
    click(ACCESSIBILITY.row.allow, cx);
    click(ACCESSIBILITY.row.cancel, cx);

    assert_eq!(
        shown(cx).control,
        super::super::access_row::AccessControl::Action(
            super::super::access_row::AccessAction::Continue
        )
    );
    click(ACCESSIBILITY.row.allow, cx);
    assert_eq!(*access.prepared.borrow(), [Accessibility, Accessibility]);
}
