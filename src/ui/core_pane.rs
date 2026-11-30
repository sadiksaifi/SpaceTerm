//! Presentation shared by every Pane whose Terminal Session a SpaceTerm Server owns.
//!
//! Every server-backed Pane shows the same screens, interruption notices, and action statuses, so
//! their copy and composition live here once. The surfaces are deliberately plain: a screen replaces the Pane outright, so nothing of a former
//! shell's output paints or reaches assistive technology after another client takes control or the
//! server restarts.

use crate::machine_connection::CoreError;
use gpui::prelude::*;
use gpui::{AnyElement, App, SharedString, Stateful, div};
use spaceterm_core::pane::{SessionEnd, control::Controller};
use spaceterm_ui::{
    Button, ButtonSize, ButtonVariant, FloatingRole, Icon, IconName, ProgressRing, ProgressSize,
    ProgressState,
};
use std::{cell::RefCell, rc::Rc};

mod directory_recovery;
#[cfg(test)]
mod tests;
pub(crate) use directory_recovery::{DirectoryRecovery, RecoveryActions};

use super::appearance::gpui_color;
use super::appearance_runtime;
use super::chrome_icons::IconRole;
use super::chrome_typography::{ChromeTextStyleExt as _, TextRole};
use super::terminal_pane::StatusIntent;

/// What the window knows while it cannot ask the server who controls the Pane: only that this
/// window does not.
pub(crate) const TAKEOVER_TITLE: &str = "Take Over to Continue";
pub(crate) const TAKEOVER_DETAIL: &str = "Take Over to type and resize here.";
pub(crate) const UNCONTROLLED_TITLE: &str = "No Client Controls This Pane";
/// The detail wherever this window may take over a Pane no other client holds.
pub(crate) const TAKEOVER_THIS_PANE_DETAIL: &str = "Take Over to type and resize this Pane.";
pub(crate) const TAKEOVER_FAILED_DETAIL: &str = "Take Over is available once SpaceTerm connects.";
/// The Takeover Screen's title and detail while it offers Take Over, naming the Controlling Client
/// the server reported. `None` means the server has not said, so the screen claims only what this
/// window knows.
pub(crate) fn takeover_copy(controller: Option<&Controller>) -> (SharedString, &'static str) {
    match controller {
        Some(Controller::Client {
            name,
            this_client: false,
        }) => (
            format!("Controlled by {}", name.as_str()).into(),
            TAKEOVER_DETAIL,
        ),
        Some(Controller::Client {
            this_client: true, ..
        }) => (TAKEOVER_TITLE.into(), TAKEOVER_THIS_PANE_DETAIL),
        Some(Controller::Nobody) => (UNCONTROLLED_TITLE.into(), TAKEOVER_THIS_PANE_DETAIL),
        None => (TAKEOVER_TITLE.into(), TAKEOVER_DETAIL),
    }
}
/// The notice a Pane of a server this client is not connected to shows. Only connecting the
/// server's Saved Connection reaches the Pane again.
pub(crate) const OFFLINE_TITLE: &str = "Machine Not Connected";
pub(crate) const OFFLINE_DETAIL: &str = "Connect to this machine in Settings to use this Pane.";
pub(crate) const SESSION_ENDED_TITLE: &str = "Session Ended";
pub(crate) const SESSION_ENDED_DETAIL: &str = "This Terminal Session is no longer available.";
pub(crate) const TAKING_OVER: &str = "Taking Over…";
pub(crate) const CLOSE_PANE: &str = "Close Pane";
pub(crate) const TAKE_OVER_UNCONFIRMED: &str = "Take Over was not confirmed.";
pub(crate) const RESTORED_TITLE: &str = "SpaceTerm Core Restarted";
/// End All Sessions ended this Pane's shell and cleared its output. The Pane, its Tab, and its
/// control stay, so only an explicit start brings a shell back.
pub(crate) const ENDED_DETAIL: &str =
    "End All Sessions ended this Pane\u{2019}s Terminal Session and cleared its output.";
/// A signal ended the shell. The server keeps no signal name, because it is native text.
pub(crate) const SIGNALED_DETAIL: &str = "A signal ended the shell.";
/// The glyph of a Pane waiting for an explicit start: a Terminal Session that isn't running.
/// It stays muted, because nothing went wrong.
pub(crate) const DORMANT_GLYPH: IconName = IconName::Terminal;

/// The Session Ended screen's detail: what ended the Session, in bounded facts only.
pub(crate) fn session_end_detail(end: SessionEnd) -> SharedString {
    match end {
        SessionEnd::EndAllSessions => ENDED_DETAIL.into(),
        SessionEnd::Exited { code } => format!("The shell exited with code {code}.").into(),
        SessionEnd::Signaled => SIGNALED_DETAIL.into(),
    }
}

/// The copy and selectors of a Pane waiting for an explicit start. A Session that ended and a
/// server restart both leave a Pane there, and each screen names its own cause and action.
pub(crate) struct DormantCopy {
    /// Names the screen's selector.
    pub(crate) screen: &'static str,
    pub(crate) title: SharedString,
    pub(crate) detail: SharedString,
    /// Names the action's selector, and its status slot's.
    pub(crate) action: &'static str,
    pub(crate) label: &'static str,
    pub(crate) description: &'static str,
    pub(crate) progress: &'static str,
    pub(crate) unconfirmed: &'static str,
    /// What the person typed as a restart ended the Terminal Session, which Copy Typed Text
    /// copies. None when nothing typed was kept.
    pub(crate) typed: Option<SharedString>,
}

impl DormantCopy {
    /// `ended` says why the Session ended; `None` means the server restarted.
    pub(crate) fn of(ended: Option<SessionEnd>) -> Self {
        if let Some(end) = ended {
            Self {
                screen: "session-ended",
                title: SESSION_ENDED_TITLE.into(),
                detail: session_end_detail(end),
                action: "start-session",
                label: "Start Session",
                description: START_DESCRIPTION,
                progress: "Starting Session…",
                unconfirmed: "Start Session was not confirmed.",
                typed: None,
            }
        } else {
            Self {
                screen: "restored",
                title: RESTORED_TITLE.into(),
                detail: RESTORED_DETAIL.into(),
                action: "start-shell",
                label: "Start Session",
                description: START_DESCRIPTION,
                progress: STARTING_SHELL,
                unconfirmed: START_SHELL_UNCONFIRMED,
                typed: None,
            }
        }
    }
}
const START_DESCRIPTION: &str =
    "Start a new Terminal Session in this Pane\u{2019}s last directory.";
pub(crate) const RESTORED_DETAIL: &str = "This Pane\u{2019}s Terminal Session ended.";
pub(crate) const DIRECTORY_UNAVAILABLE_TITLE: &str = "Directory Unavailable";
pub(crate) const DIRECTORY_UNAVAILABLE_DETAIL: &str =
    "Restore access and choose Try Again, or choose another directory.";
pub(crate) const WORKTREE_MISSING_TITLE: &str = "Worktree Missing";
pub(crate) const WORKTREE_MISSING_DETAIL: &str =
    "Restore it with Git and choose Try Again, or choose another directory.";
pub(crate) const STARTING_SHELL: &str = "Starting Session…";
const RETRY_DIRECTORY: &str = "Try Again";
const CHOOSE_DIRECTORY: &str = "Choose Directory…";
const RETRY_DIRECTORY_DESCRIPTION: &str = "Try starting the shell in this directory again.";
const CHOOSE_DIRECTORY_DESCRIPTION: &str = "Choose a directory for this Pane only; keep its Workspace\u{2019}s Pinned Directory and Worktree.";
pub(crate) const START_SHELL_UNCONFIRMED: &str = "Starting the shell was not confirmed.";
/// A start the server may have run. Starting again could leave a second shell in the Pane, so the
/// screen offers a check, which never starts a shell, and names the one restart that ends the wait
/// along with what it ends.
pub(crate) const START_UNKNOWN_TITLE: &str = "Shell Start Not Confirmed";
pub(crate) const START_UNKNOWN_DETAIL: &str = "Check whether the shell started.";
/// What restarting ends, wherever the server restarts: from Server Settings on this computer or
/// on the server's own computer.
pub(crate) const START_UNKNOWN_RESTART: &str =
    "Restarting SpaceTerm Core ends every Terminal Session on it.";
const CHECK_START_DESCRIPTION: &str = "Check whether this Pane\u{2019}s shell started.";
const MACHINE_SETTINGS: &str = "Machine Settings\u{2026}";
const MACHINE_SETTINGS_DESCRIPTION: &str = "Open Machine Settings.";
pub(crate) const CHECKING_START: &str = "Checking\u{2026}";
pub(crate) const START_STILL_UNKNOWN: &str =
    "SpaceTerm still can\u{2019}t tell whether the shell started.";

/// The notice title and cause of a connection SpaceTerm stopped retrying. A protocol refusal
/// names the side that is too old, which the protocol major says (ADR 0035).
fn failure_copy(error: CoreError) -> (&'static str, SharedString) {
    use crate::updates::copy::pane;
    match error {
        CoreError::Protocol => (
            "Connection Failed",
            SharedString::new_static("SpaceTerm stopped reconnecting."),
        ),
        CoreError::IncompatibleProtocol(incompatible) => (
            pane::blocked_title(incompatible),
            SharedString::new_static(pane::blocked_unnamed(incompatible)),
        ),
        error => (OFFLINE_TITLE, SharedString::from(error.to_string())),
    }
}

