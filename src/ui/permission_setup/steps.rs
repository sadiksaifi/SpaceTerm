//! The Setup Guide from macOS 27.3: numbered steps beside System Settings.
//!
//! macOS reports only the finished grant, so the guide marks no step as current or done.

use gpui::prelude::*;
use gpui::{AnyElement, Context, Pixels, SharedString, accesskit, canvas, div, img, px};
use spaceterm_ui::{
    Button, ButtonRole, ButtonSize, ButtonVariant, Icon, IconName, SegmentedControl,
    SegmentedOption,
};

use super::guide::{PADDING, ROW_ICON_SIZE, SetupGuide, emphasized, plain};
use super::{PermissionSetup, permission_copy};
use crate::platform::permission_access::{AccessibilityNaming, SystemPermission};
use crate::ui::appearance::{ChromeAppearance, gpui_color};
use crate::ui::chrome_icons::IconRole;
use crate::ui::chrome_typography::{ChromeTextStyleExt as _, TextRole};
use crate::updates::copy::rows::UPDATE_SETTINGS;

/// The guide's height until it has measured its steps once.
pub(super) const OPENING_HEIGHT: Pixels = px(336.0);

/// A small link's own inset, which the guide takes back so the link lines up with the steps.
const LINK_INSET: f32 = 8.0;

/// What the running guide leads the person to do.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) enum SetupTask {
    /// Grant the permission.
    #[default]
    Allow,
    /// Add an app to the ones App control already reaches.
    AddApp,
    /// Change when an app can be used, or remove it. `None` names no app.
    ChangeApp(Option<SharedString>),
}

/// How far App control reaches.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum AppAccess {
    #[default]
    Selected,
    All,
}

/// Help for a holder System Settings does not offer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum MissingHolder {
    /// Ask macOS again.
    AskAgain,
    /// macOS was asked again.
    Asked,
    /// macOS could not be asked again.
    AskFailed,
    /// Add the holder by its path.
    AddByPath,
    /// Its path is on the clipboard.
    PathCopied,
}

/// What the numbered steps lead to.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct StepGuide {
    /// The permission's place among the ones this setup holds.
    pub(super) position: usize,
    pub(super) total: usize,
    pub(super) task: SetupTask,
    /// Which apps the steps lead to allow.
    pub(super) app_access: AppAccess,
    pub(super) missing: Option<MissingHolder>,
    /// Whether the holder can be added by its path, which needs a current SpaceTerm Core.
    pub(super) adds_by_path: bool,
    /// Which apps a granted App control reaches, which can differ from the steps shown. `None`
    /// while macOS did not say.
    pub(super) reached: Option<AppAccess>,
}

/// What one of the guide's controls does to the setup.
type Operation = fn(&mut PermissionSetup, &mut Context<PermissionSetup>);

/// One sentence whose `true` parts name a control or an entry.
type Sentence<'a> = Vec<(&'a str, bool)>;

/// What one state of the guide says, in the order it says it.
#[derive(Default)]
struct Page<'a> {
    /// The confirmed result, led by a check mark.
    result: Option<&'a str>,
    heading: Option<String>,
    /// What the person should know before the steps.
    note: Option<String>,
    steps: Vec<Sentence<'a>>,
    /// What follows the steps.
    after: Option<String>,
}

const LIMITS: &str = "Programs can read the apps you add and press their buttons. Typing, shortcuts, scrolling and pointer clicks may not get through.";
const CONSEQUENCES: &str = "Every program in your terminals could read, change and delete your data, see what you type, and use websites as you. This can\u{2019}t be limited to one program.";
const RUN_AGAIN: &str = "Go back and run your task again.";

