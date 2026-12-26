//! The Privacy section's Screen Recording and Accessibility rows.
//! Nothing here captures the screen or sends input to test access.

use std::rc::Rc;

use gpui::prelude::*;
use gpui::{AnyElement, App, Entity, Task, Window};
use spaceterm_ui::{
    Alert, AlertOutcome, ModalAction, ModalActionEmphasis, ModalActionIntent, ModalActionRole,
    ModalId,
};

use crate::platform::permission_access::{
    AccessibilityNaming, AccessibilityScope, PermissionAccess, PermissionAccessError,
    PermissionAccessSubscription, PermissionAuthorization, SystemPermission,
};
use crate::ui::appearance::ChromeAppearance;
use crate::ui::permission_setup::{
    PermissionCopy, PermissionSetup, PermissionSetupFailure, PermissionSetupStatus, holder_name,
    permission_copy,
};

use super::SettingsWindow;
use super::access_row::{
    self, AccessAction, AccessControl, AccessPresentation, AccessSelectors, CaptionKind,
};

/// The selectors of one permission's row and of its reset confirmation.
pub(super) struct PermissionText {
    pub(super) row: AccessSelectors,
    pub(super) reset_modal: &'static str,
    pub(super) reset_confirm: &'static str,
    pub(super) reset_cancel: &'static str,
}

pub(super) const SCREEN_RECORDING: PermissionText = PermissionText {
    row: AccessSelectors {
        control: "settings-screen-recording-access-control",
        status: "settings-screen-recording-access-status",
        allow: "settings-screen-recording-access-allow",
        open_settings: "settings-screen-recording-access-open-settings",
        cancel: "settings-screen-recording-access-cancel",
        check_again: "settings-screen-recording-access-check-again",
        progress: "settings-screen-recording-access-progress",
    },
    reset_modal: "settings-screen-recording-reset",
    reset_confirm: "settings-screen-recording-reset-confirm",
    reset_cancel: "settings-screen-recording-reset-cancel",
};

pub(super) const ACCESSIBILITY: PermissionText = PermissionText {
    row: AccessSelectors {
        control: "settings-accessibility-access-control",
        status: "settings-accessibility-access-status",
        allow: "settings-accessibility-access-allow",
        open_settings: "settings-accessibility-access-open-settings",
        cancel: "settings-accessibility-access-cancel",
        check_again: "settings-accessibility-access-check-again",
        progress: "settings-accessibility-access-progress",
    },
    reset_modal: "settings-accessibility-reset",
    reset_confirm: "settings-accessibility-reset-confirm",
    reset_cancel: "settings-accessibility-reset-cancel",
};

/// The permission a Settings Row presents, when it presents one of these.
pub(super) const fn row_permission(row: super::SettingsRowId) -> Option<SystemPermission> {
    match row {
        super::SettingsRowId::ScreenRecordingAccess => Some(SystemPermission::ScreenRecording),
        super::SettingsRowId::AccessibilityAccess => Some(SystemPermission::Accessibility),
        _ => None,
    }
}

pub(super) const fn permission_text(permission: SystemPermission) -> &'static PermissionText {
    match permission {
        SystemPermission::ScreenRecording => &SCREEN_RECORDING,
        SystemPermission::Accessibility => &ACCESSIBILITY,
    }
}

/// What SpaceTerm currently knows about one permission.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum PermissionAccessStatus {
    Authorization(PermissionAuthorization),
    /// Authorization could not be read.
    Failed(PermissionAccessError),
}

/// What the latest recovery step reported, kept beside the status it tried to change.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum RecoveryNotice {
    Resetting,
    ResetFailed,
    /// System Settings could not be opened for an allowed permission.
    SettingsNotOpened,
}

/// The reset confirmation's decisions.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ResetDecision {
    Reset,
    Cancel,
}

/// Owns one permission's injected capability, last known status, and pending reset.
pub(super) struct PermissionAccessRow {
    permission: SystemPermission,
    access: Rc<dyn PermissionAccess>,
    status: PermissionAccessStatus,
    /// Where the permission's Permission Setup stands.
    setup: PermissionSetupStatus,
    notice: Option<RecoveryNotice>,
    /// Returns the reset result to GPUI. Dropping the window drops the bridge.
    _reset: Option<Task<()>>,
}