/// Why a Pane has no shell after the server restarted. The screen naming it replaces the Pane,
/// because the programs it showed ended with the server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Dormant {
    /// The Pane waits for a person to start a fresh shell.
    Restored,
    /// The Pane's Session ended for this reason. It waits for a person to start a fresh one.
    Ended(SessionEnd),
    /// The server refused to start a shell, because the Pane's directory is unavailable.
    DirectoryUnavailable,
}

/// Remembers announcements this client actually published, across hidden Tabs and reconnects.
#[derive(Default)]
pub(crate) struct ScreenAnnouncements {
    entry: PublishedAnnouncement,
    outcome: PublishedAnnouncement,
}

#[derive(Clone, Default)]
struct PublishedAnnouncement(Rc<RefCell<Option<SharedString>>>);

impl PublishedAnnouncement {
    fn node(&self, message: &SharedString, enabled: bool) -> gpui::accesskit::Node {
        let mut published = self.0.borrow_mut();
        let changed = enabled && !message.is_empty() && published.as_ref() != Some(message);
        if enabled {
            *published = Some(message.clone());
        }
        let mut node = gpui::accesskit::Node::new(gpui::accesskit::Role::Status);
        node.set_label(message.as_ref());
        node.set_value(message.as_ref());
        node.set_live(if changed {
            gpui::accesskit::Live::Polite
        } else {
            gpui::accesskit::Live::Off
        });
        node
    }
}

pub(crate) struct ScreenStatus {
    content: AnyElement,
    note: SharedString,
}

/// A centered screen replacing a Pane: a title, its detail, one action, and a status slot under
/// the action. The screen is one Group named by its title, which a caller can give the Pane's
/// focus so the keyboard lands on something assistive technology announces.
pub(crate) fn render_screen(
    selector: SharedString,
    copy: ScreenCopy,
    announce: bool,
    actions: ScreenActions,
    status: Option<ScreenStatus>,
    announcements: &ScreenAnnouncements,
    cx: &App,
) -> Stateful<gpui::Div> {
    render_screen_content(selector, copy, announce, actions, status, announcements, cx)
}

pub(crate) fn render_directory_screen(
    selector: SharedString,
    path: Option<SharedString>,
    actions: ScreenActions,
    status: Option<ScreenStatus>,
    missing_worktree: bool,
    announcements: &ScreenAnnouncements,
    cx: &App,
) -> Stateful<gpui::Div> {
    let detail = if missing_worktree {
        WORKTREE_MISSING_DETAIL
    } else {
        DIRECTORY_UNAVAILABLE_DETAIL
    };
    render_screen_content(
        selector,
        ScreenCopy {
            title: if missing_worktree {
                WORKTREE_MISSING_TITLE.into()
            } else {
                DIRECTORY_UNAVAILABLE_TITLE.into()
            },
            detail: detail.into(),
            path,
            intent: StatusIntent::Warning,
            glyph: None,
        },
        true,
        actions,
        status,
        announcements,
        cx,
    )
}

/// The title, detail, and intent of a screen, and the path it is about, if any. The intent
/// picks the icon the interruption notice uses for it, and colors it only when the person must
/// act.
pub(crate) struct ScreenCopy {
    title: SharedString,
    detail: SharedString,
    path: Option<SharedString>,
    intent: StatusIntent,
    glyph: Option<IconName>,
}
impl ScreenCopy {
    pub(crate) fn new(title: SharedString, detail: SharedString) -> Self {
        Self {
            title,
            detail,
            path: None,
            intent: StatusIntent::Information,
            glyph: None,
        }
    }

    pub(crate) fn intent(mut self, intent: StatusIntent) -> Self {
        self.intent = intent;
        self
    }

    /// A glyph that names what the screen is about, in place of the intent's.
    pub(crate) fn glyph(mut self, glyph: IconName) -> Self {
        self.glyph = Some(glyph);
        self
    }
}

/// A screen's Primary action and the action it offers as a link, in that reading and Tab order.
pub(crate) struct ScreenActions {
    pub(crate) primary: Option<Button>,
    pub(crate) link: Option<Button>,
    /// An action about the screen's detail, under it and before the Primary action.
    pub(crate) supplement: Option<Button>,
}

fn render_screen_content(
    selector: SharedString,
    copy: ScreenCopy,
    announce: bool,
    actions: ScreenActions,
    status: Option<ScreenStatus>,
    announcements: &ScreenAnnouncements,
    cx: &App,
) -> Stateful<gpui::Div> {
    let ScreenCopy {
        title,
        detail,
        path,
        intent,
        glyph,
    } = copy;
    let appearance = super::appearance::shared_chrome(cx);
    // The configured terminal background, never one the shell chose.
    let surface =
        appearance.pane_surface(appearance_runtime::current(cx).terminal.colors.background);
    let detail_id = SharedString::from(format!("{selector}-detail"));
    let slot_id = SharedString::from(format!("{selector}-status-slot"));
    let message: SharedString = match &path {
        Some(_) => detail.clone(),
        None => format!("{title}. {detail}").into(),
    };
    let entry = announcements.entry.clone();
    let outcome = announcements.outcome.clone();
    let note = status
        .as_ref()
        .map_or_else(SharedString::default, |status| status.note.clone());
    let element_selector = selector.clone();
    let differentiate = appearance.capabilities.differentiate_without_color;
    let mut state = super::empty_state::empty_state(title.clone(), cx)
        .icon(glyph.unwrap_or_else(|| intent.glyph(differentiate)))
        .tone(match intent {
            StatusIntent::Warning => spaceterm_ui::EmptyStateTone::Warning,
            StatusIntent::Error => spaceterm_ui::EmptyStateTone::Error,
            StatusIntent::Information | StatusIntent::Success => {
                spaceterm_ui::EmptyStateTone::Quiet
            }
        })
        .detail_element(
            div()
                .id(detail_id)
                .role(gpui::accesskit::Role::Group)
                .a11y_synthetic_children(move |builder| {
                    let mut node = entry.node(&message, announce);
                    if let Some(bounds) = builder.parent_node().bounds() {
                        node.set_bounds(bounds);
                    }
                    builder.push_child(builder.synthetic_node_id("entry"), node);
                })
                .child(detail),
        )
        // The slot keeps at least one line's height, so the actions stay put while their status
        // changes, and a status too long for a narrow Pane wraps below them.
        .footer(
            div()
                .id(slot_id)
                .role(gpui::accesskit::Role::Group)
                .a11y_synthetic_children(move |builder| {
                    let mut node = outcome.node(&note, true);
                    if let Some(bounds) = builder.parent_node().bounds() {
                        node.set_bounds(bounds);
                    }
                    builder.push_child(builder.synthetic_node_id("outcome"), node);
                })
                .mt(appearance.spacing(12.0))
                .min_h(appearance.spacing(20.0))
                .w_full()
                .flex()
                .items_center()
                .justify_center()
                .children(status.map(|status| status.content)),
        );
    if let Some(path) = path {
        state = state.supplement(
            div()
                .chrome_text(appearance.typography.style(TextRole::Body))
                .text_color(gpui_color(appearance.colors.text))
                .child(path),
        );
    }
    if let Some(supplement) = actions.supplement {
        state = state.supplement(supplement);
    }
    if let Some(primary) = actions.primary {
        state = state.primary(primary);
    }
    if let Some(link) = actions.link {
        state = state.link(link);
    }
    // The screen scrolls, and its content centers only while it fits. A Pane too short for it
    // shows the title first instead of clipping it under the Pane Caption, and a notice placed
    // after the content never covers the actions.
    div()
        .id(selector)
        .role(gpui::accesskit::Role::Group)
        .aria_label(title)
        .debug_selector(move || element_selector.to_string())
        .absolute()
        .inset_0()
        .bg(gpui_color(surface))
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .child(
            div()
                .my_auto()
                .flex()
                .flex_col()
                .items_center()
                .px(appearance.spacing(24.0))
                .py(appearance.spacing(12.0))
                .child(state),
        )
}

/// Places an interruption notice after a screen's content, at the Pane's bottom edge while the
/// content fits. A notice floating over a screen would cover its actions in a short Pane.
pub(crate) fn with_notice(
    screen: Stateful<gpui::Div>,
    notice: Option<AnyElement>,
    cx: &App,
) -> Stateful<gpui::Div> {
    let appearance = super::appearance::shared_chrome(cx);
    screen.children(notice.map(|notice| {
        div()
            .flex()
            .justify_end()
            .px(appearance.spacing(12.0))
            .pb(appearance.spacing(12.0))
            .child(notice)
    }))
}

/// Progress is available for exploration, without interrupting the action's outcome speech.
pub(crate) fn progress_status(
    selector: SharedString,
    progress_id: SharedString,
    label: SharedString,
    cx: &App,
) -> ScreenStatus {
    let appearance = super::appearance::shared_chrome(cx);
    let element_selector = selector.clone();
    let content = div()
        .id(selector)
        .debug_selector(move || element_selector.to_string())
        .flex()
        .items_center()
        .gap(appearance.spacing(6.0))
        .child(
            ProgressRing::new(progress_id, label.clone(), ProgressState::Indeterminate)
                .size(ProgressSize::Compact),
        )
        .child(
            div()
                .chrome_text(appearance.typography.style(TextRole::Secondary))
                .text_color(gpui_color(appearance.colors.text_secondary))
                .child(label),
        )
        .into_any_element();
    ScreenStatus {
        content,
        note: SharedString::default(),
    }
}

