//! Permission Setup: one guided pass through System Settings that turns on the server's entry in a
//! privacy list. A setup starts only on request, and closing System Settings ends it.
//!
//! Up to macOS 27.2 the guide docks on the list and offers a bundle to drag. From macOS 27.3 the
//! lists take no drag, so [`steps`] shows numbered steps beside the window instead.

mod confirm;
mod guide;
mod placement;
mod steps;
#[cfg(test)]
mod tests;

use std::collections::VecDeque;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{App, AppContext as _, Bounds, Context, DisplayId, Entity, Pixels, Task};

use crate::platform::permission_access::{
    AccessibilityNaming, AccessibilityScope, AllowedApp, PermissionAccess,
    PermissionAccessSubscription, PermissionAuthorization, PermissionHolder,
    PermissionSetupPreparation, PermissionSetupReadiness, SystemPermission,
};
use crate::platform::setup_guide_host::{ApplicationBundle, SetupGuideHost, SystemSettingsWindow};

pub(crate) use confirm::{SwitchDecision, switch_alert};
pub(crate) use guide::SetupGuide;
pub(crate) use steps::{AppAccess, SetupTask};
use steps::{MissingHolder, StepGuide};

/// How often the guide follows System Settings' window, which a person can move at any time.
const TRACKING_INTERVAL: Duration = Duration::from_millis(33);
/// How often the setup looks for System Settings while it is covered, when no guide follows it.
const COVERED_TRACKING_INTERVAL: Duration = Duration::from_millis(250);
/// How long System Settings may keep showing the previous list after it is asked for another.
/// The guide waits this long after opening a list, so it never points at the wrong one.
const OPENING_SETTLE: Duration = Duration::from_millis(250);
/// How many tracking intervals in front pass between authorization reads, about once a second.
/// System Settings reports no Screen Recording change.
const AUTHORIZATION_INTERVALS: u32 = 30;
/// How often the setup looks for the system's own message about recording the screen, how long
/// that message may take to show, and how long System Settings may take to come forward once the
/// person answered it. Without System Settings by then, the person chose Deny.
const MESSAGE_INTERVAL: Duration = Duration::from_millis(100);
const MESSAGE_TIMEOUT: Duration = Duration::from_secs(2);
const MESSAGE_ANSWER_TIMEOUT: Duration = Duration::from_secs(3);
/// How long System Settings may take to come forward before the setup reports it did not.
const OPENING_TIMEOUT: Duration = Duration::from_secs(10);

/// How SpaceTerm names one permission and the System Settings list that holds it.
pub(crate) struct PermissionCopy {
    /// The permission's name in running text.
    pub(crate) name: &'static str,
    /// The System Settings list that holds the grant.
    pub(crate) pane: &'static str,
    /// What a terminal program does with the grant.
    pub(crate) purpose: &'static str,
}

/// Names `permission` as System Settings does under `naming`.
pub(crate) const fn permission_copy(
    permission: SystemPermission,
    naming: AccessibilityNaming,
) -> &'static PermissionCopy {
    match (permission, naming) {
        (SystemPermission::ScreenRecording, _) => &PermissionCopy {
            name: "Screen Recording",
            pane: "Screen & System Audio Recording",
            purpose: "take screenshots",
        },
        (SystemPermission::Accessibility, AccessibilityNaming::Accessibility) => &PermissionCopy {
            name: "Accessibility",
            pane: "Accessibility",
            purpose: "click and type in other apps",
        },
        (SystemPermission::Accessibility, AccessibilityNaming::DeviceControl) => &PermissionCopy {
            name: "Device Control",
            pane: "Device Control and Data Access",
            purpose: "click and type in other apps",
        },
        (SystemPermission::Accessibility, AccessibilityNaming::ProtectionOverride) => {
            &PermissionCopy {
                name: "App control",
                pane: "System & App Protection Override",
                purpose: "read and use other apps",
            }
        }
    }
}

/// The entry System Settings lists a server's grants under, as running text names it.
pub(crate) fn holder_name(holder: PermissionHolder) -> String {
    match holder {
        PermissionHolder::Core { name, .. } => name,
        PermissionHolder::Launcher => format!(
            "the app that started {}",
            crate::application_identity::ApplicationIdentity::current().display_name()
        ),
    }
}

/// Where one permission's setup stands, as Settings presents it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PermissionSetupStatus {
    Idle,
    /// The permission is being set up now or is next in the running setup.
    Running,
    /// SpaceTerm is removing App control, for good or to change its level, so no other change to it
    /// starts.
    Removing,
    /// The latest setup of the permission ended without reaching the guide.
    Failed(PermissionSetupFailure),
    /// The person left the latest setup before the permission was granted, from macOS 27.3.
    Unfinished,
}

/// Why a setup ended before the guide could help.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PermissionSetupFailure {
    /// System Settings could not be opened.
    SettingsUnavailable,
    /// System Settings did not come forward in time.
    SettingsNotShown,
    /// The access a person wanted to remove or replace could not be removed, so it stands as it was.
    AccessNotRemoved,
    /// System Settings did not open for a change to the apps App control reaches.
    ChangeNotShown,
}

/// One permission's progress through a running setup.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SetupStep {
    /// Verifying the authorization and clearing a stale entry.
    Preparing,
    /// The system may show its own message about recording the screen, whose answer opens System
    /// Settings, from macOS 27.3.
    Asking,
    /// System Settings was asked for the permission's list and has not come forward yet.
    Opening,
    /// The guide waits on System Settings for the person to drag in or turn on the entry.
    Guiding,
    /// Tools started now receive the permission.
    Granted,
}

