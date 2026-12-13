//! Permission Setup: one guided pass through System Settings that turns on the server's entry in a
//! privacy list. A setup starts only on request, and closing System Settings ends it.

mod guide;
mod placement;
#[cfg(test)]
mod tests;

use std::collections::VecDeque;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{App, AppContext as _, Bounds, Context, DisplayId, Entity, Pixels, Task};

use crate::platform::permission_access::{
    AccessibilityNaming, PermissionAccess, PermissionAccessSubscription, PermissionAuthorization,
    PermissionHolder, PermissionSetupPreparation, PermissionSetupReadiness, SystemPermission,
};
use crate::platform::setup_guide_host::{ApplicationBundle, SetupGuideHost, SystemSettingsWindow};

pub(crate) use guide::SetupGuide;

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
    }
}

/// The entry System Settings lists a server's grants under, as running text names it.
pub(crate) fn holder_name(holder: Option<PermissionHolder>) -> String {
    match holder {
        Some(PermissionHolder::Core { name, .. }) => name,
        Some(PermissionHolder::Launcher) | None => format!(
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
    /// The latest setup of the permission ended without reaching the guide.
    Failed(PermissionSetupFailure),
}

/// Why a setup ended before the guide could help.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PermissionSetupFailure {
    /// System Settings could not be opened.
    SettingsUnavailable,
    /// System Settings did not come forward in time.
    SettingsNotShown,
}

/// One permission's progress through a running setup.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SetupStep {
    /// Verifying the authorization and clearing a stale entry.
    Preparing,
    /// System Settings was asked for the permission's list and has not come forward yet.
    Opening,
    /// The guide waits on System Settings for the person to drag in or turn on the entry.
    Guiding,
    /// Tools started now receive the permission.
    Granted,
}

/// What the Setup Guide shows.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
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
}

/// Owns the one running setup and the Setup Guide window it presents.
pub(crate) struct PermissionSetup {
    access: Rc<dyn PermissionAccess>,
    host: Arc<dyn SetupGuideHost>,
    run: Option<SetupRun>,
    /// The latest failure of each permission's setup, cleared when its next setup starts.
    failures: Vec<(SystemPermission, PermissionSetupFailure)>,
    /// Notifies this setup's observers of authorization changes, from the first
    /// [`PermissionSetup::watch_authorization`] on.
    watch: Option<(Box<dyn PermissionAccessSubscription>, Task<()>)>,
}

struct SetupRun {
    permission: SystemPermission,
    queued: VecDeque<SystemPermission>,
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
    /// Tracking intervals with System Settings in front.
    intervals: u32,
    /// When System Settings was last asked for a list.
    opened_at: Instant,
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
                    if setup.update(cx, |_, cx| cx.notify()).is_err() {
                        break;
                    }
                }
            });
            (observation.subscription, task)
        });
    }

    pub(crate) fn status(&self, permission: SystemPermission) -> PermissionSetupStatus {
        if self
            .run
            .as_ref()
            .is_some_and(|run| run.permission == permission || run.queued.contains(&permission))
        {
            return PermissionSetupStatus::Running;
        }
        self.failures
            .iter()
            .find(|(failed, _)| *failed == permission)
            .map_or(PermissionSetupStatus::Idle, |(_, failure)| {
                PermissionSetupStatus::Failed(*failure)
            })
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
        let mut requested = VecDeque::new();
        for permission in permissions {
            if !requested.contains(permission) {
                requested.push_back(*permission);
            }
        }
        self.failures
            .retain(|(permission, _)| !requested.contains(permission));
        if let Some(run) = &mut self.run {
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
                SetupStep::Preparing | SetupStep::Granted => {}
            }
            self.present(cx);
            cx.notify();
            return;
        }
        let Some(permission) = requested.pop_front() else {
            return;
        };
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
            queued: requested,
            step: SetupStep::Preparing,
            cleared: false,
            listed: false,
            _listing: None,
            guide: None,
            bundle: None,
            intervals: 0,
            opened_at: cx.background_executor().now(),
            _preparation: None,
            _step: None,
            _tracking: tracking,
            _changes: changes,
        });
        self.prepare(cx);
        cx.notify();
    }

    /// Ends the running setup and closes the guide. System Settings stays as the person left it.
    pub(crate) fn cancel(&mut self, cx: &mut Context<Self>) {
        self.finish(cx);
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
                self.open(cx);
            }
            None => self.open(cx),
        }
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
        run.permission = next;
        // System Settings moves to the next list, so the guide waits until it comes forward.
        self.dismiss_guide(cx);
        self.prepare(cx);
        cx.notify();
    }

    fn fail(&mut self, failure: PermissionSetupFailure, cx: &mut Context<Self>) {
        if let Some((permission, _)) = self.current() {
            self.failures.retain(|(failed, _)| *failed != permission);
            self.failures.push((permission, failure));
        }
        self.finish(cx);
    }

    fn finish(&mut self, cx: &mut Context<Self>) {
        self.dismiss_guide(cx);
        if self.run.take().is_some() {
            cx.notify();
        }
    }

    /// Follows System Settings' window and returns how long to wait before looking again.
    fn follow(&mut self, located: SystemSettingsWindow, cx: &mut Context<Self>) -> Duration {
        let now = cx.background_executor().now();
        let Some(run) = &mut self.run else {
            return COVERED_TRACKING_INTERVAL;
        };
        let frontmost = matches!(located, SystemSettingsWindow::Frontmost { .. });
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
            (SetupStep::Preparing, _) => {}
            // System Settings may still be launching or switching lists.
            (SetupStep::Opening, SystemSettingsWindow::Closed | SystemSettingsWindow::Covered) => {}
            (SetupStep::Opening, SystemSettingsWindow::Frontmost { display, content }) => {
                if now.saturating_duration_since(run.opened_at) >= OPENING_SETTLE {
                    run.step = SetupStep::Guiding;
                    run._step = None;
                    cx.notify();
                    self.present_guide(display, content, cx);
                }
            }
            (_, SystemSettingsWindow::Closed) => self.finish(cx),
            (_, SystemSettingsWindow::Covered) => self.dismiss_guide(cx),
            (_, SystemSettingsWindow::Frontmost { display, content }) => {
                self.present_guide(display, content, cx);
            }
        }
        next
    }

    /// Reads whether a tool started now receives the permission, and reports a grant.
    fn read_authorization(&mut self, cx: &mut Context<Self>) {
        let Some(run) = &mut self.run else {
            return;
        };
        if run.step != SetupStep::Guiding {
            return;
        }
        if self.access.authorization(run.permission) == Ok(PermissionAuthorization::Granted) {
            run.step = SetupStep::Granted;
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

    /// Docks the guide on System Settings' content column, opening it when it is not open.
    fn present_guide(
        &mut self,
        display: DisplayId,
        content: Bounds<Pixels>,
        cx: &mut Context<Self>,
    ) {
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
        let holder = holder_name(Some(holder));
        let height = guide::height(presentation, bundle.is_some());
        let bounds = placement::place_guide(content, visible, height);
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
                view.present(presentation, cx);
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
