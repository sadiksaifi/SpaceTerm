//! `permissions`: the System Permissions programs in this machine's Terminal Sessions inherit
//! from SpaceTerm Core, and the ways to set one up.
//!
//! Only the machine itself sets these up: [route validation](crate::connection::route) refuses
//! a paired `--machine` before anything is sent, and SpaceTerm Core's lane refuses a paired
//! caller as well. Status and requests ask the running SpaceTerm Core over its account-local
//! lane, because it is the responsible process whose grants its Terminal Sessions receive.
//! `settings` opens System Settings from this command, which runs in the application the person
//! uses, because macOS brings System Settings forward only for the active application. `setup`
//! does both and waits for the person.
use super::{Context, Pending, Reply};
use crate::args::{PermissionName, PermissionsCommand};
use crate::contract::{
    Code, CorePermissions, Details, Envelope, Failure, MachineRef, PermissionRequested,
    PermissionSetUp, PermissionSettings, TimeoutDetails,
};
use crate::state::RouteKey;
use spaceterm_core::permissions::{
    AccessibilityNaming, AccessibilityScope, DetailedPermissions, PermissionHolder,
    PermissionState, PermissionsReport, RequestOutcome, SetupReadiness, SystemPermission,
};
use spaceterm_core::service::lane::{
    LaneReply, LaneRequest,
    client::{Lane, Session},
};
use std::time::{Duration, Instant};

/// A probe answers within three seconds.
const LIMIT: Duration = Duration::from_secs(30);
/// Launch Services answers within a second. A slower `open` is stuck and is stopped.
const OPEN_LIMIT: Duration = Duration::from_secs(10);
/// How long `setup` waits for the person without `--timeout`, as long as a capture prompt waits.
const SETUP_LIMIT: Duration = Duration::from_secs(600);
/// How often `setup` reads the authorization while it waits.
const SETUP_POLL: Duration = Duration::from_secs(1);
/// How long a stopped `setup` tries to cancel its preparation, well within the interruption's own
/// bound.
const CANCEL_LIMIT: Duration = Duration::from_secs(2);

pub fn run(context: &Context<'_>, command: Option<&PermissionsCommand>) -> Reply {
    let path = match command {
        None => "permissions",
        Some(PermissionsCommand::Request { .. }) => "permissions.request",
        Some(PermissionsCommand::Settings { .. }) => "permissions.settings",
        Some(PermissionsCommand::Setup { .. }) => "permissions.setup",
    };
    if !context.is_local() {
        return Reply::failure(path, None, Failure::new(Code::LocalOnly));
    }
    let core = match super::local_ref(context.identity) {
        Ok(core) => core,
        Err(failure) => return Reply::failure(path, None, failure),
    };
    if let Some(PermissionsCommand::Settings { permission }) = command {
        let deadline = Instant::now() + OPEN_LIMIT;
        return match open_settings(permission.permission(), &|| deadline) {
            Ok(()) => {
                let (envelope, text) = settings(core, permission.permission());
                Reply::new(&envelope, text)
            }
            Err(failure) => Reply::failure(path, Some(core), failure),
        };
    }
    // `setup` bounds everything it does, connecting included.
    let wait = Wait::new(context.timeout(SETUP_LIMIT));
    let mut connecting = Instant::now() + spaceterm_core::service::lane::admin::REQUEST_LIMIT;
    if matches!(command, Some(PermissionsCommand::Setup { .. })) {
        connecting = connecting.min(wait.end);
    }
    let opened = Pending::open(context, &RouteKey::Local)
        .map_err(super::Unopened::from)
        .and_then(|pending| {
            super::open_lane(
                context,
                &context.local_connection(),
                &RouteKey::Local,
                &pending,
                connecting,
            )
        });
    let mut opened = match opened {
        Ok(opened) => opened,
        Err(unopened) => return Reply::unopened(path, Some(core), unopened),
    };
    let deadline = || Instant::now() + context.timeout(LIMIT);
    match command {
        Some(PermissionsCommand::Request { permission }) => {
            let permission = permission.permission();
            let reply = opened
                .session
                .call(&LaneRequest::RequestPermission { permission }, deadline());
            // The report it was made against lets the text name the holder.
            let until = deadline();
            let report = read(&mut opened.session, false, &|| until).ok();
            match reply.map_err(super::lane_failure) {
                Ok(LaneReply::PermissionRequested(outcome)) => {
                    let report = report.as_ref().map(|detailed| &detailed.report);
                    let (mut envelope, text) =
                        requested(context, core, permission, outcome, report);
                    envelope.data.recovered_operations = opened.recovered;
                    Reply::new(&envelope, text)
                }
                Ok(_) => Reply::failure(path, Some(core), Failure::new(Code::ProtocolError)),
                Err(failure) => Reply::failure(path, Some(core), failure),
            }
        }
        Some(PermissionsCommand::Setup { permission }) => {
            let permission = permission.permission();
            let (mut envelope, text) = set_up(
                context,
                core,
                permission,
                &opened.lane,
                &mut opened.session,
                &wait,
                &open_settings,
            );
            envelope.data.recovered_operations = opened.recovered;
            Reply::new(&envelope, text)
        }
        _ => match read(&mut opened.session, true, &{
            let until = deadline();
            move || until
        }) {
            Ok(detailed) => {
                let (mut envelope, text) = match detailed.accessibility_scope {
                    None => status(core, &detailed.report),
                    Some(scope) => scoped_status(core, &detailed.report, scope),
                };
                envelope.data.recovered_operations = opened.recovered;
                Reply::new(&envelope, text)
            }
            Err(failure) => Reply::failure(path, Some(core), failure),
        },
    }
}