/// An action's outcome as plain text, read by assistive technology as one status.
pub(crate) fn note_status(selector: SharedString, label: SharedString, cx: &App) -> ScreenStatus {
    let appearance = super::appearance::shared_chrome(cx);
    let element_selector = selector.clone();
    let content = div()
        .id(selector)
        .debug_selector(move || element_selector.to_string())
        .whitespace_normal()
        .text_center()
        .chrome_text(appearance.typography.style(TextRole::Secondary))
        .text_color(gpui_color(appearance.colors.text_secondary))
        .child(label.clone())
        .into_any_element();
    ScreenStatus {
        content,
        note: label,
    }
}

/// The Try Again and Choose Directory pair the directory screen offers.
///
/// The caller owns the element ids, what it knows about availability, and what each action does.
/// The copy and the enablement policy belong here, so the screen always explains itself the same
/// way.
pub(crate) struct DirectoryActions<Retry, Choose> {
    /// Element id and debug selector for Try Again.
    pub(crate) retry: SharedString,
    /// Element id and debug selector for Choose Directory.
    pub(crate) choose: SharedString,
    /// Whether the screen can act at all: nothing is starting and no picker is open.
    pub(crate) enabled: bool,
    pub(crate) offer: ChooseDirectory,
    pub(crate) on_retry: Retry,
    pub(crate) on_choose: Choose,
}

/// What the owning server and this client allow for Choose Directory, beyond a busy screen.
#[derive(Clone, Copy)]
pub(crate) enum ChooseDirectory {
    /// This client can change the Workspace, so it can choose a directory for this Pane.
    Offered,
    /// This client cannot change the Workspace, for a reason it already explains.
    Withheld(&'static str),
}

impl ChooseDirectory {
    const fn description(self) -> &'static str {
        match self {
            Self::Offered => CHOOSE_DIRECTORY_DESCRIPTION,
            Self::Withheld(explanation) => explanation,
        }
    }

    const fn offered(self) -> bool {
        matches!(self, Self::Offered)
    }
}

impl<Retry, Choose> DirectoryActions<Retry, Choose>
where
    Retry: Fn(&mut gpui::Window, &mut App) + 'static,
    Choose: Fn(&mut gpui::Window, &mut App) + 'static,
{
    /// The Primary Choose Directory, then Try Again as a link, in reading and Tab order.
    pub(crate) fn buttons(self) -> ScreenActions {
        let Self {
            retry,
            choose,
            enabled,
            offer,
            on_retry,
            on_choose,
        } = self;
        ScreenActions {
            primary: Some(
                Button::new(choose.clone(), CHOOSE_DIRECTORY)
                    .disabled(!enabled || !offer.offered())
                    .tab_stop(true)
                    // A disabled primary still says why, so nothing is refused silently.
                    .accessibility_description(offer.description())
                    .debug_selector(choose)
                    .on_activate(move |_, window, cx| on_choose(window, cx)),
            ),
            link: Some(
                Button::new(retry.clone(), RETRY_DIRECTORY)
                    .disabled(!enabled)
                    .tab_stop(true)
                    .accessibility_description(RETRY_DIRECTORY_DESCRIPTION)
                    .debug_selector(retry)
                    .on_activate(move |_, window, cx| on_retry(window, cx)),
            ),
            supplement: None,
        }
    }
}

/// The directory screen's status slot: progress while a shell starts, otherwise the last outcome.
pub(crate) fn directory_status(
    selector: SharedString,
    progress: SharedString,
    starting: bool,
    note: Option<&'static str>,
    cx: &App,
) -> Option<ScreenStatus> {
    if starting {
        return Some(progress_status(
            selector,
            progress,
            STARTING_SHELL.into(),
            cx,
        ));
    }
    note.map(|note| note_status(selector, note.into(), cx))
}

/// The screen of a Pane whose start may have run. Check Shell checks, and never starts a shell. Server
/// Settings opens the existing Restart SpaceTerm Core journey, which asks before it ends anything.
///
/// The caller owns the element ids, what each action does, and whether this client can restart
/// the Pane's server.
pub(crate) struct StartUnknownScreen<Retry, Settings> {
    /// Element id and debug selector for the screen.
    pub(crate) screen: SharedString,
    /// Element id and debug selector for Retry, and the prefix of its status slot's.
    pub(crate) retry: SharedString,
    /// Element id and debug selector for Server Settings, when this client can restart the
    /// Pane's server there. `None` explains the restart without offering it.
    pub(crate) machine_settings: Option<SharedString>,
    /// A check is waiting for the server's answer.
    pub(crate) checking: bool,
    /// The last check ended without settling the start.
    pub(crate) unanswered: bool,
    pub(crate) on_retry: Retry,
    pub(crate) on_machine_settings: Settings,
}

impl<Retry, Settings> StartUnknownScreen<Retry, Settings>
where
    Retry: Fn(&mut gpui::Window, &mut App) + 'static,
    Settings: Fn(&mut gpui::Window, &mut App) + 'static,
{
    pub(crate) fn render(
        self,
        announcements: &ScreenAnnouncements,
        cx: &App,
    ) -> Stateful<gpui::Div> {
        let Self {
            screen,
            retry,
            machine_settings,
            checking,
            unanswered,
            on_retry,
            on_machine_settings,
        } = self;
        let status_selector = SharedString::from(format!("{retry}-status"));
        let status = if checking {
            Some(progress_status(
                status_selector,
                format!("{retry}-progress").into(),
                CHECKING_START.into(),
                cx,
            ))
        } else if unanswered {
            Some(note_status(status_selector, START_STILL_UNKNOWN.into(), cx))
        } else {
            None
        };
        // The Primary check first, then Server Settings as a link, as the directory screen
        // orders its pair.
        let actions = ScreenActions {
            primary: Some(
                Button::new(retry.clone(), "Check Shell")
                    .disabled(checking)
                    .tab_stop(true)
                    .accessibility_description(CHECK_START_DESCRIPTION)
                    .debug_selector(retry)
                    .on_activate(move |_, window, cx| on_retry(window, cx)),
            ),
            link: machine_settings.map(|selector| {
                Button::new(selector.clone(), MACHINE_SETTINGS)
                    .tab_stop(true)
                    .accessibility_description(MACHINE_SETTINGS_DESCRIPTION)
                    .debug_selector(selector)
                    .on_activate(move |_, window, cx| on_machine_settings(window, cx))
            }),
            supplement: None,
        };
        render_screen_content(
            screen,
            ScreenCopy::new(
                START_UNKNOWN_TITLE.into(),
                format!("{START_UNKNOWN_DETAIL} {START_UNKNOWN_RESTART}").into(),
            )
            .intent(StatusIntent::Warning),
            true,
            actions,
            status,
            announcements,
            cx,
        )
    }
}

/// The interruption notice over a frozen server-backed screen, with the action that retries now.
pub(crate) fn render_notice(
    selector: SharedString,
    title: SharedString,
    detail: SharedString,
    intent: StatusIntent,
    retry: Option<Button>,
    anchored: bool,
    cx: &App,
) -> AnyElement {
    let appearance = super::appearance::shared_chrome(cx);
    let shell = spaceterm_ui::floating_surface_theme(cx).shell(FloatingRole::Notice);
    let floating_colors = &appearance.floating_colors;
    let intent_color = intent.color(&appearance.floating_control_colors);
    let icon = intent.glyph(appearance.capabilities.differentiate_without_color);
    let icon_size = appearance.icons.metrics(IconRole::Status).glyph_size;
    let description = detail.clone();
    let element_selector = selector.clone();
    shell
        .mount(
            div()
                .id(selector)
                .role(gpui::accesskit::Role::Status)
                .aria_label(title.clone())
                .aria_description(description)
                .debug_selector(move || element_selector.to_string())
                .when(anchored, |notice| {
                    notice
                        .absolute()
                        .right(appearance.spacing(12.0))
                        .bottom(appearance.spacing(12.0))
                })
                .w(appearance.spacing(300.0))
                .max_w(gpui::relative(if anchored { 0.94 } else { 1.0 }))
                .text_color(gpui_color(floating_colors.text))
                .chrome_text(appearance.typography.style(TextRole::Body))
                .flex()
                .flex_row()
                .child(
                    div()
                        .w(shell.hairline() * 2.0)
                        .flex_shrink_0()
                        .bg(gpui_color(intent_color)),
                )
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .px(appearance.spacing(10.0))
                        .py(appearance.spacing(8.0))
                        .flex()
                        .flex_col()
                        .gap(appearance.spacing(4.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(appearance.spacing(8.0))
                                .child(Icon::new(icon, icon_size, gpui_color(intent_color)))
                                .child(
                                    div()
                                        .chrome_text(
                                            appearance.typography.style(TextRole::BodyEmphasis),
                                        )
                                        .child(title),
                                ),
                        )
                        .child(
                            div()
                                .whitespace_normal()
                                .chrome_text(appearance.typography.style(TextRole::Secondary))
                                .text_color(gpui_color(floating_colors.text_muted))
                                .child(detail),
                        )
                        .children(retry.map(|retry| div().child(retry))),
                ),
        )
        .into_any_element()
}

