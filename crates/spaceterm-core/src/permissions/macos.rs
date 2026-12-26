//! The server's macOS System Permissions, which TCC keys to the server bundle's identifier and
//! signature.
//!
//! Reads run in a probe child, and requests run in a request child. Each child inherits the
//! server's responsibility, so its prompt and System Settings entry name the server, and a fresh
//! process holds no cached answer: a request made after a reset prompts again.
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use super::probe::{self, Probe};
use super::{
    AccessibilityNaming, DetailedPermissions, PermissionError, PermissionHolder, PermissionReading,
    PermissionState, PermissionsReport, RequestOutcome, SetupReadiness, SystemPermission,
    SystemPermissions,
};
use crate::service::{Layout, bundle_identifier, bundle_name};

/// The system's own privacy reset tool, addressed by absolute path so no search path replaces it.
const TCCUTIL: &str = "/usr/bin/tccutil";
/// Both tools answer within a second. A slower one is stuck and is stopped.
const TOOL_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a capture request waits for the person to answer the system prompt. The desktop reads
/// the decision for as long.
const PROMPT_LIMIT: Duration = Duration::from_secs(600);
/// The time a capture request child is given beyond its own limit before the server stops it.
const PROMPT_GRACE: Duration = Duration::from_secs(5);
/// How often a waiting capture request child checks that its server still runs.
const PARENT_POLL: Duration = Duration::from_millis(500);

/// The privacy service `tccutil` names for each permission.
const fn tcc_service(permission: SystemPermission) -> &'static str {
    match permission {
        SystemPermission::Microphone => "Microphone",
        SystemPermission::Camera => "Camera",
        SystemPermission::ScreenRecording => "ScreenCapture",
        SystemPermission::Accessibility => "Accessibility",
    }
}

/// The privacy service that keeps the applications a person chose for the Accessibility
/// permission, from macOS 27.3. Resetting `Accessibility` alone leaves them allowed, and earlier
/// systems do not know this service.
const CHOSEN_APPS_SERVICE: &str = "AccessibilityPerTarget";

/// The native effects, so the policy around them runs without the system in tests.
pub(super) trait Native: Send + Sync {
    /// Reads every permission and how far the Accessibility permission reaches. Only `apps` also
    /// lists the applications a person allowed, which takes a check of each installed one.
    fn probe(&self, apps: bool) -> Result<Probe, PermissionError>;
    /// Asks the system for `permission` from this process. It returns before anyone answers.
    fn request(&self, permission: SystemPermission) -> Result<(), PermissionError>;
    /// Registers the bundle at `bundle` with Launch Services, so System Settings can name the
    /// entry a request lists. launchd starts the server without Launch Services.
    fn register(&self, bundle: &std::path::Path) -> Result<(), PermissionError>;
    fn reset(&self, service: &'static str, bundle: &str) -> Result<(), PermissionError>;
    fn os_major(&self) -> Option<u32>;
    /// Whether System & App Protection Override replaced the Accessibility list, from macOS 27.3.
    fn protection_override(&self) -> bool;
}

pub(crate) struct MacosSystemPermissions {
    holder: PermissionHolder,
    /// The server's own bundle, present only while launchd runs the server from this identity's
    /// bundle as its own responsible process, so a reset reaches no other grant.
    own: Option<OwnBundle>,
    native: Box<dyn Native>,
    /// Held for each probe, setup and reset, so a reset never lands between a probe and the
    /// setup that acts on its reading.
    probing: Mutex<()>,
}

struct OwnBundle {
    identifier: String,
    path: PathBuf,
}

impl MacosSystemPermissions {
    pub(crate) fn new(identity: &str) -> Self {
        // SAFETY: getppid reads this process's parent and cannot fail.
        let launched = unsafe { libc::getppid() } == 1;
        let bundle = Layout::host(identity)
            .zip(
                std::env::current_exe()
                    .and_then(|executable| executable.canonicalize())
                    .ok(),
            )
            .and_then(|(layout, executable)| own_bundle(&executable, layout))
            .filter(|_| launched);
        Self::with(identity, bundle, Box::new(System::default()))
    }

    /// `bundle` is the server's own bundle when launchd started the server from it, which makes
    /// the server its own responsible process.
    fn with(identity: &str, bundle: Option<PathBuf>, native: Box<dyn Native>) -> Self {
        let name = bundle_name(identity).and_then(|name| name.strip_suffix(".app"));
        let (holder, own) = match (name, bundle) {
            (Some(name), Some(path)) => (
                PermissionHolder::Core {
                    name: name.into(),
                    bundle: Some(path.clone()),
                },
                Some(OwnBundle {
                    identifier: bundle_identifier(identity),
                    path,
                }),
            ),
            _ => (PermissionHolder::Launcher, None),
        };
        Self {
            holder,
            own,
            native,
            probing: Mutex::new(()),
        }
    }