impl PermissionAccessRow {
    fn new(
        permission: SystemPermission,
        access: Rc<dyn PermissionAccess>,
        setup: PermissionSetupStatus,
    ) -> Self {
        Self {
            permission,
            status: read(access.as_ref(), permission),
            access,
            setup,
            notice: None,
            _reset: None,
        }
    }

    /// Names the permission as System Settings does on the running system.
    pub(super) fn copy(&self) -> &'static PermissionCopy {
        permission_copy(self.permission, self.naming())
    }

    /// Reads the current authorization, which can change in System Settings at any time.
    pub(super) fn refresh(&mut self) {
        self.apply(read(self.access.as_ref(), self.permission));
    }

    /// A notice describes the status it was reported against, so a changed status retires it.
    /// A running reset keeps its notice until the reset reports.
    fn apply(&mut self, status: PermissionAccessStatus) {
        if status != self.status && self.notice != Some(RecoveryNotice::Resetting) {
            self.notice = None;
        }
        self.status = status;
    }

    fn readable(&self) -> bool {
        matches!(self.status, PermissionAccessStatus::Authorization(_))
    }

    fn resetting(&self) -> bool {
        self.notice == Some(RecoveryNotice::Resetting)
    }

    fn can_reset(&self) -> bool {
        self.readable() && !self.resetting() && self.access.can_reset()
    }

    /// Applies a reset's result and reports whether the reset succeeded. The capability verifies
    /// authorization before it reports, so the read here already reflects the reset.
    fn finish_reset(&mut self, result: Option<Result<(), PermissionAccessError>>) -> bool {
        self.notice = None;
        self.refresh();
        let succeeded = matches!(result, Some(Ok(())));
        if !succeeded {
            self.notice = Some(RecoveryNotice::ResetFailed);
        }
        succeeded
    }

    /// What System Settings calls the Accessibility permission, as the server reports it.
    fn naming(&self) -> AccessibilityNaming {
        self.access.accessibility_naming()
    }

    /// What System Settings lists the grant under, which is what a person turns on.
    fn holder_name(&self) -> String {
        holder_name(self.access.holder())
    }

    pub(super) fn presentation(&self) -> AccessPresentation {
        use PermissionAuthorization as Authorization;

        let copy = self.copy();
        let name = copy.name;
        let application = self.holder_name();
        let application = application.as_str();
        let pane = copy.pane;
        let purpose = (
            CaptionKind::Guidance,
            format!("Lets terminal programs {}.", copy.purpose),
        );
        // From macOS 27.3 App control has two levels, so its row leads to a dialog instead of
        // showing one state with a reset.
        let managed = self.permission == SystemPermission::Accessibility
            && self.naming() == AccessibilityNaming::ProtectionOverride;
        let allowed = AccessControl::Status {
            label: "Allowed",
            allowed: true,
        };
        let waiting = AccessControl::Status {
            label: "Waiting",
            allowed: false,
        };
        let notice = self.notice.map(|notice| match notice {
            RecoveryNotice::Resetting => {
                (CaptionKind::Waiting, format!("Resetting {name}\u{2026}"))
            }
            RecoveryNotice::ResetFailed => (
                CaptionKind::Error,
                format!("Couldn\u{2019}t reset {name}. Try again."),
            ),
            RecoveryNotice::SettingsNotOpened => {
                (CaptionKind::Error, SETTINGS_NOT_OPENED.to_owned())
            }
        });

        let (control, (caption_kind, caption)) = match self.status {
            // A running reset owns the row until it reports, whatever the reads in between say,
            // failed reads included.
            _ if self.resetting() => (waiting, notice.unwrap_or(purpose)),
            _ if self.setup == PermissionSetupStatus::Removing => (
                waiting,
                (CaptionKind::Waiting, "Removing access\u{2026}".to_owned()),
            ),
            PermissionAccessStatus::Authorization(Authorization::Granted) if managed => {
                let failure = match self.setup {
                    PermissionSetupStatus::Failed(PermissionSetupFailure::AccessNotRemoved) => {
                        Some((CaptionKind::Error, access_not_changed(name)))
                    }
                    PermissionSetupStatus::Failed(PermissionSetupFailure::ChangeNotShown) => {
                        Some((CaptionKind::Error, SETTINGS_NOT_OPENED.to_owned()))
                    }
                    _ => None,
                };
                let (action, reach) = match self.access.accessibility_scope() {
                    Some(AccessibilityScope::AllApps) => (
                        AccessAction::Manage,
                        "Terminal programs can control every app on this Mac.",
                    ),
                    Some(AccessibilityScope::ChosenApps { .. }) => (
                        AccessAction::Manage,
                        "Terminal programs can use the apps you chose.",
                    ),
                    // A Core from before macOS 27.3 doesn't report it.
                    None => (
                        AccessAction::OpenSettings,
                        "Update SpaceTerm Core to manage App control here.",
                    ),
                };
                (
                    AccessControl::Action(action),
                    notice
                        .or(failure)
                        .unwrap_or((CaptionKind::Guidance, reach.to_owned())),
                )
            }
            PermissionAccessStatus::Authorization(Authorization::Granted) => {
                (allowed, notice.unwrap_or(purpose))
            }
            PermissionAccessStatus::Authorization(Authorization::NotGranted) => match self.setup {
                PermissionSetupStatus::Running => (
                    AccessControl::Action(AccessAction::Cancel),
                    (
                        CaptionKind::Waiting,
                        "Continue in System Settings.".to_owned(),
                    ),
                ),
                PermissionSetupStatus::Unfinished => (
                    AccessControl::Action(AccessAction::Continue),
                    notice.unwrap_or((
                        CaptionKind::Guidance,
                        "Setup isn\u{2019}t finished. Pick up where you left off.".to_owned(),
                    )),
                ),
                status => {
                    let failure = match status {
                        PermissionSetupStatus::Failed(
                            PermissionSetupFailure::SettingsUnavailable,
                        ) => Some((CaptionKind::Error, open_failed(application, pane))),
                        PermissionSetupStatus::Failed(PermissionSetupFailure::SettingsNotShown) => {
                            Some((
                                CaptionKind::Error,
                                "Couldn\u{2019}t open System Settings. Choose Allow\u{2026} to try again."
                                    .to_owned(),
                            ))
                        }
                        PermissionSetupStatus::Failed(PermissionSetupFailure::AccessNotRemoved) => {
                            Some((
                                CaptionKind::Error,
                                access_not_changed(name),
                            ))
                        }
                        _ => None,
                    };
                    (
                        AccessControl::Action(AccessAction::Allow),
                        notice.or(failure).unwrap_or(purpose),
                    )
                }
            },
            PermissionAccessStatus::Failed(error) => (
                AccessControl::Action(AccessAction::CheckAgain),
                (
                    CaptionKind::Error,
                    match error {
                        PermissionAccessError::PlatformUnavailable => {
                            format!("Couldn\u{2019}t check {name} access.")
                        }
                        PermissionAccessError::PlatformRejected => {
                            format!("{name} access check failed.")
                        }
                    },
                ),
            ),
        };
        AccessPresentation {
            control,
            caption: caption.into(),
            caption_kind,
            resettable: self.status
                == PermissionAccessStatus::Authorization(Authorization::Granted)
                && !managed
                && self.can_reset(),
        }
    }
}

