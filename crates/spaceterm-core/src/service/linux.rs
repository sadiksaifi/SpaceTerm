//! The owning account's systemd user manager and scoped logind authorization.
use super::*;
use std::os::unix::fs::DirBuilderExt;

const UNIT_PROPERTIES: &str = "--property=LoadState,ActiveState,Result,MainPID,TasksCurrent,FragmentPath,DropInPaths,NeedDaemonReload";

pub(super) struct UserService {
    directory: PathBuf,
    name: String,
    identity: String,
    uid: u32,
}
impl UserService {
    pub(super) fn new(paths: &Paths, identity: &str) -> Result<Self, CoreError> {
        let home = paths
            .data
            .parent()
            .and_then(Path::parent)
            .and_then(Path::parent)
            .and_then(Path::parent)
            .ok_or(CoreError::StorageUnavailable)?;
        Ok(Self {
            directory: home.join(".config/systemd/user"),
            name: format!("com.peblon.{identity}.core.service"),
            identity: identity.into(),
            // SAFETY: geteuid has no preconditions; Paths rejects root and mismatched accounts.
            uid: unsafe { libc::geteuid() },
        })
    }
    fn registration(&self) -> registration::Registration {
        registration::Registration {
            directory: self.directory.clone(),
            name: self.name.clone(),
        }
    }
    /// The executable of `runtime`, quoted for an `ExecStart` line.
    fn exec(&self, runtime: &Path) -> Result<String, CoreError> {
        let executable = runtime.join(
            super::runtime::Layout::host(&self.identity)
                .ok_or(CoreError::RuntimeUnavailable)?
                .executable(),
        );
        let executable = executable.to_str().ok_or(CoreError::RuntimeUnavailable)?;
        Ok(super::unit::quote(executable))
    }
    /// The executable of `runtime`, unquoted.
    fn executable(&self, runtime: &Path) -> Result<String, CoreError> {
        let executable = runtime.join(
            super::runtime::Layout::host(&self.identity)
                .ok_or(CoreError::RuntimeUnavailable)?
                .executable(),
        );
        executable
            .to_str()
            .map(str::to_owned)
            .ok_or(CoreError::RuntimeUnavailable)
    }
    /// The recovery entry's unit name, beside the server's.
    fn recovery_name(&self) -> String {
        format!("com.peblon.{}.core-recovery.service", self.identity)
    }
    /// A oneshot unit that runs `runtime`'s recovery helper at the next start of the user
    /// manager. The helper may wait for a readiness deadline and a return, so no start timeout
    /// applies.
    fn recovery_contents(&self, runtime: &Path) -> Result<Vec<u8>, CoreError> {
        let quoted = self.exec(runtime)?;
        Ok(format!("[Unit]\nDescription=SpaceTerm Core update recovery ({})\n\n[Service]\nType=oneshot\nExecStart=\"{quoted}\" internal helper --identity {}\nTimeoutStartSec=infinity\nUMask=0077\n\n[Install]\nWantedBy=default.target\n", self.identity, self.identity).into_bytes())
    }
    fn contents(&self, runtime: &Path) -> Result<Vec<u8>, CoreError> {
        Ok(super::unit::systemd_unit(&self.identity, &self.executable(runtime)?).into_bytes())
    }
    fn manager(&self, program: &str, args: &[OsString]) -> Result<Vec<u8>, CoreError> {
        self.manager_within(program, args, Duration::from_secs(20))
    }
    fn manager_within(
        &self,
        program: &str,
        args: &[OsString],
        limit: Duration,
    ) -> Result<Vec<u8>, CoreError> {
        let mut command = Command::new(program);
        command
            .arg("--user")
            .args(args)
            .env("XDG_RUNTIME_DIR", format!("/run/user/{}", self.uid))
            .env(
                "DBUS_SESSION_BUS_ADDRESS",
                format!("unix:path=/run/user/{}/bus", self.uid),
            );
        super::command::execute(&mut command, limit)
    }
    fn systemctl(&self, args: &[&str]) -> Result<Vec<u8>, CoreError> {
        let mut arguments = vec!["--no-pager".into(), "--no-ask-password".into()];
        arguments.extend(args.iter().map(OsString::from));
        self.manager("/usr/bin/systemctl", &arguments)
    }
    fn observation(&self) -> Result<Vec<(String, String)>, CoreError> {
        parse_observation(&self.systemctl(&["show", &self.name, UNIT_PROPERTIES])?)
    }
    /// The unit's control group, which the service manager keeps while processes remain in it.
    fn group(&self) -> Result<Option<String>, CoreError> {
        let bytes = self.systemctl(&["show", &self.name, "--property=ControlGroup", "--value"])?;
        let text = std::str::from_utf8(&bytes).map_err(|_| CoreError::ServiceUnavailable)?;
        let group = text.trim_end_matches('\n');
        if group.is_empty() {
            return Ok(None);
        }
        super::tasks::valid_group(group)
            .map(|group| Some(group.to_owned()))
            .ok_or(CoreError::ServiceUnavailable)
    }
    fn linger(&self) -> Result<(), CoreError> {
        let bytes = command(
            "/usr/bin/loginctl",
            &[
                "show-user".into(),
                self.uid.to_string().into(),
                "--property=Linger".into(),
                "--value".into(),
            ],
        )?;
        match bytes.as_slice() {
            b"yes\n" => Ok(()),
            b"no\n" => Err(CoreError::AuthorizationRequired),
            _ => Err(CoreError::ServiceUnavailable),
        }
    }
    /// Publish or remove just our expected startup link, preserving changed or foreign entries.
    fn startup(&self, enabled: bool) -> Result<(), CoreError> {
        let path = self.directory.join("default.target.wants");
        if !enabled
            && !path
                .try_exists()
                .map_err(|_| CoreError::StorageUnavailable)?
        {
            return Ok(());
        }
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&path)
            .map_err(|_| CoreError::StorageUnavailable)?;
        let directory = owned_directory(&path)?;
        let name = CString::new(self.name.as_bytes()).map_err(|_| CoreError::UnsafeStorage)?;
        let target = self.registration().path();
        let target =
            CString::new(target.as_os_str().as_bytes()).map_err(|_| CoreError::UnsafeStorage)?;
        let mut before: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: live directory, terminated name, and correctly sized output are retained.
        let found = unsafe {
            libc::fstatat(
                directory.as_raw_fd(),
                name.as_ptr(),
                &mut before,
                libc::AT_SYMLINK_NOFOLLOW,
            )
        } == 0;
        if !found {
            if std::io::Error::last_os_error().kind() != std::io::ErrorKind::NotFound {
                return Err(CoreError::StorageUnavailable);
            }
            if !enabled {
                return Ok(());
            }
            verify_directory_path(&directory, &path)?;
            // SAFETY: symlinkat exclusively creates a named link without following or replacing it.
            if unsafe { libc::symlinkat(target.as_ptr(), directory.as_raw_fd(), name.as_ptr()) }
                != 0
            {
                return Err(CoreError::CleanupUnresolved);
            }
        } else {
            if before.st_mode & libc::S_IFMT != libc::S_IFLNK
                || before.st_uid != self.uid
                || before.st_nlink != 1
            {
                return Err(CoreError::CleanupUnresolved);
            }
            let mut bytes = vec![0u8; 8192];
            // SAFETY: writable buffer and directory/name remain live for readlinkat.
            let count = unsafe {
                libc::readlinkat(
                    directory.as_raw_fd(),
                    name.as_ptr(),
                    bytes.as_mut_ptr().cast(),
                    bytes.len(),
                )
            };
            if count < 0 || bytes.get(..count as usize) != Some(target.as_bytes()) {
                return Err(CoreError::CleanupUnresolved);
            }
            if enabled {
                return Ok(());
            }
            verify_directory_path(&directory, &path)?;
            let mut now: libc::stat = unsafe { std::mem::zeroed() };
            // SAFETY: revalidate the exact link immediately before removing its directory entry.
            if unsafe {
                libc::fstatat(
                    directory.as_raw_fd(),
                    name.as_ptr(),
                    &mut now,
                    libc::AT_SYMLINK_NOFOLLOW,
                )
            } != 0
                || (before.st_dev, before.st_ino) != (now.st_dev, now.st_ino)
            {
                return Err(CoreError::CleanupUnresolved);
            }
            // SAFETY: unlinkat removes only the revalidated expected symlink beneath our directory.
            if unsafe { libc::unlinkat(directory.as_raw_fd(), name.as_ptr(), 0) } != 0 {
                return Err(CoreError::StorageUnavailable);
            }
        }
        directory
            .sync_all()
            .map_err(|_| CoreError::StorageUnavailable)
    }
}
/// Whether the manager's `SystemState` reply leaves a Start in doubt: it is stopping, offline,
/// or says anything other than a state in which it accepts one, or can't be read.
fn manager_stopping(reply: Result<Vec<u8>, CoreError>) -> bool {
    !reply.is_ok_and(|state| {
        matches!(
            state.trim_ascii(),
            b"initializing" | b"starting" | b"running" | b"degraded" | b"maintenance"
        )
    })
}