/// What the guide says for `guide`. `name` names the permission and `holder` its entry.
fn page<'a>(
    permission: SystemPermission,
    guide: &'a StepGuide,
    holder: &'a str,
    granted: bool,
    next: bool,
) -> Page<'a> {
    let app_control = permission == SystemPermission::Accessibility;
    if granted {
        return granted_page(app_control, guide, holder, next);
    }
    match (&guide.task, guide.missing) {
        (SetupTask::AddApp, _) => Page {
            note: Some("Apps you already added stay as they are.".to_owned()),
            steps: vec![
                vec![("Click ", false), ("\u{24d8}", true), (" beside ", false), (holder, true), (".", false)],
                vec![
                    ("Click ", false),
                    ("+", true),
                    (", choose the app, then click ", false),
                    ("Add", true),
                    (". \u{2318}\u{2011}click selects several.", false),
                ],
                vec![
                    ("Enter your password or use Touch ID, then click ", false),
                    ("Done", true),
                    (".", false),
                ],
            ],
            after: Some(
                "A new app starts as Ask First, so you\u{2019}re asked before a program uses it. Always doesn\u{2019}t ask."
                    .to_owned(),
            ),
            ..Page::default()
        },
        (SetupTask::ChangeApp(app), _) => Page {
            steps: vec![
                vec![("Click ", false), ("\u{24d8}", true), (" beside ", false), (holder, true), (".", false)],
                match app {
                    Some(app) => vec![
                        ("Find ", false),
                        (app.as_ref(), true),
                        (". Choose when it can be used, or select it and click ", false),
                        ("\u{2212}", true),
                        (" to remove it.", false),
                    ],
                    None => vec![
                        ("Find the app. Choose when it can be used, or select it and click ", false),
                        ("\u{2212}", true),
                        (" to remove it.", false),
                    ],
                },
                vec![
                    ("Enter your password or use Touch ID, then click ", false),
                    ("Done", true),
                    (".", false),
                ],
            ],
            after: Some(
                "Ask First asks you again each day a program uses the app. Always doesn\u{2019}t ask."
                    .to_owned(),
            ),
            ..Page::default()
        },
        (
            SetupTask::Allow,
            Some(
                missing @ (MissingHolder::AskAgain
                | MissingHolder::Asked
                | MissingHolder::AskFailed),
            ),
        ) => Page {
            heading: Some(missing_heading(holder, app_control)),
            steps: vec![
                vec![("Click ", false), ("Ask Again", true), (" below.", false)],
                if app_control {
                    vec![
                        ("Click ", false),
                        ("+", true),
                        (" and look under Recently Requested.", false),
                    ]
                } else {
                    vec![("Look for ", false), (holder, true), (" in the upper list.", false)]
                },
            ],
            after: match missing {
                MissingHolder::Asked => {
                    Some("Asked again. It can take a few seconds.".to_owned())
                }
                MissingHolder::AskFailed => {
                    Some("The request failed. Try again.".to_owned())
                }
                _ => None,
            },
            ..Page::default()
        },
        (SetupTask::Allow, Some(MissingHolder::AddByPath | MissingHolder::PathCopied))
            if !guide.adds_by_path =>
        {
            Page {
                heading: Some(missing_heading(holder, app_control)),
                note: Some("Update SpaceTerm Core, then set this up again.".to_owned()),
                ..Page::default()
            }
        }
        (SetupTask::Allow, Some(MissingHolder::AddByPath | MissingHolder::PathCopied)) => Page {
            heading: Some(missing_heading(holder, app_control)),
            note: Some(
                "Add it by its location instead. It\u{2019}s in a hidden folder, so paste the path."
                    .to_owned(),
            ),
            steps: vec![
                vec![("Click ", false), ("Copy Path", true), (" below.", false)],
                if app_control {
                    vec![
                        ("Click ", false),
                        ("+", true),
                        (" under the list, then ", false),
                        ("Choose App\u{2026}", true),
                    ]
                } else {
                    vec![("Click ", false), ("+", true), (" under the list.", false)]
                },
                vec![
                    ("Press ", false),
                    ("\u{21e7}\u{2318}G", true),
                    (", then ", false),
                    ("\u{2318}V", true),
                    (", then Return.", false),
                ],
                vec![("Click ", false), ("Add", true), (", then go back to the steps.", false)],
            ],
            after: (guide.missing == Some(MissingHolder::PathCopied))
                .then(|| "Path copied.".to_owned()),
            ..Page::default()
        },
        (SetupTask::Allow, None) if app_control => allow_page(guide.app_access, holder),
        (SetupTask::Allow, None) => Page {
            steps: vec![
                vec![
                    ("Turn on ", false),
                    (holder, true),
                    (" in the upper list. You may need your password or Touch ID.", false),
                ],
                vec![
                    ("If you\u{2019}re asked to quit it, click ", false),
                    ("Later", true),
                    (". Quitting ends your Terminal Sessions.", false),
                ],
            ],
            ..Page::default()
        },
    }
}