    /// Asks the system for `permission`, after Launch Services learns the server's own bundle.
    /// A failed registration only leaves System Settings without the bundle's name. Registration
    /// can wait, so `cancelled` is read after it, immediately before the request. Returns whether
    /// the request was made.
    fn ask(
        &self,
        permission: SystemPermission,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<bool, PermissionError> {
        if let Some(own) = &self.own {
            let _ = self.native.register(&own.path);
        }
        if cancelled() {
            return Ok(false);
        }
        self.native.request(permission)?;
        Ok(true)
    }

    /// Removes the server's own entry for `permission` from every service that may hold it. A
    /// failure leaves the others to be removed still, and `cancelled` is read again before each
    /// one after the first.
    fn remove_entry(
        &self,
        permission: SystemPermission,
        own: &OwnBundle,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(), PermissionError> {
        let removed = self.native.reset(tcc_service(permission), &own.identifier);
        if permission == SystemPermission::Accessibility
            && self.native.protection_override()
            && !cancelled()
        {
            return self
                .native
                .reset(CHOSEN_APPS_SERVICE, &own.identifier)
                .and(removed);
        }
        removed
    }

    fn naming(&self) -> AccessibilityNaming {
        if self.native.protection_override() {
            AccessibilityNaming::ProtectionOverride
        } else {
            accessibility_naming(self.native.os_major())
        }
    }

    fn probing(&self) -> std::sync::MutexGuard<'_, ()> {
        self.probing.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn report(&self, probe: &Probe) -> PermissionsReport {
        PermissionsReport {
            permissions: probe
                .states()
                .iter()
                .map(|&(permission, state)| PermissionReading { permission, state })
                .collect(),
            accessibility_naming: self.naming(),
            holder: self.holder.clone(),
            resettable: self.own.is_some(),
        }
    }
}

impl SystemPermissions for MacosSystemPermissions {
    fn read(&self) -> Result<PermissionsReport, PermissionError> {
        let _probing = self.probing();
        self.native.probe(false).map(|probe| self.report(&probe))
    }

    fn read_detailed(&self, apps: bool) -> Result<DetailedPermissions, PermissionError> {
        let _probing = self.probing();
        self.native.probe(apps).map(|probe| DetailedPermissions {
            report: self.report(&probe),
            accessibility_scope: probe.scope().cloned(),
        })
    }

    fn request(&self, permission: SystemPermission) -> Result<RequestOutcome, PermissionError> {
        let state = {
            let _probing = self.probing();
            self.native.probe(false)?.state(permission)
        };
        // A prompt appears only before anyone decided. A permission without one is requested
        // again until it is granted, because each request lists the holder in System Settings.
        let ask = match state {
            PermissionState::NotRequested => true,
            PermissionState::NotGranted => !permission.prompts(),
            PermissionState::Granted | PermissionState::Restricted => false,
        };
        if !ask {
            return Ok(RequestOutcome::Decided { state });
        }
        self.ask(permission, &|| false)?;
        Ok(RequestOutcome::Requested)
    }

    fn prepare_setup(
        &self,
        permission: SystemPermission,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<SetupReadiness, PermissionError> {
        let _probing = self.probing();
        // A failed read resets nothing, so a grant it could not see is never removed.
        let state = self.native.probe(false)?.state(permission);
        if state == PermissionState::Granted {
            return Ok(SetupReadiness::AlreadyGranted);
        }
        // A setup may wait here for another one's probe, so it reads the cancellation again
        // right before each effect.
        if cancelled() {
            return Ok(SetupReadiness::Cancelled { cleared: false });
        }
        // A prompt appears only before anyone decided, and a setup never forgets that decision.
        if permission.prompts() {
            let asks = state == PermissionState::NotRequested;
            return Ok(if asks && !self.ask(permission, cancelled)? {
                SetupReadiness::Cancelled { cleared: false }
            } else {
                SetupReadiness::Ready { cleared: false }
            });
        }
        let Some(own) = &self.own else {
            // An application that holds the grants for its server is listed by a request.
            return if self.ask(permission, cancelled)? {
                Ok(SetupReadiness::Ready { cleared: false })
            } else {
                Ok(SetupReadiness::Cancelled { cleared: false })
            };
        };
        // Before macOS 27.3 the person drags the server's bundle into the list, where it arrives
        // turned on. The setup removes the earlier entry and requests nothing, as the desktop's
        // own setup did before the server held the grants: a request lists the bundle turned off
        // and raises the system's own alert. A failed reset leaves an entry the person turns on
        // instead.
        let cleared = self.remove_entry(permission, own, cancelled).is_ok();
        // From macOS 27.3 the lists take no drag and a request raises no alert. It lists the
        // bundle turned off for Screen Recording, and offers it in the + menu of System & App
        // Protection Override.
        if self.native.protection_override() && !self.ask(permission, cancelled)? {
            return Ok(SetupReadiness::Cancelled { cleared });
        }
        Ok(SetupReadiness::Ready { cleared })
    }

    fn reset(&self, permission: SystemPermission) -> Result<(), PermissionError> {
        let own = self.own.as_ref().ok_or(PermissionError::Unavailable)?;
        let _probing = self.probing();
        self.remove_entry(permission, own, &|| false)
    }
}

/// The bundle that holds `executable` in `layout`, when it is a retained installation's: the
/// bundle lies directly in a directory named by the installation's digest. The Development
/// desktop's bundle has the same name, and its foreground server is no installation.
fn own_bundle(executable: &Path, layout: Layout) -> Option<PathBuf> {
    let installation = layout
        .executable()
        .components()
        .try_fold(executable, |path, _| path.parent())?;
    let digest = installation.file_name()?.to_str()?;
    let retained = digest.len() == 64
        && digest
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
    (retained && installation.join(layout.executable()) == executable)
        .then(|| installation.join(layout.signed()))
}

/// Whether this macOS is 27.3 or later.
pub(super) fn has_protection_override() -> bool {
    os_version().is_some_and(|version| version >= (27, 3))
}

/// macOS 27 renamed System Settings' Accessibility list to Device Control and Data Access.
fn accessibility_naming(major: Option<u32>) -> AccessibilityNaming {
    match major {
        Some(major) if major < 27 => AccessibilityNaming::Accessibility,
        _ => AccessibilityNaming::DeviceControl,
    }
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGPreflightScreenCaptureAccess() -> bool;
    fn CGRequestScreenCaptureAccess() -> bool;
}

pub(super) type CFTypeRef = *const std::ffi::c_void;

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> u8;
    fn AXIsProcessTrustedWithOptions(options: CFTypeRef) -> u8;
    static kAXTrustedCheckOptionPrompt: CFTypeRef;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFBooleanTrue: CFTypeRef;
    static kCFTypeDictionaryKeyCallBacks: u8;
    static kCFTypeDictionaryValueCallBacks: u8;
    fn CFDictionaryCreate(
        allocator: CFTypeRef,
        keys: *const CFTypeRef,
        values: *const CFTypeRef,
        count: isize,
        key_callbacks: *const u8,
        value_callbacks: *const u8,
    ) -> CFTypeRef;
    fn CFRelease(value: CFTypeRef);
}

/// Reads this process's own authorization of `permission`.
///
/// The Screen Recording answer keeps its launch value for the life of the process, so only a
/// process started after a change reads that change.
pub(super) fn in_process_state(permission: SystemPermission) -> PermissionState {
    let granted = |granted: bool| {
        if granted {
            PermissionState::Granted
        } else {
            PermissionState::NotGranted
        }
    };
    match permission {
        SystemPermission::Microphone => capture_state(Capture::Audio),
        SystemPermission::Camera => capture_state(Capture::Video),
        // SAFETY: Both functions read the calling process's own authorization and take no input.
        SystemPermission::ScreenRecording => granted(unsafe { CGPreflightScreenCaptureAccess() }),
        SystemPermission::Accessibility => granted(unsafe { AXIsProcessTrusted() } != 0),
    }
}

/// The capture device a prompting permission authorizes.
#[derive(Clone, Copy)]
enum Capture {
    Audio,
    Video,
}

impl Capture {
    fn media_type() -> impl Fn(Self) -> Option<&'static objc2_av_foundation::AVMediaType> {
        // SAFETY: AVFoundation exports these immutable media types when available.
        |capture| match capture {
            Self::Audio => unsafe { objc2_av_foundation::AVMediaTypeAudio },
            Self::Video => unsafe { objc2_av_foundation::AVMediaTypeVideo },
        }
    }
}

fn capture_state(capture: Capture) -> PermissionState {
    use objc2_av_foundation::AVCaptureDevice;
    let Some(media_type) = Capture::media_type()(capture) else {
        return PermissionState::NotGranted;
    };
    // SAFETY: The media type is a valid input for this class method.
    match unsafe { AVCaptureDevice::authorizationStatusForMediaType(media_type) }.0 {
        0 => PermissionState::NotRequested,
        1 => PermissionState::Restricted,
        3 => PermissionState::Granted,
        _ => PermissionState::NotGranted,
    }
}

/// The system itself.
#[derive(Default)]
struct System {
    prompts: PromptChildren,
}

impl Native for System {
    fn probe(&self, apps: bool) -> Result<Probe, PermissionError> {
        probe::run(apps)
    }