/// The Start SpaceTerm Core action of a Pane whose server the person stopped. Retrying could never
/// connect, and only an explicit Start reverses Stop.
pub(crate) fn start_core_button(
    selector: SharedString,
    on_activate: impl Fn(&mut gpui::Window, &mut App) + 'static,
) -> Button {
    let debug_selector = selector.clone();
    Button::new(selector, "Start SpaceTerm Core")
        .variant(ButtonVariant::Link)
        .size(ButtonSize::Compact)
        .tab_stop(true)
        .debug_selector(debug_selector)
        .on_activate(move |_, window, cx| on_activate(window, cx))
}

/// What a blocked Workspace surface shows for the Machine `matches` picks: the side that is too
/// old, the Core's download or downloaded version from the shared update store, and SpaceTerm's
/// own update. `name` names the Machine until the store knows it. It also returns that Machine,
/// which its Restart Core acts on.
pub(crate) fn blocked_surface(
    incompatible: spaceterm_core::protocol::version::Incompatible,
    name: &str,
    matches: impl Fn(&crate::updates::machines::MachineUpdate) -> bool,
    cx: &App,
) -> (
    crate::updates::copy::pane::Blocked,
    Option<crate::updates::machines::MachineId>,
) {
    use crate::updates::copy::pane::AppRelease;
    let machine = crate::updates::machines::store::MachineUpdates::global(cx).and_then(|store| {
        store
            .read(cx)
            .machines()
            .iter()
            .find(|machine| matches(machine))
            .map(|machine| (machine.machine, machine.name.clone(), machine.facts.clone()))
    });
    let app = match cx
        .try_global::<crate::updates::UpdateService>()
        .map(|service| service.0.read(cx).state())
    {
        Some(crate::updates::UpdateState::Ready { .. }) => AppRelease::Downloaded,
        Some(crate::updates::UpdateState::Available { .. }) => AppRelease::Available,
        _ => AppRelease::None,
    };
    let facts = machine.as_ref().and_then(|(_, _, facts)| facts.as_ref());
    let name = machine.as_ref().map_or(name, |(_, name, _)| name.as_ref());
    (
        crate::updates::copy::pane::blocked(incompatible, name, facts, app),
        machine.as_ref().map(|(id, _, _)| *id),
    )
}

/// Performs a blocked surface's action through the shared update commands. Restart Core asks
/// the Machine's Core for a fresh preview and confirms what it ends before anything restarts.
pub(crate) fn perform_blocked_action(
    action: crate::updates::copy::pane::BlockedAction,
    machine: Option<crate::updates::machines::MachineId>,
    cx: &mut App,
) {
    use crate::ui::updates::commands::{Presenter, perform};
    use crate::updates::copy::pane::BlockedAction;
    use crate::updates::machines::MachineAction;
    use crate::updates::state::{Command, DesktopAction};
    let command = match action {
        BlockedAction::RestartCore { .. } => match machine {
            Some(machine) => Command::Machine(machine, MachineAction::Restart),
            None => return,
        },
        BlockedAction::RelaunchToUpdate => Command::Desktop(DesktopAction::Update),
        BlockedAction::DownloadUpdate => Command::Desktop(DesktopAction::Download),
    };
    perform(command, Presenter::Front, cx);
}

/// A blocked surface's action in an interruption notice.
pub(crate) fn blocked_button(
    selector: SharedString,
    action: crate::updates::copy::pane::BlockedAction,
    machine: Option<crate::updates::machines::MachineId>,
) -> Button {
    let debug_selector = selector.clone();
    Button::new(selector, action.label())
        .variant(ButtonVariant::Link)
        .size(ButtonSize::Compact)
        .tab_stop(true)
        .debug_selector(debug_selector)
        .on_activate(move |_, _, cx| perform_blocked_action(action, machine, cx))
}

/// The standard Try Again action of an interruption notice.
pub(crate) fn retry_button(
    selector: SharedString,
    on_activate: impl Fn(&mut gpui::Window, &mut App) + 'static,
) -> Button {
    let debug_selector = selector.clone();
    Button::new(selector, "Try Again")
        .variant(ButtonVariant::Link)
        .size(ButtonSize::Compact)
        .tab_stop(true)
        .debug_selector(debug_selector)
        .on_activate(move |_, window, cx| on_activate(window, cx))
}

/// Plain Tab the Pane did not take moves focus, so a surface's actions stay reachable from the
/// keyboard while terminal input is paused.
pub(crate) fn with_tab_traversal(surface: Stateful<gpui::Div>) -> Stateful<gpui::Div> {
    surface.on_key_down(|event: &gpui::KeyDownEvent, window, cx| {
        let modifiers = event.keystroke.modifiers;
        if event.keystroke.key != "tab"
            || modifiers.control
            || modifiers.alt
            || modifiers.platform
            || modifiers.function
        {
            return;
        }
        if modifiers.shift {
            window.focus_prev(cx);
        } else {
            window.focus_next(cx);
        }
        window.prevent_default();
        cx.stop_propagation();
    })
}

pub(crate) use connection::{
    CLASSIFY_LIMIT, CorePaneScreen, CorePaneSync, CorePaneView, MachinePaneConnection,
};

mod connection {
    use std::sync::Arc;

    use super::{Controller, Dormant, ScreenAnnouncements, SessionEnd};
    use crate::machine_connection::CoreError;
    use crate::terminal::core_session::restart::CoreRestart;
    use crate::terminal::core_session::{CorePaneState, CorePaneStatus};

    /// What a Pane needs from the server connection behind it.
    ///
    /// Only an explicit request reaches the server through this: rendering, reconciliation, and
    /// reconnection never select, take over, or start a shell.
    pub(crate) trait MachinePaneConnection: Send + Sync {
        fn status(&self) -> CorePaneStatus;

        fn submitting_line(&self) -> Option<async_channel::Receiver<()>> {
            None
        }

        /// The running version already received over this Pane's authenticated connection.
        fn running_version(&self) -> Option<spaceterm_core::update::facts::Version> {
            self.directory_core()?
                .update_facts()
                .map(|facts| facts.running.clone())
        }

        /// A Core of work minor 2 or later also says why its restart began.
        fn restart_progress(&self) -> Option<CoreRestart> {
            let core = self.directory_core()?;
            if let Some(detailed) = core.detailed_update_facts() {
                return CoreRestart::of_detailed(&detailed);
            }
            CoreRestart::of(core.update_facts()?.as_ref())
        }

        /// Whether the Core announced a confirmed Stop in its update facts, so losing its
        /// connection is the Stop rather than an interruption.
        fn stop_announced(&self) -> bool {
            use spaceterm_core::update::facts::Operation;
            self.directory_core()
                .and_then(|core| core.update_facts())
                .is_some_and(|facts| matches!(facts.operation, Some(Operation::Stopping)))
        }

        /// The version the Core last failed to start into, as its update facts report it.
        fn start_failure(&self) -> Option<spaceterm_core::update::facts::Version> {
            use spaceterm_core::update::facts::FailureKind;
            self.directory_core()?
                .update_facts()?
                .last_failure
                .as_ref()
                .filter(|failure| matches!(failure.kind, FailureKind::Start(_)))
                .map(|failure| failure.version.clone())
        }

        /// The clock that times an announced restart's deadline.
        fn now(&self) -> std::time::Instant {
            std::time::Instant::now()
        }

        /// Whether the original presentation admission still occupies a startup slot. Receiving
        /// a screen is a separate input barrier and may wait while this Pane is hidden.
        fn startup_pending(&self) -> bool {
            matches!(
                self.status(),
                CorePaneStatus::Connecting
                    | CorePaneStatus::TakingOver
                    | CorePaneStatus::Reconnecting
            )
        }

        /// Who controlled the Pane when the server last offered Take Over, if it ever did.
        fn controller(&self) -> Option<Controller>;

        /// Hints `hint` now and whenever what [`CorePaneView::sync`] reads may have changed,
        /// so a view reads the connection only then.
        fn observe(&self, hint: async_channel::Sender<()>);

        /// Why the Pane's Session ended while nobody has started a new one, as the server last
        /// said, including while the control grant belongs to another client.
        fn session_end(&self) -> Option<SessionEnd> {
            None
        }

        /// Identifies the connection that last supplied an authoritative screen. It changes when a
        /// new connection reaches the Terminal Session and when another client takes control, and
        /// it outlives any status the Pane misses.
        fn connection_generation(&self) -> u64;

        /// Asks the server for this Pane, which starts or acquires only this Pane.
        fn select(&self);

        /// Whether this Pane is the Focused Pane of the Tab and Workspace the person has open.
        /// After SpaceTerm Core restarts, the Pane the person was using starts its fresh shell
        /// at once; every other Pane waits.
        fn set_foreground(&self, _foreground: bool) {}

        /// Whether a background start of this Pane is on its way and unanswered.
        fn preparing(&self) -> bool {
            false
        }

        /// Whether this Pane's shell is starting and has not attached yet.
        fn shell_starting(&self) -> bool {
            false
        }