fn allow_page(access: AppAccess, holder: &str) -> Page<'_> {
    let add = vec![
        ("Click ", false),
        ("+", true),
        (" under the list and choose ", false),
        (holder, true),
        (".", false),
    ];
    match access {
        AppAccess::Selected => Page {
            note: Some(LIMITS.to_owned()),
            steps: vec![
                add,
                vec![("Click ", false), ("Choose Apps", true), (".", false)],
                vec![
                    ("Click ", false),
                    ("+", true),
                    (", choose the apps your task uses, then click ", false),
                    ("Add", true),
                    (". \u{2318}\u{2011}click selects several.", false),
                ],
                vec![
                    ("Enter your password or use Touch ID, then click ", false),
                    ("Done", true),
                    (".", false),
                ],
            ],
            after: Some(
                "Each app starts as Ask First, so you\u{2019}re asked again each day. Always doesn\u{2019}t ask."
                    .to_owned(),
            ),
            ..Page::default()
        },
        AppAccess::All => Page {
            note: Some(CONSEQUENCES.to_owned()),
            steps: vec![
                add,
                vec![
                    ("Click ", false),
                    ("Override System Protections", true),
                    (".", false),
                ],
                vec![
                    ("Scroll to read each warning and click ", false),
                    ("OK", true),
                    (". To stop, click ", false),
                    ("Cancel", true),
                    (". App control stays off.", false),
                ],
                vec![
                    ("Click ", false),
                    ("Allow System & App Protection Override", true),
                    (", then enter your password or use Touch ID.", false),
                ],
            ],
            ..Page::default()
        },
    }
}

/// What a confirmed grant says. It claims only what macOS reported, which can be the other level
/// than the steps led to.
fn granted_page<'a>(app_control: bool, guide: &StepGuide, holder: &str, next: bool) -> Page<'a> {
    let (result, note) = match (app_control, guide.reached) {
        (false, _) => (
            "Screen Recording is on",
            format!("If you\u{2019}re asked to quit {holder}, click Later."),
        ),
        (true, None) => (
            "App control is on",
            "Update SpaceTerm Core to manage it in Settings > Privacy.".to_owned(),
        ),
        (true, Some(AppAccess::Selected)) => (
            "App control is on for the apps you chose",
            if guide.app_access == AppAccess::All {
                "You chose apps in System Settings instead of allowing all of them. That may be enough, but typing and pointer clicks may not get through. You can change this in Settings > Privacy."
                    .to_owned()
            } else {
                "If the list of apps is still open, click Done. You\u{2019}re asked before a program uses an app set to Ask First."
                    .to_owned()
            },
        ),
        (true, Some(AppAccess::All)) => (
            "App control is on for all apps",
            if guide.app_access == AppAccess::Selected {
                "You allowed every app in System Settings instead of choosing some. Programs can change your data and see what you type. You can limit this in Settings > Privacy."
                    .to_owned()
            } else {
                "Every program in your terminals can change your data and see what you type. You can limit this in Settings > Privacy."
                    .to_owned()
            },
        ),
    };
    Page {
        result: Some(result),
        note: Some(note),
        after: Some(if next {
            "One more permission is left.".to_owned()
        } else {
            RUN_AGAIN.to_owned()
        }),
        ..Page::default()
    }
}

fn missing_heading(holder: &str, app_control: bool) -> String {
    let place = if app_control { "menu" } else { "list" };
    format!("{holder} isn\u{2019}t in the {place}")
}

