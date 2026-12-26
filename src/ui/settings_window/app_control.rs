//! App Control: the dialog behind the Privacy row's Manage button, from macOS 27.3.
//!
//! It lists the apps macOS reports as usable at any time. macOS reports no app set to Ask First,
//! which is its default, and SpaceTerm asks only about the apps in the Applications folders, so the
//! dialog says so and leads to System Settings for the whole list.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use gpui::prelude::*;
use gpui::{
    AnyElement, Entity, FocusHandle, SharedString, Task, Text, WeakEntity, Window, accesskit, div,
    img, px,
};
use spaceterm_ui::{
    Alert, AlertOutcome, Button, ButtonSize, ButtonVariant, Dialog, DialogCloseDecision,
    DialogCompletion, DialogInitialFocus, DialogSize, FuzzyTarget, ModalAction,
    ModalActionEmphasis, ModalActionIntent, ModalActionRole, ModalId, ModalPresentationError,
    SearchField, TextInput, TextInputEscapeBehavior, TextInputEvent, TextInputReturnBehavior,
    TextInputVariant, fuzzy_filter,
};

use super::SettingsWindow;
use super::access_row::AccessAction;
use crate::platform::permission_access::{AccessibilityScope, AllowedApp, SystemPermission};
use crate::ui::appearance::{ChromeAppearance, gpui_color, shared_chrome};
use crate::ui::chrome_geometry::HAIRLINE;
use crate::ui::chrome_typography::{ChromeTextStyleExt as _, TextRole};
use crate::ui::permission_setup::{AppAccess, Returning, SetupTask, SwitchDecision, switch_alert};
use crate::ui::sidebar_window::form::action_button;

pub(super) const ADD_SELECTOR: &str = "settings-app-control-add";
pub(super) const VIEW_SELECTOR: &str = "settings-app-control-view";
pub(super) const OPEN_SETTINGS_SELECTOR: &str = "settings-app-control-open-settings";
pub(super) const TRY_AGAIN_SELECTOR: &str = "settings-app-control-try-again";
pub(super) const CHOOSE_SELECTOR: &str = "settings-app-control-choose-apps";
pub(super) const DONE_SELECTOR: &str = "settings-app-control-done";
pub(super) const REMOVE_SELECTOR: &str = "settings-app-control-remove";
pub(super) const ALL_APPS_SELECTOR: &str = "settings-app-control-all-apps";
pub(super) const REMOVE_CONFIRM_SELECTOR: &str = "settings-app-control-remove-confirm";
const SEARCH_SELECTOR: &str = "settings-app-control-search";
const MODAL_ID: &str = "settings-app-control";

/// An app's icon in the list, unscaled.
const ICON_SIZE: f32 = 28.0;
/// The widest an explanation with no list runs, unscaled.
const EXPLANATION_WIDTH: f32 = 340.0;
const ASK_FIRST: &str =
    "Apps set to Ask First, or kept outside your Applications folders, aren\u{2019}t listed here.";

/// A change to the whole grant, which the person confirms first.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum AccessChange {
    Remove,
    Switch(AppAccess),
}

/// The dialog's footer decisions.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FooterAction {
    Change(AccessChange),
    Done,
}

/// The dialog's body, and the presentation it shows in.
pub(super) struct AppControl {
    owner: WeakEntity<SettingsWindow>,
    /// The scope the list shows. `None` while the permission is off or its scope is unknown.
    scope: Option<AccessibilityScope>,
    /// The apps macOS reported as usable at any time when they were last read.
    always: Vec<AllowedApp>,
    /// Whether the last read failed.
    unread: bool,
    /// The running read of those apps, which only this dialog needs.
    listing: Option<Task<()>>,
    icons: BTreeMap<PathBuf, Option<Arc<gpui::Image>>>,
    search: Entity<TextInput>,
    query: SharedString,
    presented: Option<DialogCompletion>,
}