/// How long one lane call may still take. `deadline` is read again while the call waits.
type Deadline<'a> = &'a dyn Fn() -> Instant;

/// Opens System Settings at a permission's list, as [`open_settings`] does.
type Opener<'a> = &'a dyn Fn(SystemPermission, Deadline<'_>) -> Result<(), Failure>;

/// Reads every permission. A Core older than the detailed report answers without a scope, and may
/// name the Accessibility list as an earlier macOS did, so this Mac's version decides that name.
/// `apps` also lists the apps App control reaches, which takes the Core longer.
fn read(
    session: &mut Session,
    apps: bool,
    deadline: Deadline<'_>,
) -> Result<DetailedPermissions, Failure> {
    let request = if reports_apps(session) {
        LaneRequest::DetailedPermissions { apps }
    } else {
        LaneRequest::Permissions
    };
    let mut detailed = match session
        .call_within(&request, deadline)
        .map_err(super::lane_failure)?
    {
        LaneReply::DetailedPermissions(detailed) => *detailed,
        LaneReply::Permissions(report) => DetailedPermissions {
            report,
            accessibility_scope: None,
        },
        _ => return Err(Failure::new(Code::ProtocolError)),
    };
    if spaceterm_core::permissions::has_protection_override() {
        detailed.report.accessibility_naming = AccessibilityNaming::ProtectionOverride;
    }
    Ok(detailed)
}

/// Whether the running Core says which apps App control reaches.
fn reports_apps(session: &Session) -> bool {
    LaneRequest::DetailedPermissions { apps: true }.supported_at(session.selected())
}

/// How long a setup waits: until its deadline, or until Control-C.
struct Wait {
    started: Instant,
    end: Instant,
}

impl Wait {
    fn new(limit: Duration) -> Self {
        let started = Instant::now();
        Self {
            started,
            end: started + limit,
        }
    }

    /// Why the setup must stop now, if it must.
    fn over(&self) -> Option<Failure> {
        if crate::interrupt::interrupted() {
            Some(Failure::new(Code::Interrupted))
        } else if Instant::now() >= self.end {
            Some(timed_out(self.started.elapsed()))
        } else {
            None
        }
    }

    /// Runs one step for at most `limit`, or none once the setup must stop, so every effect is
    /// checked here. A step the setup's own end cut short failed for that reason, whatever it
    /// reports.
    fn step<T>(
        &self,
        limit: Duration,
        step: impl FnOnce(Deadline<'_>) -> Result<T, Failure>,
    ) -> Result<T, Failure> {
        if let Some(failure) = self.over() {
            return Err(failure);
        }
        let until = self.end.min(Instant::now() + limit);
        let result = step(&|| {
            if crate::interrupt::interrupted() {
                Instant::now()
            } else {
                until
            }
        });
        result.map_err(|failure| self.over().unwrap_or(failure))
    }
}

/// Asks for `permission`, shows the person what to do, and waits until macOS reports the grant.
fn set_up(
    context: &Context<'_>,
    core: MachineRef,
    permission: SystemPermission,
    lane: &Lane,
    session: &mut Session,
    wait: &Wait,
    open: Opener<'_>,
) -> (Envelope<PermissionSetUp>, String) {
    let mut data = PermissionSetUp {
        permission,
        state: None,
        accessibility_scope: None,
        steps: Vec::new(),
    };
    let result = follow(context, permission, lane, session, wait, open, &mut data);
    let text = match (&result, data.state) {
        (Ok(naming), _) => finished(permission, *naming, data.accessibility_scope.as_ref()),
        (Err(_), Some(PermissionState::Restricted)) => format!(
            "An administrator restricts {} on this Mac.\n",
            name(permission, here())
        ),
        (Err(_), _) => String::new(),
    };
    let envelope = match result {
        Ok(_) => Envelope::ok("permissions.setup", Some(core), data),
        Err(failure) => Envelope::error("permissions.setup", Some(core), failure, data),
    };
    (envelope, text)
}

/// Runs the setup, keeping what the last read found in `data`, and returns what System Settings
/// calls the Accessibility permission once `permission` is granted.
fn follow(
    context: &Context<'_>,
    permission: SystemPermission,
    lane: &Lane,
    session: &mut Session,
    wait: &Wait,
    open: Opener<'_>,
    data: &mut PermissionSetUp,
) -> Result<AccessibilityNaming, Failure> {
    // Ctrl-C ends the wait. What macOS already lists stays for the person to turn on or remove.
    let _cooperation = crate::interrupt::cooperate()?;
    let mut asked = false;
    let mut guided = false;
    loop {
        let DetailedPermissions {
            report,
            accessibility_scope,
        } = wait.step(LIMIT, |deadline| read(session, false, deadline))?;
        let naming = report.accessibility_naming;
        let state = report
            .state(permission)
            .unwrap_or(PermissionState::NotGranted);
        data.state = Some(state);
        if permission == SystemPermission::Accessibility {
            data.accessibility_scope = accessibility_scope;
        }
        match state {
            PermissionState::Granted => return Ok(naming),
            PermissionState::Restricted => return Err(Failure::new(Code::PermissionFailed)),
            // From macOS 27.3 a Screen Recording request raises the system's own message, which
            // System Settings would cover if it opened afterward. Its open list shows the entry.
            PermissionState::NotGranted
                if !guided
                    && naming == AccessibilityNaming::ProtectionOverride
                    && permission == SystemPermission::ScreenRecording =>
            {
                guided = true;
                guide(context, permission, &report, wait, open, data)?;
            }
            PermissionState::NotRequested | PermissionState::NotGranted if !asked => {
                asked = true;
                ask(permission, naming, lane, session, wait)?;
                continue;
            }
            PermissionState::NotRequested if data.steps.is_empty() => {
                data.steps = vec!["Answer the system prompt on this Mac.".to_owned()];
                show(context, &data.steps);
            }
            PermissionState::NotGranted if !guided => {
                guided = true;
                guide(context, permission, &report, wait, open, data)?;
            }
            PermissionState::NotRequested | PermissionState::NotGranted => {}
        }
        let next = Instant::now() + SETUP_POLL;
        while Instant::now() < next {
            if let Some(failure) = wait.over() {
                return Err(failure);
            }
            std::thread::sleep(crate::interrupt::TICK);
        }
    }
}

/// Opens System Settings at the list that holds `permission` and shows what to do there.
fn guide(
    context: &Context<'_>,
    permission: SystemPermission,
    report: &PermissionsReport,
    wait: &Wait,
    open: Opener<'_>,
    data: &mut PermissionSetUp,
) -> Result<(), Failure> {
    data.steps = steps(
        permission,
        report.accessibility_naming,
        holder_name(&report.holder),
    );
    wait.step(OPEN_LIMIT, |deadline| open(permission, deadline))?;
    show(context, &data.steps);
    Ok(())
}

/// Has the Core offer its entry in System Settings or show the system's prompt.
fn ask(
    permission: SystemPermission,
    naming: AccessibilityNaming,
    lane: &Lane,
    session: &mut Session,
    wait: &Wait,
) -> Result<(), Failure> {
    // Only a preparation can be cancelled once it was sent. An older Core's would forget what the
    // person decided about a prompt, and before macOS 27.3 one requests nothing for a permission
    // without a prompt, so those are requested directly.
    let prepares = if permission.prompts() {
        reports_apps(session)
    } else {
        naming == AccessibilityNaming::ProtectionOverride
    };
    if prepares {
        let setup = spaceterm_core::service::operations::random_operation_id()
            .map_err(crate::contract::from_core_error)?
            .to_string();
        let request = LaneRequest::PreparePermissionSetup {
            permission,
            setup: setup.clone(),
        };
        let prepared = wait.step(LIMIT, |deadline| {
            session
                .call_within(&request, deadline)
                .map_err(super::lane_failure)
        });
        match prepared {
            Ok(LaneReply::PermissionSetup(
                SetupReadiness::AlreadyGranted | SetupReadiness::Ready { .. },
            )) => {}
            Ok(_) => return Err(Failure::new(Code::ProtocolError)),
            Err(failure) => {
                // The Core may still be preparing, and must take no effect the person stopped.
                let by = Instant::now() + CANCEL_LIMIT;
                let _ = lane.session_by(by).map(|mut session| {
                    session.call_within(&LaneRequest::CancelPermissionSetup { setup }, &|| by)
                });
                return Err(failure);
            }
        }
    }
    // An older Core only removes its entry while it prepares.
    if prepares && reports_apps(session) {
        return Ok(());
    }
    let request = LaneRequest::RequestPermission { permission };
    match wait.step(LIMIT, |deadline| {
        session
            .call_within(&request, deadline)
            .map_err(super::lane_failure)
    })? {
        LaneReply::PermissionRequested(_) => Ok(()),
        _ => Err(Failure::new(Code::ProtocolError)),
    }
}

fn timed_out(elapsed: Duration) -> Failure {
    Failure::with(
        Code::Timeout,
        Details::Timeout(TimeoutDetails {
            elapsed_ms: u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX),
        }),
    )
}

/// Shows the steps on stderr while the command waits, because its result follows on stdout.
fn show(context: &Context<'_>, steps: &[String]) {
    if context.global.json || context.global.quiet {
        return;
    }
    let mut text = String::new();
    for (index, step) in steps.iter().enumerate() {
        text.push_str(&format!("{}. {step}\n", index + 1));
    }
    text.push_str("Waiting for macOS to confirm. Press Control-C to stop.\n");
    // A reader that stopped draining stderr must not hold the setup past its deadline.
    let _ = crate::interrupt::write_all(libc::STDERR_FILENO, text.as_bytes());
}

/// What the person does in System Settings to allow `permission` for `holder`, in order.
fn steps(permission: SystemPermission, naming: AccessibilityNaming, holder: &str) -> Vec<String> {
    match (naming, permission) {
        (AccessibilityNaming::ProtectionOverride, SystemPermission::Accessibility) => vec![
            format!("Click + under the list and choose {holder}."),
            "Click Choose Apps to allow only some apps, or Override System Protections to allow every app.".to_owned(),
            "For Choose Apps, click +, select the apps your task uses, click Add, enter your password or use Touch ID, then click Done. Programs can read these apps and press their buttons, but typing and pointer clicks may not get through.".to_owned(),
            "For Override System Protections, scroll to read each warning and click OK, then click Allow System & App Protection Override and enter your password.".to_owned(),
        ],
        (AccessibilityNaming::ProtectionOverride, SystemPermission::ScreenRecording) => vec![
            "If macOS asks about recording your screen, click Open System Settings, not Deny."
                .to_owned(),
            format!(
                "Turn on {holder} under {}. macOS may ask for your password or Touch ID.",
                pane(permission, naming)
            ),
            format!(
                "If macOS offers to quit {holder}, click Later. Quitting it ends your Terminal Sessions."
            ),
        ],
        _ => vec![format!(
            "Turn on {holder} in System Settings > Privacy & Security > {}.",
            pane(permission, naming)
        )],
    }
}

/// What a finished setup says, which claims no more than macOS confirmed.
fn finished(
    permission: SystemPermission,
    naming: AccessibilityNaming,
    scope: Option<&AccessibilityScope>,
) -> String {
    let name = name(permission, naming);
    let result = match scope {
        Some(AccessibilityScope::AllApps) => format!("{name} is on for all apps."),
        Some(AccessibilityScope::ChosenApps { .. }) => {
            format!("{name} is on for the apps you chose.")
        }
        None => format!("{name} is allowed."),
    };
    format!("{result} Quit and reopen any program that was already running.\n")
}

/// What System Settings calls the Accessibility permission on this Mac, when no report says.
fn here() -> AccessibilityNaming {
    if spaceterm_core::permissions::has_protection_override() {
        AccessibilityNaming::ProtectionOverride
    } else {
        AccessibilityNaming::default()
    }
}

/// The `permissions` envelope and its text.
pub(crate) fn status(
    core: MachineRef,
    report: &PermissionsReport,
) -> (Envelope<CorePermissions>, String) {
    status_with(core, report, None)
}

/// [`status`] with which apps App control reaches, from macOS 27.3.
fn scoped_status(
    core: MachineRef,
    report: &PermissionsReport,
    scope: AccessibilityScope,
) -> (Envelope<CorePermissions>, String) {
    let detail = match &scope {
        AccessibilityScope::AllApps => String::new(),
        AccessibilityScope::ChosenApps { always } => {
            let mut names: Vec<_> = always
                .iter()
                .flatten()
                .map(|app| app.name.as_str())
                .collect();
            names.sort_by_key(|name| name.to_lowercase());
            let mut detail = if names.is_empty() {
                String::new()
            } else {
                format!(
                    "Programs can use these apps at any time: {}.\n",
                    names.join(", ")
                )
            };
            detail.push_str(
                "Apps set to Ask First, or kept outside your Applications folders, aren\u{2019}t listed here.\n",
            );
            detail
        }
    };
    let (envelope, text) = status_with(core, report, Some(scope));
    (envelope, text + &detail)
}

fn status_with(
    core: MachineRef,
    report: &PermissionsReport,
    scope: Option<AccessibilityScope>,
) -> (Envelope<CorePermissions>, String) {
    let naming = report.accessibility_naming;
    let width = report
        .permissions
        .iter()
        .map(|reading| name(reading.permission, naming).len())
        .max()
        .unwrap_or(0);
    let mut text = String::new();
    for reading in &report.permissions {
        text.push_str(&format!(
            "{:width$}  {}\n",
            name(reading.permission, naming),
            match &scope {
                Some(AccessibilityScope::AllApps)
                    if reading.permission == SystemPermission::Accessibility =>
                {
                    "allowed for all apps"
                }
                Some(AccessibilityScope::ChosenApps { .. })
                    if reading.permission == SystemPermission::Accessibility =>
                {
                    "allowed for chosen apps"
                }
                _ => state(reading.state),
            },
        ));
    }
    text.push_str(&holder_sentence(&report.holder));
    text.push('\n');
    if naming == AccessibilityNaming::ProtectionOverride
        && scope.is_none()
        && report.state(SystemPermission::Accessibility) == Some(PermissionState::Granted)
    {
        text.push_str("Update SpaceTerm Core to see which apps App control reaches.\n");
    }
    let envelope = Envelope::ok(
        "permissions",
        Some(core),
        CorePermissions {
            permissions: report.permissions.clone(),
            accessibility_naming: naming,
            accessibility_scope: scope,
            holder: report.holder.clone(),
        },
    );
    (envelope, text)
}

/// The `permissions.request` envelope and its text.
pub(crate) fn requested(
    context: &Context<'_>,
    core: MachineRef,
    permission: SystemPermission,
    outcome: RequestOutcome,
    report: Option<&PermissionsReport>,
) -> (Envelope<PermissionRequested>, String) {
    let naming = report.map_or_else(here, |report| report.accessibility_naming);
    let product = spaceterm_core::service::bundle_name(context.identity)
        .and_then(|name| name.strip_suffix(".app"))
        .unwrap_or("SpaceTerm");
    let holder = report.map_or(product, |report| holder_name(&report.holder));
    let name = name(permission, naming);
    let settings = || {
        context.command_line(
            &core,
            &[
                "permissions",
                "settings",
                PermissionName::of(permission).spelling(),
            ],
        )
    };
    let text = match outcome {
        RequestOutcome::Requested if permission.prompts() => {
            "Answer the system prompt on this Mac.".to_owned()
        }
        // From macOS 27.3 the person adds the holder and chooses its apps, which takes more than
        // one sentence.
        RequestOutcome::Requested
            if naming == AccessibilityNaming::ProtectionOverride
                && permission == SystemPermission::Accessibility =>
        {
            format!(
                "Add {holder} in System Settings > Privacy & Security > {}. Follow the steps with: {}",
                pane(permission, naming),
                context.command_line(&core, &["permissions", "setup", "app-control"])
            )
        }
        RequestOutcome::Requested => format!(
            "Turn on {holder} in System Settings > Privacy & Security > {}. Open it with: {}",
            pane(permission, naming),
            settings()
        ),
        RequestOutcome::Decided {
            state: PermissionState::Granted,
        } => format!("{name} is already allowed."),
        RequestOutcome::Decided {
            state: PermissionState::Restricted,
        } => format!("An administrator restricts {name} on this Mac."),
        RequestOutcome::Decided { .. } => format!(
            "{name} was denied. Turn on {holder} in System Settings > Privacy & Security > {}. Open it with: {}",
            pane(permission, naming),
            settings()
        ),
    };
    let envelope = Envelope::ok(
        "permissions.request",
        Some(core),
        PermissionRequested {
            permission,
            outcome,
        },
    );
    (envelope, format!("{text}\n"))
}

/// Opens System Settings at the list that holds `permission`, through Launch Services.
fn open_settings(permission: SystemPermission, deadline: Deadline<'_>) -> Result<(), Failure> {
    if !cfg!(target_os = "macos") {
        return Err(Failure::new(Code::Unsupported));
    }
    let mut child = std::process::Command::new("/usr/bin/open")
        .arg(spaceterm_core::permissions::settings_uri(permission))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|_| Failure::new(Code::PermissionFailed))?;
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(_)) => return Err(Failure::new(Code::PermissionFailed)),
            Ok(None) if Instant::now() < deadline() => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Ok(None) | Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Failure::new(Code::PermissionFailed));
            }
        }
    }
}