    /// Each request runs in a fresh child, which inherits the server's responsibility as a
    /// Terminal Session's programs do. A process lists itself and shows a prompt only once, so the
    /// long-running server could not ask again after a reset.
    fn request(&self, permission: SystemPermission) -> Result<(), PermissionError> {
        let executable = std::env::current_exe().map_err(|_| PermissionError::Unavailable)?;
        let mut command = Command::new(executable);
        command.args(request_arguments(permission)).env_clear();
        if permission.prompts() {
            // The child waits for the person's answer, so the request returns once it starts.
            self.prompts
                .start(permission, &mut command, PROMPT_LIMIT + PROMPT_GRACE)
        } else {
            run_tool(&mut command)
        }
    }

    fn register(&self, bundle: &std::path::Path) -> Result<(), PermissionError> {
        if crate::launch_services::register(bundle) {
            Ok(())
        } else {
            Err(PermissionError::Rejected)
        }
    }

    fn reset(&self, service: &'static str, bundle: &str) -> Result<(), PermissionError> {
        run_tool(Command::new(TCCUTIL).args(["reset", service, bundle]))
    }

    fn os_major(&self) -> Option<u32> {
        os_version().map(|(major, _)| major)
    }

    fn protection_override(&self) -> bool {
        has_protection_override()
    }
}

/// This macOS's major and minor version.
fn os_version() -> Option<(u32, u32)> {
    let mut buffer = [0u8; 32];
    let mut length = buffer.len();
    // SAFETY: The name is NUL-terminated, and the buffer and its length describe writable memory
    // the call fills with at most `length` bytes.
    let result = unsafe {
        libc::sysctlbyname(
            c"kern.osproductversion".as_ptr(),
            buffer.as_mut_ptr().cast(),
            &mut length,
            std::ptr::null_mut(),
            0,
        )
    };
    if result != 0 {
        return None;
    }
    let version = std::str::from_utf8(&buffer[..length]).ok()?;
    let mut parts = version.trim_end_matches('\0').split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts
        .next()
        .and_then(|minor| minor.parse().ok())
        .unwrap_or(0);
    Some((major, minor))
}

/// The hidden command that runs one request in a child of the server.
fn request_arguments(permission: SystemPermission) -> [&'static str; 3] {
    let name = match permission {
        SystemPermission::Microphone => "microphone",
        SystemPermission::Camera => "camera",
        SystemPermission::ScreenRecording => "screen-recording",
        SystemPermission::Accessibility => "accessibility",
    };
    ["internal", "permission-request", name]
}

/// The request role: asks the system for `permission` from this process, which lists this
/// process's responsible bundle in System Settings and may show the system's prompt. A capture
/// request waits for the person's answer, up to [`PROMPT_LIMIT`].
pub(super) fn request_in_process(permission: SystemPermission) -> Result<(), PermissionError> {
    match permission {
        SystemPermission::Microphone => request_capture(Capture::Audio),
        SystemPermission::Camera => request_capture(Capture::Video),
        SystemPermission::ScreenRecording => {
            // SAFETY: The function takes no input. The return value only repeats the grant.
            let _ = unsafe { CGRequestScreenCaptureAccess() };
            Ok(())
        }
        SystemPermission::Accessibility => request_accessibility(),
    }
}

fn request_capture(capture: Capture) -> Result<(), PermissionError> {
    use block2::RcBlock;
    use objc2::runtime::Bool;
    use objc2_av_foundation::AVCaptureDevice;
    let media_type = Capture::media_type()(capture).ok_or(PermissionError::Unavailable)?;
    // The decision reaches the probe's next read, so the completion only reports that it came.
    let (sender, decided) = std::sync::mpsc::sync_channel(1);
    let completion = RcBlock::new(move |_: Bool| {
        let _ = sender.try_send(());
    });
    // SAFETY: The media type is valid here. AVCaptureDevice copies the escaping block, which
    // captures only a sender that may be used from any thread, and runs it on an arbitrary queue.
    unsafe {
        AVCaptureDevice::requestAccessForMediaType_completionHandler(media_type, &completion);
    }
    // SAFETY: getppid reads this process's parent and cannot fail.
    let parent = unsafe { libc::getppid() };
    // SAFETY: As above.
    wait_for_answer(&decided, PROMPT_LIMIT, PARENT_POLL, || unsafe {
        libc::getppid() == parent
    });
    Ok(())
}

/// Keeps a capture request child, which owns its prompt, until the person answers, `limit`
/// passes, or the server that asked ends. A child whose server ended has no one to report to, so
/// it stops asking instead of outliving the server.
fn wait_for_answer(
    decided: &std::sync::mpsc::Receiver<()>,
    limit: Duration,
    poll: Duration,
    server_runs: impl Fn() -> bool,
) {
    let deadline = std::time::Instant::now() + limit;
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            return;
        }
        match decided.recv_timeout(poll.min(left)) {
            Ok(()) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) if !server_runs() => return,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
}

fn request_accessibility() -> Result<(), PermissionError> {
    // SAFETY: The key and value are immortal Core Foundation constants. Prompting happens
    // asynchronously and does not change the result.
    unsafe { accessibility_check(kAXTrustedCheckOptionPrompt, kCFBooleanTrue) }
        .map(|_| ())
        .ok_or(PermissionError::Unavailable)
}

/// Whether macOS trusts this process for Accessibility under one option, or `None` when the check
/// could not be made.
///
/// # Safety
///
/// `option` and `value` are live Core Foundation objects for the call.
pub(super) unsafe fn accessibility_check(option: CFTypeRef, value: CFTypeRef) -> Option<bool> {
    // SAFETY: The caller keeps the key and value alive. The dictionary retains them with the
    // standard callbacks and is released after the call that reads it.
    unsafe {
        let keys = [option];
        let values = [value];
        let options = CFDictionaryCreate(
            std::ptr::null(),
            keys.as_ptr(),
            values.as_ptr(),
            1,
            &raw const kCFTypeDictionaryKeyCallBacks,
            &raw const kCFTypeDictionaryValueCallBacks,
        );
        if options.is_null() {
            return None;
        }
        let trusted = AXIsProcessTrustedWithOptions(options) != 0;
        CFRelease(options);
        Some(trusted)
    }
}

/// The capture request children still waiting for an answer, at most one for each permission.
#[derive(Default)]
struct PromptChildren {
    waiting: Arc<Mutex<Vec<SystemPermission>>>,
}

impl PromptChildren {
    /// Starts `command` as the child that asks for `permission` and returns. A child already
    /// waiting for the same permission keeps asking, so a repeated request starts nothing. A
    /// thread owns each child from the start: it reaps the child, stops one that outlives
    /// `limit`, and then lets the permission be asked again.
    fn start(
        &self,
        permission: SystemPermission,
        command: &mut Command,
        limit: std::time::Duration,
    ) -> Result<(), PermissionError> {
        let mut waiting = self.waiting.lock().unwrap_or_else(PoisonError::into_inner);
        if waiting.contains(&permission) {
            return Ok(());
        }
        // The owner starts before the child, so no child is ever left without one.
        let (hand_over, owned) = std::sync::mpsc::channel::<std::process::Child>();
        let release = Arc::clone(&self.waiting);
        std::thread::Builder::new()
            .name("spaceterm-permission-prompt".to_owned())
            .spawn(move || {
                if let Ok(mut child) = owned.recv() {
                    let _ = probe::wait_bounded(&mut child, limit);
                }
                release
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .retain(|waiting| *waiting != permission);
            })
            .map_err(|_| PermissionError::Unavailable)?;
        // The owner waits for this lock before it releases the permission, so the entry made
        // here is the one it removes, also when the child fails to start.
        waiting.push(permission);
        let child = command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| PermissionError::Unavailable)?;
        let _ = hand_over.send(child);
        Ok(())
    }
}