/// What the Setup Guide shows.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct GuidePresentation {
    pub(crate) permission: SystemPermission,
    pub(crate) granted: bool,
    /// Whether the setup removed the holder's earlier entry, so the guide says why the list no
    /// longer holds it.
    pub(crate) cleared: bool,
    /// Whether the server listed its entry turned off at the person's request, so the guide names
    /// the entry to turn on.
    pub(crate) listed: bool,
    /// The permission set up after this one, when the setup holds another.
    pub(crate) next: Option<SystemPermission>,
    pub(crate) naming: AccessibilityNaming,
    /// The numbered steps shown instead of a bundle to drag, from macOS 27.3.
    pub(crate) steps: Option<StepGuide>,
}

/// Takes the person back to where they began a change to App control.
pub(crate) type Returning = Box<dyn FnOnce(&mut App)>;

/// Owns the one running setup and the Setup Guide window it presents.
pub(crate) struct PermissionSetup {
    access: Rc<dyn PermissionAccess>,
    host: Arc<dyn SetupGuideHost>,
    run: Option<SetupRun>,
    /// The latest failure of each permission's setup, cleared when its next setup starts.
    failures: Vec<(SystemPermission, PermissionSetupFailure)>,
    /// The permissions whose latest setup the person left before the grant, from macOS 27.3, with
    /// the apps they chose for App control.
    unfinished: Vec<(SystemPermission, AppAccess)>,
    /// The running removal of App control, which outlives a setup that waits for it.
    removal: Option<Task<()>>,
    /// Notifies this setup's observers of authorization changes, from the first
    /// [`PermissionSetup::watch_authorization`] on.
    watch: Option<(Box<dyn PermissionAccessSubscription>, Task<()>)>,
}

struct SetupRun {
    permission: SystemPermission,
    queued: VecDeque<SystemPermission>,
    /// How many permissions this run already set up, so the guide counts them.
    completed: usize,
    task: SetupTask,
    /// Which apps the steps lead to allow, as the person chose in the guide.
    app_access: AppAccess,
    /// The help shown while System Settings does not offer the holder.
    missing: Option<MissingHolder>,
    step: SetupStep,
    /// Whether preparing the current permission removed the holder's earlier entry.
    cleared: bool,
    /// Whether the server listed the current permission's entry turned off at the person's
    /// request.
    listed: bool,
    /// The current permission's listing request, until the server answers.
    _listing: Option<Task<()>>,
    guide: Option<GuideWindow>,
    /// The holder's bundle that the guide offers to drag, looked up once for each path the
    /// server reports.
    bundle: Option<(PathBuf, Option<ApplicationBundle>)>,
    /// Where Back to SpaceTerm leads while App control is on.
    returning: Option<Returning>,
    /// Tracking intervals with System Settings in front.
    intervals: u32,
    /// When System Settings was last asked for a list.
    opened_at: Instant,
    /// Whether System Settings was open before the system's message, so it can come forward on
    /// another list and SpaceTerm then opens the right one.
    reopens: bool,
    /// The current permission's preparation. Ending the setup drops it, which cancels a reset it
    /// has not begun.
    _preparation: Option<PermissionSetupPreparation>,
    /// Waits for the current step: the preparation's result or the opening timeout.
    _step: Option<Task<()>>,
    _tracking: Task<()>,
    _changes: Option<(Box<dyn PermissionAccessSubscription>, Task<()>)>,
}

struct GuideWindow {
    /// The guide's window, or None while GPUI opens it.
    handle: Option<gpui::WindowHandle<SetupGuide>>,
    display: DisplayId,
    bounds: Bounds<Pixels>,
}

impl GuideWindow {
    /// Whether the window is still open. GPUI refuses an update while the window handles an
    /// event, so a refused update alone does not mean the window closed.
    fn is_open(&self, cx: &App) -> bool {
        self.handle.is_some_and(|handle| {
            cx.windows()
                .iter()
                .any(|window| window.window_id() == handle.window_id())
        })
    }
}

impl PermissionSetup {
    /// Creates the application's one Permission Setup, which the composition hands to Settings
    /// and every Pane.
    pub(crate) fn create(
        access: Rc<dyn PermissionAccess>,
        host: Arc<dyn SetupGuideHost>,
        cx: &mut App,
    ) -> Entity<Self> {
        cx.new(|_| Self::new(access, host))
    }

    /// What System Settings calls the Accessibility permission, as the server reports it.
    fn naming(&self) -> AccessibilityNaming {
        self.access.accessibility_naming()
    }

    fn new(access: Rc<dyn PermissionAccess>, host: Arc<dyn SetupGuideHost>) -> Self {
        Self {
            access,
            host,
            run: None,
            failures: Vec::new(),
            unfinished: Vec::new(),
            removal: None,
            watch: None,
        }
    }

    /// Notifies this setup's observers whenever an authorization may have changed, so a Pane
    /// waiting on a Permission Request reads again and withdraws or renews its offer.
    pub(crate) fn watch_authorization(&mut self, cx: &mut Context<Self>) {
        if self.watch.is_some() {
            return;
        }
        self.watch = self.access.observe().map(|observation| {
            let changed = observation.changed;
            let task = cx.spawn(async move |setup, cx| {
                while changed.recv().await.is_ok() {
                    while changed.try_recv().is_ok() {}
                    let settled = setup.update(cx, |setup, cx| {
                        setup.retire_settled();
                        cx.notify();
                    });
                    if settled.is_err() {
                        break;
                    }
                }
            });
            (observation.subscription, task)
        });
    }