/// The `permissions.settings` envelope and its text.
pub(crate) fn settings(
    core: MachineRef,
    permission: SystemPermission,
) -> (Envelope<PermissionSettings>, String) {
    let envelope = Envelope::ok(
        "permissions.settings",
        Some(core),
        PermissionSettings { permission },
    );
    (
        envelope,
        format!(
            "Opened System Settings > Privacy & Security > {}.\n",
            pane(permission, here())
        ),
    )
}

/// The permission's name in running text, as System Settings names it.
fn name(permission: SystemPermission, naming: AccessibilityNaming) -> &'static str {
    match (permission, naming) {
        (SystemPermission::Microphone, _) => "Microphone",
        (SystemPermission::Camera, _) => "Camera",
        (SystemPermission::ScreenRecording, _) => "Screen Recording",
        (SystemPermission::Accessibility, AccessibilityNaming::Accessibility) => "Accessibility",
        (SystemPermission::Accessibility, AccessibilityNaming::DeviceControl) => "Device Control",
        (SystemPermission::Accessibility, AccessibilityNaming::ProtectionOverride) => "App control",
    }
}

/// The System Settings list that holds the permission.
fn pane(permission: SystemPermission, naming: AccessibilityNaming) -> &'static str {
    match (permission, naming) {
        (SystemPermission::Microphone, _) => "Microphone",
        (SystemPermission::Camera, _) => "Camera",
        (SystemPermission::ScreenRecording, _) => "Screen & System Audio Recording",
        (SystemPermission::Accessibility, AccessibilityNaming::Accessibility) => "Accessibility",
        (SystemPermission::Accessibility, AccessibilityNaming::DeviceControl) => {
            "Device Control and Data Access"
        }
        (SystemPermission::Accessibility, AccessibilityNaming::ProtectionOverride) => {
            "System & App Protection Override"
        }
    }
}