/// How long each signal gives a confirmed operation's leftover processes to exit.
const LEFTOVER_GRACE: Duration = Duration::from_secs(5);

/// Whether the server itself runs: an active unit or a main process. Processes left in the
/// unit's control group after its server exited are leftovers, which [`Supervisor::leftovers`]
/// reports apart. They hold no instance lock and no endpoint.
fn server_running(state: &[(String, String)]) -> Result<bool, CoreError> {
    if property(state, "LoadState")? == "not-found" {
        return Ok(false);
    }
    if !matches!(property(state, "ActiveState")?, "inactive" | "failed") {
        return Ok(true);
    }
    Ok(property(state, "MainPID")? != "0")
}

fn parse_observation(bytes: &[u8]) -> Result<Vec<(String, String)>, CoreError> {
    let text = std::str::from_utf8(bytes).map_err(|_| CoreError::ServiceUnavailable)?;
    text.lines()
        .map(|line| {
            line.split_once('=')
                .map(|(key, value)| (key.into(), value.into()))
                .ok_or(CoreError::ServiceUnavailable)
        })
        .collect()
}
fn property<'a>(observation: &'a [(String, String)], key: &str) -> Result<&'a str, CoreError> {
    observation
        .iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.as_str())
        .ok_or(CoreError::ServiceUnavailable)
}

