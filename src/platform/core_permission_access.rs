//! The desktop's view of this machine's System Permissions, which belong to its SpaceTerm Server.
//!
//! Programs in a Terminal Session inherit their server's grants, so the desktop reads and sets
//! them up by asking the server on this machine over its account-local service lane. It never asks
//! a paired server: those grants are set up only on their own machines. The desktop opens System
//! Settings itself, because macOS brings it forward only for the active application. Reads return the latest
//! report at once and refresh it in the background, and a refreshed report that differs signals
//! every observer, so a Settings row converges on what the server reports.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use spaceterm_core::CoreError;
use spaceterm_core::permissions::{
    self as core_permissions, DetailedPermissions, PermissionHolder, PermissionState,
    RequestOutcome,
};
use spaceterm_core::service::lane::{LaneReply, LaneRequest};

use super::capture_access::{
    CaptureAccess, CaptureAccessError, CaptureAuthorization, CaptureAuthorizationCompletion,
    CaptureDevice, CaptureResetCompletion,
};
use super::permission_access::{
    AccessibilityNaming, AccessibilityScope, AllowedAppsCompletion, PermissionAccess,
    PermissionAccessError, PermissionAccessObservation, PermissionAccessSubscription,
    PermissionAuthorization, PermissionListingCompletion, PermissionResetCompletion,
    PermissionSetupCompletion, PermissionSetupPreparation, PermissionSetupReadiness,
    SystemPermission,
};

/// A probe answers within three seconds, and the server's own tools within ten each.
const READ_LIMIT: Duration = Duration::from_secs(10);
const CHANGE_LIMIT: Duration = Duration::from_secs(30);
/// How often a waiting Permission Setup preparation checks whether its owner cancelled it.
const CANCEL_POLL: Duration = Duration::from_millis(20);
/// How long a capture prompt may stay unanswered before the request reports the state then.
const PROMPT_LIMIT: Duration = Duration::from_secs(600);

/// One request to the server on this machine.
pub(crate) trait PermissionLane: Send + Sync {
    /// Sends `request` over a fresh lane connection and returns the server's reply, which may be
    /// a lane error.
    fn call(&self, request: &LaneRequest, limit: Duration) -> Result<LaneReply, CoreError>;

    /// Reads every permission as `Permissions` or, when the lane has it, `DetailedPermissions`,
    /// with the allowed applications when `apps` asks for them.
    fn read(&self, _apps: bool, limit: Duration) -> Result<LaneReply, CoreError> {
        self.call(&LaneRequest::Permissions, limit)
    }
}

/// The lane of this identity's account-local server. Opening it never starts a server.
pub(crate) struct LocalPermissionLane {
    pub(crate) identity: &'static str,
}

impl PermissionLane for LocalPermissionLane {
    fn call(&self, request: &LaneRequest, limit: Duration) -> Result<LaneReply, CoreError> {
        spaceterm_core::MachineConnection::for_identity(self.identity)?
            .service_lane()?
            .session()?
            .request(request, Instant::now() + limit)
    }

    /// A Core that still runs an earlier version lacks the detailed report until it restarts.
    fn read(&self, apps: bool, limit: Duration) -> Result<LaneReply, CoreError> {
        let mut session = spaceterm_core::MachineConnection::for_identity(self.identity)?
            .service_lane()?
            .session()?;
        let detailed = LaneRequest::DetailedPermissions { apps };
        let request = if detailed.supported_at(session.selected()) {
            detailed
        } else {
            LaneRequest::Permissions
        };
        session.request(&request, Instant::now() + limit)
    }
}

/// Why the server did not answer with what was asked. Each names a classification only.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Failure {
    /// The server is unreachable, refused the caller or does not support the request.
    Unavailable,
    /// The system did not complete the operation.
    Rejected,
}

impl From<Failure> for PermissionAccessError {
    fn from(failure: Failure) -> Self {
        match failure {
            Failure::Unavailable => Self::PlatformUnavailable,
            Failure::Rejected => Self::PlatformRejected,
        }
    }
}

impl From<Failure> for CaptureAccessError {
    fn from(failure: Failure) -> Self {
        match failure {
            Failure::Unavailable => Self::PlatformUnavailable,
            Failure::Rejected => Self::PlatformRejected,
        }
    }
}

fn failure(reply: Result<LaneReply, CoreError>) -> Result<LaneReply, Failure> {
    match reply {
        Ok(LaneReply::Error { code }) if code == core_permissions::PERMISSION_FAILED => {
            Err(Failure::Rejected)
        }
        Ok(LaneReply::Error { .. }) | Err(_) => Err(Failure::Unavailable),
        Ok(reply) => Ok(reply),
    }
}