fn read(access: &dyn PermissionAccess, permission: SystemPermission) -> PermissionAccessStatus {
    match access.authorization(permission) {
        Ok(authorization) => PermissionAccessStatus::Authorization(authorization),
        Err(error) => PermissionAccessStatus::Failed(error),
    }
}

const SETTINGS_NOT_OPENED: &str = "Couldn\u{2019}t open System Settings. Try again.";

fn access_not_changed(name: &str) -> String {
    format!("Couldn\u{2019}t change {name}. Try again.")
}

fn open_failed(application: &str, pane: &str) -> String {
    format!("Open System Settings and allow {application} in Privacy & Security > {pane}.")
}

/// Keeps the rows current with authorization changes the system reports while the window is open. A
/// read can return a cached value until the system reports the change.
pub(super) struct PermissionAccessChanges {
    _subscription: Box<dyn PermissionAccessSubscription>,
    _refresh: Task<()>,
}

impl PermissionAccessChanges {
    pub(super) fn observe(
        access: &Rc<dyn PermissionAccess>,
        cx: &mut Context<SettingsWindow>,
    ) -> Option<Self> {
        let observation = access.observe()?;
        let changed = observation.changed;
        let refresh = cx.spawn(async move |settings, cx| {
            while changed.recv().await.is_ok() {
                while changed.try_recv().is_ok() {}
                // One server report holds every System Permission, so a change also refreshes the
                // microphone and camera rows.
                let refreshed = settings.update(cx, |settings, cx| {
                    settings.refresh_permission_access(cx);
                    settings.refresh_capture_access(cx);
                });
                if refreshed.is_err() {
                    break;
                }
            }
        });
        Some(Self {
            _subscription: observation.subscription,
            _refresh: refresh,
        })
    }
}