fn loaded_definition(state: &[(String, String)], registration: &Path) -> Result<bool, CoreError> {
    if property(state, "LoadState")? == "not-found" {
        return Ok(false);
    }
    if property(state, "LoadState")? != "loaded"
        || Path::new(property(state, "FragmentPath")?) != registration
        || !property(state, "DropInPaths")?.is_empty()
        || property(state, "NeedDaemonReload")? != "no"
    {
        return Err(CoreError::CleanupUnresolved);
    }
    Ok(true)
}

/// Start after the owning service has validated its registration, runtime and account authority.
fn start_unit(
    name: &str,
    registration: &Path,
    mut systemctl: impl FnMut(&[&str]) -> Result<Vec<u8>, CoreError>,
) -> Result<(), CoreError> {
    let state = parse_observation(&systemctl(&["show", name, UNIT_PROPERTIES])?)?;
    if loaded_definition(&state, registration)?
        && (property(&state, "ActiveState")? == "failed"
            || property(&state, "Result")? == "start-limit-hit")
    {
        // Inactive units can be garbage-collected before reset-failed, which then refuses an
        // unloaded unit. Reset only an observed failure; Start loads fresh registrations itself.
        systemctl(&["reset-failed", name])?;
    }
    systemctl(&["start", name])?;
    Ok(())
}

fn linger_command(uid: u32, authorization: LingerAuthorization) -> Command {
    let mut process = Command::new(if authorization == LingerAuthorization::Desktop {
        "/usr/bin/pkexec"
    } else {
        "/usr/bin/sudo"
    });
    process.args(["/usr/bin/loginctl", "enable-linger", &uid.to_string()]);
    linger_stdio(&mut process, authorization);
    process
}

fn linger_stdio(process: &mut Command, authorization: LingerAuthorization) {
    if authorization == LingerAuthorization::Desktop {
        process
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
    }
}