fn run_tool(command: &mut Command) -> Result<(), PermissionError> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| PermissionError::Unavailable)?;
    match probe::wait_bounded(&mut child, TOOL_TIMEOUT) {
        Some(status) if status.success() => Ok(()),
        Some(_) => Err(PermissionError::Rejected),
        None => Err(PermissionError::Unavailable),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Native effects whose readings and failures the test scripts, recording each effect.
    #[derive(Default)]
    struct Scripted {
        states: Mutex<Vec<(SystemPermission, PermissionState)>>,
        probe_fails: std::sync::atomic::AtomicBool,
        reset_fails: std::sync::atomic::AtomicBool,
        /// Whether the scripted system is macOS 27.3 or later.
        protection_override: std::sync::atomic::AtomicBool,
        effects: Arc<Mutex<Vec<String>>>,
    }

    impl Native for Arc<Scripted> {
        fn probe(&self, apps: bool) -> Result<Probe, PermissionError> {
            let probe = if apps { "probe apps" } else { "probe" };
            self.effects.lock().unwrap().push(probe.into());
            if self.probe_fails.load(std::sync::atomic::Ordering::Relaxed) {
                return Err(PermissionError::Unavailable);
            }
            let states = self.states.lock().unwrap().clone();
            Ok(Probe::read(|permission| {
                states
                    .iter()
                    .find_map(|(read, state)| (*read == permission).then_some(*state))
                    .unwrap_or(PermissionState::NotGranted)
            }))
        }
        fn request(&self, permission: SystemPermission) -> Result<(), PermissionError> {
            self.effects
                .lock()
                .unwrap()
                .push(format!("request {}", permission.as_str()));
            Ok(())
        }
        fn register(&self, bundle: &Path) -> Result<(), PermissionError> {
            self.effects
                .lock()
                .unwrap()
                .push(format!("register {}", bundle.display()));
            Ok(())
        }
        fn reset(&self, service: &'static str, bundle: &str) -> Result<(), PermissionError> {
            self.effects
                .lock()
                .unwrap()
                .push(format!("reset {service} {bundle}"));
            if self.reset_fails.load(std::sync::atomic::Ordering::Relaxed) {
                return Err(PermissionError::Rejected);
            }
            Ok(())
        }
        fn os_major(&self) -> Option<u32> {
            Some(27)
        }
        fn protection_override(&self) -> bool {
            self.protection_override
                .load(std::sync::atomic::Ordering::Relaxed)
        }
    }

    fn permissions(
        own: bool,
        states: &[(SystemPermission, PermissionState)],
    ) -> (MacosSystemPermissions, Arc<Scripted>) {
        let scripted = Arc::new(Scripted::default());
        *scripted.states.lock().unwrap() = states.to_vec();
        (
            MacosSystemPermissions::with(
                "spaceterm-preflight",
                own.then(|| PathBuf::from(OWN_BUNDLE)),
                Box::new(Arc::clone(&scripted)),
            ),
            scripted,
        )
    }

    fn effects(scripted: &Scripted) -> Vec<String> {
        std::mem::take(&mut *scripted.effects.lock().unwrap())
    }

    const BUNDLE: &str = "com.peblon.spaceterm-preflight.core";
    const OWN_BUNDLE: &str = "/installations/aa/SpaceTerm Core Preflight.app";
    const REGISTER: &str = "register /installations/aa/SpaceTerm Core Preflight.app";

    #[test]
    fn the_machine_names_its_own_bundle_only_when_launchd_started_it_from_there() {
        let (own, _) = permissions(true, &[]);
        let report = own.read().unwrap();
        assert_eq!(
            report.holder,
            PermissionHolder::Core {
                name: "SpaceTerm Core Preflight".into(),
                bundle: Some(PathBuf::from(OWN_BUNDLE)),
            }
        );
        assert!(report.resettable);
        assert_eq!(
            report.accessibility_naming,
            AccessibilityNaming::DeviceControl
        );

        let (inherited, scripted) = permissions(false, &[]);
        let report = inherited.read().unwrap();
        assert_eq!(report.holder, PermissionHolder::Launcher);
        assert!(!report.resettable);
        assert_eq!(
            inherited.reset(SystemPermission::ScreenRecording),
            Err(PermissionError::Unavailable)
        );
        assert_eq!(
            effects(&scripted),
            ["probe"],
            "nothing is reset for another app"
        );
    }

    #[test]
    fn a_microphone_prompt_is_requested_only_before_anyone_decided() {
        for (state, expected, asked) in [
            (
                PermissionState::NotRequested,
                RequestOutcome::Requested,
                true,
            ),
            (
                PermissionState::NotGranted,
                RequestOutcome::Decided {
                    state: PermissionState::NotGranted,
                },
                false,
            ),
            (
                PermissionState::Granted,
                RequestOutcome::Decided {
                    state: PermissionState::Granted,
                },
                false,
            ),
            (
                PermissionState::Restricted,
                RequestOutcome::Decided {
                    state: PermissionState::Restricted,
                },
                false,
            ),
        ] {
            let (permissions, scripted) =
                permissions(true, &[(SystemPermission::Microphone, state)]);
            assert_eq!(
                permissions.request(SystemPermission::Microphone),
                Ok(expected)
            );
            let mut expected_effects = vec!["probe".to_owned()];
            if asked {
                expected_effects.extend([REGISTER.to_owned(), "request microphone".into()]);
            }
            assert_eq!(effects(&scripted), expected_effects, "{state:?}");
        }
    }

    #[test]
    fn a_permission_without_a_prompt_is_requested_until_it_is_granted() {
        let (permissions, scripted) = permissions(
            true,
            &[(
                SystemPermission::ScreenRecording,
                PermissionState::NotGranted,
            )],
        );
        assert_eq!(
            permissions.request(SystemPermission::ScreenRecording),
            Ok(RequestOutcome::Requested)
        );
        assert_eq!(
            effects(&scripted),
            ["probe", REGISTER, "request screen_recording"]
        );

        *scripted.states.lock().unwrap() =
            vec![(SystemPermission::ScreenRecording, PermissionState::Granted)];
        assert_eq!(
            permissions.request(SystemPermission::ScreenRecording),
            Ok(RequestOutcome::Decided {
                state: PermissionState::Granted
            })
        );
        assert_eq!(effects(&scripted), ["probe"]);
    }

    #[test]
    fn a_setup_clears_the_machines_earlier_entry_and_requests_nothing() {
        let (permissions, scripted) = permissions(
            true,
            &[(SystemPermission::Accessibility, PermissionState::NotGranted)],
        );
        assert_eq!(
            permissions.prepare_setup(SystemPermission::Accessibility, &|| false),
            Ok(SetupReadiness::Ready { cleared: true })
        );
        assert_eq!(
            effects(&scripted),
            ["probe".to_owned(), format!("reset Accessibility {BUNDLE}"),],
            "a request would list the dragged bundle turned off"
        );

        scripted
            .reset_fails
            .store(true, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(
            permissions.prepare_setup(SystemPermission::Accessibility, &|| false),
            Ok(SetupReadiness::Ready { cleared: false }),
            "a failed reset leaves an entry to turn on"
        );
    }

    #[test]
    fn a_setup_never_resets_a_grant_or_acts_on_a_failed_read() {
        let (permissions, scripted) = permissions(
            true,
            &[(SystemPermission::ScreenRecording, PermissionState::Granted)],
        );
        assert_eq!(
            permissions.prepare_setup(SystemPermission::ScreenRecording, &|| false),
            Ok(SetupReadiness::AlreadyGranted)
        );
        assert_eq!(effects(&scripted), ["probe"]);

        scripted
            .probe_fails
            .store(true, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(
            permissions.prepare_setup(SystemPermission::ScreenRecording, &|| false),
            Err(PermissionError::Unavailable)
        );
        assert_eq!(effects(&scripted), ["probe"]);
    }

    /// A setup cancelled while it waited resets nothing.
    #[test]
    fn a_cancelled_setup_takes_no_effect() {
        let (permissions, scripted) = permissions(
            true,
            &[(
                SystemPermission::ScreenRecording,
                PermissionState::NotGranted,
            )],
        );
        assert_eq!(
            permissions.prepare_setup(SystemPermission::ScreenRecording, &|| true),
            Ok(SetupReadiness::Cancelled { cleared: false })
        );
        assert_eq!(effects(&scripted), ["probe"]);
    }

    #[test]
    fn a_capture_setup_asks_once_and_forgets_no_decision() {
        const MICROPHONE: SystemPermission = SystemPermission::Microphone;
        let ready = Ok(SetupReadiness::Ready { cleared: false });
        let (undecided, scripted) =
            permissions(true, &[(MICROPHONE, PermissionState::NotRequested)]);
        assert_eq!(undecided.prepare_setup(MICROPHONE, &|| false), ready);
        assert_eq!(
            effects(&scripted),
            ["probe", REGISTER, "request microphone"]
        );

        // A cancellation that arrives while the bundle registers raises no prompt.
        let reads = std::cell::Cell::new(0);
        let cancelled = || reads.replace(reads.get() + 1) > 0;
        assert_eq!(
            undecided.prepare_setup(MICROPHONE, &cancelled),
            Ok(SetupReadiness::Cancelled { cleared: false })
        );
        assert_eq!(effects(&scripted), ["probe", REGISTER]);

        let (denied, scripted) = permissions(true, &[(MICROPHONE, PermissionState::NotGranted)]);
        assert_eq!(denied.prepare_setup(MICROPHONE, &|| false), ready);
        assert_eq!(effects(&scripted), ["probe"]);
    }

    /// From macOS 27.3 the list takes no drag, so a setup removes both kinds of access an earlier
    /// entry may hold, then asks, which offers the server's bundle in System Settings.
    #[test]
    fn a_setup_from_macos_27_3_removes_both_entries_then_asks() {
        let (permissions, scripted) = permissions(true, &[]);
        scripted
            .protection_override
            .store(true, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(
            permissions.prepare_setup(SystemPermission::Accessibility, &|| false),
            Ok(SetupReadiness::Ready { cleared: true })
        );
        let resets = [
            format!("reset Accessibility {BUNDLE}"),
            format!("reset AccessibilityPerTarget {BUNDLE}"),
        ];
        let mut expected = vec!["probe".to_owned()];
        expected.extend(resets.clone());
        expected.extend([REGISTER.to_owned(), "request accessibility".into()]);
        assert_eq!(effects(&scripted), expected);

        permissions
            .prepare_setup(SystemPermission::ScreenRecording, &|| false)
            .unwrap();
        assert_eq!(
            effects(&scripted),
            [
                "probe".to_owned(),
                format!("reset ScreenCapture {BUNDLE}"),
                REGISTER.to_owned(),
                "request screen_recording".into(),
            ]
        );

        // A cancellation that arrives after the entry was removed stops the request.
        let reads = std::cell::Cell::new(0);
        let cancelled = || reads.replace(reads.get() + 1) > 0;
        assert_eq!(
            permissions.prepare_setup(SystemPermission::ScreenRecording, &cancelled),
            Ok(SetupReadiness::Cancelled { cleared: true })
        );
        assert!(
            !effects(&scripted)
                .iter()
                .any(|effect| effect.starts_with("request"))
        );

        // One that arrives during the first removal stops the second.
        reads.set(0);
        permissions
            .prepare_setup(SystemPermission::Accessibility, &cancelled)
            .unwrap();
        assert_eq!(
            effects(&scripted),
            ["probe", &resets[0], REGISTER],
            "a cancelled setup takes no further effect"
        );

        permissions.reset(SystemPermission::Accessibility).unwrap();
        assert_eq!(effects(&scripted), resets);
        assert_eq!(
            permissions.read().unwrap().accessibility_naming,
            AccessibilityNaming::ProtectionOverride
        );
    }

    /// Each repeated setup clears the entry an earlier one may have left.
    #[test]
    fn a_repeated_setup_clears_each_time() {
        let (permissions, scripted) = permissions(
            true,
            &[(
                SystemPermission::ScreenRecording,
                PermissionState::NotGranted,
            )],
        );
        for _ in 0..2 {
            assert_eq!(
                permissions.prepare_setup(SystemPermission::ScreenRecording, &|| false),
                Ok(SetupReadiness::Ready { cleared: true })
            );
        }
        let resets = effects(&scripted)
            .into_iter()
            .filter(|effect| effect == &format!("reset ScreenCapture {BUNDLE}"))
            .count();
        assert_eq!(resets, 2);
    }

    #[test]
    fn request_arguments_spell_screen_recording_and_accessibility() {
        assert_eq!(
            request_arguments(SystemPermission::ScreenRecording),
            ["internal", "permission-request", "screen-recording"]
        );
        assert_eq!(
            request_arguments(SystemPermission::Accessibility),
            ["internal", "permission-request", "accessibility"]
        );
    }

    /// An inherited holder is the launching app, which Launch Services already knows.
    #[test]
    fn a_setup_for_an_inherited_holder_requests_without_resetting_or_registering() {
        let (permissions, scripted) = permissions(
            false,
            &[(
                SystemPermission::ScreenRecording,
                PermissionState::NotGranted,
            )],
        );
        assert_eq!(
            permissions.prepare_setup(SystemPermission::ScreenRecording, &|| false),
            Ok(SetupReadiness::Ready { cleared: false })
        );
        assert_eq!(effects(&scripted), ["probe", "request screen_recording"]);
    }

    #[test]
    fn settings_routes_and_reset_services_are_exact() {
        let (permissions, scripted) = permissions(true, &[]);
        for permission in SystemPermission::ALL {
            permissions.reset(permission).unwrap();
        }
        assert_eq!(
            effects(&scripted),
            [
                format!("reset Microphone {BUNDLE}"),
                format!("reset Camera {BUNDLE}"),
                format!("reset ScreenCapture {BUNDLE}"),
                format!("reset Accessibility {BUNDLE}"),
            ]
        );
        assert_eq!(
            SystemPermission::ALL.map(super::super::settings_uri),
            [
                "x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension?Privacy_Microphone",
                "x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension?Privacy_Camera",
                "x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension?Privacy_ScreenCapture",
                "x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension?Privacy_Accessibility",
            ]
        );
    }

    #[test]
    fn the_own_bundle_is_the_one_that_holds_the_executable() {
        let layout = Layout::for_target("aarch64-apple-darwin", "spaceterm-preflight").unwrap();
        let installation = Path::new("/data/installations").join("a".repeat(64));
        assert_eq!(
            own_bundle(&installation.join(layout.executable()), layout),
            Some(installation.join("SpaceTerm Core Preflight.app"))
        );
        let development =
            Layout::for_target("aarch64-apple-darwin", "spaceterm-development").unwrap();
        assert_eq!(
            own_bundle(
                Path::new(
                    "/target/development-apps/SpaceTerm Development.app/Contents/MacOS/spaceterm"
                ),
                development
            ),
            None,
            "the Development desktop's bundle is no installation"
        );
    }

    #[test]
    fn macos_27_names_the_accessibility_list_device_control() {
        assert_eq!(
            accessibility_naming(Some(26)),
            AccessibilityNaming::Accessibility
        );
        assert_eq!(
            accessibility_naming(Some(27)),
            AccessibilityNaming::DeviceControl
        );
        assert_eq!(
            accessibility_naming(None),
            AccessibilityNaming::DeviceControl
        );
    }

    #[test]
    fn this_macos_reports_its_major_version() {
        assert!(
            System::default()
                .os_major()
                .is_some_and(|major| major >= 26)
        );
    }

    /// Waits until no child asks for `permission`, as its owner thread reports.
    fn released(prompts: &PromptChildren, permission: SystemPermission) -> bool {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            if !prompts.waiting.lock().unwrap().contains(&permission) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    /// A child still waiting for an answer takes every repeated request for its permission, so
    /// repeated requests never stack children; another permission asks for itself.
    #[test]
    fn a_waiting_prompt_child_takes_repeated_requests_for_its_permission() {
        let prompts = PromptChildren::default();
        let limit = Duration::from_millis(500);
        let mut waiting = Command::new("/bin/sleep");
        waiting.arg("30");
        assert_eq!(
            prompts.start(SystemPermission::Microphone, &mut waiting, limit),
            Ok(())
        );

        // This command cannot start, so success proves the waiting child took the request.
        let mut missing = Command::new("/nonexistent/spaceterm");
        assert_eq!(
            prompts.start(SystemPermission::Microphone, &mut missing, limit),
            Ok(())
        );
        assert_eq!(
            prompts.start(SystemPermission::Camera, &mut missing, limit),
            Err(PermissionError::Unavailable)
        );

        // The owner stops the child at its limit, and the permission can be asked again.
        assert!(released(&prompts, SystemPermission::Microphone));
        assert_eq!(
            prompts.start(SystemPermission::Microphone, &mut missing, limit),
            Err(PermissionError::Unavailable)
        );
    }

    /// A child that ends, or never starts, leaves its permission free to be asked again.
    #[test]
    fn an_ended_prompt_child_releases_its_permission() {
        let prompts = PromptChildren::default();
        let limit = Duration::from_secs(5);
        let mut missing = Command::new("/nonexistent/spaceterm");
        assert_eq!(
            prompts.start(SystemPermission::Camera, &mut missing, limit),
            Err(PermissionError::Unavailable)
        );
        assert!(released(&prompts, SystemPermission::Camera));

        let mut answered = Command::new("/usr/bin/true");
        assert_eq!(
            prompts.start(SystemPermission::Camera, &mut answered, limit),
            Ok(())
        );
        assert!(released(&prompts, SystemPermission::Camera));
    }

    /// A waiting capture request child returns when the person answers, when its server ends, or
    /// at its limit, whichever comes first.
    #[test]
    fn a_waiting_capture_child_stops_when_answered_or_when_its_server_ends() {
        let poll = Duration::from_millis(5);
        let limit = Duration::from_secs(30);

        let (answer, decided) = std::sync::mpsc::sync_channel(1);
        answer.send(()).unwrap();
        let started = std::time::Instant::now();
        wait_for_answer(&decided, limit, poll, || true);
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "an answer ends the wait"
        );

        let (_answer, decided) = std::sync::mpsc::sync_channel::<()>(1);
        let checks = std::cell::Cell::new(0);
        let started = std::time::Instant::now();
        wait_for_answer(&decided, limit, poll, || {
            checks.set(checks.get() + 1);
            checks.get() < 3
        });
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "an ended server ends the wait"
        );
        assert_eq!(checks.get(), 3);

        let (_answer, decided) = std::sync::mpsc::sync_channel::<()>(1);
        let started = std::time::Instant::now();
        wait_for_answer(&decided, Duration::from_millis(50), poll, || true);
        assert!(started.elapsed() >= Duration::from_millis(50));
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the limit ends the wait"
        );
    }
}