        /// Whether this Pane's Core starts retained shells in the background, so the window
        /// opens a worker for the Pane even before the person shows it.
        fn background_starts(&self) -> bool {
            false
        }

        /// Whether this Pane waits for a turn to start its shell in the background.
        fn awaiting_turn(&self) -> bool {
            false
        }

        /// Whether this Pane holds a background start turn or uses one now.
        fn starting_in_background(&self) -> bool {
            self.preparing()
        }

        /// Gives this Pane its turn to start its shell in the background.
        fn grant_turn(&self) {}

        /// Asks this Pane's worker, which stopped reconnecting, to connect once more in the
        /// current Core run. Returns whether it asked.
        fn rearm_background(&self) -> bool {
            false
        }

        /// Leaves this client's view of the Pane for the next window that presents it.
        fn retain_view(&self) {}

        /// Starts this client's exact new Pane after membership binds, without acquiring control
        /// or authorizing a retained shell after a server restart.
        fn start_created(&self) {}

        /// Asks for a reconnection attempt now instead of at the next automatic one.
        fn retry(&self);

        /// Asks the server to make this client the Controlling Client.
        fn take_over(&self);

        /// Asks the server to start a fresh shell in a Pane retained across a server restart.
        fn start_restored(&self);

        /// Whether a shell start this client asked for may have run without an answer. While it
        /// may have, nothing starts another shell, and Retry only checks.
        fn start_unconfirmed(&self) -> bool {
            false
        }
        fn start_waiting(&self) -> bool {
            false
        }
        /// What the person typed that the Core refused or never confirmed, since the Pane last
        /// attached to a Terminal Session. SpaceTerm never sends it again by itself.
        fn unsent_input(&self) -> Option<crate::terminal::core_session::unsent::UnsentInput> {
            None
        }
        fn directory_progress(&self) -> (bool, Option<&'static str>) {
            (false, None)
        }
        fn directory_core(&self) -> Option<crate::machine_connection::MachineConnection> {
            None
        }
        fn recovery_target(&self) -> Option<spaceterm_core::pane::directories::Target> {
            None
        }
        fn repair_directory(
            &self,
            _: spaceterm_core::pane::directories::Target,
            _: std::path::PathBuf,
        ) {
        }
    }

    impl MachinePaneConnection for CorePaneState {
        fn submitting_line(&self) -> Option<async_channel::Receiver<()>> {
            Self::submitting_line(self)
        }
        fn start_waiting(&self) -> bool {
            Self::start_waiting(self)
        }
        fn unsent_input(&self) -> Option<crate::terminal::core_session::unsent::UnsentInput> {
            Self::unsent_input(self)
        }
        fn status(&self) -> CorePaneStatus {
            Self::status(self)
        }

        fn startup_pending(&self) -> bool {
            Self::startup_pending(self)
        }

        fn controller(&self) -> Option<Controller> {
            Self::controller(self)
        }

        fn observe(&self, hint: async_channel::Sender<()>) {
            Self::observe(self, hint);
        }

        fn session_end(&self) -> Option<SessionEnd> {
            Self::session_end(self)
        }

        fn connection_generation(&self) -> u64 {
            Self::connection_generation(self)
        }

        fn select(&self) {
            Self::select(self);
        }

        fn set_foreground(&self, foreground: bool) {
            Self::set_foreground(self, foreground);
        }

        fn preparing(&self) -> bool {
            Self::preparing(self)
        }

        fn shell_starting(&self) -> bool {
            Self::shell_starting(self)
        }

        fn background_starts(&self) -> bool {
            Self::prepares(self)
        }

        fn awaiting_turn(&self) -> bool {
            Self::awaiting_turn(self)
        }

        fn starting_in_background(&self) -> bool {
            Self::starting_in_background(self)
        }

        fn grant_turn(&self) {
            Self::grant_turn(self);
        }

        fn rearm_background(&self) -> bool {
            Self::rearm_background(self)
        }

        fn retain_view(&self) {
            Self::retain_view(self);
        }

        fn start_created(&self) {
            Self::start_created(self);
        }

        fn retry(&self) {
            Self::retry(self);
        }

        fn take_over(&self) {
            Self::take_over(self);
        }

        fn start_restored(&self) {
            Self::start_restored(self);
        }

        fn start_unconfirmed(&self) -> bool {
            Self::start_unconfirmed(self)
        }
        fn directory_progress(&self) -> (bool, Option<&'static str>) {
            Self::directory_progress(self)
        }
        fn directory_core(&self) -> Option<crate::machine_connection::MachineConnection> {
            Self::directory_core(self)
        }
        fn recovery_target(&self) -> Option<spaceterm_core::pane::directories::Target> {
            Self::recovery_target(self)
        }
        fn repair_directory(
            &self,
            target: spaceterm_core::pane::directories::Target,
            replacement: std::path::PathBuf,
        ) {
            Self::repair_directory(self, target, replacement);
        }
    }