impl SetupGuide {
    pub(super) fn render_steps(&self, guide: &StepGuide, cx: &Context<Self>) -> AnyElement {
        let appearance = crate::ui::appearance::chrome(cx);
        let presentation = &self.presentation;
        let page = page(
            presentation.permission,
            guide,
            &self.holder,
            presentation.granted,
            presentation.next.is_some(),
        );
        let measured = self.steps_height.clone();
        let window = cx.entity_id();
        self.surface(appearance)
            .size_full()
            .overflow_hidden()
            .child(
                div()
                    .relative()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(appearance.spacing(10.0))
                    .p(px(PADDING))
                    // The setup reads this height and sizes the window to it.
                    .child(
                        canvas(
                            move |bounds, _, cx| {
                                let height = Some(bounds.size.height.ceil());
                                if measured.replace(height) != height {
                                    cx.notify(window);
                                }
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full(),
                    )
                    .child(self.render_header(guide, appearance))
                    .children(self.render_access(guide, cx))
                    .child(render_page(&page, appearance))
                    .children(self.render_links(guide, appearance))
                    .children(self.render_actions(guide, appearance)),
            )
            .into_any_element()
    }

    fn render_header(&self, guide: &StepGuide, appearance: &ChromeAppearance) -> AnyElement {
        let name = permission_copy(
            self.presentation.permission,
            AccessibilityNaming::ProtectionOverride,
        )
        .name;
        let position = (guide.total > 1).then(|| format!("{} of {}", guide.position, guide.total));
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap(appearance.spacing(8.0))
            .children(
                self.bundle
                    .as_ref()
                    .map(|bundle| img(bundle.icon.clone()).size(px(ROW_ICON_SIZE)).flex_none()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(
                        label("setup-guide-title", name.into())
                            .chrome_text(appearance.typography.style(TextRole::BodyEmphasis)),
                    )
                    .children(position.map(|position| {
                        secondary("setup-guide-position", position.into(), appearance)
                    })),
            )
            .child(div().flex_none().child(self.render_close()))
            .into_any_element()
    }

    /// The choice between chosen apps and all apps, while the steps depend on it.
    fn render_access(&self, guide: &StepGuide, _: &Context<Self>) -> Option<AnyElement> {
        let offered = self.presentation.permission == SystemPermission::Accessibility
            && !self.presentation.granted
            && guide.task == SetupTask::Allow
            && guide.missing.is_none();
        if !offered {
            return None;
        }
        let setup = self.setup.clone();
        Some(
            SegmentedControl::new(
                "setup-guide-access",
                "Allowed Apps",
                &guide.app_access,
                vec![
                    SegmentedOption::new(AppAccess::Selected, "Selected Apps")
                        .debug_selector("setup-guide-selected-apps"),
                    SegmentedOption::new(AppAccess::All, "All Apps")
                        .debug_selector("setup-guide-all-apps"),
                ],
            )
            .expect("two levels are within the bounded option set")
            .full_width(true)
            .debug_selector("setup-guide-access")
            .on_change(move |change, _, cx| {
                let access = *change.requested();
                let setup = setup.clone();
                cx.defer(move |cx| {
                    let _ = setup.update(cx, |setup, cx| setup.choose_access(access, cx));
                });
            })
            .into_any_element(),
        )
    }

    /// The way out when System Settings does not offer the holder, and back to the steps.
    fn render_links(&self, guide: &StepGuide, appearance: &ChromeAppearance) -> Option<AnyElement> {
        if self.presentation.granted || guide.task != SetupTask::Allow {
            return None;
        }
        let app_control = self.presentation.permission == SystemPermission::Accessibility;
        let (selector, title, operation): (_, String, Operation) = if guide.missing.is_some() {
            (
                "setup-guide-back",
                "Back to the steps".to_owned(),
                |setup, cx| setup.show_missing(None, cx),
            )
        } else {
            (
                "setup-guide-missing",
                missing_heading(&self.holder, app_control),
                |setup, cx| setup.show_missing(Some(MissingHolder::AskAgain), cx),
            )
        };
        Some(
            div()
                .flex()
                .ml(-appearance.spacing(LINK_INSET))
                .child(
                    Button::new(selector, title)
                        .variant(ButtonVariant::Link)
                        .size(ButtonSize::Small)
                        .debug_selector(selector)
                        .on_activate(self.deferred(operation)),
                )
                .into_any_element(),
        )
    }

    fn render_actions(
        &self,
        guide: &StepGuide,
        appearance: &ChromeAppearance,
    ) -> Option<AnyElement> {
        let button = |selector: &'static str, title: &'static str, operation: Operation| {
            Button::new(selector, title)
                .size(ButtonSize::Small)
                .debug_selector(selector)
                .on_activate(self.deferred(operation))
        };
        let primary = |selector, title, operation| {
            button(selector, title, operation).variant(ButtonVariant::Primary)
        };
        // A holder without a bundle of its own has no path to add.
        let has_path = self.bundle.is_some();
        let actions = match (&guide.task, guide.missing, self.presentation.granted) {
            (_, _, true) if self.presentation.next.is_some() => vec![
                button("setup-guide-not-now", "Not Now", |setup, cx| {
                    setup.cancel(cx)
                })
                .role(ButtonRole::Cancel),
                primary("setup-guide-continue", "Continue", |setup, cx| {
                    setup.continue_setup(cx)
                }),
            ],
            (_, _, true) => vec![primary(
                "setup-guide-done",
                "Back to SpaceTerm",
                |setup, cx| setup.leave(cx),
            )],
            (SetupTask::AddApp | SetupTask::ChangeApp(_), ..) => vec![button(
                "setup-guide-done",
                "Back to SpaceTerm",
                |setup, cx| setup.leave(cx),
            )],
            (SetupTask::Allow, None, _) => return None,
            (
                _,
                Some(MissingHolder::AskAgain | MissingHolder::Asked | MissingHolder::AskFailed),
                _,
            ) => {
                let mut actions = Vec::new();
                if has_path {
                    actions.push(button(
                        "setup-guide-still-missing",
                        "Still Missing",
                        |setup, cx| setup.show_missing(Some(MissingHolder::AddByPath), cx),
                    ));
                }
                actions.push(primary(
                    "setup-guide-ask-again",
                    "Ask Again",
                    |setup, cx| setup.ask_again(cx),
                ));
                actions
            }
            (_, Some(MissingHolder::AddByPath | MissingHolder::PathCopied), _)
                if !guide.adds_by_path =>
            {
                vec![primary(
                    "setup-guide-update-settings",
                    UPDATE_SETTINGS,
                    |setup, cx| setup.show_updates(cx),
                )]
            }
            (_, Some(MissingHolder::AddByPath | MissingHolder::PathCopied), _) => vec![primary(
                "setup-guide-copy-path",
                "Copy Path",
                |setup, cx| setup.copy_holder_path(cx),
            )],
        };
        Some(
            div()
                .flex()
                .flex_wrap()
                .justify_end()
                .gap(appearance.spacing(8.0))
                .children(actions)
                .into_any_element(),
        )
    }
}

/// Text assistive technology reads as a label.
fn label(id: impl Into<gpui::ElementId>, text: SharedString) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .role(accesskit::Role::Label)
        .aria_value(text.clone())
        .whitespace_normal()
        .child(text)
}

fn secondary(
    id: impl Into<gpui::ElementId>,
    text: SharedString,
    appearance: &ChromeAppearance,
) -> gpui::Stateful<gpui::Div> {
    label(id, text)
        .chrome_text(appearance.typography.style(TextRole::Secondary))
        .text_color(gpui_color(appearance.floating_colors.text_secondary))
}

fn render_page(page: &Page<'_>, appearance: &ChromeAppearance) -> AnyElement {
    let colors = &appearance.floating_colors;
    let glyph = appearance.icons.metrics(IconRole::Status).glyph_size;
    let heading = |id, text: SharedString| {
        label(id, text).chrome_text(appearance.typography.style(TextRole::BodyEmphasis))
    };
    div()
        .flex()
        .flex_col()
        .gap(appearance.spacing(8.0))
        .children(page.result.map(|result| {
            div()
                .flex()
                .flex_row()
                .gap(appearance.spacing(6.0))
                .child(div().flex_none().child(Icon::new(
                    IconName::Check,
                    glyph,
                    gpui_color(colors.success),
                )))
                .child(
                    heading("setup-guide-result", result.to_owned().into())
                        .flex_1()
                        .min_w_0(),
                )
        }))
        .children(
            page.heading
                .clone()
                .map(|text| heading("setup-guide-heading", text.into())),
        )
        .children(
            page.note
                .clone()
                .map(|note| secondary("setup-guide-note", note.into(), appearance)),
        )
        .children((!page.steps.is_empty()).then(|| {
            div()
                .id("setup-guide-steps")
                .role(accesskit::Role::List)
                .aria_label("Steps")
                .flex()
                .flex_col()
                .gap(appearance.spacing(6.0))
                .children(page.steps.iter().enumerate().map(|(index, step)| {
                    let number = index + 1;
                    div()
                        .id(("setup-guide-step", number))
                        .role(accesskit::Role::ListItem)
                        .aria_label(SharedString::from(format!("{number}. {}", plain(step))))
                        .flex()
                        .flex_row()
                        .gap(appearance.spacing(8.0))
                        .child(
                            div()
                                .flex_none()
                                .w(appearance.spacing(14.0))
                                .text_color(gpui_color(colors.text_secondary))
                                .child(SharedString::from(format!("{number}."))),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .whitespace_normal()
                                .child(emphasized(step)),
                        )
                }))
        }))
        .children(
            page.after
                .clone()
                .map(|after| secondary("setup-guide-after", after.into(), appearance)),
        )
        .into_any_element()
}