impl AppControl {
    pub(super) fn new(
        owner: WeakEntity<SettingsWindow>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = cx.new(|cx| {
            TextInput::new(
                SEARCH_SELECTOR,
                "Search allowed apps",
                String::new(),
                window,
                cx,
            )
            .placeholder("Search allowed apps")
            .variant(TextInputVariant::Bare)
            .return_behavior(TextInputReturnBehavior::Propagate)
            .escape_behavior(TextInputEscapeBehavior::Propagate)
            .input_length_limit(Some(128))
            .emit_programmatic_changes(true)
            .debug_selector(SEARCH_SELECTOR)
        });
        cx.subscribe(&search, |dialog, search, event: &TextInputEvent, cx| {
            if matches!(event, TextInputEvent::ValueChanged(_)) {
                dialog.query = SharedString::from(search.read(cx).value().to_owned());
                cx.notify();
            }
        })
        .detach();
        Self {
            owner,
            scope: None,
            always: Vec::new(),
            unread: false,
            listing: None,
            icons: BTreeMap::new(),
            search,
            query: SharedString::default(),
            presented: None,
        }
    }

    /// The apps matching the query, best match first, or every app from A to Z.
    fn matches(&self) -> Vec<&AllowedApp> {
        let always = &self.always;
        let mut matched = fuzzy_filter(always, &self.query, |app| FuzzyTarget::new(&app.name))
            .into_iter()
            .map(|matched| &always[matched.item_index()])
            .collect::<Vec<_>>();
        if self.query.trim().is_empty() {
            matched.sort_by_cached_key(|app| (app.name.to_lowercase(), app.identifier.clone()));
        }
        matched
    }