    /// Forgets how earlier setups ended once macOS granted their permission, or once the access a
    /// failed change was about is gone. Neither says anything about a later setup.
    fn retire_settled(&mut self) {
        if !self.guides_with_steps() {
            return;
        }
        let access = Rc::clone(&self.access);
        let stands = |permission: &SystemPermission, granted| {
            access
                .authorization(*permission)
                .is_ok_and(|authorization| {
                    (authorization == PermissionAuthorization::Granted) == granted
                })
        };
        self.unfinished
            .retain(|(permission, _)| !stands(permission, true));
        self.failures.retain(|(permission, failure)| {
            let needs_access = matches!(
                failure,
                PermissionSetupFailure::AccessNotRemoved | PermissionSetupFailure::ChangeNotShown
            );
            !stands(permission, !needs_access)
        });
    }

    pub(crate) fn status(&self, permission: SystemPermission) -> PermissionSetupStatus {
        if permission == SystemPermission::Accessibility && self.removal.is_some() {
            return PermissionSetupStatus::Removing;
        }
        if self
            .run
            .as_ref()
            .is_some_and(|run| run.permission == permission || run.queued.contains(&permission))
        {
            return PermissionSetupStatus::Running;
        }
        let failure = self
            .failures
            .iter()
            .find(|(failed, _)| *failed == permission);
        match failure {
            Some((_, failure)) => PermissionSetupStatus::Failed(*failure),
            None if self.unfinished.iter().any(|(left, _)| *left == permission) => {
                PermissionSetupStatus::Unfinished
            }
            None => PermissionSetupStatus::Idle,
        }
    }

    /// Whether this system sets permissions up through numbered steps, from macOS 27.3.
    pub(crate) fn guides_with_steps(&self) -> bool {
        self.naming() == AccessibilityNaming::ProtectionOverride
    }

    /// Which apps the Accessibility permission reaches, while it is granted from macOS 27.3.
    pub(crate) fn accessibility_scope(&self) -> Option<AccessibilityScope> {
        self.access.accessibility_scope()
    }

    /// Lists the chosen apps macOS allows at any time. `None` when they can't be read.
    pub(crate) fn allowed_apps(&self, cx: &App) -> Task<Option<Vec<AllowedApp>>> {
        let (sender, receiver) = async_channel::bounded(1);
        let started = self.access.allowed_apps(Box::new(move |apps| {
            let _ = sender.try_send(apps);
        }));
        cx.background_spawn(async move {
            started.ok()?;
            receiver.recv().await.ok()?.ok()
        })
    }

    /// Whether App control is on for chosen apps only.
    pub(crate) fn reaches_chosen_apps(&self) -> bool {
        matches!(
            self.accessibility_scope(),
            Some(AccessibilityScope::ChosenApps { .. })
        )
    }

    /// Whether macOS reported App control as off.
    pub(crate) fn app_control_is_off(&self) -> bool {
        self.access.has_report()
            && self.access.authorization(SystemPermission::Accessibility)
                == Ok(PermissionAuthorization::NotGranted)
    }

    /// Whether SpaceTerm can remove the grant itself, which changing its level needs.
    pub(crate) fn can_replace_access(&self) -> bool {
        self.removal.is_none() && self.access.can_reset()
    }

    /// What System Settings lists the grants under.
    pub(crate) fn holder_name(&self) -> String {
        holder_name(self.access.holder())
    }

    /// The icon of the application at `path`, which the server reported as allowed.
    pub(crate) fn application_icon(&self, path: &std::path::Path) -> Option<Arc<gpui::Image>> {
        self.host.application_bundle(path).map(|bundle| bundle.icon)
    }

    /// The permissions among `permissions` that a tool started now would not receive, in order.
    pub(crate) fn ungranted(&self, permissions: &[SystemPermission]) -> Vec<SystemPermission> {
        permissions
            .iter()
            .copied()
            .filter(|permission| {
                self.access.authorization(*permission) != Ok(PermissionAuthorization::Granted)
            })
            .collect()
    }

    pub(crate) fn current(&self) -> Option<(SystemPermission, SetupStep)> {
        self.run.as_ref().map(|run| (run.permission, run.step))
    }

    /// Sets up each permission in order. A running setup takes the permissions it does not hold
    /// yet and brings System Settings forward again.
    pub(crate) fn start(&mut self, permissions: &[SystemPermission], cx: &mut Context<Self>) {
        // Changing a granted permission has no grant to wait for, so a setup replaces it.
        if self
            .run
            .as_ref()
            .is_some_and(|run| run.task != SetupTask::Allow)
        {
            self.finish(cx);
        }
        let mut requested = VecDeque::new();
        for permission in permissions {
            if !requested.contains(permission)
                && self.status(*permission) != PermissionSetupStatus::Removing
            {
                requested.push_back(*permission);
            }
        }
        // A setup the person left resumes the level they chose.
        let resumed = self
            .unfinished
            .iter()
            .find(|(left, _)| *left == SystemPermission::Accessibility && requested.contains(left))
            .map(|(_, app_access)| *app_access);
        for permission in &requested {
            self.forget(*permission);
        }
        if let Some(run) = &mut self.run {
            run.app_access = resumed.unwrap_or(run.app_access);
            // A permission asked for again after its grant, as a reset asks, starts over. Its
            // guide would otherwise keep reporting the grant the reset removed.
            let restart = run.step == SetupStep::Granted && requested.contains(&run.permission);
            for permission in requested {
                if permission != run.permission && !run.queued.contains(&permission) {
                    run.queued.push_back(permission);
                }
            }
            match run.step {
                SetupStep::Granted if restart => {
                    self.dismiss_guide(cx);
                    self.prepare(cx);
                    cx.notify();
                    return;
                }
                SetupStep::Opening | SetupStep::Guiding => {
                    let _ = self.access.open_settings(run.permission);
                }
                // The person asked for more after a grant, so the setup moves on rather than
                // waiting for Continue in a guide that may be hidden.
                SetupStep::Granted if !run.queued.is_empty() => {
                    self.advance(cx);
                    return;
                }
                SetupStep::Preparing | SetupStep::Asking | SetupStep::Granted => {}
            }
            self.present(cx);
            cx.notify();
            return;
        }
        let Some(permission) = requested.pop_front() else {
            return;
        };
        self.begin(
            permission,
            requested,
            SetupTask::Allow,
            resumed.unwrap_or_default(),
            cx,
        );
        self.prepare(cx);
        cx.notify();
    }

