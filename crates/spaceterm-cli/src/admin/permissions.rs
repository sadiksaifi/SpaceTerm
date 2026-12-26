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
use spaceterm_core::service::lane::{LaneReply, LaneRequest, client::Session};
use std::io::Write as _;
use std::time::{Duration, Instant};

/// A probe answers within three seconds.
const LIMIT: Duration = Duration::from_secs(30);
/// Launch Services answers within a second. A slower `open` is stuck and is stopped.
const OPEN_LIMIT: Duration = Duration::from_secs(10);
/// How long `setup` waits for the person without `--timeout`, as long as a capture prompt waits.
const SETUP_LIMIT: Duration = Duration::from_secs(600);
/// How often `setup` reads the authorization while it waits.
const SETUP_POLL: Duration = Duration::from_secs(1);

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
        return match open_settings(permission.permission()) {
            Ok(()) => {
                let (envelope, text) = settings(core, permission.permission());
                Reply::new(&envelope, text)
            }
            Err(failure) => Reply::failure(path, Some(core), failure),
        };
    }
    let opened = Pending::open(context, &RouteKey::Local)
        .map_err(super::Unopened::from)
        .and_then(|pending| {
            super::open_lane(
                context,
                &context.local_connection(),
                &RouteKey::Local,
                &pending,
                Instant::now() + spaceterm_core::service::lane::admin::REQUEST_LIMIT,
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
            let report = read(&mut opened.session, deadline()).ok();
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
            let (mut envelope, text) = set_up(context, core, permission, &mut opened.session);
            envelope.data.recovered_operations = opened.recovered;
            Reply::new(&envelope, text)
        }
        _ => match read(&mut opened.session, deadline()) {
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

/// Reads every permission. A Core older than the detailed report answers without a scope.
fn read(session: &mut Session, deadline: Instant) -> Result<DetailedPermissions, Failure> {
    let detailed = LaneRequest::DetailedPermissions {};
    let request = if detailed.supported_at(session.selected()) {
        detailed
    } else {
        LaneRequest::Permissions
    };
    match session
        .call(&request, deadline)
        .map_err(super::lane_failure)?
    {
        LaneReply::DetailedPermissions(detailed) => Ok(*detailed),
        LaneReply::Permissions(report) => Ok(DetailedPermissions {
            report,
            accessibility_scope: None,
        }),
        _ => Err(Failure::new(Code::ProtocolError)),
    }
}

/// Asks for `permission`, shows the person what to do, and waits until macOS reports the grant.
fn set_up(
    context: &Context<'_>,
    core: MachineRef,
    permission: SystemPermission,
    session: &mut Session,
) -> (Envelope<PermissionSetUp>, String) {
    let mut data = PermissionSetUp {
        permission,
        state: PermissionState::NotGranted,
        accessibility_scope: None,
        steps: Vec::new(),
    };
    let result = follow(context, permission, session, &mut data);
    let text = match (&result, data.state) {
        (Ok(naming), _) => finished(permission, *naming, data.accessibility_scope.as_ref()),
        (Err(_), PermissionState::Restricted) => format!(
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
    session: &mut Session,
    data: &mut PermissionSetUp,
) -> Result<AccessibilityNaming, Failure> {
    // Ctrl-C ends the wait. What macOS already lists stays for the person to turn on or remove.
    let _cooperation = crate::interrupt::cooperate()?;
    let started = Instant::now();
    let end = started + context.timeout(SETUP_LIMIT);
    let bounded = || end.min(Instant::now() + LIMIT);
    let first = read(session, bounded())?;
    // Only macOS 27.3 can hold an entry that a request does not offer again, so its setup removes
    // that entry first. Elsewhere a request lists the holder to turn on or shows the prompt.
    let prepares = first.report.accessibility_naming == AccessibilityNaming::ProtectionOverride
        && !permission.prompts();
    let request = if prepares {
        LaneRequest::PreparePermissionSetup {
            permission,
            setup: spaceterm_core::service::operations::random_operation_id()
                .map_err(crate::contract::from_core_error)?
                .to_string(),
        }
    } else {
        LaneRequest::RequestPermission { permission }
    };
    match session
        .call(&request, bounded())
        .map_err(super::lane_failure)?
    {
        LaneReply::PermissionRequested(_)
        | LaneReply::PermissionSetup(
            SetupReadiness::AlreadyGranted | SetupReadiness::Ready { .. },
        ) => {}
        _ => return Err(Failure::new(Code::ProtocolError)),
    }
    let mut guided = false;
    loop {
        let DetailedPermissions {
            report,
            accessibility_scope,
        } = read(session, bounded())?;
        let naming = report.accessibility_naming;
        data.state = report
            .state(permission)
            .unwrap_or(PermissionState::NotGranted);
        match data.state {
            PermissionState::Granted => {
                if permission == SystemPermission::Accessibility {
                    data.accessibility_scope = accessibility_scope;
                }
                return Ok(naming);
            }
            PermissionState::Restricted => return Err(Failure::new(Code::PermissionFailed)),
            PermissionState::NotRequested if data.steps.is_empty() => {
                data.steps = vec!["Answer the system prompt on this Mac.".to_owned()];
                show(context, &data.steps);
            }
            PermissionState::NotGranted if !guided => {
                guided = true;
                data.steps = steps(permission, naming, holder_name(&report.holder));
                open_settings(permission)?;
                show(context, &data.steps);
            }
            PermissionState::NotRequested | PermissionState::NotGranted => {}
        }
        let next = Instant::now() + SETUP_POLL;
        while Instant::now() < next {
            if crate::interrupt::interrupted() {
                return Err(Failure::new(Code::Interrupted));
            }
            if Instant::now() >= end {
                return Err(timed_out(started.elapsed()));
            }
            std::thread::sleep(crate::interrupt::TICK);
        }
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
    let _ = std::io::stderr().lock().write_all(text.as_bytes());
}

/// What the person does in System Settings to allow `permission` for `holder`, in order.
fn steps(permission: SystemPermission, naming: AccessibilityNaming, holder: &str) -> Vec<String> {
    match (naming, permission) {
        (AccessibilityNaming::ProtectionOverride, SystemPermission::Accessibility) => vec![
            format!("Click + under the list and choose {holder}."),
            "Click Choose Apps to allow only some apps, or Override System Protections to allow every app.".to_owned(),
            "For Choose Apps, click +, select the apps your task uses, click Add, then click Done. Programs can read these apps and press their buttons, but typing and pointer clicks may not get through.".to_owned(),
            "For Override System Protections, confirm each warning, then click Allow System & App Protection Override.".to_owned(),
        ],
        (AccessibilityNaming::ProtectionOverride, SystemPermission::ScreenRecording) => vec![
            "If macOS asks about recording your screen, click Open System Settings, not Deny."
                .to_owned(),
            format!(
                "Turn on {holder} under {}.",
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
            let mut names: Vec<_> = always.iter().map(|app| app.name.as_str()).collect();
            names.sort_by_key(|name| name.to_lowercase());
            let mut detail = if names.is_empty() {
                String::new()
            } else {
                format!(
                    "Programs can use these apps at any time: {}.\n",
                    names.join(", ")
                )
            };
            detail.push_str("macOS doesn\u{2019}t say which apps are set to Ask First.\n");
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
fn open_settings(permission: SystemPermission) -> Result<(), Failure> {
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
    let deadline = Instant::now() + OPEN_LIMIT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(_)) => return Err(Failure::new(Code::PermissionFailed)),
            Ok(None) if Instant::now() < deadline => {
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
        let chosen = |always| AccessibilityScope::ChosenApps { always };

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
             macOS doesn\u{2019}t say which apps are set to Ask First.\n"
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
        let chosen = AccessibilityScope::ChosenApps { always: Vec::new() };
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
                state: PermissionState::NotGranted,
                accessibility_scope: None,
                steps: accessibility,
            },
        );
        crate::contract::golden::assert_golden("permissions_setup_timeout", &envelope);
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