    /// Runs `operation` on the Settings Window, which owns every step that leaves the dialog.
    fn on_owner(
        &self,
        operation: impl Fn(&mut SettingsWindow, &mut Window, &mut Context<SettingsWindow>) + 'static,
    ) -> impl Fn(&mut Window, &mut gpui::App) + 'static {
        let owner = self.owner.clone();
        move |window, cx| {
            let _ = owner.update(cx, |settings, cx| operation(settings, window, cx));
        }
    }

    fn add_button(&self) -> impl IntoElement {
        action_button(
            ADD_SELECTOR,
            "Add an App\u{2026}",
            true,
            self.on_owner(|settings, window, cx| {
                settings.change_apps(SetupTask::AddApp, window, cx);
            }),
        )
    }

    fn view_button(&self) -> impl IntoElement {
        action_button(
            VIEW_SELECTOR,
            "View in System Settings\u{2026}",
            true,
            self.on_owner(|settings, window, cx| {
                settings.change_apps(SetupTask::ChangeApp(None), window, cx);
            }),
        )
    }

    fn render_row(
        &self,
        app: &AllowedApp,
        divided: bool,
        appearance: &ChromeAppearance,
    ) -> AnyElement {
        let colors = appearance.host_colors(spaceterm_ui::ControlHost::Floating);
        let selector = format!("settings-app-control-app-{}", app.identifier);
        let change = format!("settings-app-control-change-{}", app.identifier);
        let name = SharedString::from(app.name.clone());
        let task = SetupTask::ChangeApp(Some(name.clone()));
        let on_change = self.on_owner(move |settings, window, cx| {
            settings.change_apps(task.clone(), window, cx);
        });
        let icon = self.icons.get(&app.path).cloned().flatten();
        div()
            .id(SharedString::from(selector.clone()))
            .role(accesskit::Role::ListItem)
            .aria_label(name.clone())
            .aria_description("Can be used at any time")
            .debug_selector(move || selector)
            .flex()
            .flex_row()
            .items_center()
            .w_full()
            .gap(appearance.spacing(12.0))
            .py(appearance.spacing(10.0))
            .when(divided, |row| {
                row.border_b(px(HAIRLINE))
                    .border_color(gpui_color(colors.border))
            })
            // An app without a readable icon keeps the names aligned.
            .child(
                div()
                    .flex_none()
                    .size(appearance.spacing(ICON_SIZE))
                    .children(icon.map(|icon| img(icon).size_full())),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .flex_1()
                    .gap(appearance.spacing(1.0))
                    .child(
                        div()
                            .truncate()
                            .chrome_text(appearance.typography.style(TextRole::BodyEmphasis))
                            .text_color(gpui_color(colors.text))
                            .child(name),
                    )
                    .child(
                        div()
                            .truncate()
                            .chrome_text(appearance.typography.style(TextRole::Secondary))
                            .text_color(gpui_color(colors.text_secondary))
                            .child("Can be used at any time"),
                    ),
            )
            .child(
                Button::new(SharedString::from(change.clone()), "Change\u{2026}")
                    .variant(ButtonVariant::Outline)
                    .size(ButtonSize::Small)
                    .tab_stop(true)
                    .debug_selector(change)
                    .on_activate(move |_, window, cx| on_change(window, cx)),
            )
            .into_any_element()
    }

    /// The apps usable at any time, then what SpaceTerm cannot list.
    fn render_apps(&self, appearance: &ChromeAppearance) -> AnyElement {
        let shown = self.matches();
        let count = shown.len();
        let list = if shown.is_empty() {
            secondary(
                "settings-app-control-no-results",
                format!(
                    "No allowed apps match \u{201c}{}\u{201d}. To allow another app, use Add an App\u{2026}.",
                    self.query
                )
                .into(),
                appearance,
            )
            .py(appearance.spacing(24.0))
            .text_center()
            .into_any_element()
        } else {
            div()
                .id("settings-app-control-apps")
                .role(accesskit::Role::List)
                .aria_label("Allowed apps")
                .flex()
                .flex_col()
                .w_full()
                .children(
                    shown
                        .into_iter()
                        .enumerate()
                        .map(|(index, app)| self.render_row(app, index + 1 < count, appearance)),
                )
                .into_any_element()
        };
        div()
            .flex()
            .flex_col()
            .w_full()
            .gap(appearance.spacing(12.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(appearance.spacing(10.0))
                    .child(
                        div().flex_1().min_w_0().child(
                            SearchField::new(
                                "settings-app-control-search-frame",
                                self.search.clone(),
                            )
                            .debug_selectors(
                                "settings-app-control-search-frame",
                                "settings-app-control-search-clear",
                            ),
                        ),
                    )
                    .child(div().flex_none().child(self.add_button())),
            )
            .child(list)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(appearance.spacing(12.0))
                    .child(
                        secondary(
                            "settings-app-control-ask-first",
                            ASK_FIRST.into(),
                            appearance,
                        )
                        .flex_1()
                        .min_w_0(),
                    )
                    .child(div().flex_none().child(self.view_button())),
            )
            .into_any_element()
    }

    /// One centered statement where the list would be, with the steps it leads to.
    fn render_statement(
        title: &'static str,
        text: &'static str,
        actions: Vec<AnyElement>,
        appearance: &ChromeAppearance,
    ) -> AnyElement {
        let colors = appearance.host_colors(spaceterm_ui::ControlHost::Floating);
        div()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(appearance.spacing(10.0))
            .min_h(appearance.spacing(160.0))
            .text_center()
            .child(
                div()
                    .chrome_text(appearance.typography.style(TextRole::BodyEmphasis))
                    .text_color(gpui_color(colors.text))
                    .child(Text::new("settings-app-control-title".into(), title.into())),
            )
            .child(
                secondary("settings-app-control-statement", text.into(), appearance)
                    .max_w(appearance.spacing(EXPLANATION_WIDTH)),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .justify_center()
                    .gap(appearance.spacing(8.0))
                    .children(actions),
            )
            .into_any_element()
    }
}

fn secondary(id: &'static str, text: SharedString, appearance: &ChromeAppearance) -> gpui::Div {
    let colors = appearance.host_colors(spaceterm_ui::ControlHost::Floating);
    div()
        .debug_selector(move || id.to_owned())
        .chrome_text(appearance.typography.style(TextRole::Secondary))
        .text_color(gpui_color(colors.text_secondary))
        .whitespace_normal()
        .child(Text::new(id.into(), text))
}