fn state(state: PermissionState) -> &'static str {
    match state {
        PermissionState::NotRequested => "not requested",
        PermissionState::Granted => "allowed",
        PermissionState::NotGranted => "not allowed",
        PermissionState::Restricted => "restricted by an administrator",
    }
}

fn holder_name(holder: &PermissionHolder) -> &str {
    match holder {
        PermissionHolder::Core { name, .. } => name,
        PermissionHolder::Launcher => "the app that started SpaceTerm",
    }
}

fn holder_sentence(holder: &PermissionHolder) -> String {
    match holder {
        PermissionHolder::Core { name, .. } => {
            format!("System Settings lists these permissions under {name}.")
        }
        PermissionHolder::Launcher => {
            "The app that started SpaceTerm holds these permissions.".to_owned()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::args::Global;
    use spaceterm_core::permissions::{PermissionReading, PermissionsReport};

    fn core() -> MachineRef {
        MachineRef {
            id: "ab".repeat(32),
            name: "local".into(),
            route: "local".into(),
        }
    }

    fn report(holder: PermissionHolder) -> PermissionsReport {
        PermissionsReport {
            permissions: vec![
                PermissionReading {
                    permission: SystemPermission::Microphone,
                    state: PermissionState::NotRequested,
                },
                PermissionReading {
                    permission: SystemPermission::Camera,
                    state: PermissionState::NotGranted,
                },
                PermissionReading {
                    permission: SystemPermission::ScreenRecording,
                    state: PermissionState::Granted,
                },
                PermissionReading {
                    permission: SystemPermission::Accessibility,
                    state: PermissionState::NotGranted,
                },
            ],
            accessibility_naming: AccessibilityNaming::DeviceControl,
            holder,
            resettable: true,
        }
    }

    fn global(core: Option<&str>) -> Global {
        Global {
            machine: core.map(Into::into),
            agent: None,
            json: true,
            quiet: false,
            verbose: false,
            no_input: true,
            timeout: None,
        }
    }

    #[test]
    fn the_status_names_each_permission_and_its_holder() {
        let (envelope, text) = status(
            core(),
            &report(PermissionHolder::Core {
                name: "SpaceTerm".into(),
                bundle: None,
            }),
        );
        crate::contract::golden::assert_golden("permissions", &envelope);
        assert_eq!(
            text,
            "Microphone        not requested\n\
             Camera            not allowed\n\
             Screen Recording  allowed\n\
             Device Control    not allowed\n\
             System Settings lists these permissions under SpaceTerm.\n"
        );
        let (_, text) = status(core(), &report(PermissionHolder::Launcher));
        assert!(text.ends_with("The app that started SpaceTerm holds these permissions.\n"));
    }

    /// macOS 27.3 trusts a Core as soon as one app is allowed, so the status says how far that
    /// reaches and what macOS does not tell.
    #[test]
    fn the_status_from_macos_27_3_says_which_apps_are_allowed() {
        let mut held = report(PermissionHolder::Core {
            name: "SpaceTerm Core".into(),
            bundle: None,
        });
        held.accessibility_naming = AccessibilityNaming::ProtectionOverride;
        held.permissions[3].state = PermissionState::Granted;
        let app = |name: &str| spaceterm_core::permissions::AllowedApp {
            identifier: format!("com.example.{name}"),
            name: name.into(),
            path: format!("/Applications/{name}.app").into(),
        };
        let chosen = |always| AccessibilityScope::ChosenApps {
            always: Some(always),
        };

        let (envelope, text) =
            scoped_status(core(), &held, chosen(vec![app("Safari"), app("calendar")]));
        crate::contract::golden::assert_golden("permissions_chosen_apps", &envelope);
        assert_eq!(
            text,
            "Microphone        not requested\n\
             Camera            not allowed\n\
             Screen Recording  allowed\n\
             App control       allowed for chosen apps\n\
             System Settings lists these permissions under SpaceTerm Core.\n\
             Programs can use these apps at any time: calendar, Safari.\n\
             Apps set to Ask First, or kept outside your Applications folders, aren\u{2019}t listed here.\n"
        );
        let (_, text) = scoped_status(core(), &held, chosen(Vec::new()));
        assert!(!text.contains("at any time"));
        let (_, text) = scoped_status(core(), &held, AccessibilityScope::AllApps);
        assert!(text.contains("App control       allowed for all apps\n"));
        assert!(!text.contains("Ask First"));
    }

    #[test]
    fn a_setup_names_the_steps_of_this_macos_and_the_scope_it_ends_with() {
        let steps = |permission, naming| steps(permission, naming, "SpaceTerm Core");
        assert_eq!(
            steps(
                SystemPermission::Accessibility,
                AccessibilityNaming::DeviceControl
            ),
            [
                "Turn on SpaceTerm Core in System Settings > Privacy & Security > Device Control and Data Access."
            ]
        );
        let accessibility = steps(
            SystemPermission::Accessibility,
            AccessibilityNaming::ProtectionOverride,
        );
        assert_eq!(
            accessibility[0],
            "Click + under the list and choose SpaceTerm Core."
        );
        let recording = steps(
            SystemPermission::ScreenRecording,
            AccessibilityNaming::ProtectionOverride,
        );
        assert!(
            recording[2].contains("click Later"),
            "quitting SpaceTerm Core ends Terminal Sessions"
        );
        let chosen = AccessibilityScope::ChosenApps { always: None };
        assert!(
            finished(
                SystemPermission::Accessibility,
                AccessibilityNaming::ProtectionOverride,
                Some(&chosen)
            )
            .starts_with("App control is on for the apps you chose.")
        );
        let envelope = Envelope::error(
            "permissions.setup",
            Some(core()),
            timed_out(Duration::from_secs(30)),
            PermissionSetUp {
                permission: SystemPermission::Accessibility,
                state: Some(PermissionState::NotGranted),
                accessibility_scope: None,
                steps: accessibility,
            },
        );
        crate::contract::golden::assert_golden("permissions_setup_timeout", &envelope);
    }

    /// A Core that answers reads with one state, and finishes a preparation only when `prepares`.
    struct Stalled {
        state: PermissionState,
        prepares: bool,
        requests: std::sync::Arc<std::sync::Mutex<Vec<LaneRequest>>>,
    }

    impl spaceterm_core::service::lane::client::Connector for Stalled {
        fn connect(
            &self,
            _: Instant,
        ) -> Result<spaceterm_core::service::lane::client::Connected, spaceterm_core::CoreError>
        {
            let version = spaceterm_core::protocol::version::SERVICE;
            let connection = StalledConnection {
                state: self.state,
                prepares: self.prepares,
                requests: std::sync::Arc::clone(&self.requests),
            };
            Ok((Box::new(connection), version, version))
        }
    }

    struct StalledConnection {
        state: PermissionState,
        prepares: bool,
        requests: std::sync::Arc<std::sync::Mutex<Vec<LaneRequest>>>,
    }

    impl spaceterm_client::admission::Preamble for StalledConnection {
        fn send(&mut self, frame: &[u8], _: Instant) -> Result<(), spaceterm_core::CoreError> {
            let request = serde_json::from_slice(frame).unwrap();
            self.requests.lock().unwrap().push(request);
            Ok(())
        }
        fn receive(
            &mut self,
            _: usize,
            deadline: Instant,
        ) -> Result<Vec<u8>, spaceterm_core::CoreError> {
            let request = self.requests.lock().unwrap().last().cloned();
            let reply = match request {
                Some(LaneRequest::DetailedPermissions { .. }) => {
                    let mut report = report(PermissionHolder::Launcher);
                    report.accessibility_naming = AccessibilityNaming::ProtectionOverride;
                    report.permissions[2].state = self.state;
                    report.permissions[3].state = self.state;
                    LaneReply::DetailedPermissions(Box::new(DetailedPermissions {
                        report,
                        accessibility_scope: None,
                    }))
                }
                Some(LaneRequest::PreparePermissionSetup { .. }) if self.prepares => {
                    LaneReply::PermissionSetup(SetupReadiness::Ready { cleared: true })
                }
                _ => {
                    std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
                    return Err(spaceterm_core::CoreError::Protocol);
                }
            };
            Ok(serde_json::to_vec(&reply).unwrap())
        }
    }

    /// Runs a setup that must open nothing against a [`Stalled`] Core for at most `limit`.
    fn stalled(
        permission: SystemPermission,
        state: PermissionState,
        limit: Duration,
    ) -> (Envelope<PermissionSetUp>, Vec<LaneRequest>) {
        let (envelope, requests, opened) = scripted(permission, state, false, limit);
        assert!(opened.is_empty());
        (envelope, requests)
    }

    /// Runs a setup against a [`Stalled`] Core for at most `limit`. Also returns how many requests
    /// the Core had received each time System Settings opened.
    fn scripted(
        permission: SystemPermission,
        state: PermissionState,
        prepares: bool,
        limit: Duration,
    ) -> (Envelope<PermissionSetUp>, Vec<LaneRequest>, Vec<usize>) {
        let requests: std::sync::Arc<std::sync::Mutex<Vec<LaneRequest>>> =
            std::sync::Arc::default();
        let opened = std::cell::RefCell::new(Vec::new());
        let lane = Lane::over(std::sync::Arc::new(Stalled {
            state,
            prepares,
            requests: std::sync::Arc::clone(&requests),
        }));
        let mut session = lane.session().unwrap();
        let global = global(None);
        let context = Context {
            credentials: crate::connection::CliCredentials::new("spaceterm"),
            facts: Default::default(),
            state: Default::default(),
            identity: "spaceterm",
            global: &global,
        };
        let (envelope, _) = set_up(
            &context,
            core(),
            permission,
            &lane,
            &mut session,
            &Wait::new(limit),
            &|_, _| {
                opened.borrow_mut().push(requests.lock().unwrap().len());
                Ok(())
            },
        );
        let requests = requests.lock().unwrap().clone();
        (envelope, requests, opened.into_inner())
    }

    /// System Settings would cover the system's Screen Recording message if it opened after the
    /// request, while App control's open page keeps its menu from before one.
    #[test]
    fn only_screen_recording_opens_system_settings_before_it_asks() {
        let run = |permission| {
            let limit = Duration::from_millis(1500);
            let (_, requests, opened) =
                scripted(permission, PermissionState::NotGranted, true, limit);
            let asked = requests
                .iter()
                .position(|request| matches!(request, LaneRequest::PreparePermissionSetup { .. }))
                .expect("the setup asks");
            let [opened] = opened[..] else {
                panic!("System Settings opens once: {opened:?}");
            };
            opened <= asked
        };
        assert!(run(SystemPermission::ScreenRecording));
        assert!(!run(SystemPermission::Accessibility));
    }

    #[test]
    fn a_setup_past_its_deadline_takes_no_step() {
        let wait = Wait::new(Duration::ZERO);
        let step = wait.step(OPEN_LIMIT, |_| -> Result<(), Failure> {
            panic!("an expired setup opens nothing")
        });
        assert_eq!(step.unwrap_err().code, Code::Timeout);
    }

    #[test]
    fn a_setup_that_times_out_while_the_core_prepares_cancels_the_preparation() {
        for (permission, state) in [
            (SystemPermission::Accessibility, PermissionState::NotGranted),
            // Its report scripts no other state for the microphone.
            (SystemPermission::Microphone, PermissionState::NotRequested),
        ] {
            let started = Instant::now();
            let (envelope, requests) = stalled(permission, state, Duration::from_millis(300));

            assert!(started.elapsed() < Duration::from_secs(5));
            assert_eq!(envelope.error.as_ref().unwrap().code, Code::Timeout);
            assert_eq!(envelope.data.body.state, Some(state));
            let [
                LaneRequest::DetailedPermissions { .. },
                LaneRequest::PreparePermissionSetup {
                    setup: prepared, ..
                },
                LaneRequest::CancelPermissionSetup { setup: cancelled },
            ] = requests.as_slice()
            else {
                panic!("a preparation and its cancellation: {requests:?}");
            };
            assert_eq!(prepared, cancelled);
        }
    }

    #[test]
    fn a_setup_already_allowed_changes_nothing() {
        let (envelope, requests) = stalled(
            SystemPermission::Accessibility,
            PermissionState::Granted,
            Duration::from_secs(5),
        );

        assert!(envelope.error.is_none());
        assert_eq!(envelope.data.body.state, Some(PermissionState::Granted));
        assert_eq!(requests, [LaneRequest::DetailedPermissions { apps: false }]);
    }

    #[test]
    fn a_request_says_what_the_person_does_next() {
        let global = global(None);
        let context = Context {
            credentials: crate::connection::CliCredentials::new("spaceterm"),
            facts: Default::default(),
            state: Default::default(),
            identity: "spaceterm",
            global: &global,
        };
        let held = report(PermissionHolder::Core {
            name: "SpaceTerm".into(),
            bundle: None,
        });
        let text =
            |permission, outcome| requested(&context, core(), permission, outcome, Some(&held)).1;
        assert_eq!(
            text(SystemPermission::Microphone, RequestOutcome::Requested),
            "Answer the system prompt on this Mac.\n"
        );
        assert_eq!(
            text(SystemPermission::Camera, RequestOutcome::Requested),
            "Answer the system prompt on this Mac.\n"
        );
        assert_eq!(
            text(
                SystemPermission::Camera,
                RequestOutcome::Decided {
                    state: PermissionState::NotGranted
                }
            ),
            "Camera was denied. Turn on SpaceTerm in System Settings > Privacy & Security > Camera. Open it with: spaceterm --machine local permissions settings camera\n"
        );
        assert_eq!(
            text(SystemPermission::Accessibility, RequestOutcome::Requested),
            "Turn on SpaceTerm in System Settings > Privacy & Security > Device Control and Data Access. Open it with: spaceterm --machine local permissions settings accessibility\n"
        );
        assert_eq!(
            text(
                SystemPermission::Microphone,
                RequestOutcome::Decided {
                    state: PermissionState::NotGranted
                }
            ),
            "Microphone was denied. Turn on SpaceTerm in System Settings > Privacy & Security > Microphone. Open it with: spaceterm --machine local permissions settings microphone\n"
        );
        assert_eq!(
            text(
                SystemPermission::ScreenRecording,
                RequestOutcome::Decided {
                    state: PermissionState::Granted
                }
            ),
            "Screen Recording is already allowed.\n"
        );
        let (envelope, _) = requested(
            &context,
            core(),
            SystemPermission::Microphone,
            RequestOutcome::Requested,
            Some(&held),
        );
        crate::contract::golden::assert_golden("permissions_request", &envelope);
    }

    #[test]
    fn a_paired_machine_is_refused_before_anything_is_sent() {
        let global = global(Some("studio"));
        let context = Context {
            credentials: crate::connection::CliCredentials::new("spaceterm-development"),
            facts: Default::default(),
            state: Default::default(),
            identity: "spaceterm-development",
            global: &global,
        };
        for command in [
            None,
            Some(PermissionsCommand::Request {
                permission: PermissionName::Microphone,
            }),
            Some(PermissionsCommand::Settings {
                permission: PermissionName::ScreenRecording,
            }),
            Some(PermissionsCommand::Setup {
                permission: PermissionName::Accessibility,
            }),
        ] {
            let reply = run(&context, command.as_ref());
            let mut stdout = Vec::new();
            let mut stderr = Vec::new();
            let exit = reply.write(
                crate::contract::Mode {
                    json: true,
                    ..crate::contract::Mode::default()
                },
                &mut stdout,
                &mut stderr,
            );
            let value: serde_json::Value = serde_json::from_slice(&stdout).unwrap();
            assert_eq!(value["error"]["code"], "local_only", "{command:?}");
            assert_eq!(value["machine"], serde_json::Value::Null);
            assert_eq!(exit, Code::LocalOnly.exit());
        }
    }
}