/// Opens a System Settings list, reporting whether the system accepted it.
pub(crate) type SettingsOpener = Box<dyn Fn(&'static str) -> bool>;

/// The server's System Permissions as the desktop presents them.
pub(crate) struct CorePermissionAccess {
    shared: Arc<Shared>,
    open: SettingsOpener,
    /// The holder System Settings lists before the first report arrives.
    expected_holder: PermissionHolder,
    /// Whether this macOS has System & App Protection Override. A Core from before macOS 27.3
    /// reports an earlier name for it.
    protection_override: bool,
    /// How often an unanswered capture request reads again.
    poll: Duration,
}

struct Shared {
    lane: Box<dyn PermissionLane>,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// The latest read, or `None` before the first one finished.
    latest: Option<Result<DetailedPermissions, Failure>>,
    /// Whether the last read came from a Core without the detailed report, which prepares a setup
    /// without asking macOS for the permission and refuses Finder metadata beside its bundle.
    earlier_core: bool,
    reading: bool,
    read_again: bool,
    subscribers: Vec<async_channel::Sender<()>>,
}

impl Shared {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn call(&self, request: &LaneRequest, limit: Duration) -> Result<LaneReply, Failure> {
        failure(self.lane.call(request, limit))
    }

    fn read(&self) -> Result<DetailedPermissions, Failure> {
        let reply = failure(self.lane.read(false, READ_LIMIT))?;
        self.lock().earlier_core = matches!(reply, LaneReply::Permissions(_));
        match reply {
            LaneReply::DetailedPermissions(detailed) => Ok(*detailed),
            LaneReply::Permissions(report) => Ok(DetailedPermissions {
                report,
                accessibility_scope: None,
            }),
            _ => Err(Failure::Unavailable),
        }
    }

    /// Keeps a read and signals every subscriber when it differs from the last one.
    fn record(&self, read: Result<DetailedPermissions, Failure>) {
        let mut state = self.lock();
        if state.latest.as_ref() != Some(&read) {
            state.latest = Some(read);
            state
                .subscribers
                .retain(|subscriber| !subscriber.is_closed());
            for subscriber in &state.subscribers {
                let _ = subscriber.try_send(());
            }
        }
    }

    /// Reads again in the background. A request made while one runs starts one more
    /// afterward, so the last report always follows the last request.
    fn refresh(this: &Arc<Self>) {
        {
            let mut state = this.lock();
            if state.reading {
                state.read_again = true;
                return;
            }
            state.reading = true;
        }
        let shared = Arc::clone(this);
        let spawned = std::thread::Builder::new()
            .name("spaceterm-permission-read".to_owned())
            .spawn(move || {
                loop {
                    let read = shared.read();
                    shared.record(read);
                    let mut state = shared.lock();
                    if !std::mem::take(&mut state.read_again) {
                        state.reading = false;
                        break;
                    }
                }
            });
        if spawned.is_err() {
            this.lock().reading = false;
        }
    }

    fn latest(&self) -> Option<Result<DetailedPermissions, Failure>> {
        self.lock().latest.clone()
    }
}

impl CorePermissionAccess {
    /// The System Permissions of `identity`'s server, read once now so Settings opens on a
    /// report.
    pub(crate) fn new(identity: &'static str) -> Self {
        Self::with(
            Box::new(LocalPermissionLane { identity }),
            Box::new(super::macos_system_settings::open),
            expected_holder(identity),
            core_permissions::has_protection_override(),
            Duration::from_millis(500),
        )
    }

    fn with(
        lane: Box<dyn PermissionLane>,
        open: SettingsOpener,
        expected_holder: PermissionHolder,
        protection_override: bool,
        poll: Duration,
    ) -> Self {
        let shared = Arc::new(Shared {
            lane,
            state: Mutex::default(),
        });
        Shared::refresh(&shared);
        Self {
            shared,
            open,
            expected_holder,
            protection_override,
            poll,
        }
    }

    /// The latest state of `permission`, starting a background read.
    fn state(
        &self,
        permission: core_permissions::SystemPermission,
    ) -> Option<Result<PermissionState, Failure>> {
        let latest = self.shared.latest();
        Shared::refresh(&self.shared);
        latest.map(|read| {
            read.map(|detailed| {
                detailed
                    .report
                    .state(permission)
                    .unwrap_or(PermissionState::NotGranted)
            })
        })
    }

    /// The holder of the latest report, or the one System Settings is expected to list.
    fn current_holder(&self) -> PermissionHolder {
        match self.shared.latest() {
            Some(Ok(detailed)) => detailed.report.holder,
            _ => self.expected_holder.clone(),
        }
    }

    /// Asks the server to forget the system's decision for `permission`, its own entry only. The
    /// completion follows a fresh read, so a read made on completion reflects the reset. Returns
    /// whether the work started.
    fn reset_permission(
        &self,
        permission: core_permissions::SystemPermission,
        completion: Box<dyn FnOnce(Result<(), Failure>) + Send>,
    ) -> bool {
        let request = LaneRequest::ResetPermission { permission };
        self.spawn("spaceterm-permission-reset", move |shared| {
            let result = shared
                .call(&request, CHANGE_LIMIT)
                .and_then(|reply| match reply {
                    LaneReply::PermissionReset => Ok(()),
                    _ => Err(Failure::Unavailable),
                });
            shared.record(shared.read());
            completion(result);
        })
    }

    fn spawn(&self, name: &str, work: impl FnOnce(&Arc<Shared>) + Send + 'static) -> bool {
        let shared = Arc::clone(&self.shared);
        std::thread::Builder::new()
            .name(name.to_owned())
            .spawn(move || work(&shared))
            .is_ok()
    }
}

/// A fresh random name for one Permission Setup: 32 lowercase hexadecimal digits.
fn setup_name() -> Option<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).ok()?;
    Some(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// The name System Settings lists `identity`'s server under, when launchd runs it from its
/// bundle.
fn expected_holder(identity: &str) -> PermissionHolder {
    spaceterm_core::service::bundle_name(identity)
        .and_then(|name| name.strip_suffix(".app"))
        .map_or(PermissionHolder::Launcher, |name| PermissionHolder::Core {
            name: name.to_owned(),
            bundle: None,
        })
}

const fn core_permission(permission: SystemPermission) -> core_permissions::SystemPermission {
    match permission {
        SystemPermission::ScreenRecording => core_permissions::SystemPermission::ScreenRecording,
        SystemPermission::Accessibility => core_permissions::SystemPermission::Accessibility,
    }
}

const fn capture_permission(device: CaptureDevice) -> core_permissions::SystemPermission {
    match device {
        CaptureDevice::Microphone => core_permissions::SystemPermission::Microphone,
        CaptureDevice::Camera => core_permissions::SystemPermission::Camera,
    }
}

const fn capture_authorization(state: PermissionState) -> CaptureAuthorization {
    match state {
        PermissionState::NotRequested => CaptureAuthorization::NotDetermined,
        PermissionState::Granted => CaptureAuthorization::Authorized,
        PermissionState::NotGranted => CaptureAuthorization::Denied,
        PermissionState::Restricted => CaptureAuthorization::Restricted,
    }
}

/// Keeps nothing alive: a closed receiver is dropped from the subscribers on the next change.
struct CoreSubscription;

impl PermissionAccessSubscription for CoreSubscription {}

impl PermissionAccess for CorePermissionAccess {
    fn authorization(
        &self,
        permission: SystemPermission,
    ) -> Result<PermissionAuthorization, PermissionAccessError> {
        match self.state(core_permission(permission)) {
            Some(Ok(PermissionState::Granted)) => Ok(PermissionAuthorization::Granted),
            Some(Ok(_)) | None => Ok(PermissionAuthorization::NotGranted),
            Some(Err(failure)) => Err(failure.into()),
        }
    }

    fn has_report(&self) -> bool {
        matches!(self.shared.latest(), Some(Ok(_)))
    }

    fn observe(&self) -> Option<PermissionAccessObservation> {
        let (sender, changed) = async_channel::bounded(1);
        let mut state = self.shared.lock();
        state
            .subscribers
            .retain(|subscriber| !subscriber.is_closed());
        state.subscribers.push(sender);
        Some(PermissionAccessObservation {
            changed,
            subscription: Box::new(CoreSubscription),
        })
    }

    fn prepare_setup(
        &self,
        permission: SystemPermission,
        completion: PermissionSetupCompletion,
    ) -> Result<PermissionSetupPreparation, PermissionAccessError> {
        let (preparation, cancellation) = PermissionSetupPreparation::new();
        let permission = core_permission(permission);
        let protection_override = self.protection_override;
        let spawned = self.spawn("spaceterm-permission-setup", move |shared| {
            if cancellation.is_cancelled() {
                return;
            }
            let Some(setup) = setup_name() else {
                completion(Err(PermissionAccessError::PlatformUnavailable));
                return;
            };
            let request = LaneRequest::PreparePermissionSetup {
                permission,
                setup: setup.clone(),
            };
            // The preparation waits on its own thread, so this one can carry a cancellation to
            // the server while the server still waits for another setup or its probe.
            let (sender, replied) = std::sync::mpsc::sync_channel(1);
            let preparing = Arc::clone(shared);
            let started = std::thread::Builder::new()
                .name("spaceterm-permission-prepare".to_owned())
                .spawn(move || {
                    let _ = sender.send(preparing.call(&request, CHANGE_LIMIT));
                });
            if started.is_err() {
                completion(Err(PermissionAccessError::PlatformUnavailable));
                return;
            }
            let mut cancel_sent = false;
            let reply = loop {
                match replied.recv_timeout(CANCEL_POLL) {
                    Ok(reply) => break reply,
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                        if !cancel_sent && cancellation.is_cancelled() {
                            cancel_sent = true;
                            let cancel = LaneRequest::CancelPermissionSetup {
                                setup: setup.clone(),
                            };
                            let _ = shared.call(&cancel, READ_LIMIT);
                        }
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                        break Err(Failure::Unavailable);
                    }
                }
            };
            shared.record(shared.read());
            // A cancelled preparation's completion never runs.
            if cancellation.is_cancelled() {
                return;
            }
            let readiness = reply.and_then(|reply| match reply {
                LaneReply::PermissionSetup(core_permissions::SetupReadiness::AlreadyGranted) => {
                    Ok(PermissionSetupReadiness::AlreadyGranted)
                }
                LaneReply::PermissionSetup(core_permissions::SetupReadiness::Ready { cleared }) => {
                    Ok(PermissionSetupReadiness::Ready { cleared })
                }
                _ => Err(Failure::Unavailable),
            });
            // System Settings offers the holder from macOS 27.3 only once it asked. The guide
            // helps when it still doesn't.
            if protection_override
                && matches!(readiness, Ok(PermissionSetupReadiness::Ready { .. }))
                && shared.lock().earlier_core
            {
                let _ = shared.call(&LaneRequest::RequestPermission { permission }, CHANGE_LIMIT);
            }
            completion(readiness.map_err(Into::into));
        });
        spawned
            .then_some(preparation)
            .ok_or(PermissionAccessError::PlatformUnavailable)
    }

    fn request_listing(
        &self,
        permission: SystemPermission,
        completion: PermissionListingCompletion,
    ) -> Result<(), PermissionAccessError> {
        let request = LaneRequest::RequestPermission {
            permission: core_permission(permission),
        };
        let spawned = self.spawn("spaceterm-permission-listing", move |shared| {
            let reply = shared.call(&request, CHANGE_LIMIT);
            shared.record(shared.read());
            completion(match reply {
                Ok(LaneReply::PermissionRequested(_)) => Ok(()),
                Ok(_) => Err(PermissionAccessError::PlatformUnavailable),
                Err(failure) => Err(failure.into()),
            });
        });
        spawned
            .then_some(())
            .ok_or(PermissionAccessError::PlatformUnavailable)
    }

    fn open_settings(&self, permission: SystemPermission) -> Result<(), PermissionAccessError> {
        (self.open)(core_permissions::settings_uri(core_permission(permission)))
            .then_some(())
            .ok_or(PermissionAccessError::PlatformRejected)
    }

    fn accessibility_naming(&self) -> AccessibilityNaming {
        match self.shared.latest() {
            _ if self.protection_override => AccessibilityNaming::ProtectionOverride,
            Some(Ok(detailed)) => detailed.report.accessibility_naming,
            _ => AccessibilityNaming::default(),
        }
    }

    fn accessibility_scope(&self) -> Option<AccessibilityScope> {
        self.shared.latest()?.ok()?.accessibility_scope
    }

    fn allowed_apps(&self, completion: AllowedAppsCompletion) -> Result<(), PermissionAccessError> {
        self.spawn("spaceterm-permission-apps", move |shared| {
            let listed =
                failure(shared.lane.read(true, READ_LIMIT)).and_then(|reply| match reply {
                    LaneReply::DetailedPermissions(detailed) => {
                        match detailed.accessibility_scope {
                            Some(AccessibilityScope::ChosenApps {
                                always: Some(always),
                            }) => Ok(always),
                            _ => Err(Failure::Unavailable),
                        }
                    }
                    _ => Err(Failure::Unavailable),
                });
            completion(listed.map_err(Into::into));
        })
        .then_some(())
        .ok_or(PermissionAccessError::PlatformUnavailable)
    }

    fn holder(&self) -> PermissionHolder {
        self.current_holder()
    }

    fn accepts_added_path(&self) -> bool {
        !self.shared.lock().earlier_core
    }

    fn can_reset(&self) -> bool {
        matches!(self.shared.latest(), Some(Ok(detailed)) if detailed.report.resettable)
    }

    fn reset(
        &self,
        permission: SystemPermission,
        completion: PermissionResetCompletion,
    ) -> Result<(), PermissionAccessError> {
        self.reset_permission(
            core_permission(permission),
            Box::new(move |result| completion(result.map_err(Into::into))),
        )
        .then_some(())
        .ok_or(PermissionAccessError::PlatformUnavailable)
    }
}