impl Render for AppControl {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let appearance = shared_chrome(cx);
        let body = if self.scope == Some(AccessibilityScope::AllApps) {
            let can_switch = self.owner.upgrade().is_some_and(|settings| {
                settings
                    .read(cx)
                    .permission_access
                    .setup()
                    .read(cx)
                    .can_replace_access()
            });
            // An application that started SpaceTerm Core holds the grant, so only the person can
            // change it.
            let change = if can_switch {
                action_button(
                    CHOOSE_SELECTOR,
                    "Choose Apps Instead\u{2026}",
                    true,
                    self.on_owner(|settings, window, cx| {
                        settings.confirm_access_change(
                            AccessChange::Switch(AppAccess::Selected),
                            window,
                            cx,
                        );
                    }),
                )
            } else {
                action_button(
                    OPEN_SETTINGS_SELECTOR,
                    AccessAction::OpenSettings.label(),
                    true,
                    self.on_owner(|settings, window, cx| {
                        settings.close_app_control(window, cx);
                        settings.open_permission_settings(SystemPermission::Accessibility, cx);
                    }),
                )
            };
            Self::render_statement(
                "All apps are allowed",
                "Programs can also change your data and see what you type. If you only need a few apps, choose them instead.",
                vec![change.into_any_element()],
                &appearance,
            )
        } else if self.always.is_empty() && self.unread {
            let try_again = action_button(
                TRY_AGAIN_SELECTOR,
                "Try Again",
                true,
                self.on_owner(|settings, _, cx| settings.list_apps(false, cx)),
            );
            Self::render_statement(
                "Couldn\u{2019}t read your allowed apps",
                "System Settings lists them too.",
                vec![
                    self.view_button().into_any_element(),
                    try_again.into_any_element(),
                ],
                &appearance,
            )
        } else if self.always.is_empty() {
            Self::render_statement(
                "Your apps are listed in System Settings",
                ASK_FIRST,
                vec![
                    self.view_button().into_any_element(),
                    self.add_button().into_any_element(),
                ],
                &appearance,
            )
        } else {
            self.render_apps(&appearance)
        };
        div()
            .debug_selector(|| MODAL_ID.to_owned())
            .chrome_text(appearance.typography.style(TextRole::Body))
            .w_full()
            .child(body)
    }
}

impl SettingsWindow {
    /// Shows which apps App control reaches, and every way to change that. Chosen apps are read
    /// first, so the dialog opens with them.
    pub(super) fn open_app_control(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.permission_access.accessibility_scope(cx) {
            Some(AccessibilityScope::ChosenApps { .. }) => self.list_apps(true, cx),
            Some(AccessibilityScope::AllApps) => {
                self.present_app_control(Some(Vec::new()), window, cx)
            }
            None => {}
        }
    }

    /// Reads the chosen apps, then opens the dialog with them or, unless `opens`, shows them in the
    /// dialog if it is still open.
    fn list_apps(&mut self, opens: bool, cx: &mut Context<Self>) {
        let listed = self.permission_access.setup().read(cx).allowed_apps(cx);
        let handle = self.update_window;
        let task = cx.spawn(async move |settings, cx| {
            let always = listed.await;
            let _ = handle.update(cx, |_, window, cx| {
                settings.update(cx, |settings, cx| {
                    let body = settings.app_control.clone();
                    if opens {
                        settings.present_app_control(always, window, cx);
                    } else if body.read(cx).presented.is_some()
                        && let Some(scope @ AccessibilityScope::ChosenApps { .. }) =
                            settings.permission_access.accessibility_scope(cx)
                    {
                        body.update(cx, |body, cx| {
                            body.show(scope, always, &settings.permission_access, cx);
                        });
                    }
                })
            });
        });
        self.app_control
            .update(cx, |body, _| body.listing = Some(task));
    }