    /// What a server-backed Pane presents in place of its terminal, if anything.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub(crate) enum CorePaneScreen {
        /// Another client is the Controlling Client. `offered` is whether Take Over can be asked
        /// for now; `ended` means the Terminal Session ended while the other client held it.
        /// `controller` is who the server last said controls the Pane, while that still holds.
        Takeover {
            taking_over: bool,
            unconfirmed: bool,
            offered: bool,
            ended: bool,
            controller: Option<Controller>,
        },
        /// The Pane kept its place and lost its shell: the server restarted, or `ended` says why
        /// its Session ended. Either way only an explicit start brings a shell back. Every client
        /// sees an ended Session the same way, whichever client holds its control grant.
        Restored {
            starting: bool,
            unconfirmed: bool,
            offered: bool,
            ended: Option<SessionEnd>,
        },
        /// The server refused to start a shell because the Pane's directory is unavailable.
        /// Repairing it belongs to directory repair, which is not available yet.
        DirectoryUnavailable { starting: bool, offered: bool },
        /// A start may have run without an answer, so only a check is offered. `checking` waits
        /// for the server; `unanswered` means the last check settled nothing.
        StartUnknown { checking: bool, unanswered: bool },
    }

    /// What one status reading changed about a Pane's presentation.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub(crate) struct CorePaneSync {
        /// The presentation changed, so the Pane repaints.
        pub(crate) changed: bool,
        /// Forget every Screen, title, and accessible value the Pane presented before.
        pub(crate) clear_presentation: bool,
        /// A screen replaced the Pane just now, so focus must leave its terminal.
        pub(crate) entering_screen: bool,
        /// Terminal input is paused and is never replayed.
        pub(crate) interrupted: bool,
    }

    /// One Pane's view of its server connection: the last status read, and the screen that
    /// replaces the Pane while no authoritative shell output belongs to this client.
    ///
    /// An unanswered Take Over or Start New Shell is claimed by nobody, and a screen stays through
    /// interruptions until a fresh screen arrives for this client.
    pub(crate) struct CorePaneView {
        announcements: ScreenAnnouncements,
        connection: Arc<dyn MachinePaneConnection>,
        status: CorePaneStatus,
        running_version: Option<spaceterm_core::update::facts::Version>,
        /// The version the Core last reported failing to start into.
        start_failure: Option<spaceterm_core::update::facts::Version>,
        /// The announced restart, until its deadline passes.
        restart: Option<CoreRestart>,
        /// The Core announced a confirmed Stop, so its lost connection reads as that Stop.
        stopping: bool,
        /// The Pane lost its connection, and nothing has explained the loss yet.
        lost: bool,
        /// Counts the Pane's connection losses, so a classification names the exact one.
        losses: u64,
        /// The connection generation the current loss began on. A connection that reached the
        /// Terminal Session again changes it, so a recovery and a new loss that one reading
        /// coalesces still count as a new loss.
        loss_generation: Option<u64>,
        /// The person selected this restored Pane, so its ordinary shell start is on the way and
        /// the Pane stays blank instead of showing the restored screen.
        selecting: bool,
        /// The loss outlasted [`CLASSIFY_LIMIT`] without an explanation, so it is an
        /// interruption the Pane says it reconnects from.
        interrupted: bool,
        /// When this Pane first read the restart the Core announces now.
        restart_since: Option<std::time::Instant>,
        /// The last restart the Core announced since this Pane's Terminal Session ran.
        announced: Option<CoreRestart>,
        /// The running version while this Pane's Terminal Session last ran, if this view saw it
        /// run. Its end is the restart the Pane explains.
        session_ran: Option<Option<spaceterm_core::update::facts::Version>>,
        deadline_hint: Option<async_channel::Sender<()>>,
        /// The Pane's Machine, which a protocol refusal names.
        machine_name: gpui::SharedString,
        controller: Option<Controller>,
        session_end: Option<SessionEnd>,
        generation: u64,
        takeover_shown: bool,
        take_over_unconfirmed: bool,
        dormant: Option<Dormant>,
        start_pending: bool,
        start_unconfirmed: bool,
        /// The connection's word that a start may have run, which withholds every new start.
        start_unknown: bool,
        check_pending: bool,
        check_unanswered: bool,
        /// An interruption lost a start's answer, so the Pane says the start is unconfirmed until
        /// the server settles it.
        unknown_shown: bool,
        directory_progress: (bool, Option<&'static str>),
    }

    /// How the restart that ended a Pane's Terminal Session went.
    #[derive(Clone, Debug, PartialEq, Eq)]
    enum RestartEnd {
        Updated(spaceterm_core::update::facts::Version),
        UpdatedWhileIdle(spaceterm_core::update::facts::Version),
        SameVersion,
        StartFailed(spaceterm_core::update::facts::Version),
    }

    /// Hints `hint` once an announced restart's deadline passes. Without the thread, the deadline
    /// still passes at the next reading.
    /// How long a lost connection stays unclassified, with input paused and no notice, while
    /// SpaceTerm reads whether SpaceTerm Core stopped on purpose.
    pub(crate) const CLASSIFY_LIMIT: std::time::Duration = std::time::Duration::from_secs(1);

    fn wake_at_deadline(hint: async_channel::Sender<()>, since: std::time::Instant) {
        let deadline = since + crate::terminal::core_session::restart::RECONNECT_LIMIT;
        let _ = std::thread::Builder::new()
            .name("spaceterm-pane-restart-deadline".into())
            .spawn(move || {
                std::thread::sleep(deadline.saturating_duration_since(std::time::Instant::now()));
                let _ = hint.try_send(());
            });
    }

    impl CorePaneView {
        pub(crate) fn new(connection: Arc<dyn MachinePaneConnection>) -> Self {
            let mut view = Self {
                announcements: ScreenAnnouncements::default(),
                status: connection.status(),
                running_version: connection.running_version(),
                start_failure: connection.start_failure(),
                restart: None,
                stopping: false,
                lost: false,
                losses: 0,
                loss_generation: None,
                selecting: false,
                interrupted: false,
                restart_since: None,
                announced: None,
                session_ran: None,
                deadline_hint: None,
                machine_name: gpui::SharedString::default(),
                controller: connection.controller(),
                session_end: connection.session_end(),
                generation: connection.connection_generation(),
                connection: Arc::clone(&connection),
                takeover_shown: false,
                take_over_unconfirmed: false,
                dormant: None,
                start_pending: false,
                start_unconfirmed: false,
                start_unknown: connection.start_unconfirmed(),
                check_pending: false,
                check_unanswered: false,
                unknown_shown: false,
                directory_progress: connection.directory_progress(),
            };
            view.read_restart();
            view.apply();
            view
        }

        pub(crate) fn set_machine_name(&mut self, name: gpui::SharedString) {
            self.machine_name = name;
        }

        /// Hints `hint` when an announced restart's deadline passes, so the Pane reads its
        /// connection again then.
        pub(crate) fn observe_deadlines(&mut self, hint: async_channel::Sender<()>) {
            if let Some(since) = self.restart_since {
                wake_at_deadline(hint.clone(), since);
            }
            self.deadline_hint = Some(hint);
        }

        /// Reads the announced restart and reports whether what the Pane shows of it changed.
        /// An announcement counts for the 180-second restart deadline from when this Pane first
        /// read it; after that the Pane treats the wait as an ordinary connection loss (ADR 0045).
        fn read_restart(&mut self) -> bool {
            use crate::terminal::core_session::restart::RECONNECT_LIMIT;
            // The deadline belongs to the announcement, whatever the connection's status meanwhile.
            let reported = self.connection.restart_progress();
            let now = self.connection.now();
            let restart = match reported {
                Some(restart) => {
                    let since = *self.restart_since.get_or_insert_with(|| {
                        if let Some(hint) = self.deadline_hint.clone() {
                            wake_at_deadline(hint, now);
                        }
                        now
                    });
                    self.announced = Some(restart.clone());
                    (now.saturating_duration_since(since) < RECONNECT_LIMIT).then_some(restart)
                }
                None => {
                    self.restart_since = None;
                    None
                }
            };
            let stopping = self.connection.stop_announced();
            let changed = restart != self.restart || stopping != self.stopping;
            self.restart = restart;
            self.stopping = stopping;
            changed
        }

        /// Follows whether the Pane's connection is lost. Input pauses at once; the notice
        /// waits for [`Self::classify`], which its Tab calls [`CLASSIFY_LIMIT`] after the loss,
        /// so a Stop or Restart SpaceTerm Core announces meanwhile never reads as one.
        fn read_interruption(&mut self, status: CorePaneStatus) -> bool {
            let lost = matches!(
                status,
                CorePaneStatus::Reconnecting | CorePaneStatus::TakeoverReconnecting
            );
            // The connection's own generation says whether it recovered in between, which a
            // reading that missed the recovery can't see in the status alone.
            let generation = self.connection.connection_generation();
            let new_loss = lost && (!self.lost || self.loss_generation != Some(generation));
            if !new_loss && lost == self.lost {
                return false;
            }
            self.lost = lost;
            if new_loss {
                self.losses = self.losses.wrapping_add(1);
                self.loss_generation = Some(generation);
            }
            std::mem::take(&mut self.interrupted)
        }

        /// The loss the Pane waits to classify with [`Self::classify`], if any.
        pub(crate) fn classifying(&self) -> Option<u64> {
            (self.lost && !self.interrupted).then_some(self.losses)
        }

        /// Calls `loss`, which nothing explained within [`CLASSIFY_LIMIT`], an interruption. A
        /// loss that ended, or one that a later loss replaced, is left alone.
        pub(crate) fn classify(&mut self, loss: u64) -> CorePaneSync {
            if self.classifying() != Some(loss) {
                return CorePaneSync::default();
            }
            self.interrupted = true;
            // Only the notice changes. Input stays paused while the connection is lost.
            CorePaneSync {
                changed: true,
                interrupted: self.status != CorePaneStatus::Connected,
                ..CorePaneSync::default()
            }
        }

        /// Asks the server for this Pane, which starts or acquires only this Pane. Only an
        /// explicit Pane selection or Tab opening calls it; rendering and reconciliation never do.
        pub(crate) fn select(&mut self) {
            self.selecting = self.status == CorePaneStatus::Restored
                && self.session_end.is_none()
                && !self.start_unconfirmed;
            self.connection.select();
        }

        /// Says whether this Pane is the Focused Pane of the Tab and Workspace the person has
        /// open. It asks the server for nothing by itself.
        pub(crate) fn set_foreground(&self, foreground: bool) {
            self.connection.set_foreground(foreground);
        }

        /// Leaves this client's view of the Pane for the next window that presents it.
        pub(crate) fn retain_view(&self) {
            self.connection.retain_view();
        }

        /// Reads the connection and reports what changed.
        pub(crate) fn sync(&mut self) -> CorePaneSync {
            // Status first, because a connection publishes its generation before it reports
            // Connected.
            let status = self.connection.status();
            let restart_changed = self.read_restart() | self.read_interruption(status);
            let version = self.connection.running_version();
            let version_changed = version.is_some() && version != self.running_version;
            if version_changed {
                self.running_version = version;
            }
            // The ended screen names a start failure the Core may publish after the Pane came
            // back.
            let start_failure = self.connection.start_failure();
            let failure_changed = start_failure != self.start_failure;
            self.start_failure = start_failure;
            let generation = self.connection.connection_generation();
            let generation_changed = generation != self.generation;
            let progress = self.connection.directory_progress();
            let controller = self.connection.controller();
            let session_end = self.connection.session_end();
            let start_unknown = self.connection.start_unconfirmed();
            // A selection waits only while the Pane stays restored on the same connection.
            if status != CorePaneStatus::Restored || generation_changed {
                self.selecting = false;
            }
            if status == self.status
                && !version_changed
                && !restart_changed
                && !failure_changed
                && !generation_changed
                && progress == self.directory_progress
                && controller == self.controller
                && session_end == self.session_end
                && start_unknown == self.start_unknown
            {
                return CorePaneSync::default();
            }
            // A check ends when the server answers it: a new connection reached the Pane, or the
            // start is settled either way.
            if self.check_pending && (generation_changed || !start_unknown) {
                self.check_pending = false;
                self.check_unanswered = start_unknown;
            }
            if !start_unknown {
                self.check_unanswered = false;
                self.start_unconfirmed = false;
            }
            self.start_unknown = start_unknown;
            self.directory_progress = progress;
            self.controller = controller;
            self.session_end = session_end;
            // Take Over that returns to the Takeover Screen on the same connection generation is
            // unconfirmed: the server may have refused it, or committed it and lost the reply.
            // A new generation means this client held control and another client took it since.
            if self.status == CorePaneStatus::TakingOver
                && matches!(
                    status,
                    CorePaneStatus::Takeover
                        | CorePaneStatus::TakeoverReconnecting
                        | CorePaneStatus::TakeoverFailed(_)
                )
            {
                self.take_over_unconfirmed = !generation_changed;
            }
            // A new connection that still finds the Pane dormant never received the start, or
            // lost its answer. The Pane claims neither and offers Start New Shell again.
            if self.start_pending
                && generation_changed
                && matches!(
                    status,
                    CorePaneStatus::Restored | CorePaneStatus::SessionEnded(_)
                )
            {
                self.start_pending = false;
                self.start_unconfirmed = start_unknown;
            }
            self.status = status;
            self.generation = generation;
            let mut sync = self.apply();
            sync.changed = true;
            sync
        }

        fn apply(&mut self) -> CorePaneSync {
            if self.status == CorePaneStatus::Connected {
                self.session_ran = Some(self.running_version.clone());
                self.announced = self.restart.clone();
                self.announcements = ScreenAnnouncements::default();
                self.takeover_shown = false;
                self.take_over_unconfirmed = false;
                self.dormant = None;
                self.start_pending = false;
                self.start_unconfirmed = false;
                self.check_pending = false;
                self.check_unanswered = false;
            }
            let entering_dormant = self.apply_dormancy();
            // Another client controls the Pane, so this client forgets what it showed. Neither an
            // interruption nor a Take Over in progress reveals that screen again.
            let entering_takeover = !self.takeover_shown
                && matches!(
                    self.status,
                    CorePaneStatus::Takeover
                        | CorePaneStatus::TakeoverReconnecting
                        | CorePaneStatus::TakeoverFailed(_)
                        | CorePaneStatus::TakingOver
                );
            let controlled_elsewhere = matches!(
                self.status,
                CorePaneStatus::Takeover
                    | CorePaneStatus::TakeoverReconnecting
                    | CorePaneStatus::TakeoverFailed(_)
            );
            if entering_takeover {
                self.takeover_shown = true;
                // Another client started the shell, so nothing here waits to start it.
                self.dormant = None;
                self.start_pending = false;
                self.start_unconfirmed = false;
            }
            // A start in flight that meets an interruption has lost its answer, whether a click or
            // a first selection sent it. The Pane says so through checks and reconnects until the
            // server settles the start.
            if !self.start_unknown
                || self.status == CorePaneStatus::Connected
                || self.restart.is_some()
            {
                self.unknown_shown = false;
            }
            let entering_unknown = self.restart.is_none()
                && !self.unknown_shown
                && self.start_unknown
                && matches!(
                    self.status,
                    CorePaneStatus::Reconnecting
                        | CorePaneStatus::TakeoverReconnecting
                        | CorePaneStatus::Failed(_)
                        | CorePaneStatus::TakeoverFailed(_)
                );
            if entering_unknown {
                self.unknown_shown = true;
            }
            CorePaneSync {
                changed: false,
                clear_presentation: entering_takeover
                    || controlled_elsewhere
                    || self.dormant.is_some()
                    || self.unknown_shown,
                entering_screen: entering_takeover || entering_dormant || entering_unknown,
                interrupted: self.status != CorePaneStatus::Connected,
            }
        }

        /// Presents a Pane retained across a server restart. Its former screen and title belong to
        /// programs that ended with the server. Only an explicit Start New Shell starts a shell.
        fn apply_dormancy(&mut self) -> bool {
            let dormant = match self.status {
                CorePaneStatus::Restored => Dormant::Restored,
                CorePaneStatus::SessionEnded(end) => Dormant::Ended(end),
                CorePaneStatus::Failed(CoreError::DirectoryUnavailable) => {
                    Dormant::DirectoryUnavailable
                }
                // An interruption while starting leaves the outcome unknown. Reconnecting
                // answers it.
                CorePaneStatus::Reconnecting | CorePaneStatus::Failed(_) if self.start_pending => {
                    self.start_pending = false;
                    self.start_unconfirmed = self.start_unknown && self.restart.is_none();
                    return false;
                }
                _ => return false,
            };
            // A Pane that changes why it waits presents its new screen, and its focus follows.
            let entering = self.dormant != Some(dormant);
            if dormant == Dormant::DirectoryUnavailable {
                self.start_pending = false;
                self.start_unconfirmed = false;
            }
            self.dormant = Some(dormant);
            self.takeover_shown = false;
            self.take_over_unconfirmed = false;
            entering
        }

        /// The Session ended while another client controlled it, so nothing remains to take over.
        pub(crate) fn session_ended(&self) -> bool {
            self.status == CorePaneStatus::TakeoverFailed(CoreError::SessionUnavailable)
        }

        /// A restart that ended this Pane's Terminal Session names how it went. A Pane this view
        /// never saw run keeps its first-use copy (ADR 0043). A new Session replaces the evidence,
        /// so a later ordinary restart cannot inherit an earlier cause.
        pub(crate) fn dormant_copy(&self, ended: Option<SessionEnd>) -> super::DormantCopy {
            use crate::updates::copy::pane;
            let mut copy = super::DormantCopy::of(ended);
            if ended.is_some() {
                return copy;
            }
            let detail = match self.restart_end() {
                Some(RestartEnd::Updated(version)) => pane::restarted_into(&version),
                Some(RestartEnd::UpdatedWhileIdle(version)) => {
                    pane::restarted_into_while_idle(&version)
                }
                Some(RestartEnd::StartFailed(version)) => pane::could_not_restart_into(&version),
                Some(RestartEnd::SameVersion) => pane::RESTARTED.to_owned(),
                None => return copy,
            };
            copy.title = pane::SESSION_ENDED.into();
            // What the person typed as the restart began is kept for them to copy, and never
            // sent again. The detail says whether any of it may have reached the shell.
            let detail = match self.connection.unsent_input() {
                Some(typed) => {
                    use crate::terminal::core_session::unsent::Delivery;
                    copy.typed = (!typed.text.is_empty()).then(|| typed.text.into());
                    // Only input the Core refused is proven unsent. A lost connection may have
                    // delivered the rest before an idle period began.
                    pane::with_typed_input(&detail, typed.delivery == Delivery::NotSent)
                }
                None => detail,
            };
            copy.detail = detail.into();
            copy
        }

        /// How the restart that ended this Pane's Terminal Session went, from what the facts
        /// prove: a changed running version, or a start failure for the announced version.
        fn restart_end(&self) -> Option<RestartEnd> {
            // Only a Terminal Session this view saw run proves that the restart ended one. A
            // saved version change alone does not, so such a Pane keeps its first-use copy.
            let before = self.session_ran.as_ref()?;
            let running = self.running_version.as_ref();
            if let (Some(before), Some(running)) = (before, running)
                && before != running
            {
                let while_idle = self
                    .announced
                    .as_ref()
                    .is_some_and(|restart| restart.while_idle);
                return Some(if while_idle {
                    RestartEnd::UpdatedWhileIdle(running.clone())
                } else {
                    RestartEnd::Updated(running.clone())
                });
            }
            if let Some(target) = self
                .announced
                .as_ref()
                .and_then(|restart| restart.to.clone())
                && self.start_failure.as_ref() == Some(&target)
            {
                return Some(RestartEnd::StartFailed(target));
            }
            Some(RestartEnd::SameVersion)
        }

        /// The screen replacing the Pane, if one does.
        pub(crate) fn screen(&self) -> Option<CorePaneScreen> {
            if self.unknown_shown {
                return Some(CorePaneScreen::StartUnknown {
                    checking: self.check_pending,
                    unanswered: self.check_unanswered,
                });
            }
            if let Some(dormant) = self.dormant {
                return Some(match dormant {
                    Dormant::DirectoryUnavailable => CorePaneScreen::DirectoryUnavailable {
                        starting: self.start_pending
                            || self.directory_progress.0
                            || self.start_in_flight(),
                        offered: self.can_start_shell(),
                    },
                    // An ordinary shell start keeps the Pane blank and steady until its shell's
                    // output arrives. Only an ended Session or an unconfirmed start explains itself.
                    Dormant::Restored
                        if !(self.start_unconfirmed && self.restart.is_none())
                            && (self.selecting
                                || self.starting_shell()
                                || self.start_in_flight()
                                || self.connection.start_waiting()) =>
                    {
                        return None;
                    }
                    Dormant::Restored | Dormant::Ended(_) => CorePaneScreen::Restored {
                        starting: self.starting_shell()
                            || self.start_in_flight()
                            || self.connection.start_waiting(),
                        unconfirmed: self.start_unconfirmed && self.restart.is_none(),
                        offered: self.can_start_shell(),
                        ended: match dormant {
                            Dormant::Ended(end) => Some(end),
                            _ => None,
                        },
                    },
                });
            }
            let taking_over = self.status == CorePaneStatus::TakingOver;
            let offered = self.can_take_over();
            // Nothing runs to take over in an ended Session, so this client sees the same Session
            // Ended screen as the one holding its grant, and its Start Session takes over.
            if let Some(end) = self.ended_elsewhere() {
                return Some(CorePaneScreen::Restored {
                    starting: taking_over || self.connection.start_waiting(),
                    unconfirmed: self.take_over_unconfirmed && self.restart.is_none(),
                    offered: self.can_start_shell(),
                    ended: Some(end),
                });
            }
            self.takeover_shown.then(|| CorePaneScreen::Takeover {
                taking_over,
                unconfirmed: self.take_over_unconfirmed && !self.session_ended(),
                offered,
                ended: self.session_ended(),
                // An interrupted connection cannot say who controls the Pane now.
                controller: self.controller.clone().filter(|_| offered || taking_over),
            })
        }

        /// Why the Session ended while another client holds the Pane's control grant.
        fn ended_elsewhere(&self) -> Option<SessionEnd> {
            self.session_end
                .filter(|_| self.takeover_shown && !self.session_ended())
        }

        fn starting_shell(&self) -> bool {
            self.start_pending
                && matches!(
                    self.status,
                    CorePaneStatus::Restored
                        | CorePaneStatus::SessionEnded(_)
                        | CorePaneStatus::Connecting
                        | CorePaneStatus::Failed(CoreError::DirectoryUnavailable)
                )
        }

        /// A start the server has not answered and no interruption has lost, such as one a first
        /// selection sent. It shows as starting.
        fn start_in_flight(&self) -> bool {
            self.start_unknown && !self.unknown_shown
        }

        pub(crate) fn can_start_shell(&self) -> bool {
            if self.ended_elsewhere().is_some() {
                return self.can_take_over()
                    || (self.status == CorePaneStatus::TakeoverReconnecting
                        && !self.start_unknown
                        && !self.connection.start_waiting()
                        && !self.start_pending);
            }
            !self.start_unknown
                && !self.connection.start_waiting()
                && (matches!(
                    self.status,
                    CorePaneStatus::Restored
                        | CorePaneStatus::SessionEnded(_)
                        | CorePaneStatus::Failed(CoreError::DirectoryUnavailable)
                ) || (self.status == CorePaneStatus::Reconnecting && self.dormant.is_some()))
                && !self.start_pending
                && !self.directory_progress.0
        }

        pub(crate) fn directory_note(&self) -> Option<&'static str> {
            self.directory_progress.1
        }
        pub(crate) fn announcements(&self) -> &ScreenAnnouncements {
            &self.announcements
        }
        pub(crate) fn connection(&self) -> Arc<dyn MachinePaneConnection> {
            Arc::clone(&self.connection)
        }

        pub(crate) fn can_take_over(&self) -> bool {
            self.status == CorePaneStatus::Takeover && !self.start_unknown
        }

        /// The interruption notice's title, detail, and intent, or `None` while nothing
        /// interrupts the Pane. A screen that explains the state itself reports no notice.
        pub(crate) fn notice(
            &self,
        ) -> Option<(gpui::SharedString, gpui::SharedString, super::StatusIntent)> {
            use gpui::SharedString;
            // The title bar owns an announced restart's progress. Until its deadline the Pane
            // keeps its frozen screen with input disabled and adds nothing.
            if self.restart.is_some() {
                return None;
            }
            match self.status {
                // A confirmed Stop ends the connection on purpose. Input stays paused and nothing
                // says reconnecting; the stopped state follows once the Core is gone.
                CorePaneStatus::Reconnecting | CorePaneStatus::TakeoverReconnecting
                    if self.stopping || !self.interrupted =>
                {
                    None
                }
                CorePaneStatus::Reconnecting | CorePaneStatus::TakeoverReconnecting => Some((
                    SharedString::new_static("Reconnecting…"),
                    // The screen explains the unconfirmed start and offers its check, so the notice
                    // adds only what reconnecting does.
                    SharedString::new_static(if self.unknown_shown {
                        "SpaceTerm checks whether the shell started after reconnecting."
                    } else if self.ended_elsewhere().is_some()
                        || matches!(self.dormant, Some(Dormant::Restored | Dormant::Ended(_)))
                    {
                        "Start Session waits for SpaceTerm Core to reconnect."
                    } else if self.takeover_shown {
                        "Take Over is available after reconnection."
                    } else if self.dormant.is_some() {
                        "No shell is running."
                    } else {
                        "Typing is paused."
                    }),
                    super::StatusIntent::Warning,
                )),
                CorePaneStatus::Offline => Some((
                    SharedString::new_static(super::OFFLINE_TITLE),
                    SharedString::new_static(super::OFFLINE_DETAIL),
                    super::StatusIntent::Warning,
                )),
                // The screen replacing the Pane says what happened, and nothing here repairs it.
                CorePaneStatus::TakeoverFailed(_) if self.session_ended() => None,
                CorePaneStatus::Failed(CoreError::DirectoryUnavailable)
                    if self.dormant == Some(Dormant::DirectoryUnavailable) =>
                {
                    None
                }
                CorePaneStatus::Failed(CoreError::Stopped)
                | CorePaneStatus::TakeoverFailed(CoreError::Stopped) => Some((
                    SharedString::new_static("SpaceTerm Core Stopped"),
                    SharedString::new_static("The programs in this Pane ended."),
                    super::StatusIntent::Warning,
                )),
                CorePaneStatus::Failed(error) | CorePaneStatus::TakeoverFailed(error) => {
                    let (title, mut cause) = super::failure_copy(error);
                    // A protocol refusal names the side that is too old (ADR 0035).
                    if let CoreError::IncompatibleProtocol(incompatible) = error
                        && !self.machine_name.is_empty()
                    {
                        cause = crate::updates::copy::pane::blocked(
                            incompatible,
                            &self.machine_name,
                            None,
                            crate::updates::copy::pane::AppRelease::None,
                        )
                        .detail
                        .into();
                    }
                    // The screen explains an unconfirmed start, so the notice names only the cause.
                    let next = if self.unknown_shown {
                        None
                    } else if error == CoreError::Protocol {
                        Some(self.after_reconnecting())
                    } else {
                        None
                    };
                    Some((
                        SharedString::new_static(title),
                        match next {
                            Some(next) => next.into(),
                            None => cause,
                        },
                        super::StatusIntent::Error,
                    ))
                }
                _ => None,
            }
        }

        /// What becomes of the Pane once SpaceTerm connects, after it stopped reconnecting.
        fn after_reconnecting(&self) -> &'static str {
            if self.ended_elsewhere().is_some()
                || matches!(self.dormant, Some(Dormant::Restored | Dormant::Ended(_)))
            {
                "Choose Try Again to reconnect, then Start Session to open a shell."
            } else if self.takeover_shown {
                "Choose Try Again to reconnect, then Take Over to use this Pane."
            } else if self.dormant.is_some() {
                "No shell is running in this Pane. Choose Try Again to reconnect."
            } else {
                "Choose Try Again to reconnect."
            }
        }

        /// The protocol refusal that blocks this Pane until SpaceTerm or its Core updates.
        pub(crate) fn blocked(&self) -> Option<spaceterm_core::protocol::version::Incompatible> {
            match self.status {
                CorePaneStatus::Failed(CoreError::IncompatibleProtocol(incompatible))
                | CorePaneStatus::TakeoverFailed(CoreError::IncompatibleProtocol(incompatible)) => {
                    Some(incompatible)
                }
                _ => None,
            }
        }

        /// Whether the person stopped the server behind this Pane, which only Start reverses.
        pub(crate) fn core_stopped(&self) -> bool {
            matches!(
                self.status,
                CorePaneStatus::Failed(CoreError::Stopped)
                    | CorePaneStatus::TakeoverFailed(CoreError::Stopped)
            )
        }

        /// Whether a person can ask for a connection attempt now. A stopped server offers
        /// Start SpaceTerm Core instead, because a retry could never connect. A start that may have run
        /// can be checked from any status, because the check is passive.
        pub(crate) fn can_retry(&self) -> bool {
            let interrupted = self.status
                != CorePaneStatus::Failed(CoreError::DirectoryUnavailable)
                && matches!(
                    self.status,
                    CorePaneStatus::Reconnecting
                        | CorePaneStatus::TakeoverReconnecting
                        | CorePaneStatus::TakeoverFailed(_)
                        | CorePaneStatus::Failed(_)
                );
            !self.session_ended()
                && !self.core_stopped()
                && !self.check_pending
                && (interrupted || self.unknown_shown)
        }

        /// Whether the interruption notice offers Retry. The unconfirmed-start screen offers its own
        /// Retry, so the notice doesn't repeat it.
        pub(crate) fn notice_offers_retry(&self) -> bool {
            self.restart.is_none() && self.can_retry() && !self.unknown_shown
        }

        /// Connects again once the server behind this Pane runs again, after the person started
        /// it or turned it on in Login Items. The connection keeps its mode, so the server says
        /// what became of the Pane; nothing takes control or starts a shell. A connected Pane, or
        /// one that only a directory repair or the person can recover, is left alone.
        pub(crate) fn core_started(&mut self) -> CorePaneSync {
            if !self.core_stopped() && !self.can_retry() {
                return CorePaneSync::default();
            }
            self.connection.retry();
            self.sync()
        }

        /// Retries the connection only. It never starts a shell in a dormant Pane. While a start
        /// may have run, the retry checks it until the server answers.
        pub(crate) fn retry(&mut self) -> CorePaneSync {
            if !self.can_retry() {
                return CorePaneSync::default();
            }
            let checking = self.unknown_shown;
            if checking {
                self.check_pending = true;
                self.check_unanswered = false;
            }
            self.connection.retry();
            let mut sync = self.sync();
            sync.changed |= checking;
            sync
        }

        pub(crate) fn take_over(&mut self) -> CorePaneSync {
            if !self.can_take_over() {
                return CorePaneSync::default();
            }
            self.take_over_unconfirmed = false;
            self.connection.take_over();
            let mut sync = self.sync();
            sync.changed = true;
            sync
        }

        pub(crate) fn start_shell(&mut self) -> CorePaneSync {
            if self.ended_elsewhere().is_some() && self.can_take_over() {
                return self.take_over();
            }
            if !self.can_start_shell() {
                return CorePaneSync::default();
            }
            self.start_unconfirmed = false;
            self.start_pending = true;
            self.connection.start_restored();
            let mut sync = self.sync();
            sync.changed = true;
            sync
        }
    }
}