impl CaptureAccess for CorePermissionAccess {
    fn authorization(
        &self,
        device: CaptureDevice,
    ) -> Result<CaptureAuthorization, CaptureAccessError> {
        match self.state(capture_permission(device)) {
            Some(Ok(state)) => Ok(capture_authorization(state)),
            None => Ok(CaptureAuthorization::NotDetermined),
            Some(Err(failure)) => Err(failure.into()),
        }
    }

    /// The server shows the prompt. Its answer reaches the server's next read, so the request
    /// reads again until the device is no longer undecided.
    fn request_authorization(
        &self,
        device: CaptureDevice,
        completion: CaptureAuthorizationCompletion,
    ) -> Result<(), CaptureAccessError> {
        let poll = self.poll;
        let permission = capture_permission(device);
        let spawned = self.spawn("spaceterm-capture-request", move |shared| {
            let request = LaneRequest::RequestPermission { permission };
            let state = match shared.call(&request, CHANGE_LIMIT) {
                Ok(LaneReply::PermissionRequested(RequestOutcome::Decided { state })) => state,
                Ok(LaneReply::PermissionRequested(RequestOutcome::Requested)) => {
                    let deadline = Instant::now() + PROMPT_LIMIT;
                    loop {
                        std::thread::sleep(poll);
                        let read = shared.read();
                        let state = read
                            .as_ref()
                            .ok()
                            .and_then(|detailed| detailed.report.state(permission));
                        shared.record(read);
                        match state {
                            Some(PermissionState::NotRequested) | None
                                if Instant::now() < deadline => {}
                            Some(state) => break state,
                            None => break PermissionState::NotGranted,
                        }
                    }
                }
                _ => {
                    shared.record(shared.read());
                    PermissionState::NotGranted
                }
            };
            completion(capture_authorization(state));
        });
        spawned
            .then_some(())
            .ok_or(CaptureAccessError::PlatformUnavailable)
    }