impl Supervisor for UserService {
    fn arm_recovery(&self, runtime: &Path) -> Result<(), CoreError> {
        let unit = self.directory.join(self.recovery_name());
        super::publish_entry(&unit, &self.recovery_contents(runtime)?)?;
        let wants = self.directory.join("default.target.wants");
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&wants)
            .map_err(|_| CoreError::StorageUnavailable)?;
        let link = wants.join(self.recovery_name());
        if std::fs::read_link(&link).ok().as_deref() != Some(unit.as_path()) {
            super::remove_entry(&link)?;
            std::os::unix::fs::symlink(&unit, &link).map_err(|_| CoreError::StorageUnavailable)?;
        }
        // The entry must survive the power loss it exists for, before Stop is dispatched.
        for directory in [&self.directory, &wants] {
            std::fs::File::open(directory)
                .and_then(|directory| directory.sync_all())
                .map_err(|_| CoreError::StorageUnavailable)?;
        }
        self.systemctl(&["daemon-reload"])?;
        Ok(())
    }
    /// The manager's own `SystemState`, which `show` reports with a successful exit, unlike
    /// `is-system-running`. A state that can't be read counts as shutting down, so no Start is
    /// recorded that the manager may refuse.
    fn shutting_down(&self) -> bool {
        // A one-shot boot entry gets one chance, so a passing failure to reach the manager is
        // retried, all within one short budget, before the Start waits for the next one.
        let deadline = Instant::now() + Duration::from_secs(3);
        let arguments: Vec<OsString> = [
            "--no-pager",
            "--no-ask-password",
            "show",
            "--property=SystemState",
            "--value",
        ]
        .map(OsString::from)
        .into();
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return true;
            }
            let reply = self.manager_within("/usr/bin/systemctl", &arguments, left);
            if reply.is_ok() || Instant::now() + Duration::from_millis(300) >= deadline {
                return manager_stopping(reply);
            }
            std::thread::sleep(Duration::from_millis(300));
        }
    }
    fn foreign_processes(&self) -> Result<bool, CoreError> {
        let Some(group) = self.group()? else {
            return Ok(false);
        };
        let Some(core) = self.process()?.and_then(|pid| i32::try_from(pid).ok()) else {
            return self.occupied();
        };
        let members = super::tasks::members(&group, true)?;
        let session = members
            .iter()
            .find(|task| task.pid == core)
            .ok_or(CoreError::CleanupUnresolved)?
            .session;
        let sessions = super::tasks::live_sessions(&members, core);
        Ok(!super::tasks::confined_to(&members, session, &sessions))
    }
    fn arms_before_stop(&self) -> bool {
        true
    }
    fn helpers_running(&self) -> bool {
        let pattern = format!("{}-service-*", self.identity);
        self.systemctl(&[
            "list-units",
            "--plain",
            "--no-legend",
            "--state=active,activating,deactivating,reloading",
            &pattern,
        ])
        // A listing that can't be read keeps what a helper may still run.
        .map_or(true, |units| !units.trim_ascii().is_empty())
    }
    fn recovery_armed(&self) -> bool {
        self.directory
            .join(self.recovery_name())
            .symlink_metadata()
            .is_ok()
            || self
                .directory
                .join("default.target.wants")
                .join(self.recovery_name())
                .symlink_metadata()
                .is_ok()
    }
    fn disarm_recovery(&self) -> Result<(), CoreError> {
        let link = self
            .directory
            .join("default.target.wants")
            .join(self.recovery_name());
        let unit = self.directory.join(self.recovery_name());
        let armed = link.symlink_metadata().is_ok() || unit.symlink_metadata().is_ok();
        super::remove_entry(&link)?;
        super::remove_entry(&unit)?;
        if armed {
            self.systemctl(&["daemon-reload"])?;
        }
        Ok(())
    }
    fn replace(&self, previous: &Path, candidate: &Path) -> Result<(), CoreError> {
        self.registration()
            .check(&self.contents(previous)?, false)
            .or_else(|_| self.registration().check(&self.contents(candidate)?, false))?;
        if self.running()? {
            return Err(CoreError::ActivationUnresolved);
        }
        let observation = self.observation()?;
        if property(&observation, "LoadState")? != "not-found"
            && (property(&observation, "LoadState")? != "loaded"
                || Path::new(property(&observation, "FragmentPath")?) != self.registration().path()
                || !property(&observation, "DropInPaths")?.is_empty())
        {
            return Err(CoreError::CleanupUnresolved);
        }
        self.registration()
            .replace(&self.contents(previous)?, &self.contents(candidate)?)?;
        self.systemctl(&["daemon-reload"])?;
        self.check(candidate, false)
    }
    /// At boot with linger, otherwise from login to logout.
    fn startup(&self) -> ServiceStartup {
        if self.linger().is_ok() {
            ServiceStartup::AtBoot
        } else {
            ServiceStartup::AtLogin
        }
    }
    fn check(&self, runtime: &Path, removing: bool) -> Result<(), CoreError> {
        self.registration()
            .check(&self.contents(runtime)?, removing)?;
        let state = self.observation()?;
        if !loaded_definition(&state, &self.registration().path())? {
            return Ok(());
        }
        let object = format!(
            "/org/freedesktop/systemd1/unit/{}",
            self.name
                .bytes()
                .map(|byte| {
                    if byte.is_ascii_alphanumeric() {
                        char::from(byte).to_string()
                    } else {
                        format!("_{byte:02x}")
                    }
                })
                .collect::<String>()
        );
        let bytes = self.manager(
            "/usr/bin/busctl",
            &[
                "--json=short".into(),
                "get-property".into(),
                "org.freedesktop.systemd1".into(),
                object.into(),
                "org.freedesktop.systemd1.Service".into(),
                "ExecStart".into(),
            ],
        )?;
        let value: serde_json::Value =
            serde_json::from_slice(&bytes).map_err(|_| CoreError::ServiceUnavailable)?;
        let entries = value
            .get("data")
            .and_then(|v| v.as_array())
            .ok_or(CoreError::ServiceUnavailable)?;
        let executable = runtime.join(
            super::runtime::Layout::host(&self.identity)
                .ok_or(CoreError::RuntimeUnavailable)?
                .executable(),
        );
        let expected = executable.to_str().ok_or(CoreError::RuntimeUnavailable)?;
        if entries.len() != 1
            || entries[0].get(0).and_then(|v| v.as_str()) != Some(expected)
            || entries[0].get(1)
                != Some(&serde_json::json!([
                    expected,
                    "internal",
                    "serve",
                    "--service",
                    "--identity",
                    self.identity
                ]))
        {
            return Err(CoreError::CleanupUnresolved);
        }
        Ok(())
    }
    fn install(&self, runtime: &Path) -> Result<(), CoreError> {
        self.registration().install(&self.contents(runtime)?)?;
        self.systemctl(&["daemon-reload"])?;
        self.check(runtime, false)
    }
    /// Starting needs no linger. Without it the account's user manager, and SpaceTerm Core with
    /// it, runs while the user is logged in and stops at logout. Remote setup and pairing
    /// require linger themselves.
    fn prepare_start(&self) -> Result<(), CoreError> {
        Ok(())
    }
    fn linger_authorized(&self) -> Result<Option<bool>, CoreError> {
        match self.linger() {
            Ok(()) => Ok(Some(true)),
            Err(CoreError::AuthorizationRequired) => Ok(Some(false)),
            Err(error) => Err(error),
        }
    }
    fn start(&self) -> Result<(), CoreError> {
        start_unit(&self.name, &self.registration().path(), |args| {
            self.systemctl(args)
        })
    }
    fn set_automatic_start(&self, enabled: bool) -> Result<(), CoreError> {
        self.startup(enabled)?;
        self.systemctl(&["daemon-reload"])?;
        Ok(())
    }
    fn stop(&self) -> Result<(), CoreError> {
        self.set_automatic_start(false)?;
        self.systemctl(&["--no-block", "stop", &self.name])?;
        Ok(())
    }
    /// systemd never limits this unit's stop: it sets `TimeoutStopSec=infinity` and
    /// `SendSIGKILL=no`. This is SpaceTerm's own cap, equal to systemd's stock default
    /// `DefaultTimeoutStopSec=90s`. The server keeps stopping after the cap.
    fn stop_timeout(&self) -> Duration {
        Duration::from_secs(90)
    }
    fn uninstall(&self, runtime: &Path) -> Result<(), CoreError> {
        // The startup link goes first, so systemd never keeps a link to a removed unit.
        self.startup(false)?;
        self.registration().remove(&self.contents(runtime)?)?;
        self.systemctl(&["daemon-reload"])?;
        Ok(())
    }
    fn running(&self) -> Result<bool, CoreError> {
        server_running(&self.observation()?)
    }
    fn process(&self) -> Result<Option<u32>, CoreError> {
        let state = self.observation()?;
        Ok(property(&state, "MainPID")?
            .parse::<u32>()
            .ok()
            .filter(|pid| *pid > 0))
    }
    fn server_process(&self) -> Option<ServerProcess> {
        let pid = i32::try_from(self.process().ok()??).ok()?;
        let task = super::tasks::task(pid).ok()??;
        // Read now, before Stop ends them: the sessions a confirmation covers.
        let sessions = self
            .group()
            .ok()
            .flatten()
            .and_then(|group| super::tasks::members(&group, false).ok())
            .map(|members| super::tasks::live_sessions(&members, pid))
            .unwrap_or_default();
        Some(ServerProcess {
            start: task.start,
            session: task.session,
            sessions,
        })
    }
    /// cgroup v2 keeps `populated` for the whole subtree, so a process that forked while the
    /// group was listed still counts.
    fn occupied(&self) -> Result<bool, CoreError> {
        let Some(group) = self.group()? else {
            return Ok(false);
        };
        match std::fs::read_to_string(format!("/sys/fs/cgroup{group}/cgroup.events")) {
            Ok(events) => match events
                .lines()
                .find_map(|line| line.strip_prefix("populated "))
            {
                Some("0") => Ok(false),
                Some("1") => Ok(true),
                _ => Err(CoreError::ServiceUnavailable),
            },
            // The group went away, which only the unified hierarchy can prove. On a legacy or
            // hybrid hierarchy nothing here proves the unit empty, so it counts as occupied.
            Err(error)
                if error.kind() == std::io::ErrorKind::NotFound
                    && std::path::Path::new("/sys/fs/cgroup/cgroup.controllers").exists() =>
            {
                Ok(false)
            }
            Err(_) => Err(CoreError::CleanupUnresolved),
        }
    }
    fn stopping(&self) -> Result<bool, CoreError> {
        Ok(property(&self.observation()?, "ActiveState")? == "deactivating")
    }
    /// Signals each covered process through its process descriptor, only while the unit is
    /// SpaceTerm's own, its server stopped and the process is still in the unit's group. Each
    /// pass reads the group again, so a covered process that one started meanwhile, such as
    /// in its SIGTERM handler, is covered as well.
    fn end_leftovers(&self, covered: &dyn Fn(&Leftover) -> bool) -> Result<usize, CoreError> {
        let state = self.observation()?;
        if !loaded_definition(&state, &self.registration().path())? {
            return Ok(0);
        }
        if server_running(&state)? {
            return Err(CoreError::CleanupUnresolved);
        }
        let Some(group) = self.group()? else {
            return Ok(0);
        };
        let current = || -> Result<Vec<super::tasks::Task>, CoreError> {
            Ok(super::tasks::members(&group, false)?
                .into_iter()
                .filter(|task| {
                    covered(&Leftover {
                        pid: task.pid,
                        session: task.session,
                        start: task.start,
                    })
                })
                .collect())
        };
        for signal in [libc::SIGTERM, libc::SIGKILL] {
            let remaining = current()?;
            if remaining.is_empty() {
                break;
            }
            for task in &remaining {
                super::tasks::signal(task, &group, signal);
            }
            let deadline = Instant::now() + LEFTOVER_GRACE;
            while !current()?.is_empty() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        Ok(super::tasks::members(&group, false)?.len())
    }
    fn enable_linger(&self, authorization: LingerAuthorization) -> Result<(), CoreError> {
        match self.linger() {
            Ok(()) => return Ok(()),
            Err(CoreError::AuthorizationRequired) => {}
            Err(error) => return Err(error),
        }
        let mut process = linger_command(self.uid, authorization);
        let mut child = process
            .spawn()
            .map_err(|_| CoreError::AuthorizationRequired)?;
        let deadline = Instant::now() + Duration::from_secs(120);
        loop {
            match child.try_wait() {
                Ok(Some(status)) if status.success() => return self.linger(),
                Ok(Some(_)) => return Err(CoreError::AuthorizationRequired),
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(50))
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(CoreError::AuthorizationRequired);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_unit_is_named_for_the_identity_core_and_runs_internal_serve() {
        let paths = Paths {
            identity: "spaceterm-preflight".into(),
            data: "/home/owner/.local/share/spaceterm-preflight/core".into(),
            runtime: "/tmp/spaceterm-preflight-core-1000".into(),
        };
        let service = UserService::new(&paths, "spaceterm-preflight").unwrap();
        assert_eq!(service.name, "com.peblon.spaceterm-preflight.core.service");
        assert_eq!(
            service.directory,
            Path::new("/home/owner/.config/systemd/user")
        );
        let contents = String::from_utf8(service.contents(Path::new("/runtime")).unwrap()).unwrap();
        assert!(contents.contains("Description=SpaceTerm Core (spaceterm-preflight)\n"));
        assert!(contents.contains(
            "ExecStart=\"/runtime/bin/spaceterm\" internal serve --service --identity spaceterm-preflight\n"
        ));
    }

    const UNIT: &str = "spaceterm-test.service";
    const DEFINITION: &str = "/owned/spaceterm-test.service";

    /// Substitute only the systemctl process boundary. The real start policy consumes its output.
    struct StartManager {
        observation: Result<Vec<u8>, CoreError>,
        reset: Result<(), CoreError>,
        start: Result<(), CoreError>,
        calls: Vec<Vec<String>>,
    }
    impl StartManager {
        fn new(active: &str, result: &str) -> Self {
            Self {
                observation: Ok(format!("LoadState=loaded\nActiveState={active}\nResult={result}\nMainPID=0\nTasksCurrent=0\nFragmentPath={DEFINITION}\nDropInPaths=\nNeedDaemonReload=no\n").into_bytes()),
                // A fresh inactive unit can be garbage-collected between show and reset-failed.
                reset: if active == "inactive" && result == "success" { Err(CoreError::ServiceUnavailable) } else { Ok(()) },
                start: Ok(()),
                calls: Vec::new(),
            }
        }
        fn run(&mut self) -> Result<(), CoreError> {
            start_unit(UNIT, Path::new(DEFINITION), |args| {
                self.calls
                    .push(args.iter().map(|arg| (*arg).to_owned()).collect());
                assert_eq!(args.get(1), Some(&UNIT));
                match args[0] {
                    "show" => self.observation.clone(),
                    "reset-failed" => self.reset.map(|()| Vec::new()),
                    "start" => self.start.map(|()| Vec::new()),
                    command => panic!("unexpected manager command: {command}"),
                }
            })
        }
        fn commands(&self) -> Vec<&str> {
            self.calls.iter().map(|args| args[0].as_str()).collect()
        }
    }

    /// systemd keeps an escaped Terminal Session process in the inactive unit's group, as
    /// Debian 13's systemd 257 reported after a Stop. Only the server itself counts as running.
    /// `is-system-running` exits nonzero while the manager stops, so only the `SystemState`
    /// property reads that state. Anything unreadable defers a Start.
    #[test]
    fn only_a_running_or_starting_manager_admits_a_start() {
        for (reply, stopping) in [
            (Ok(b"running\n".to_vec()), false),
            (Ok(b"degraded\n".to_vec()), false),
            (Ok(b"starting\n".to_vec()), false),
            (Ok(b"stopping\n".to_vec()), true),
            (Ok(b"offline\n".to_vec()), true),
            (Ok(b"\n".to_vec()), true),
            (Err(CoreError::ServiceUnavailable), true),
        ] {
            assert_eq!(manager_stopping(reply.clone()), stopping, "{reply:?}");
        }
    }

    #[test]
    fn processes_left_in_an_inactive_unit_are_not_its_server_running() {
        let observe = |active: &str, pid: &str, tasks: &str| {
            parse_observation(
                format!(
                    "LoadState=loaded\nActiveState={active}\nMainPID={pid}\nTasksCurrent={tasks}\n"
                )
                .as_bytes(),
            )
            .unwrap()
        };
        assert_eq!(server_running(&observe("inactive", "0", "2")), Ok(false));
        assert_eq!(server_running(&observe("failed", "0", "1")), Ok(false));
        assert_eq!(server_running(&observe("inactive", "0", "0")), Ok(false));
        assert_eq!(server_running(&observe("deactivating", "0", "2")), Ok(true));
        assert_eq!(server_running(&observe("inactive", "42", "1")), Ok(true));
        assert_eq!(server_running(&observe("active", "42", "1")), Ok(true));
    }

    #[test]
    fn fresh_inactive_registration_starts_without_resetting_an_unloaded_unit() {
        let mut manager = StartManager::new("inactive", "success");
        assert_eq!(manager.run(), Ok(()));
        assert_eq!(manager.commands(), ["show", "start"]);
    }

    #[test]
    fn failed_and_start_limited_units_are_reset_before_one_start() {
        for (active, result) in [
            ("failed", "exit-code"),
            ("failed", "start-limit-hit"),
            ("inactive", "start-limit-hit"),
        ] {
            let mut manager = StartManager::new(active, result);
            assert_eq!(manager.run(), Ok(()));
            assert_eq!(manager.commands(), ["show", "reset-failed", "start"]);
        }
    }

    #[test]
    fn a_required_reset_failure_is_returned_without_starting() {
        let mut manager = StartManager::new("failed", "start-limit-hit");
        manager.reset = Err(CoreError::ServiceUnavailable);
        assert_eq!(manager.run(), Err(CoreError::ServiceUnavailable));
        assert_eq!(manager.commands(), ["show", "reset-failed"]);
    }

    #[test]
    fn observation_and_start_failures_are_returned_without_retry() {
        let mut manager = StartManager::new("inactive", "success");
        manager.observation = Err(CoreError::ServiceUnavailable);
        assert_eq!(manager.run(), Err(CoreError::ServiceUnavailable));
        assert_eq!(manager.commands(), ["show"]);
        let mut manager = StartManager::new("inactive", "success");
        manager.start = Err(CoreError::StartupFailed);
        assert_eq!(manager.run(), Err(CoreError::StartupFailed));
        assert_eq!(manager.commands(), ["show", "start"]);
    }

    #[test]
    fn changed_loaded_definitions_are_neither_reset_nor_started() {
        for changed in [
            String::from(
                "LoadState=loaded\nActiveState=failed\nResult=start-limit-hit\nFragmentPath=/foreign/unit.service\nDropInPaths=\nNeedDaemonReload=no\n",
            ),
            format!(
                "LoadState=loaded\nActiveState=failed\nResult=start-limit-hit\nFragmentPath={DEFINITION}\nDropInPaths=/foreign/override.conf\nNeedDaemonReload=no\n"
            ),
            format!(
                "LoadState=loaded\nActiveState=failed\nResult=start-limit-hit\nFragmentPath={DEFINITION}\nDropInPaths=\nNeedDaemonReload=yes\n"
            ),
        ] {
            let mut manager = StartManager::new("failed", "start-limit-hit");
            manager.observation = Ok(changed.into_bytes());
            assert_eq!(manager.run(), Err(CoreError::CleanupUnresolved));
            assert_eq!(manager.commands(), ["show"]);
        }
    }

    #[test]
    fn an_unloaded_registration_starts_without_resetting_manager_state() {
        let mut manager = StartManager::new("inactive", "success");
        manager.observation = Ok(b"LoadState=not-found\n".to_vec());
        assert_eq!(manager.run(), Ok(()));
        assert_eq!(manager.commands(), ["show", "start"]);
    }

    impl UserService {
        /// The processes in the service's control group.
        fn leftovers(&self) -> Result<Vec<Leftover>, CoreError> {
            let Some(group) = self.group()? else {
                return Ok(Vec::new());
            };
            Ok(crate::service::tasks::members(&group, false)?
                .into_iter()
                .map(|task| Leftover {
                    pid: task.pid,
                    session: task.session,
                    start: task.start,
                })
                .collect())
        }
    }

    /// A Terminal Session process that leaves its session stays in the Core's unit after Stop,
    /// as on Debian 13. This runs a fixture unit with the Core's kill policy under the real user
    /// manager: Stop finishes once the server exits, the escaped process is a leftover, and a
    /// confirmed cleanup ends it.
    #[test]
    #[ignore = "starts a fixture unit in the user manager; run on Linux with systemd"]
    fn an_escaped_session_process_is_a_leftover_that_never_holds_stop() {
        let suffix =
            u64::from_be_bytes(crate::protocol::random().unwrap()[..8].try_into().unwrap());
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap();
        let service = UserService {
            directory: home.join(".config/systemd/user"),
            name: format!("spaceterm-leftover-probe-{suffix:x}.service"),
            identity: "spaceterm-development".into(),
            uid: unsafe { libc::geteuid() },
        };
        struct Unit<'a>(&'a UserService);
        impl Drop for Unit<'_> {
            fn drop(&mut self) {
                let _ = self
                    .0
                    .systemctl(&["kill", "--signal=SIGKILL", &self.0.name]);
                let _ = std::fs::remove_file(self.0.registration().path());
                let _ = self.0.systemctl(&["daemon-reload"]);
            }
        }
        std::fs::create_dir_all(&service.directory).unwrap();
        std::fs::write(
            service.registration().path(),
            "[Service]\nType=exec\nExecStart=/bin/sh -c 'setsid /bin/sleep 600 </dev/null >/dev/null 2>&1 & exec /bin/sleep 600'\nTimeoutStopSec=infinity\nKillMode=mixed\nSendSIGKILL=no\n",
        )
        .unwrap();
        let _unit = Unit(&service);
        service.systemctl(&["daemon-reload"]).unwrap();
        service.systemctl(&["start", &service.name]).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while service.leftovers().unwrap().len() < 2 {
            assert!(
                Instant::now() < deadline,
                "the escaped process never started"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        let started = service.server_process().unwrap().start;
        service
            .systemctl(&["--no-block", "stop", &service.name])
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while service.running().unwrap() {
            assert!(
                Instant::now() < deadline,
                "a leftover process held the stopped server running"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        let leftovers = service.leftovers().unwrap();
        assert_eq!(leftovers.len(), 1, "the escaped process stays in the unit");
        assert!(leftovers[0].start >= started);
        assert_eq!(
            service.end_leftovers(&|leftover| leftovers.contains(leftover)),
            Ok(0)
        );
        assert!(service.leftovers().unwrap().is_empty());
    }

    #[test]
    fn startup_link_cleanup_preserves_a_replacement_and_removes_only_its_own_link() {
        let root = std::env::temp_dir().join(format!(
            "sts-unit-{:x}",
            u64::from_be_bytes(crate::protocol::random().unwrap()[..8].try_into().unwrap())
        ));
        Directory::open(&root, true).unwrap();
        let service = UserService {
            directory: root.join("units"),
            name: "spaceterm-test.service".into(),
            identity: "spaceterm-development".into(),
            uid: unsafe { libc::geteuid() },
        };
        service.startup(true).unwrap();
        let link = service
            .directory
            .join("default.target.wants")
            .join(&service.name);
        assert_eq!(
            std::fs::read_link(&link).unwrap(),
            service.registration().path()
        );
        service.startup(false).unwrap();
        assert!(!link.exists());
        std::os::unix::fs::symlink("/foreign.service", &link).unwrap();
        assert_eq!(service.startup(false), Err(CoreError::CleanupUnresolved));
        assert_eq!(service.startup(true), Err(CoreError::CleanupUnresolved));
        assert_eq!(
            std::fs::read_link(&link).unwrap(),
            Path::new("/foreign.service")
        );
        std::fs::remove_dir_all(root).unwrap();
    }
}