    /// Guides the person through a change to App control that is already granted, from macOS 27.3.
    pub(crate) fn change(
        &mut self,
        task: SetupTask,
        returning: Option<Returning>,
        cx: &mut Context<Self>,
    ) {
        const PERMISSION: SystemPermission = SystemPermission::Accessibility;
        if self.removal.is_some() {
            return;
        }
        self.finish(cx);
        self.forget(PERMISSION);
        self.begin(PERMISSION, VecDeque::new(), task, AppAccess::default(), cx);
        if let Some(run) = &mut self.run {
            run.returning = returning;
        }
        self.open(cx);
        cx.notify();
    }

    /// Turns App control off, and leaves it off. The person confirmed the removal.
    pub(crate) fn remove_access(&mut self, cx: &mut Context<Self>) {
        if self.removal.is_none() {
            self.finish(cx);
            self.remove(None, cx);
        }
    }

    /// Removes App control, which System Settings cannot switch between chosen apps and all
    /// apps, then sets it up again for `app_access`. The person confirmed the removal.
    pub(crate) fn switch_access(
        &mut self,
        app_access: AppAccess,
        returning: Option<Returning>,
        cx: &mut Context<Self>,
    ) {
        if self.removal.is_some() {
            return;
        }
        self.finish(cx);
        self.begin(
            SystemPermission::Accessibility,
            VecDeque::new(),
            SetupTask::Allow,
            app_access,
            cx,
        );
        if let Some(run) = &mut self.run {
            run.returning = returning;
        }
        self.remove(Some(app_access), cx);
    }