    fn open_settings(&self, device: CaptureDevice) -> Result<(), CaptureAccessError> {
        (self.open)(core_permissions::settings_uri(capture_permission(device)))
            .then_some(())
            .ok_or(CaptureAccessError::PlatformRejected)
    }

    fn can_reset(&self) -> bool {
        matches!(self.shared.latest(), Some(Ok(detailed)) if detailed.report.resettable)
    }

    fn reset(
        &self,
        device: CaptureDevice,
        completion: CaptureResetCompletion,
    ) -> Result<(), CaptureAccessError> {
        self.reset_permission(
            capture_permission(device),
            Box::new(move |result| completion(result.map_err(Into::into))),
        )
        .then_some(())
        .ok_or(CaptureAccessError::PlatformUnavailable)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use spaceterm_core::permissions::{PermissionReading, PermissionsReport};

    /// A server whose report and replies the test scripts, recording every request.
    #[derive(Default)]
    struct ScriptedLane {
        report: Mutex<Option<PermissionsReport>>,
        replies: Mutex<Vec<LaneReply>>,
        requests: Mutex<Vec<LaneRequest>>,
        /// Holds the next preparation until the test releases it, as a server waiting for
        /// another setup's probe does.
        held_preparation: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
    }

    impl PermissionLane for Arc<ScriptedLane> {
        fn call(&self, request: &LaneRequest, _: Duration) -> Result<LaneReply, CoreError> {
            self.requests.lock().unwrap().push(request.clone());
            if *request == LaneRequest::Permissions {
                return self
                    .report
                    .lock()
                    .unwrap()
                    .clone()
                    .map(LaneReply::Permissions)
                    .ok_or(CoreError::NotRunning);
            }
            if matches!(request, LaneRequest::CancelPermissionSetup { .. }) {
                return Ok(LaneReply::PermissionSetupCancelled);
            }
            if matches!(request, LaneRequest::PreparePermissionSetup { .. }) {
                let held = self.held_preparation.lock().unwrap().take();
                if let Some(release) = held {
                    release.recv().unwrap();
                }
            }
            let mut replies = self.replies.lock().unwrap();
            Ok(if replies.is_empty() {
                LaneReply::Error {
                    code: "unsupported".into(),
                }
            } else {
                replies.remove(0)
            })
        }
    }

    fn report(microphone: PermissionState, screen: PermissionState) -> PermissionsReport {
        PermissionsReport {
            permissions: vec![
                PermissionReading {
                    permission: core_permissions::SystemPermission::Microphone,
                    state: microphone,
                },
                PermissionReading {
                    permission: core_permissions::SystemPermission::Camera,
                    state: PermissionState::NotGranted,
                },
                PermissionReading {
                    permission: core_permissions::SystemPermission::ScreenRecording,
                    state: screen,
                },
                PermissionReading {
                    permission: core_permissions::SystemPermission::Accessibility,
                    state: PermissionState::NotGranted,
                },
            ],
            accessibility_naming: core_permissions::AccessibilityNaming::Accessibility,
            holder: PermissionHolder::Core {
                name: "SpaceTerm".into(),
                bundle: None,
            },
            resettable: true,
        }
    }

    fn access(lane: &Arc<ScriptedLane>) -> CorePermissionAccess {
        access_on(lane, false)
    }

    fn access_on(lane: &Arc<ScriptedLane>, protection_override: bool) -> CorePermissionAccess {
        CorePermissionAccess::with(
            Box::new(Arc::clone(lane)),
            Box::new(|uri| uri.ends_with("Privacy_Microphone")),
            expected_holder("spaceterm"),
            protection_override,
            Duration::from_millis(1),
        )
    }

    /// Waits for the background read the access started to land.
    fn settle(access: &CorePermissionAccess) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while access.shared.lock().reading || access.shared.latest().is_none() {
            assert!(Instant::now() < deadline, "the read finished");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn reads_present_the_machines_report_and_its_holder() {
        let lane = Arc::new(ScriptedLane::default());
        *lane.report.lock().unwrap() = Some(report(
            PermissionState::Restricted,
            PermissionState::Granted,
        ));
        let access = access(&lane);
        settle(&access);

        assert_eq!(
            PermissionAccess::authorization(&access, SystemPermission::ScreenRecording),
            Ok(PermissionAuthorization::Granted)
        );
        assert_eq!(
            PermissionAccess::authorization(&access, SystemPermission::Accessibility),
            Ok(PermissionAuthorization::NotGranted)
        );
        assert_eq!(
            CaptureAccess::authorization(&access, CaptureDevice::Microphone),
            Ok(CaptureAuthorization::Restricted)
        );
        assert_eq!(
            CaptureAccess::authorization(&access, CaptureDevice::Camera),
            Ok(CaptureAuthorization::Denied),
            "each device reads its own grant"
        );
        assert_eq!(
            access.accessibility_naming(),
            AccessibilityNaming::Accessibility
        );
        assert!(PermissionAccess::can_reset(&access));
        assert!(
            CaptureAccess::can_reset(&access),
            "the server resets its own capture grants too"
        );
        assert_eq!(
            PermissionAccess::holder(&access),
            PermissionHolder::Core {
                name: "SpaceTerm".into(),
                bundle: None,
            }
        );
    }

    #[test]
    fn an_unreachable_core_reads_as_unavailable_and_resets_nothing() {
        let lane = Arc::new(ScriptedLane::default());
        let access = access(&lane);
        settle(&access);

        assert_eq!(
            PermissionAccess::authorization(&access, SystemPermission::ScreenRecording),
            Err(PermissionAccessError::PlatformUnavailable)
        );
        assert_eq!(
            CaptureAccess::authorization(&access, CaptureDevice::Microphone),
            Err(CaptureAccessError::PlatformUnavailable)
        );
        assert!(!PermissionAccess::can_reset(&access));
        assert!(!CaptureAccess::can_reset(&access));
        assert_eq!(
            PermissionAccess::holder(&access),
            PermissionHolder::Core {
                name: "SpaceTerm Core".into(),
                bundle: None,
            },
            "the holder System Settings is expected to list"
        );
    }

    #[test]
    fn a_changed_report_signals_every_observer() {
        let lane = Arc::new(ScriptedLane::default());
        *lane.report.lock().unwrap() = Some(report(
            PermissionState::NotRequested,
            PermissionState::NotGranted,
        ));
        let access = access(&lane);
        settle(&access);
        let observation = access.observe().unwrap();

        *lane.report.lock().unwrap() = Some(report(
            PermissionState::NotRequested,
            PermissionState::Granted,
        ));
        let _ = PermissionAccess::authorization(&access, SystemPermission::ScreenRecording);
        let deadline = Instant::now() + Duration::from_secs(5);
        while observation.changed.try_recv().is_err() {
            assert!(Instant::now() < deadline, "the change was signalled");
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(
            PermissionAccess::authorization(&access, SystemPermission::ScreenRecording),
            Ok(PermissionAuthorization::Granted)
        );
    }

    /// Waits until the scripted server received a request `matching` accepts, and returns it.
    fn received(lane: &ScriptedLane, matching: impl Fn(&LaneRequest) -> bool) -> LaneRequest {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(request) = lane.requests.lock().unwrap().iter().find(|r| matching(r)) {
                return request.clone();
            }
            assert!(Instant::now() < deadline, "the request arrived");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Cancelling a setup while the server still waits to prepare it tells the server, which then
    /// takes no further effect, and the cancelled setup reports nothing.
    #[test]
    fn a_cancelled_setup_reaches_the_core_while_it_prepares() {
        let lane = Arc::new(ScriptedLane::default());
        *lane.report.lock().unwrap() = Some(report(
            PermissionState::NotRequested,
            PermissionState::NotGranted,
        ));
        lane.replies
            .lock()
            .unwrap()
            .push(LaneReply::PermissionSetup(
                core_permissions::SetupReadiness::Cancelled { cleared: false },
            ));
        let (release, held) = std::sync::mpsc::channel();
        *lane.held_preparation.lock().unwrap() = Some(held);
        let access = access(&lane);
        settle(&access);
        let (sender, ready) = std::sync::mpsc::channel();
        let preparation = access
            .prepare_setup(
                SystemPermission::ScreenRecording,
                Box::new(move |result| sender.send(result).unwrap()),
            )
            .unwrap();
        let LaneRequest::PreparePermissionSetup { setup, .. } = received(&lane, |request| {
            matches!(request, LaneRequest::PreparePermissionSetup { .. })
        }) else {
            unreachable!("a preparation");
        };
        assert_eq!(setup.len(), 32);

        drop(preparation);
        assert_eq!(
            received(&lane, |request| matches!(
                request,
                LaneRequest::CancelPermissionSetup { .. }
            )),
            LaneRequest::CancelPermissionSetup {
                setup: setup.clone()
            },
            "the cancellation names the waiting setup"
        );
        release.send(()).unwrap();
        assert!(
            ready.recv_timeout(Duration::from_millis(200)).is_err(),
            "a cancelled setup's completion never runs"
        );
    }

    #[test]
    fn a_setup_asks_the_core_and_reports_its_readiness() {
        let lane = Arc::new(ScriptedLane::default());
        *lane.report.lock().unwrap() = Some(report(
            PermissionState::NotRequested,
            PermissionState::NotGranted,
        ));
        lane.replies
            .lock()
            .unwrap()
            .push(LaneReply::PermissionSetup(
                core_permissions::SetupReadiness::Ready { cleared: true },
            ));
        let access = access(&lane);
        settle(&access);
        let (sender, ready) = std::sync::mpsc::channel();
        let preparation = access
            .prepare_setup(
                SystemPermission::Accessibility,
                Box::new(move |result| sender.send(result).unwrap()),
            )
            .unwrap();
        assert_eq!(
            ready.recv_timeout(Duration::from_secs(5)).unwrap(),
            Ok(PermissionSetupReadiness::Ready { cleared: true })
        );
        drop(preparation);
        assert!(lane.requests.lock().unwrap().iter().any(|request| matches!(
            request,
            LaneRequest::PreparePermissionSetup {
                permission: core_permissions::SystemPermission::Accessibility,
                ..
            }
        )));
    }

    /// An update restarts SpaceTerm Core later than the desktop, so macOS 27.3 can meet a Core that
    /// reports an earlier name and doesn't ask macOS while it prepares.
    #[test]
    fn an_earlier_core_on_macos_27_3_is_asked_to_request_the_permission() {
        let lane = Arc::new(ScriptedLane::default());
        *lane.report.lock().unwrap() = Some(report(
            PermissionState::NotRequested,
            PermissionState::NotGranted,
        ));
        lane.replies.lock().unwrap().extend([
            LaneReply::PermissionSetup(core_permissions::SetupReadiness::Ready { cleared: true }),
            LaneReply::PermissionRequested(RequestOutcome::Requested),
        ]);
        let access = access_on(&lane, true);
        settle(&access);
        assert_eq!(
            access.accessibility_naming(),
            AccessibilityNaming::ProtectionOverride
        );
        assert!(!access.accepts_added_path());

        let (sender, ready) = std::sync::mpsc::channel();
        let _preparation = access
            .prepare_setup(
                SystemPermission::Accessibility,
                Box::new(move |result| sender.send(result).unwrap()),
            )
            .unwrap();
        assert_eq!(
            ready.recv_timeout(Duration::from_secs(5)).unwrap(),
            Ok(PermissionSetupReadiness::Ready { cleared: true })
        );
        assert!(
            lane.requests
                .lock()
                .unwrap()
                .contains(&LaneRequest::RequestPermission {
                    permission: core_permissions::SystemPermission::Accessibility,
                })
        );
    }

    #[test]
    fn a_microphone_request_completes_once_the_prompt_is_answered() {
        let lane = Arc::new(ScriptedLane::default());
        *lane.report.lock().unwrap() = Some(report(
            PermissionState::NotRequested,
            PermissionState::NotGranted,
        ));
        lane.replies
            .lock()
            .unwrap()
            .push(LaneReply::PermissionRequested(RequestOutcome::Requested));
        let access = access(&lane);
        settle(&access);
        let (sender, decided) = std::sync::mpsc::channel();
        access
            .request_authorization(
                CaptureDevice::Microphone,
                Box::new(move |decision| sender.send(decision).unwrap()),
            )
            .unwrap();
        assert!(
            decided.recv_timeout(Duration::from_millis(50)).is_err(),
            "an unanswered prompt keeps the request open"
        );
        *lane.report.lock().unwrap() = Some(report(
            PermissionState::Granted,
            PermissionState::NotGranted,
        ));
        assert_eq!(
            decided.recv_timeout(Duration::from_secs(5)).unwrap(),
            CaptureAuthorization::Authorized
        );
    }

    /// Listing the entry asks the server for the permission itself, which lists its entry.
    #[test]
    fn listing_the_entry_requests_the_permission_from_the_machine() {
        let lane = Arc::new(ScriptedLane::default());
        lane.replies
            .lock()
            .unwrap()
            .push(LaneReply::PermissionRequested(RequestOutcome::Requested));
        let access = access(&lane);
        settle(&access);
        let (sender, listed) = std::sync::mpsc::channel();
        access
            .request_listing(
                SystemPermission::Accessibility,
                Box::new(move |result| sender.send(result).unwrap()),
            )
            .unwrap();
        assert_eq!(listed.recv_timeout(Duration::from_secs(5)).unwrap(), Ok(()));
        assert!(
            lane.requests
                .lock()
                .unwrap()
                .contains(&LaneRequest::RequestPermission {
                    permission: core_permissions::SystemPermission::Accessibility,
                })
        );
    }

    #[test]
    fn a_failed_operation_is_reported_as_the_systems_refusal() {
        let lane = Arc::new(ScriptedLane::default());
        lane.replies.lock().unwrap().push(LaneReply::Error {
            code: core_permissions::PERMISSION_FAILED.into(),
        });
        let access = access(&lane);
        let (sender, reset) = std::sync::mpsc::channel();
        PermissionAccess::reset(
            &access,
            SystemPermission::ScreenRecording,
            Box::new(move |result| sender.send(result).unwrap()),
        )
        .unwrap();
        assert_eq!(
            reset.recv_timeout(Duration::from_secs(5)).unwrap(),
            Err(PermissionAccessError::PlatformRejected)
        );
    }

    /// A capture reset asks the server to forget exactly that device's decision.
    #[test]
    fn a_capture_reset_asks_the_server_to_forget_that_device() {
        let lane = Arc::new(ScriptedLane::default());
        lane.replies
            .lock()
            .unwrap()
            .push(LaneReply::PermissionReset);
        let access = access(&lane);
        let (sender, reset) = std::sync::mpsc::channel();
        CaptureAccess::reset(
            &access,
            CaptureDevice::Camera,
            Box::new(move |result| sender.send(result).unwrap()),
        )
        .unwrap();
        assert_eq!(reset.recv_timeout(Duration::from_secs(5)).unwrap(), Ok(()));
        assert!(
            lane.requests
                .lock()
                .unwrap()
                .contains(&LaneRequest::ResetPermission {
                    permission: core_permissions::SystemPermission::Camera,
                })
        );
    }

    /// The desktop opens System Settings itself, so the server is asked nothing.
    #[test]
    fn system_settings_opens_at_the_permissions_list_without_the_machine() {
        let lane = Arc::new(ScriptedLane::default());
        let access = access(&lane);
        settle(&access);
        assert_eq!(
            CaptureAccess::open_settings(&access, CaptureDevice::Microphone),
            Ok(())
        );
        assert_eq!(
            CaptureAccess::open_settings(&access, CaptureDevice::Camera),
            Err(CaptureAccessError::PlatformRejected),
            "the camera opens its own list"
        );
        assert_eq!(
            PermissionAccess::open_settings(&access, SystemPermission::ScreenRecording),
            Err(PermissionAccessError::PlatformRejected),
            "the scripted system accepts only the microphone list"
        );
        assert_eq!(*lane.requests.lock().unwrap(), [LaneRequest::Permissions]);
    }
}