    fn present_app_control(
        &mut self,
        always: Option<Vec<AllowedApp>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(scope) = self.permission_access.accessibility_scope(cx) else {
            return;
        };
        let all_apps = scope == AccessibilityScope::AllApps;
        let body = self.app_control.clone();
        let focus = body.update(cx, |body, cx| {
            body.search
                .update(cx, |search, cx| search.set_value(String::new(), cx));
            body.show(scope, always, &self.permission_access, cx);
            body.focus(cx)
        });
        let mut actions = Vec::new();
        if self.permission_access.setup().read(cx).can_replace_access() {
            actions.push(ModalAction::new(
                FooterAction::Change(AccessChange::Remove),
                "Remove Access\u{2026}",
                ModalActionRole::Auxiliary,
                REMOVE_SELECTOR,
            ));
            if !all_apps {
                actions.push(ModalAction::new(
                    FooterAction::Change(AccessChange::Switch(AppAccess::All)),
                    "Use All Apps\u{2026}",
                    ModalActionRole::Auxiliary,
                    ALL_APPS_SELECTOR,
                ));
            }
        }
        actions.push(
            ModalAction::new(
                FooterAction::Done,
                "Done",
                ModalActionRole::Cancel,
                DONE_SELECTOR,
            )
            .with_emphasis(ModalActionEmphasis::Prominent),
        );
        let description = match (all_apps, focus.is_some()) {
            (true, _) => "Programs in your terminals can read and control every app on this Mac.",
            (false, true) => {
                "Programs in your terminals can use these apps. Changes are made in System Settings."
            }
            (false, false) => {
                "Programs in your terminals can use the apps you chose. Changes are made in System Settings."
            }
        };
        let dialog = Dialog::new(
            ModalId::new(MODAL_ID),
            "App control",
            "App Control",
            actions,
            focus.map_or(
                DialogInitialFocus::Action(FooterAction::Done),
                DialogInitialFocus::Body,
            ),
        )
        .description(description)
        .size(DialogSize::Wide)
        .body(body.clone());
        let owner = cx.weak_entity();
        let handle = window.window_handle();
        let closed = body.downgrade();
        let presented = dialog.present(
            window,
            cx,
            move |request, _, cx| {
                let FooterAction::Change(change) = *request.action_id() else {
                    return DialogCloseDecision::Allow;
                };
                // The confirmation takes this dialog's place once this answer unwinds.
                let owner = owner.clone();
                cx.defer(move |cx| {
                    let _ = handle.update(cx, |_, window, cx| {
                        owner.update(cx, |settings, cx| {
                            settings.confirm_access_change(change, window, cx);
                        })
                    });
                });
                DialogCloseDecision::Deny {
                    first_invalid: None,
                }
            },
            move |_, cx| {
                let _ = closed.update(cx, |body, _| body.presented = None);
            },
        );
        match presented {
            Ok(presented) => body.update(cx, |body, _| body.presented = Some(presented)),
            Err(_) => eprintln!("failed to present the SpaceTerm App Control sheet"),
        }
    }

    /// Follows a change macOS reports while the dialog shows. The dialog closes when the level it
    /// was opened for changed, and the row then says what is true.
    pub(super) fn follow_app_control(&mut self, cx: &mut Context<Self>) {
        // Apps from access that ended say nothing about a later grant.
        if self.permission_access.setup().read(cx).app_control_is_off() {
            self.app_control.update(cx, |body, _| body.always.clear());
        }
        let Some(presented) = self.app_control.read(cx).presented.clone() else {
            return;
        };
        let scope = self.permission_access.accessibility_scope(cx);
        let body = self.app_control.clone();
        let shown = body.read(cx).scope.clone();
        match (scope, shown) {
            (
                Some(AccessibilityScope::ChosenApps { .. }),
                Some(AccessibilityScope::ChosenApps { .. }),
            ) => self.list_apps(false, cx),
            (scope, shown) if scope == shown => {}
            _ => {
                let handle = self.update_window;
                cx.defer(move |cx| {
                    let _ = handle.update(cx, |_, window, cx| presented.dismiss(window, cx));
                });
            }
        }
    }

    /// Leaves the dialog for the guide that leads through `task` in System Settings.
    fn change_apps(&mut self, task: SetupTask, window: &mut Window, cx: &mut Context<Self>) {
        self.close_app_control(window, cx);
        let returning = Self::return_to_app_control(window, cx);
        self.permission_access
            .setup()
            .update(cx, |setup, cx| setup.change(task, Some(returning), cx));
    }

    /// Shows the dialog again once a guide it started ends with App control on.
    fn return_to_app_control(window: &Window, cx: &Context<Self>) -> Returning {
        let owner = cx.weak_entity();
        let handle = window.window_handle();
        Box::new(move |cx| {
            let _ = handle.update(cx, |_, window, cx| {
                window.activate_window();
                owner.update(cx, |settings, cx| settings.open_app_control(window, cx))
            });
        })
    }

    fn close_app_control(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(presented) = self.app_control.update(cx, |body, _| body.presented.take()) {
            let _ = presented.dismiss(window, cx);
        }
    }