/// Both System Permission rows and the Permission Setup they start.
pub(super) struct PermissionAccessRows {
    screen_recording: PermissionAccessRow,
    accessibility: PermissionAccessRow,
    setup: Entity<PermissionSetup>,
}

impl PermissionAccessRows {
    pub(super) fn new(
        access: Rc<dyn PermissionAccess>,
        setup: Entity<PermissionSetup>,
        cx: &App,
    ) -> Self {
        let status = |permission| setup.read(cx).status(permission);
        Self {
            screen_recording: PermissionAccessRow::new(
                SystemPermission::ScreenRecording,
                access.clone(),
                status(SystemPermission::ScreenRecording),
            ),
            accessibility: PermissionAccessRow::new(
                SystemPermission::Accessibility,
                access,
                status(SystemPermission::Accessibility),
            ),
            setup,
        }
    }

    /// What System Settings calls the Accessibility permission on the running system.
    pub(super) fn naming(&self) -> AccessibilityNaming {
        self.accessibility.naming()
    }

    pub(super) fn setup(&self) -> &Entity<PermissionSetup> {
        &self.setup
    }

    /// Which apps App control reaches, while it is on from macOS 27.3.
    pub(super) fn accessibility_scope(&self, cx: &App) -> Option<AccessibilityScope> {
        self.setup.read(cx).accessibility_scope()
    }

    /// Reads each permission's setup and authorization after the Permission Setup changed.
    pub(super) fn synchronize_setup(&mut self, cx: &App) {
        let setup = self.setup.clone();
        let setup = setup.read(cx);
        for permission in [
            SystemPermission::ScreenRecording,
            SystemPermission::Accessibility,
        ] {
            let row = self.row_mut(permission);
            row.setup = setup.status(permission);
            row.refresh();
        }
    }

    pub(super) fn row(&self, permission: SystemPermission) -> &PermissionAccessRow {
        match permission {
            SystemPermission::ScreenRecording => &self.screen_recording,
            SystemPermission::Accessibility => &self.accessibility,
        }
    }

    fn row_mut(&mut self, permission: SystemPermission) -> &mut PermissionAccessRow {
        match permission {
            SystemPermission::ScreenRecording => &mut self.screen_recording,
            SystemPermission::Accessibility => &mut self.accessibility,
        }
    }

    pub(super) fn refresh(&mut self) {
        self.screen_recording.refresh();
        self.accessibility.refresh();
    }
}

impl SettingsWindow {
    /// Starts a Permission Setup of one permission. The setup reports its progress back to the
    /// row through its own notifications.
    pub(super) fn set_up_permission(
        &mut self,
        permission: SystemPermission,
        cx: &mut Context<Self>,
    ) {
        let row = self.permission_access.row_mut(permission);
        if row.status != PermissionAccessStatus::Authorization(PermissionAuthorization::NotGranted)
            || row.resetting()
        {
            return;
        }
        row.notice = None;
        self.permission_access
            .setup
            .update(cx, |setup, cx| setup.start(&[permission], cx));
        cx.notify();
    }

    /// Opens the list that holds an allowed permission SpaceTerm can't manage.
    pub(super) fn open_permission_settings(
        &mut self,
        permission: SystemPermission,
        cx: &mut Context<Self>,
    ) {
        let row = self.permission_access.row_mut(permission);
        row.notice = row
            .access
            .open_settings(permission)
            .is_err()
            .then_some(RecoveryNotice::SettingsNotOpened);
        cx.notify();
    }