    /// Removes App control. The setup that waits for the removal leads to `replacement`.
    fn remove(&mut self, replacement: Option<AppAccess>, cx: &mut Context<Self>) {
        const PERMISSION: SystemPermission = SystemPermission::Accessibility;
        self.forget(PERMISSION);
        let (sender, receiver) = async_channel::bounded(1);
        let started = self.access.reset(
            PERMISSION,
            Box::new(move |removed| {
                let _ = sender.try_send(removed);
            }),
        );
        self.removal = Some(cx.spawn(async move |setup, cx| {
            let removed =
                started.is_ok() && receiver.recv().await.is_ok_and(|removed| removed.is_ok());
            let _ = setup.update(cx, |setup, cx| {
                // A removal that failed in part can still have turned App control off.
                let removed = removed || setup.app_control_is_off();
                setup.removal = None;
                let waits = setup.current() == Some((PERMISSION, SetupStep::Preparing));
                match (removed, replacement) {
                    (true, Some(_)) if waits => setup.prepare(cx),
                    // The person left the setup before the removal finished.
                    (true, Some(app_access)) => {
                        setup.forget(PERMISSION);
                        setup.unfinished.push((PERMISSION, app_access));
                    }
                    (true, None) => {}
                    (false, _) => {
                        setup
                            .failures
                            .push((PERMISSION, PermissionSetupFailure::AccessNotRemoved));
                        if waits {
                            setup.finish(cx);
                        }
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Forgets how the latest setup of `permission` ended.
    fn forget(&mut self, permission: SystemPermission) {
        self.failures.retain(|(failed, _)| *failed != permission);
        self.unfinished.retain(|(left, _)| *left != permission);
    }

    /// Makes `permission` the running setup's first, and follows System Settings and
    /// authorization changes until it ends.
    fn begin(
        &mut self,
        permission: SystemPermission,
        queued: VecDeque<SystemPermission>,
        task: SetupTask,
        app_access: AppAccess,
        cx: &mut Context<Self>,
    ) {
        let changes = self.access.observe().map(|observation| {
            let changed = observation.changed;
            let task = cx.spawn(async move |setup, cx| {
                while changed.recv().await.is_ok() {
                    while changed.try_recv().is_ok() {}
                    if setup
                        .update(cx, |setup, cx| setup.read_authorization(cx))
                        .is_err()
                    {
                        break;
                    }
                }
            });
            (observation.subscription, task)
        });
        let host = Arc::clone(&self.host);
        let tracking = cx.spawn(async move |setup, cx| {
            let mut interval = TRACKING_INTERVAL;
            loop {
                cx.background_executor().timer(interval).await;
                let host = Arc::clone(&host);
                let located = cx
                    .background_spawn(async move { host.locate_system_settings() })
                    .await;
                match setup.update(cx, |setup, cx| setup.follow(located, cx)) {
                    Ok(next) => interval = next,
                    Err(_) => break,
                }
            }
        });
        self.run = Some(SetupRun {
            permission,
            queued,
            completed: 0,
            task,
            app_access,
            missing: None,
            step: SetupStep::Preparing,
            cleared: false,
            listed: false,
            _listing: None,
            guide: None,
            bundle: None,
            returning: None,
            intervals: 0,
            opened_at: cx.background_executor().now(),
            reopens: false,
            _preparation: None,
            _step: None,
            _tracking: tracking,
            _changes: changes,
        });
    }

    /// Ends the running setup and closes the guide. System Settings stays as the person left it.
    pub(crate) fn cancel(&mut self, cx: &mut Context<Self>) {
        self.finish(cx);
    }

    /// Ends the running setup and returns the person to SpaceTerm, where they began a change that
    /// left App control on.
    pub(crate) fn leave(&mut self, cx: &mut Context<Self>) {
        let returning = self.run.as_mut().and_then(|run| run.returning.take());
        self.finish(cx);
        cx.activate(true);
        if let Some(returning) = returning
            && self
                .ungranted(&[SystemPermission::Accessibility])
                .is_empty()
        {
            cx.defer(returning);
        }
    }

    /// Shows the steps that lead to `app_access`.
    pub(crate) fn choose_access(&mut self, app_access: AppAccess, cx: &mut Context<Self>) {
        self.update_guide(|run| run.app_access = app_access, cx);
    }

    /// Shows help for a holder System Settings does not offer, or the steps again.
    pub(crate) fn show_missing(&mut self, missing: Option<MissingHolder>, cx: &mut Context<Self>) {
        self.update_guide(|run| run.missing = missing, cx);
    }

    fn update_guide(&mut self, change: impl FnOnce(&mut SetupRun), cx: &mut Context<Self>) {
        if let Some(run) = &mut self.run {
            change(run);
            self.present(cx);
            cx.notify();
        }
    }

    /// Asks macOS for the permission again, so System Settings offers its holder, then reopens the
    /// list, which an open page does not refresh.
    pub(crate) fn ask_again(&mut self, cx: &mut Context<Self>) {
        let Some(run) = &mut self.run else {
            return;
        };
        if run._listing.is_some() {
            return;
        }
        let permission = run.permission;
        let (sender, receiver) = async_channel::bounded(1);
        let started = self.access.request_listing(
            permission,
            Box::new(move |asked| {
                let _ = sender.try_send(asked);
            }),
        );
        run._listing = Some(cx.spawn(async move |setup, cx| {
            let asked = started.is_ok() && receiver.recv().await.is_ok_and(|asked| asked.is_ok());
            let reopens = setup
                .update(cx, |setup, cx| setup.asked_again(asked, cx))
                .unwrap_or(false);
            if reopens {
                cx.background_executor().timer(OPENING_SETTLE).await;
            }
            let _ = setup.update(cx, |setup, _| {
                if reopens {
                    let _ = setup.access.open_settings(permission);
                }
                if let Some(run) = &mut setup.run {
                    run._listing = None;
                }
            });
        }));
    }

    /// Says whether macOS was asked, while the guide still shows that help, and leaves the list so
    /// that it can open again. Returns whether it left.
    fn asked_again(&mut self, asked: bool, cx: &mut Context<Self>) -> bool {
        let Some(run) = &self.run else {
            return false;
        };
        let shown = run.step == SetupStep::Guiding
            && matches!(
                run.missing,
                Some(MissingHolder::AskAgain | MissingHolder::Asked | MissingHolder::AskFailed)
            );
        if !shown {
            return false;
        }
        let other = match run.permission {
            SystemPermission::ScreenRecording => SystemPermission::Accessibility,
            SystemPermission::Accessibility => SystemPermission::ScreenRecording,
        };
        self.show_missing(
            Some(if asked {
                MissingHolder::Asked
            } else {
                MissingHolder::AskFailed
            }),
            cx,
        );
        asked && self.access.open_settings(other).is_ok()
    }

    /// Copies where the holder's bundle lies, which a hidden folder keeps out of a file panel.
    pub(crate) fn copy_holder_path(&mut self, cx: &mut Context<Self>) {
        let PermissionHolder::Core {
            bundle: Some(path), ..
        } = self.access.holder()
        else {
            return;
        };
        if !self.access.accepts_added_path() {
            return;
        }
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(
            path.to_string_lossy().into_owned(),
        ));
        self.show_missing(Some(MissingHolder::PathCopied), cx);
    }

    /// Leaves the setup for the updates that a holder's path waits on.
    pub(crate) fn show_updates(&mut self, cx: &mut Context<Self>) {
        self.finish(cx);
        cx.activate(true);
        cx.defer(|cx| {
            super::settings_window::open_or_activate(
                Some(super::settings_window::SettingsSectionId::Updates),
                cx,
            );
        });
    }

    /// Ends a setup whose grant arrived and returns the person to SpaceTerm.
    pub(crate) fn done(&mut self, cx: &mut Context<Self>) {
        if self
            .current()
            .is_some_and(|(_, step)| step == SetupStep::Granted)
        {
            self.finish(cx);
            cx.activate(true);
        }
    }

    /// Asks the server to list its entry turned off, for a person who turns it on instead of
    /// dragging the bundle into the list.
    pub(crate) fn list_entry(&mut self, cx: &mut Context<Self>) {
        let Some(run) = &mut self.run else {
            return;
        };
        if run.step != SetupStep::Guiding || run.listed || run._listing.is_some() {
            return;
        }
        let permission = run.permission;
        let (sender, receiver) = async_channel::bounded(1);
        let started = self.access.request_listing(
            permission,
            Box::new(move |listed| {
                let _ = sender.try_send(listed);
            }),
        );
        if started.is_err() {
            return;
        }
        run._listing = Some(cx.spawn(async move |setup, cx| {
            let listed = receiver.recv().await.is_ok_and(|listed| listed.is_ok());
            let _ = setup.update(cx, |setup, cx| {
                let Some(run) = &mut setup.run else {
                    return;
                };
                if run.permission != permission {
                    return;
                }
                run._listing = None;
                run.listed = listed;
                setup.present(cx);
                cx.notify();
            });
        }));
    }

    /// Moves from a granted permission to the next one.
    pub(crate) fn continue_setup(&mut self, cx: &mut Context<Self>) {
        if self
            .current()
            .is_some_and(|(_, step)| step == SetupStep::Granted)
        {
            self.advance(cx);
        }
    }

    fn prepare(&mut self, cx: &mut Context<Self>) {
        let Some(run) = &mut self.run else {
            return;
        };
        run.step = SetupStep::Preparing;
        run.cleared = false;
        run.listed = false;
        run.missing = None;
        run._listing = None;
        let permission = run.permission;
        let (sender, receiver) = async_channel::bounded(1);
        let started = self
            .access
            .prepare_setup(
                permission,
                Box::new(move |readiness| {
                    let _ = sender.try_send(readiness);
                }),
            )
            .map(|preparation| run._preparation = Some(preparation));
        run._step = Some(cx.spawn(async move |setup, cx| {
            let readiness = match started {
                Ok(()) => receiver.recv().await.ok().and_then(Result::ok),
                Err(_) => None,
            };
            let _ = setup.update(cx, |setup, cx| setup.prepared(permission, readiness, cx));
        }));
    }

    /// A failed preparation leaves any existing entry in place, and the guide also explains how
    /// to turn one on.
    fn prepared(
        &mut self,
        permission: SystemPermission,
        readiness: Option<PermissionSetupReadiness>,
        cx: &mut Context<Self>,
    ) {
        if self.current() != Some((permission, SetupStep::Preparing)) {
            return;
        }
        match readiness {
            Some(PermissionSetupReadiness::AlreadyGranted) => self.advance(cx),
            Some(PermissionSetupReadiness::Ready { cleared }) => {
                if let Some(run) = &mut self.run {
                    run.cleared = cleared;
                }
                if permission == SystemPermission::ScreenRecording && self.guides_with_steps() {
                    self.await_message(cx);
                } else {
                    self.open(cx);
                }
            }
            None => self.open(cx),
        }
    }

    /// Lets the person answer the system's own message about recording the screen, which opens
    /// System Settings itself. SpaceTerm opens System Settings only when no message shows,
    /// because it would cover the message.
    fn await_message(&mut self, cx: &mut Context<Self>) {
        let Some(run) = &mut self.run else {
            return;
        };
        run.step = SetupStep::Asking;
        let host = Arc::clone(&self.host);
        // Ending the setup, and the guide once System Settings comes forward, drop this task.
        run._step = Some(cx.spawn(async move |setup, cx| {
            let executor = cx.background_executor().clone();
            let shows = || {
                let host = Arc::clone(&host);
                executor.spawn(async move { host.shows_permission_message() })
            };
            let locating = Arc::clone(&host);
            let settings_open =
                executor
                    .spawn(async move {
                        locating.locate_system_settings() != SystemSettingsWindow::Closed
                    })
                    .await;
            let asked = executor.now();
            while !shows().await {
                if executor.now().saturating_duration_since(asked) >= MESSAGE_TIMEOUT {
                    let _ = setup.update(cx, |setup, cx| setup.open(cx));
                    return;
                }
                executor.timer(MESSAGE_INTERVAL).await;
            }
            while shows().await {
                executor.timer(MESSAGE_INTERVAL).await;
            }
            let answered = setup.update(cx, |setup, cx| {
                if let Some(run) = &mut setup.run {
                    run.reopens = settings_open;
                    run.step = SetupStep::Opening;
                    run.opened_at = cx.background_executor().now();
                }
            });
            if answered.is_ok() {
                executor.timer(MESSAGE_ANSWER_TIMEOUT).await;
                let _ = setup.update(cx, |setup, cx| setup.finish(cx));
            }
        }));
        cx.notify();
    }

    fn open(&mut self, cx: &mut Context<Self>) {
        let Some(run) = &mut self.run else {
            return;
        };
        let permission = run.permission;
        if self.access.open_settings(permission).is_err() {
            self.fail(PermissionSetupFailure::SettingsUnavailable, cx);
            return;
        }
        run.step = SetupStep::Opening;
        run.opened_at = cx.background_executor().now();
        run._step = Some(cx.spawn(async move |setup, cx| {
            cx.background_executor().timer(OPENING_TIMEOUT).await;
            let _ = setup.update(cx, |setup, cx| {
                if setup.current() == Some((permission, SetupStep::Opening)) {
                    setup.fail(PermissionSetupFailure::SettingsNotShown, cx);
                }
            });
        }));
        cx.notify();
    }

    fn advance(&mut self, cx: &mut Context<Self>) {
        let Some(run) = &mut self.run else {
            return;
        };
        let Some(next) = run.queued.pop_front() else {
            self.finish(cx);
            return;
        };
        // A permission that was granted before the setup reached it is not counted.
        run.completed += usize::from(run.step == SetupStep::Granted);
        run.permission = next;
        // System Settings moves to the next list, so the guide waits until it comes forward.
        self.dismiss_guide(cx);
        self.prepare(cx);
        cx.notify();
    }

    fn fail(&mut self, failure: PermissionSetupFailure, cx: &mut Context<Self>) {
        if let Some(run) = &self.run {
            let failure = if run.task == SetupTask::Allow {
                failure
            } else {
                PermissionSetupFailure::ChangeNotShown
            };
            self.failures
                .retain(|(failed, _)| *failed != run.permission);
            self.failures.push((run.permission, failure));
        }
        self.finish(cx);
    }

    fn finish(&mut self, cx: &mut Context<Self>) {
        self.dismiss_guide(cx);
        let Some(run) = self.run.take() else {
            return;
        };
        if self.guides_with_steps() && run.task == SetupTask::Allow {
            // A permission can be granted before its setup reaches the guide.
            let permissions = std::iter::once(run.permission)
                .chain(run.queued)
                .collect::<Vec<_>>();
            for permission in self.ungranted(&permissions) {
                self.unfinished.retain(|(left, _)| *left != permission);
                self.unfinished.push((permission, run.app_access));
            }
        }
        if self.guides_with_steps() {
            self.watch_authorization(cx);
        }
        cx.notify();
    }

    /// Follows System Settings' window and returns how long to wait before looking again.
    fn follow(&mut self, located: SystemSettingsWindow, cx: &mut Context<Self>) -> Duration {
        let now = cx.background_executor().now();
        let Some(run) = &mut self.run else {
            return COVERED_TRACKING_INTERVAL;
        };
        let frontmost = matches!(
            located,
            SystemSettingsWindow::Frontmost { .. } | SystemSettingsWindow::FrontmostBeside { .. }
        );
        if frontmost {
            run.intervals = run.intervals.wrapping_add(1);
        }
        // Authorization is read only while the person can change it in System Settings, and once
        // more as System Settings leaves the front, so a grant made just before is not missed.
        let read_due = if frontmost {
            run.intervals.is_multiple_of(AUTHORIZATION_INTERVALS)
        } else {
            run.guide.is_some()
        };
        let next = if frontmost || run.step == SetupStep::Opening {
            TRACKING_INTERVAL
        } else {
            COVERED_TRACKING_INTERVAL
        };
        if read_due {
            self.read_authorization(cx);
        }
        let Some(run) = &mut self.run else {
            return next;
        };
        match (run.step, located) {
            (SetupStep::Preparing | SetupStep::Asking, _) => {}
            // System Settings may still be launching or switching lists.
            (SetupStep::Opening, SystemSettingsWindow::Closed | SystemSettingsWindow::Covered) => {}
            (
                SetupStep::Opening,
                SystemSettingsWindow::Frontmost { .. }
                | SystemSettingsWindow::FrontmostBeside { .. },
            ) => {
                if std::mem::take(&mut run.reopens) {
                    self.open(cx);
                } else if now.saturating_duration_since(run.opened_at) >= OPENING_SETTLE {
                    run.step = SetupStep::Guiding;
                    run._step = None;
                    cx.notify();
                    self.present_guide(located, cx);
                }
            }
            (_, SystemSettingsWindow::Closed) => self.finish(cx),
            (_, SystemSettingsWindow::Covered) => self.dismiss_guide(cx),
            (
                _,
                SystemSettingsWindow::Frontmost { .. }
                | SystemSettingsWindow::FrontmostBeside { .. },
            ) => self.present_guide(located, cx),
        }
        next
    }

    /// Reads whether a tool started now receives the permission, and reports a grant. The numbered
    /// steps stay beside System Settings, where the person can also take the grant back, so they
    /// return when it is gone.
    fn read_authorization(&mut self, cx: &mut Context<Self>) {
        let stepped = self.guides_with_steps();
        let Some(run) = &mut self.run else {
            return;
        };
        if run.task != SetupTask::Allow {
            return;
        }
        let step = match run.step {
            SetupStep::Guiding => SetupStep::Granted,
            SetupStep::Granted if stepped => SetupStep::Guiding,
            _ => return,
        };
        let sought = if step == SetupStep::Granted {
            PermissionAuthorization::Granted
        } else {
            PermissionAuthorization::NotGranted
        };
        if self.access.authorization(run.permission) == Ok(sought) {
            run.step = step;
            run.missing = None;
            self.present(cx);
            cx.notify();
        }
    }

    fn presentation(&self) -> Option<GuidePresentation> {
        let run = self.run.as_ref()?;
        Some(GuidePresentation {
            permission: run.permission,
            granted: run.step == SetupStep::Granted,
            cleared: run.cleared,
            listed: run.listed,
            next: run.queued.front().copied(),
            naming: self.naming(),
            steps: self.guides_with_steps().then(|| StepGuide {
                position: run.completed + 1,
                total: run.completed + 1 + run.queued.len(),
                task: run.task.clone(),
                app_access: run.app_access,
                missing: run.missing,
                adds_by_path: self.access.accepts_added_path(),
                reached: self.accessibility_scope().map(|scope| match scope {
                    AccessibilityScope::ChosenApps { .. } => AppAccess::Selected,
                    AccessibilityScope::AllApps => AppAccess::All,
                }),
            }),
        })
    }

    /// Names `permission` as System Settings does on the running system.
    pub(crate) fn copy(&self, permission: SystemPermission) -> &'static PermissionCopy {
        permission_copy(permission, self.naming())
    }

    /// Shows the latest presentation in an open guide.
    fn present(&mut self, cx: &mut Context<Self>) {
        let Some(presentation) = self.presentation() else {
            return;
        };
        let Some(run) = &mut self.run else {
            return;
        };
        if let Some(guide) = &run.guide
            && let Some(handle) = guide.handle
        {
            let presented = handle.update(cx, |guide, _, cx| guide.present(presentation, cx));
            // A window busy with an event keeps its guide; the next tick presents again.
            if presented.is_err() && !guide.is_open(cx) {
                run.guide = None;
            }
        }
    }

    /// Docks the guide on System Settings' content column, or stands it beside the window when it
    /// shows steps, opening it when it is not open.
    fn present_guide(&mut self, located: SystemSettingsWindow, cx: &mut Context<Self>) {
        let (display, content, frames) = match located {
            SystemSettingsWindow::Frontmost { display, content } => (display, content, None),
            SystemSettingsWindow::FrontmostBeside { display, frames } => {
                (display, frames.content, Some(frames))
            }
            SystemSettingsWindow::Closed | SystemSettingsWindow::Covered => return,
        };
        let Some(visible) = cx
            .find_display(display)
            .map(|display| display.visible_bounds())
        else {
            self.dismiss_guide(cx);
            return;
        };
        let Some(presentation) = self.presentation() else {
            return;
        };
        let holder = self.access.holder();
        let Some(run) = &mut self.run else {
            return;
        };
        let bundle = match &holder {
            PermissionHolder::Core {
                bundle: Some(path), ..
            } => {
                if run
                    .bundle
                    .as_ref()
                    .is_none_or(|(looked_up, _)| looked_up != path)
                {
                    run.bundle = Some((path.clone(), self.host.application_bundle(path)));
                }
                run.bundle.as_ref().and_then(|(_, bundle)| bundle.clone())
            }
            _ => None,
        };
        let holder = holder_name(holder);
        let bounds = match frames.filter(|_| presentation.steps.is_some()) {
            Some(frames) => {
                // The guide measures its steps as it draws them.
                let height = run
                    .guide
                    .as_ref()
                    .and_then(|guide| guide.handle)
                    .and_then(|handle| handle.read(cx).ok())
                    .and_then(SetupGuide::measured_height)
                    .unwrap_or(steps::OPENING_HEIGHT);
                placement::place_beside(frames, visible, height)
            }
            None => {
                let height = guide::height(&presentation, bundle.is_some());
                placement::place_guide(content, visible, height)
            }
        };
        if let Some(guide) = &mut run.guide {
            // The guide still opening shows what the next interval presents.
            let Some(handle) = guide.handle else {
                return;
            };
            let moved = guide.display != display || guide.bounds != bounds;
            let presented = handle.update(cx, |view, window, cx| {
                if moved {
                    window.set_bounds(bounds, Some(display));
                }
                view.offer(holder.clone(), bundle.clone(), cx);
                view.present(presentation.clone(), cx);
            });
            if presented.is_ok() {
                guide.display = display;
                guide.bounds = bounds;
                return;
            }
            // A window busy with an event is still the guide; opening another would leave two.
            if guide.is_open(cx) {
                return;
            }
            run.guide = None;
        }
        let setup = cx.weak_entity();
        let host = Arc::clone(&self.host);
        run.guide = Some(GuideWindow {
            handle: None,
            display,
            bounds,
        });
        let opening = setup.clone();
        guide::open(
            display,
            bounds,
            presentation,
            holder,
            bundle,
            host,
            setup,
            cx,
            move |opened, cx| {
                let opened = opened.map(|handle| GuideWindow {
                    handle: Some(handle),
                    display,
                    bounds,
                });
                let handle = opened.as_ref().and_then(|guide| guide.handle);
                let adopted = opening.update(cx, |setup, cx| setup.adopt_guide(opened, cx));
                // A guide that opens after its setup ended or let it go closes at once.
                if let (Some(handle), Ok(false) | Err(_)) = (handle, adopted) {
                    let _ = handle.update(cx, |_, window, _| window.remove_window());
                }
            },
        );
    }

    /// Takes the guide that finished opening as the running setup's guide. Returns false when no
    /// setup waits for it, because the setup ended or dismissed the guide while it opened.
    fn adopt_guide(&mut self, opened: Option<GuideWindow>, cx: &mut Context<Self>) -> bool {
        let Some(run) = &mut self.run else {
            return false;
        };
        let Some(guide) = run.guide.as_mut().filter(|guide| guide.handle.is_none()) else {
            return false;
        };
        match opened {
            Some(opened) => {
                // The setup may have moved the guide while it opened.
                let (display, bounds) = (guide.display, guide.bounds);
                *guide = opened;
                if let Some(handle) = guide.handle
                    && (guide.display != display || guide.bounds != bounds)
                    && handle
                        .update(cx, |_, window, _| window.set_bounds(bounds, Some(display)))
                        .is_ok()
                {
                    guide.display = display;
                    guide.bounds = bounds;
                }
                self.present(cx);
                true
            }
            None => {
                run.guide = None;
                false
            }
        }
    }

    /// Closes the guide. A guide busy with an event closes once the event ends, so no guide
    /// outlives its setup.
    fn dismiss_guide(&mut self, cx: &mut Context<Self>) {
        let Some(guide) = self.run.as_mut().and_then(|run| run.guide.take()) else {
            return;
        };
        // A guide still opening closes once it opens, because no setup adopts it.
        let Some(handle) = guide.handle else {
            return;
        };
        let removed = handle.update(cx, |_, window, _| window.remove_window());
        if removed.is_err() && guide.is_open(cx) {
            cx.defer(move |cx| {
                let _ = handle.update(cx, |_, window, _| window.remove_window());
            });
        }
    }
}