    /// Asks before a change to the whole grant, in the dialog's place. Cancel returns to it.
    fn confirm_access_change(
        &mut self,
        change: AccessChange,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let owner = cx.weak_entity();
        let handle = window.window_handle();
        let answer = move |confirmed: bool, cx: &mut gpui::App| {
            let _ = handle.update(cx, |_, window, cx| {
                owner.update(cx, |settings, cx| match (confirmed, change) {
                    (false, _) => settings.open_app_control(window, cx),
                    (true, AccessChange::Remove) => settings
                        .permission_access
                        .setup()
                        .update(cx, |setup, cx| setup.remove_access(cx)),
                    (true, AccessChange::Switch(access)) => {
                        let returning = Self::return_to_app_control(window, cx);
                        settings.permission_access.setup().update(cx, |setup, cx| {
                            setup.switch_access(access, Some(returning), cx);
                        });
                    }
                })
            });
        };
        let presented = match change {
            AccessChange::Remove => {
                present_over(remove_alert(), RemoveDecision::Remove, window, cx, answer)
            }
            AccessChange::Switch(access) => present_over(
                switch_alert(access),
                SwitchDecision::Switch,
                window,
                cx,
                answer,
            ),
        };
        if presented.is_err() {
            eprintln!("failed to present the SpaceTerm App control confirmation");
        }
    }
}

impl AppControl {
    /// Shows `scope` and the apps in `always`, reading the icons it newly needs. Apps that couldn't
    /// be read keep the last ones shown.
    fn show(
        &mut self,
        scope: AccessibilityScope,
        always: Option<Vec<AllowedApp>>,
        access: &super::permission_access::PermissionAccessRows,
        cx: &mut Context<Self>,
    ) {
        self.scope = Some(scope);
        self.unread = always.is_none();
        if let Some(always) = always {
            self.always = always;
        }
        let paths = self
            .always
            .iter()
            .map(|app| app.path.clone())
            .collect::<Vec<_>>();
        self.icons.retain(|path, _| paths.contains(path));
        let setup = access.setup().read(cx);
        for path in paths {
            self.icons
                .entry(path)
                .or_insert_with_key(|path| setup.application_icon(path));
        }
        cx.notify();
    }

    /// The search field, while there is a list to search.
    fn focus(&self, cx: &gpui::App) -> Option<FocusHandle> {
        (!self.always.is_empty()).then(|| self.search.read(cx).focus_handle())
    }
}

/// The removal confirmation's decisions.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RemoveDecision {
    Remove,
    Cancel,
}

fn remove_alert() -> Alert<RemoveDecision> {
    let title = "Remove App control access?";
    Alert::new(
        ModalId::new("settings-app-control-remove-alert"),
        title,
        title,
        "Programs in your terminals can\u{2019}t use other apps anymore. To turn it on again, you set it up from the start.",
        vec![
            ModalAction::new(
                RemoveDecision::Remove,
                "Remove Access",
                ModalActionRole::Affirmative,
                REMOVE_CONFIRM_SELECTOR,
            )
            .with_intent(ModalActionIntent::Destructive)
            .with_emphasis(ModalActionEmphasis::Prominent),
            ModalAction::new(
                RemoveDecision::Cancel,
                "Cancel",
                ModalActionRole::Cancel,
                "settings-app-control-remove-cancel",
            ),
        ],
    )
}

/// Presents `alert` in the visible dialog's place, and answers whether the person chose
/// `confirm`.
fn present_over<A: Clone + Eq + 'static>(
    alert: Alert<A>,
    confirm: A,
    window: &Window,
    cx: &mut Context<SettingsWindow>,
    answer: impl FnOnce(bool, &mut gpui::App) + 'static,
) -> Result<(), ModalPresentationError> {
    alert
        .replace_active(
            window,
            cx,
            move |outcome, cx| {
                let confirmed = matches!(
                    outcome,
                    AlertOutcome::Activated { action_id, .. } if action_id == confirm
                );
                answer(confirmed, cx);
            },
            |_, _| {},
        )
        .map(|_| ())
}

#[cfg(test)]
#[path = "app_control_tests.rs"]
mod tests;