    pub(super) fn cancel_permission_setup(&mut self, cx: &mut Context<Self>) {
        self.permission_access
            .setup
            .update(cx, |setup, cx| setup.cancel(cx));
        cx.notify();
    }

    pub(super) fn refresh_permission_access(&mut self, cx: &mut Context<Self>) {
        self.permission_access.refresh();
        self.follow_app_control(cx);
        cx.notify();
    }

    /// Asks before resetting an allowed grant, because the reset removes access until the person
    /// allows it again.
    pub(super) fn confirm_permission_reset(
        &mut self,
        permission: SystemPermission,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let row = self.permission_access.row(permission);
        if !row.presentation().resettable {
            return;
        }
        let text = permission_text(permission);
        let name = row.copy().name;
        let application = row.holder_name();
        let title = format!("Reset {name}?");
        let owner = cx.weak_entity();
        let result = Alert::new(
            ModalId::new(text.reset_modal),
            title.clone(),
            title,
            format!("{application} loses {name} access, then System Settings opens so you can allow it again."),
            vec![
                ModalAction::new(
                    ResetDecision::Reset,
                    "Reset",
                    ModalActionRole::Affirmative,
                    text.reset_confirm,
                )
                .with_intent(ModalActionIntent::Destructive)
                .with_emphasis(ModalActionEmphasis::Prominent),
                ModalAction::new(
                    ResetDecision::Cancel,
                    "Cancel",
                    ModalActionRole::Cancel,
                    text.reset_cancel,
                ),
            ],
        )
        .detail(
            "If a program can\u{2019}t use it, quit and reopen the program first. Some programs use a helper app that needs its own permission.",
        )
        .present(window, cx, move |outcome, cx| {
            let AlertOutcome::Activated {
                action_id: ResetDecision::Reset,
                ..
            } = outcome
            else {
                return;
            };
            let _ = owner.update(cx, |settings, cx| settings.reset_permission(permission, cx));
        });
        if result.is_err() {
            eprintln!("failed to present the SpaceTerm permission reset alert");
        }
    }

    /// Runs a chosen reset, then allows the running application again. The native completion may
    /// run on any thread, so it sends the result through a channel to the foreground executor.
    pub(super) fn reset_permission(
        &mut self,
        permission: SystemPermission,
        cx: &mut Context<Self>,
    ) {
        let row = self.permission_access.row_mut(permission);
        if !row.can_reset() {
            return;
        }
        let access = Rc::clone(&row.access);
        let (sender, receiver) = async_channel::bounded(1);
        match access.reset(
            permission,
            Box::new(move |result| {
                let _ = sender.try_send(result);
            }),
        ) {
            Ok(()) => {
                row.notice = Some(RecoveryNotice::Resetting);
                row._reset = Some(cx.spawn(async move |settings, cx| {
                    let result = receiver.recv().await.ok();
                    let _ = settings.update(cx, |settings, cx| {
                        let reset = settings
                            .permission_access
                            .row_mut(permission)
                            .finish_reset(result);
                        if reset {
                            settings.set_up_permission(permission, cx);
                        }
                        cx.notify();
                    });
                }));
            }
            Err(_) => row.notice = Some(RecoveryNotice::ResetFailed),
        }
        cx.notify();
    }

    /// The row's one trailing control: its next step, or its state.
    pub(super) fn render_permission_access(
        &mut self,
        permission: SystemPermission,
        appearance: &ChromeAppearance,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let control = self
            .permission_access
            .row(permission)
            .presentation()
            .control;
        let owner = cx.weak_entity();
        access_row::render_control(
            &permission_text(permission).row,
            control,
            appearance,
            move |action, window, cx| {
                let _ = owner.update(cx, |settings, cx| match action {
                    AccessAction::Allow | AccessAction::Continue => {
                        settings.set_up_permission(permission, cx);
                    }
                    AccessAction::Manage => settings.open_app_control(window, cx),
                    AccessAction::Cancel => settings.cancel_permission_setup(cx),
                    AccessAction::CheckAgain => settings.refresh_permission_access(cx),
                    AccessAction::OpenSettings => settings.open_permission_settings(permission, cx),
                });
            },
        )
    }
}

#[cfg(test)]
#[path = "permission_access_tests.rs"]
pub(super) mod tests;
