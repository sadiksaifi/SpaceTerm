use std::io;
use std::mem::MaybeUninit;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};

use crate::ssh::process::{
    ProcessExit, ProcessSignal, SpawnedSshProcess, SshProcessAdapter, SshProcessMechanismError,
    SshProcessPipes, SshProcessSpawnRequest, SshProcessStdio,
};

mod owner_guard;

#[derive(Clone, Copy, Default)]
pub(crate) struct UnixSshProcessAdapter;

pub(crate) struct UnixSshProcess {
    child: Child,
    process_group: libc::pid_t,
    observed_exit: Option<ProcessExit>,
    _owner_guard: owner_guard::OwnerGuard,
}

impl SshProcessAdapter for UnixSshProcessAdapter {
    type Process = UnixSshProcess;

    fn spawn(
        &self,
        request: SshProcessSpawnRequest,
    ) -> Result<SpawnedSshProcess<Self::Process>, SshProcessMechanismError> {
        let owner_guard =
            owner_guard::OwnerGuard::spawn().map_err(|_| SshProcessMechanismError::LaunchFailed)?;
        let mut command = Command::new(request.executable());
        command
            .args(request.arguments())
            .env_clear()
            .current_dir(request.current_directory())
            .process_group(owner_guard.group())
            .stdin(stdio(request.stdin()))
            .stdout(stdio(request.stdout()))
            .stderr(stdio(request.stderr()));
        for (name, value) in request.environment() {
            command.env(name, value);
        }
        if let Some((name, capability)) = request.askpass_capability_environment() {
            command.env(name, std::ffi::OsStr::from_bytes(capability));
        }
        let lease = owner_guard.lease_fd();
        // SAFETY: the callback performs only async-signal-safe descriptor and signal-mask
        // operations. The command must never retain its owner's lifetime writer.
        unsafe {
            command.pre_exec(move || {
                libc::close(lease);
                clear_child_signal_mask()
            });
        }
        let mut child = command.spawn().map_err(|error| {
            if error.kind() == io::ErrorKind::NotFound {
                SshProcessMechanismError::NotFound
            } else {
                SshProcessMechanismError::LaunchFailed
            }
        })?;
        let process_group = owner_guard.group();
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        Ok(SpawnedSshProcess::new(
            UnixSshProcess {
                child,
                process_group,
                observed_exit: None,
                _owner_guard: owner_guard,
            },
            SshProcessPipes::new(
                stdin.map(|pipe| Box::new(pipe) as Box<dyn std::io::Write + Send>),
                stdout.map(|pipe| Box::new(pipe) as Box<dyn std::io::Read + Send>),
                stderr.map(|pipe| Box::new(pipe) as Box<dyn std::io::Read + Send>),
            ),
        ))
    }

    fn try_status(
        &self,
        process: &mut Self::Process,
    ) -> Result<Option<ProcessExit>, SshProcessMechanismError> {
        process.observe_status(true)
    }

    fn signal(
        &self,
        process: &mut Self::Process,
        signal: ProcessSignal,
    ) -> Result<(), SshProcessMechanismError> {
        let signal = match signal {
            ProcessSignal::Kill => libc::SIGKILL,
        };
        signal_group(process, signal)
    }

    fn reap(&self, mut process: Self::Process) -> Result<(), SshProcessMechanismError> {
        // A group signal can miss a descendant still being forked by the command. Reaping runs
        // on the cleanup worker: observe command exit without releasing its identity, then
        // signal the group after its final fork has completed. Signal delivery itself never
        // waits for exit, so a caller can still enforce its shutdown deadline.
        process
            .observe_status(false)
            .map_err(|_| SshProcessMechanismError::ReapFailed)?;
        let group = signal_group(&mut process, libc::SIGKILL);
        let reaped = process
            .child
            .wait()
            .map(|_| ())
            .map_err(|_| SshProcessMechanismError::ReapFailed);
        reaped.and(group)
    }
}

impl UnixSshProcess {
    fn observe_status(
        &mut self,
        nonblocking: bool,
    ) -> Result<Option<ProcessExit>, SshProcessMechanismError> {
        if let Some(exit) = self.observed_exit {
            return Ok(Some(exit));
        }
        loop {
            let mut information = MaybeUninit::<libc::siginfo_t>::zeroed();
            // SAFETY: this exclusively owned child is unreaped. WNOWAIT retains its PID until
            // reap; the separately owned guard reserves the group throughout cleanup.
            let result = unsafe {
                libc::waitid(
                    libc::P_PID,
                    self.child.id() as libc::id_t,
                    information.as_mut_ptr(),
                    libc::WEXITED | libc::WNOWAIT | if nonblocking { libc::WNOHANG } else { 0 },
                )
            };
            if result == -1 {
                if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(SshProcessMechanismError::StatusFailed);
            }
            // SAFETY: the structure was zeroed and waitid succeeded. WNOHANG leaves si_pid zero
            // when no exit is available; otherwise si_code and si_status describe that exit.
            let information = unsafe { information.assume_init() };
            if unsafe { information.si_pid() } == 0 {
                return Ok(None);
            }
            let code = (information.si_code == libc::CLD_EXITED)
                .then(|| unsafe { information.si_status() });
            let exit = ProcessExit::new(code == Some(0), code);
            self.observed_exit = Some(exit);
            return Ok(Some(exit));
        }
    }
}

fn clear_child_signal_mask() -> io::Result<()> {
    let mut empty = MaybeUninit::<libc::sigset_t>::uninit();
    // SAFETY: sigemptyset initializes the provided signal set.
    if unsafe { libc::sigemptyset(empty.as_mut_ptr()) } == -1 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: sigemptyset initialized the signal set after succeeding above.
    let empty = unsafe { empty.assume_init() };
    // SAFETY: empty is initialized and the previous mask is not needed in the child process.
    if unsafe { libc::sigprocmask(libc::SIG_SETMASK, &empty, std::ptr::null_mut()) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn stdio(mode: SshProcessStdio) -> Stdio {
    match mode {
        SshProcessStdio::Null => Stdio::null(),
        SshProcessStdio::Piped => Stdio::piped(),
    }
}

fn signal_group(
    process: &mut UnixSshProcess,
    signal: libc::c_int,
) -> Result<(), SshProcessMechanismError> {
    // SAFETY: the unreaped guard reserves the private process group until final cleanup.
    let result = unsafe { libc::kill(-process.process_group, signal) };
    if result == 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    #[cfg(target_os = "macos")]
    if error.raw_os_error() == Some(libc::EPERM)
        && process.observe_status(true).ok().flatten().is_some()
        && retained_group_has_only_zombies(process.process_group)
    {
        // macOS reports EPERM when every group member is a zombie. Prove that state for every
        // member, including the guard, rather than suppressing failure for a live process.
        return Ok(());
    }
    if error.raw_os_error() == Some(libc::ESRCH) {
        Ok(())
    } else {
        Err(SshProcessMechanismError::SignalFailed)
    }
}

#[cfg(target_os = "macos")]
fn retained_group_has_only_zombies(leader: libc::pid_t) -> bool {
    let Some(members) = process_group_members(leader) else {
        return false;
    };
    if !members.contains(&leader) {
        return false;
    }
    let exited = members.iter().all(|member| {
        let mut information = MaybeUninit::<libc::proc_bsdinfo>::zeroed();
        let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
        // SAFETY: proc_pidinfo writes at most size bytes into this valid structure. Process
        // identities here are observed only; no descendant PID is ever used for signalling.
        let bytes = unsafe {
            libc::proc_pidinfo(
                *member,
                libc::PROC_PIDTBSDINFO,
                0,
                information.as_mut_ptr().cast(),
                size,
            )
        };
        if bytes != size {
            return bytes == 0 && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
        }
        // SAFETY: proc_pidinfo returned the complete initialized BSD information structure.
        let information = unsafe { information.assume_init() };
        information.pbi_pid == *member as u32
            && information.pbi_pgid == leader as u32
            && information.pbi_status == libc::SZOMB
    });
    // A member could finish a fork while membership was being read. Once the observed
    // members are all dead, reject any later member rather than guessing its state.
    exited
        && process_group_members(leader)
            .is_some_and(|current| current.iter().all(|member| members.contains(member)))
}

#[cfg(target_os = "macos")]
fn process_group_members(leader: libc::pid_t) -> Option<Vec<libc::pid_t>> {
    // PROC_PGRP_ONLY from sys/proc_info.h.
    const PROC_PGRP_ONLY: u32 = 2;
    let width = std::mem::size_of::<libc::pid_t>();
    // SAFETY: a null buffer queries the required byte count without writing memory.
    let size =
        unsafe { libc::proc_listpids(PROC_PGRP_ONLY, leader as u32, std::ptr::null_mut(), 0) };
    let count = usize::try_from(size)
        .ok()?
        .checked_div(width)?
        .checked_add(1)?;
    let mut members = vec![0; count];
    let capacity = libc::c_int::try_from(std::mem::size_of_val(members.as_slice())).ok()?;
    // SAFETY: proc_listpids writes at most capacity bytes into this live PID buffer.
    let bytes = unsafe {
        libc::proc_listpids(
            PROC_PGRP_ONLY,
            leader as u32,
            members.as_mut_ptr().cast(),
            capacity,
        )
    };
    let bytes = usize::try_from(bytes).ok()?;
    if bytes >= capacity as usize || bytes % width != 0 {
        return None;
    }
    members.truncate(bytes / width);
    Some(members)
}

#[cfg(all(test, feature = "native-tests"))]
mod tests {
    use std::ffi::OsString;
    use std::fs;
    use std::path::PathBuf;
    use std::time::Duration;

    use super::*;
    use crate::platform::unix_adapter_tests::short_temporary_root;
    use crate::ssh::askpass::AskPassCapabilityCopy;

    use crate::ssh::provisioning::SshCoreBootstrap as _;

    const IDENTITY: &str = "spaceterm-development";

    /// Discovery commands quote the action and compiled application identity.
    #[test]
    fn discovery_commands_quote_the_action_and_application_identity() {
        let adapter = UnixSshProcessAdapter;
        for (action, command) in [
            ("ssh-discover", "ssh-discover"),
            ("setup-start", "ssh-start"),
            ("setup-direct-status", "ssh-direct-status"),
        ] {
            let script = adapter.locator(IDENTITY, action, action == "ssh-discover");
            assert!(
                script.ends_with(&format!(
                    "{}\"$path\" internal '{command}'\n",
                    if action == "ssh-discover" {
                        ""
                    } else {
                        "exec "
                    }
                )),
                "{script}"
            );
            assert!(script.contains("Darwin) executable='SpaceTerm Core Development.app/Contents/MacOS/spaceterm';;\n*) executable='bin/spaceterm';;"), "{script}");
            // The identity directory above the Core data root must not be a link either.
            assert!(
                script.contains("root=\"$HOME/.local/share/spaceterm-development/core\"\n"),
                "{script}"
            );
            assert!(script.contains("[ ! -L \"${root%/core}\" ]"), "{script}");
        }
    }

    #[test]
    fn discovery_retries_when_uninstall_removed_the_approved_executable() {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        let mut random = [0; 8];
        getrandom::fill(&mut random).unwrap();
        let home = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "spaceterm-removed-runtime-{:x}",
            u64::from_be_bytes(random)
        ));
        let core = home.join(".local/share/spaceterm-development/core");
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&core)
            .unwrap();
        let policy = core.join("service.json");
        fs::write(
            &policy,
            format!(r#"{{"installation":"{}"}}"#, "a".repeat(64)),
        )
        .unwrap();
        fs::set_permissions(&policy, fs::Permissions::from_mode(0o600)).unwrap();
        let script = UnixSshProcessAdapter.locator(IDENTITY, "ssh-discover", true);
        let output = std::process::Command::new("/bin/sh")
            .args(["-c", &script])
            .env_clear()
            .env("HOME", &home)
            .output()
            .unwrap();
        fs::remove_dir_all(&home).unwrap();
        assert_eq!(
            output.status.code(),
            Some(i32::from(spaceterm_core::provisioning::DISCOVERY_BUSY)),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn shell_request(script: &str) -> SshProcessSpawnRequest {
        SshProcessSpawnRequest::new(
            PathBuf::from("/bin/sh"),
            vec![OsString::from("-c"), OsString::from(script)],
            short_temporary_root().to_path_buf(),
            vec![
                (
                    OsString::from("HOME"),
                    short_temporary_root().as_os_str().to_owned(),
                ),
                (OsString::from("PATH"), OsString::from("/usr/bin:/bin")),
            ],
            SshProcessStdio::Null,
            SshProcessStdio::Null,
            SshProcessStdio::Null,
        )
    }

    fn current_test_request(test: &str) -> SshProcessSpawnRequest {
        SshProcessSpawnRequest::new(
            std::env::current_exe().unwrap(),
            vec![
                OsString::from("--ignored"),
                OsString::from("--exact"),
                OsString::from(test),
            ],
            short_temporary_root().to_path_buf(),
            Vec::new(),
            SshProcessStdio::Null,
            SshProcessStdio::Null,
            SshProcessStdio::Null,
        )
    }

    struct SignalMaskRestore(libc::sigset_t);

    impl Drop for SignalMaskRestore {
        fn drop(&mut self) {
            // SAFETY: the saved signal set was initialized by pthread_sigmask for this thread.
            let result =
                unsafe { libc::pthread_sigmask(libc::SIG_SETMASK, &self.0, std::ptr::null_mut()) };
            assert_eq!(result, 0, "the test thread signal mask should be restored");
        }
    }

    fn block_sigwinch() -> SignalMaskRestore {
        let mut blocked = MaybeUninit::<libc::sigset_t>::uninit();
        // SAFETY: sigemptyset initializes the provided signal set.
        assert_eq!(unsafe { libc::sigemptyset(blocked.as_mut_ptr()) }, 0);
        // SAFETY: sigemptyset initialized the signal set above.
        let mut blocked = unsafe { blocked.assume_init() };
        // SAFETY: blocked is initialized and SIGWINCH is a valid signal number.
        assert_eq!(unsafe { libc::sigaddset(&mut blocked, libc::SIGWINCH) }, 0);
        let mut previous = MaybeUninit::<libc::sigset_t>::uninit();
        // SAFETY: both signal-set pointers are valid for the duration of this call.
        assert_eq!(
            unsafe { libc::pthread_sigmask(libc::SIG_BLOCK, &blocked, previous.as_mut_ptr()) },
            0
        );
        // SAFETY: pthread_sigmask initialized previous after succeeding above.
        SignalMaskRestore(unsafe { previous.assume_init() })
    }

    #[test]
    #[ignore = "runs only as a child of the SSH process signal-mask test"]
    fn spawned_ssh_process_child_requires_unblocked_sigwinch() {
        let mut current = MaybeUninit::<libc::sigset_t>::uninit();
        // SAFETY: a null input set queries the current thread mask into the valid output pointer.
        assert_eq!(
            unsafe {
                libc::pthread_sigmask(libc::SIG_BLOCK, std::ptr::null(), current.as_mut_ptr())
            },
            0
        );
        // SAFETY: pthread_sigmask initialized current after succeeding above.
        let current = unsafe { current.assume_init() };
        // SAFETY: current is initialized and SIGWINCH is a valid signal number.
        assert_eq!(unsafe { libc::sigismember(&current, libc::SIGWINCH) }, 0);
        // A dedicated exit code proves this ignored child reached its assertion.
        std::process::exit(73);
    }

    #[test]
    fn spawned_ssh_process_should_not_inherit_the_calling_thread_signal_mask() {
        let adapter = UnixSshProcessAdapter;
        let restore = block_sigwinch();
        let mut spawned = adapter
            .spawn(current_test_request(
                "platform::unix_ssh_process::tests::spawned_ssh_process_child_requires_unblocked_sigwinch",
            ))
            .unwrap();
        drop(restore);

        let exit = (0..100).find_map(|_| {
            let exit = adapter.try_status(spawned.process_mut()).unwrap();
            if exit.is_none() {
                std::thread::sleep(Duration::from_millis(10));
            }
            exit
        });
        adapter.reap(spawned.into_process()).unwrap();

        assert_eq!(exit.map(ProcessExit::code), Some(Some(73)));
    }

    #[test]
    fn process_should_have_a_private_group_and_nonblocking_status() {
        let adapter = UnixSshProcessAdapter;
        let mut spawned = adapter.spawn(shell_request("sleep 1")).unwrap();
        let process_group = spawned.process_mut().process_group;
        let child = spawned.process_mut().child.id() as libc::pid_t;

        // SAFETY: getpgid only reads the identity of the live child owned by this test.
        let group = unsafe { libc::getpgid(process_group) };
        let initial = adapter.try_status(spawned.process_mut()).unwrap();
        adapter
            .signal(spawned.process_mut(), ProcessSignal::Kill)
            .unwrap();
        adapter.reap(spawned.into_process()).unwrap();

        assert!(group > 0 && group == process_group && initial.is_none());
        assert!(wait_for_missing_process(child) && wait_for_missing_process(process_group));
    }

    #[test]
    fn status_polling_preserves_the_child_identity_until_reaping() {
        let adapter = UnixSshProcessAdapter;
        let mut spawned = adapter.spawn(shell_request("exit 7")).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let exit = loop {
            if let Some(exit) = adapter.try_status(spawned.process_mut()).unwrap() {
                break exit;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "fixture child did not exit"
            );
            std::thread::yield_now();
        };
        let process = spawned.process_mut().child.id() as libc::pid_t;
        let mut retained = MaybeUninit::<libc::siginfo_t>::zeroed();
        // SAFETY: this checks that status observation has left our child waitable. WNOWAIT
        // preserves that child for the adapter's final cleanup below.
        let waitable = unsafe {
            libc::waitid(
                libc::P_PID,
                process as libc::id_t,
                retained.as_mut_ptr(),
                libc::WEXITED | libc::WNOWAIT | libc::WNOHANG,
            )
        };
        adapter.reap(spawned.into_process()).unwrap();
        assert_eq!(
            waitable, 0,
            "status observation must not reap the owned child"
        );
        // SAFETY: waitid succeeded and initialized the zeroed information structure.
        assert_eq!(unsafe { retained.assume_init().si_pid() }, process);
        assert_eq!(exit.code(), Some(7));
    }

    #[test]
    fn askpass_capability_should_cross_the_native_spawn_boundary_separately() {
        let capability = b"test-only-capability";
        let script = "test \"$SPACETERM_SSH_ASKPASS_CAPABILITY\" = test-only-capability";
        let request = shell_request(script)
            .with_askpass_capability(Some(AskPassCapabilityCopy::from_test_bytes(capability)));
        assert!(
            request
                .environment()
                .iter()
                .all(|(name, _)| name != "SPACETERM_SSH_ASKPASS_CAPABILITY")
        );
        assert_eq!(
            request.askpass_capability_environment(),
            Some((
                std::ffi::OsStr::new("SPACETERM_SSH_ASKPASS_CAPABILITY"),
                capability.as_slice(),
            ))
        );

        let adapter = UnixSshProcessAdapter;
        let mut spawned = adapter.spawn(request).unwrap();
        let exit = (0..100).find_map(|_| {
            let exit = adapter.try_status(spawned.process_mut()).unwrap();
            if exit.is_none() {
                std::thread::sleep(Duration::from_millis(10));
            }
            exit
        });
        adapter.reap(spawned.into_process()).unwrap();

        assert!(exit.is_some_and(ProcessExit::is_success));
    }

    #[test]
    fn cleanup_after_observed_leader_exit_closes_member_stdout() {
        use std::io::Read;

        let adapter = UnixSshProcessAdapter;
        let mut spawned = adapter
            .spawn(SshProcessSpawnRequest::new(
                PathBuf::from("/bin/sh"),
                vec!["-c".into(), "read value".into()],
                short_temporary_root().to_path_buf(),
                Vec::new(),
                SshProcessStdio::Piped,
                SshProcessStdio::Null,
                SshProcessStdio::Null,
            ))
            .unwrap();
        let group = spawned.process_mut().process_group;
        let mut member = Command::new("/bin/sleep")
            .arg("30")
            .process_group(group)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut stdout = member.stdout.take().unwrap();
        let (sender, receiver) = std::sync::mpsc::channel();
        let reader = std::thread::spawn(move || {
            let mut bytes = Vec::new();
            sender.send(stdout.read_to_end(&mut bytes)).unwrap();
        });
        // Dropping the owned stdin lets the leader exit, while the other owned group member
        // still holds stdout. No signal is sent before observing that exit.
        let mut process = spawned.into_process();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let exited = loop {
            if adapter.try_status(&mut process).unwrap().is_some() {
                break true;
            }
            if std::time::Instant::now() >= deadline {
                break false;
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        if !exited {
            adapter.signal(&mut process, ProcessSignal::Kill).unwrap();
        }
        let cleanup = adapter.reap(process);
        let eof = receiver.recv_timeout(Duration::from_secs(2));
        // Keep the test's direct child owned until cleanup even when the regression returns.
        let _ = member.kill();
        let _ = member.wait();
        reader.join().unwrap();

        assert!(exited, "the fixture leader must exit before cleanup");
        cleanup.unwrap();
        assert!(
            eof.unwrap().is_ok(),
            "cleanup must close the member-held pipe"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn reaping_a_group_with_multiple_zombies_should_succeed() {
        let adapter = UnixSshProcessAdapter;
        let mut spawned = adapter.spawn(shell_request("exec /bin/sleep 30")).unwrap();
        let group = spawned.process_mut().process_group;
        let mut member = Command::new("/bin/sh")
            .args(["-c", "exit 7"])
            .env_clear()
            .process_group(group)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut information = MaybeUninit::<libc::siginfo_t>::zeroed();
        // SAFETY: this child belongs to the test. Retain its zombie in the owned group until
        // after adapter cleanup, so the all-exited group state does not depend on launchd.
        let waitable = unsafe {
            libc::waitid(
                libc::P_PID,
                member.id() as libc::id_t,
                information.as_mut_ptr(),
                libc::WEXITED | libc::WNOWAIT,
            )
        };
        let signal = adapter.signal(spawned.process_mut(), ProcessSignal::Kill);
        let cleanup = adapter.reap(spawned.into_process());
        let exit = member.wait().unwrap();

        assert_eq!(waitable, 0);
        assert_eq!(exit.code(), Some(7));
        signal.unwrap();
        cleanup.unwrap();
    }

    #[test]
    fn kill_should_reap_the_leader_and_descendants() {
        let pid_file = short_temporary_root()
            .join(format!("spaceterm-process-kill-{}.pid", std::process::id()));
        let script = format!("sleep 30 & echo $! > '{}'; wait", pid_file.display());
        let adapter = UnixSshProcessAdapter;
        let mut spawned = adapter.spawn(shell_request(&script)).unwrap();
        let mut descendant = None;
        for _ in 0..100 {
            descendant = fs::read_to_string(&pid_file)
                .ok()
                .and_then(|value| value.trim().parse::<libc::pid_t>().ok());
            if descendant.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let descendant = descendant.expect("the child must finish publishing its process ID");
        let leader = spawned.process_mut().process_group;

        adapter
            .signal(spawned.process_mut(), ProcessSignal::Kill)
            .unwrap();
        adapter.reap(spawned.into_process()).unwrap();

        assert!(wait_for_missing_process(leader) && wait_for_missing_process(descendant));
        let _ = fs::remove_file(pid_file);
    }

    #[test]
    #[ignore = "runs only as the separate owner in the SSH owner-death regression"]
    fn ssh_owner_death_fixture() {
        let pid_file = std::env::var_os("SPACETERM_OWNER_CHILD").unwrap();
        let ready_file = PathBuf::from(&pid_file).with_extension("ready");
        // Exercise a closed standard descriptor as well as descriptor inheritance.
        // This is a freshly exec'd fixture, so ordinary Rust and native adapter calls are safe.
        unsafe {
            libc::close(1);
        }
        let mode = if std::env::var_os("SPACETERM_OWNER_PIPED").is_some() {
            SshProcessStdio::Piped
        } else {
            SshProcessStdio::Null
        };
        let request = SshProcessSpawnRequest::new(
            "/bin/sh".into(),
            vec![
                "-c".into(),
                concat!(
                    "trap '' TERM; if [ \"$SPACETERM_OWNER_PIPED\" = 1 ]; then ",
                    "[ -p /dev/fd/0 ] && [ -p /dev/fd/1 ] && [ -p /dev/fd/2 ] || exit 1; fi; ",
                    "sleep 120 & echo \"$$ $!\" > \"$SPACETERM_OWNER_CHILD\"; wait"
                )
                .into(),
            ],
            short_temporary_root().to_path_buf(),
            vec![
                ("PATH".into(), "/usr/bin:/bin".into()),
                ("SPACETERM_OWNER_CHILD".into(), pid_file),
                (
                    "SPACETERM_OWNER_PIPED".into(),
                    if std::env::var_os("SPACETERM_OWNER_PIPED").is_some() {
                        "1"
                    } else {
                        "0"
                    }
                    .into(),
                ),
            ],
            mode,
            mode,
            mode,
        );
        let _owned = UnixSshProcessAdapter.spawn(request).unwrap();
        // A second guard must close the first process's inherited lease and capture descriptors.
        // Retain both handles until SIGKILL; neither gets a Drop cleanup opportunity.
        let _other_owned = UnixSshProcessAdapter
            .spawn(shell_request("exit 0"))
            .unwrap();
        fs::write(ready_file, b"ready").unwrap();
        loop {
            std::thread::park();
        }
    }

    #[test]
    fn sigkill_of_the_actual_owner_should_kill_its_ssh_group() {
        use std::os::unix::process::ExitStatusExt;

        for piped in [false, true] {
            let pid_file = short_temporary_root().join(format!(
                "spaceterm-owner-death-{}-{piped}.pid",
                std::process::id()
            ));
            let _ = fs::remove_file(&pid_file);
            let ready_file = pid_file.with_extension("ready");
            let _ = fs::remove_file(&ready_file);
            let mut command = Command::new(std::env::current_exe().unwrap());
            command
                .args([
                    "--ignored",
                    "--exact",
                    "platform::unix_ssh_process::tests::ssh_owner_death_fixture",
                ])
                .env("SPACETERM_OWNER_CHILD", &pid_file)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::inherit());
            if piped {
                command.env("SPACETERM_OWNER_PIPED", "1");
            }
            let mut owner = command.spawn().unwrap();
            let pids = (0..200).find_map(|_| {
                let pids = ready_file
                    .exists()
                    .then(|| fs::read_to_string(&pid_file).ok())
                    .flatten()
                    .and_then(|text| {
                        let mut pids = text.split_whitespace();
                        Some((
                            pids.next()?.parse::<libc::pid_t>().ok()?,
                            pids.next()?.parse::<libc::pid_t>().ok()?,
                        ))
                    });
                if pids.is_none() {
                    std::thread::sleep(Duration::from_millis(10));
                }
                pids
            });
            let Some((leader, descendant)) = pids else {
                let _ = owner.kill();
                let _ = owner.wait();
                panic!("the separate owner did not publish its live child group");
            };
            // A direct, unreaped witness reserves the group's identity for failure cleanup.
            // It also proves that owner death kills group members beyond the command itself.
            // SAFETY: these calls only observe the fixture's live child and this test group.
            let group = unsafe { libc::getpgid(leader) };
            assert!(group > 0 && group != unsafe { libc::getpgrp() });
            let mut witness = Command::new("/bin/sleep")
                .arg("120")
                .process_group(group)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            owner.kill().unwrap();
            let owner_exit = owner.wait().unwrap();
            let mut observed = MaybeUninit::<libc::siginfo_t>::zeroed();
            let killed = (0..200).any(|_| {
                // SAFETY: this direct child is kept unreaped until after failure cleanup.
                let result = unsafe {
                    libc::waitid(
                        libc::P_PID,
                        witness.id(),
                        observed.as_mut_ptr(),
                        libc::WEXITED | libc::WNOWAIT | libc::WNOHANG,
                    )
                };
                assert_eq!(result, 0);
                let exited = unsafe { observed.assume_init().si_pid() } != 0;
                if !exited {
                    std::thread::sleep(Duration::from_millis(10));
                }
                exited
            });
            let children_gone = wait_for_missing_process(leader)
                && wait_for_missing_process(descendant)
                && (group == leader || wait_for_missing_process(group));
            // Capture the regression result first, then clean only the still-reserved test group.
            unsafe {
                libc::kill(-group, libc::SIGKILL);
            }
            let witness_exit = witness.wait().unwrap();
            let _ = fs::remove_file(&pid_file);
            let _ = fs::remove_file(&ready_file);
            eprintln!(
                "owner-death piped={piped}: owner={} signal={:?}, child={leader}, descendant={descendant}, group={group}, group_killed={killed}, children_gone={children_gone}",
                owner.id(),
                owner_exit.signal()
            );
            assert_eq!(owner_exit.signal(), Some(libc::SIGKILL));
            assert!(
                killed && children_gone,
                "SIGKILL of the real adapter owner must terminate its private group (piped={piped})"
            );
            assert_eq!(witness_exit.signal(), Some(libc::SIGKILL));
        }
    }

    fn wait_for_missing_process(process: libc::pid_t) -> bool {
        (0..100).any(|_| {
            // SAFETY: signal zero checks process existence and dereferences no pointers.
            let missing = unsafe { libc::kill(process, 0) } == -1
                && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
            if !missing {
                std::thread::sleep(Duration::from_millis(10));
            }
            missing
        })
    }
}

#[cfg(feature = "desktop")]
fn quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// Sets shell `variable` to the identity's server executable within a package, in the layout
/// of the machine the script runs on.
#[cfg(feature = "desktop")]
fn executable_case(identity: &str, variable: &str) -> String {
    use spaceterm_core::service::Layout;
    let executable = |target| {
        Layout::for_target(target, identity)
            .map(|layout| quote(&layout.executable().to_string_lossy()))
            .unwrap_or_else(|| "''".to_owned())
    };
    format!(
        "case \"$(uname -s)\" in\nDarwin) {variable}={};;\n*) {variable}={};;\nesac\n",
        executable("aarch64-apple-darwin"),
        executable("x86_64-unknown-linux-gnu"),
    )
}
/// The script that sets `path` to the approved installation's executable. It selects only the
/// approved digest in a fixed account/build namespace, and never evaluates a path or an
/// endpoint supplied by the remote protocol. Without `missing`, an account with no SpaceTerm
/// Core service exits 73.
#[cfg(feature = "desktop")]
fn locate(identity: &str, missing: bool) -> String {
    let mut script = format!(
        r#"set -eu
PATH=/usr/bin:/bin:/usr/sbin:/sbin
export PATH
unset SPACETERM_MACHINE SPACETERM_AS
uid=$(id -u)
[ "$uid" -gt 0 ] || exit 71
root="$HOME/.local/share/{}/core"
policy="$root/service.json"
if [ ! -e "$policy" ]; then
"#,
        identity
    );
    if missing {
        script.push_str(
            r#"case "$(uname -s):$(uname -m)" in
Darwin:arm64) target=aarch64-apple-darwin;;
Linux:x86_64) target=x86_64-unknown-linux-gnu;;
*) exit 72;;
esac
printf 'SPACETERM_MISSING %s %s\n' "$uid" "$target"
exit 0
"#,
        );
    } else {
        script.push_str("exit 73\n");
    }
    script.push_str("fi\n");
    if missing {
        // The uninstall helper can remove service.json or its executable after lookup.
        // Only disappearing approved files turn a failed lookup into retryable discovery.
        script.push_str(&format!(r#"trap 'code=$?; if [ "$code" -ne 0 ] && {{ [ ! -e "$policy" ] || {{ [ -n "${{path:-}}" ] && [ ! -e "$path" ]; }}; }}; then exit {}; fi' EXIT
"#, spaceterm_core::provisioning::DISCOVERY_BUSY));
    }
    script.push_str(r#"[ ! -L "$HOME/.local" ] && [ ! -L "$HOME/.local/share" ] && [ ! -L "${root%/core}" ] && [ ! -L "$root" ] && [ ! -L "$policy" ] || exit 74
case "$(uname -s)" in
Darwin) owner=$(stat -f '%u:%Lp' "$policy"); dir_owner=$(stat -f '%u:%Lp' "$root");;
Linux) owner=$(stat -c '%u:%a' "$policy"); dir_owner=$(stat -c '%u:%a' "$root");;
*) exit 72;;
esac
[ "$owner" = "$uid:600" ] && [ "$dir_owner" = "$uid:700" ] || exit 74
[ "$(wc -c < "$policy")" -le 16384 ] || exit 74
[ "$(grep -o '"installation"' "$policy" | wc -l | tr -d ' ')" = 1 ] || exit 74
digest=$(sed -n 's/.*"installation"[[:space:]]*:[[:space:]]*"\([0-9a-f]\{64\}\)".*/\1/p' "$policy")
[ "${#digest}" = 64 ] || exit 74
case "$digest" in *[!0-9a-f]*) exit 74;; esac
[ ! -L "$root/installations" ] || exit 74
"#);
    script.push_str(&executable_case(identity, "executable"));
    script.push_str(
        r#"path="$root/installations/$digest"
rest=$executable
while :; do
[ ! -L "$path" ] || exit 74
[ -n "$rest" ] || break
path="$path/${rest%%/*}"
case "$rest" in */*) rest=${rest#*/};; *) rest=;; esac
done
"#,
    );
    script
}
/// The script of one step of finishing an update that stopped SpaceTerm Core and never started
/// it again, on Linux. It runs the recovery helper of the runtime the activation started from,
/// as the boot entry does, which resumes the update or returns to that version and never Stops
/// a server again.
///
/// Each step prints one state first. `none`: no unfinished update. `local`: an unfinished
/// update this script won't act on, because the computer isn't Linux, the activation never
/// dispatched its Stop, the server still runs without stopping, or the unit or its control
/// group isn't one SpaceTerm Core would accept or can't be read whole. `stopping`: the server
/// is still stopping. `busy`: a service helper or the recovery entry is at work. `unsettled`:
/// the update settled and SpaceTerm Core runs, but a record of a helper that ended stays
/// unsettled. `stopped`: the update can finish here; a `unit SHA256 SERVER` line follows, for
/// the caller to compare byte for byte with the unit SpaceTerm Core writes, then a
/// `leftover PID START` line for each process its ended Terminal Sessions left in the unit.
///
/// Finish holds a lock that admits one Finish at a time before it observes anything, then
/// checks it all again. It reads the unit digest the caller verified and the processes the
/// person agreed to end. It freezes the unit's control group, so nothing there forks or exits,
/// confirms every process there is one of those, signals each of them by process ID while the
/// group stays frozen, and thaws it, on a hangup or termination too. A process anyone didn't
/// agree to end, including one moved into the group, is never signalled.
#[cfg(feature = "desktop")]
fn recovery_script(identity: &str, step: crate::ssh::provisioning::RecoveryStep) -> String {
    use crate::ssh::provisioning::RecoveryStep;
    let unit = quote(&format!("com.peblon.{identity}.core.service"));
    let recovery_unit = quote(&format!("com.peblon.{identity}.core-recovery.service"));
    let helpers = quote(&format!("{identity}-service-*"));
    let helper_unit = quote(&format!("{identity}-service-recovery"));
    let lock = quote(&format!("{identity}-core-recovery.lock"));
    let mut script = locate(identity, false);
    let identity = quote(identity);
    script.push_str(&format!(
        r#"unit={unit}
say() {{ echo "$1"; exit 0; }}
linux=
if [ "$(uname -s)" = Linux ]; then
linux=1
XDG_RUNTIME_DIR="/run/user/$uid"
DBUS_SESSION_BUS_ADDRESS="unix:path=$XDG_RUNTIME_DIR/bus"
export XDG_RUNTIME_DIR DBUS_SESSION_BUS_ADDRESS
fi
"#
    ));
    if step == RecoveryStep::Finish {
        script.push_str(&format!(
            r#"inspect=
[ -n "$linux" ] || exit 76
command -v flock >/dev/null || exit 76
exec 9> "$XDG_RUNTIME_DIR/"{lock}
flock -n 9 || exit 76
"#
        ));
    } else {
        script.push_str("inspect=1\n");
    }
    script.push_str(&format!(
        r#"step=$(grep -o '"step":"[a-z_]*"' "$policy" | head -n 1)
settled= admitted=
case "$step" in
'') say none;;
'"step":"completed"'|'"step":"returned"') settled=1;;
'"step":"admitted"') admitted=1;;
esac
if [ -z "$linux" ]; then
[ -n "$settled" ] && say none
say local
fi
digest_of() {{ grep -o "\"$1\":{{\"digest\":\"[0-9a-f]*\"" "$policy" | head -n 1 | sed 's/.*"\([0-9a-f]*\)"$/\1/'; }}
previous=$(digest_of previous)
candidate=$(digest_of candidate)
[ "${{#previous}}" = 64 ] && [ "${{#candidate}}" = 64 ] || say local
[ -z "$(printf '%s%s' "$previous" "$candidate" | tr -d 0-9a-f)" ] || say local
helper="$root/installations/$previous"
rest=$executable
while :; do
[ ! -L "$helper" ] || helper=
[ -n "$helper" ] && [ -n "$rest" ] || break
helper="$helper/${{rest%%/*}}"
case "$rest" in */*) rest=${{rest#*/}};; *) rest=;; esac
done
[ -n "$helper" ] && [ -f "$helper" ] && [ -x "$helper" ] || helper=
group=
# The unified hierarchy systemd uses, alone or beside legacy controllers, found as systemd finds
# it. Only it can freeze a group.
cgroot=
case "$(stat -f -c %T /sys/fs/cgroup 2>/dev/null)" in
cgroup2fs) cgroot=/sys/fs/cgroup;;
tmpfs)
if [ "$(stat -f -c %T /sys/fs/cgroup/unified 2>/dev/null)" = cgroup2fs ]; then cgroot=/sys/fs/cgroup/unified
elif [ "$(stat -f -c %T /sys/fs/cgroup/systemd 2>/dev/null)" = cgroup2fs ]; then cgroot=/sys/fs/cgroup/systemd
fi;;
esac
members() {{
[ -n "$group" ] || return 0
[ -n "$cgroot" ] || {{ echo "unreadable hierarchy"; return 0; }}
[ -d "$cgroot$group" ] || return 0
files=$(find "$cgroot$group" -name cgroup.procs 2>/dev/null) || {{ echo "unreadable tree"; return 0; }}
printf '%s\n' "$files" | while read -r f; do
[ -n "$f" ] || continue
if ! procs=$(cat "$f" 2>/dev/null); then
[ ! -e "$f" ] || echo "unreadable group"
continue
fi
for pid in $procs; do
if line=$(cat "/proc/$pid/stat" 2>/dev/null); then
set -- ${{line##*) }}
# A zombie whose main thread alone exited still runs its other threads, which field 20 counts.
if [ "$#" -lt 20 ]; then echo "unreadable $pid"
elif [ "$1" = Z ] && ! [ "${{18}}" -ge 1 ] 2>/dev/null; then echo "unreadable $pid"
elif [ "$1" != Z ] || [ "${{18}}" -gt 1 ]; then shift 19; echo "$pid $1"; fi
elif grep -qx "$pid" "$f" 2>/dev/null; then echo "unreadable $pid"; fi
done
done
}}
present() {{
line=$(cat "/proc/$1/stat" 2>/dev/null) || return 1
cg=$(grep '^0::' "/proc/$1/cgroup" 2>/dev/null) || return 1
case "$cg" in "0::$group"|"0::$group/"*) ;; *) return 1;; esac
set -- "$2" ${{line##*) }}
[ "$#" -ge 21 ] || return 1
[ "$2" != Z ] || [ "${{19}}" -gt 1 ] 2>/dev/null || return 1
expected=$1
shift 20
[ "$1" = "$expected" ]
}}
safe_path() {{
p=
rest=${{1#/}}
while [ -n "$rest" ]; do
part=${{rest%%/*}}
case "$rest" in */*) rest=${{rest#*/}};; *) rest=;; esac
p="$p/$part"
[ ! -L "$p" ] || return 1
owner=$(stat -c '%u' "$p") && mode=$(stat -c '%a' "$p") || return 1
m=$((0$mode))
if {{ [ "$owner" != 0 ] && [ "$owner" != "$uid" ]; }} || [ $((m & 18)) -ne 0 ]; then
[ "$owner" = 0 ] && [ -d "$p" ] && [ $((m & 512)) -ne 0 ] && [ -n "$rest" ] || return 1
fi
[ -n "$rest" ] || [ "$owner" = "$uid" ] || return 1
done
}}
busy=$(systemctl --user list-units --plain --no-legend --state=active,activating,deactivating,reloading {helpers} {recovery_unit} 2>/dev/null) || busy=unverified
# A helper at work may be replacing the unit, so Inspect reads it as busy, not as a unit to refuse.
unverified() {{ [ -z "$inspect" ] || [ -z "$busy" ] || say busy; say local; }}
show() {{ systemctl --user show "$unit" -p "$1" --value; }}
load=$(show LoadState) || unverified
[ "$load" = loaded ] || unverified
unit_file="$HOME/.config/systemd/user/$unit"
fragment=$(show FragmentPath) || unverified
[ "$fragment" = "$unit_file" ] && [ -f "$unit_file" ] || unverified
safe_path "${{unit_file%/*}}" && safe_path "$unit_file" || unverified
[ "$(stat -c '%h' "$unit_file")" = 1 ] || unverified
dropins=$(show DropInPaths) || unverified
reload=$(show NeedDaemonReload) || unverified
[ -z "$dropins" ] && [ "$reload" = no ] || unverified
server=$(sed -n 's/^ExecStart="\(.*\)" internal serve --service --identity [^ ]*$/\1/p' "$unit_file" | head -n 1)
case "$server" in ''|*'\'*|*%*|*'$'*|*'"'*) unverified;; esac
[ "$server" = "$root/installations/$previous/$executable" ] || [ "$server" = "$root/installations/$candidate/$executable" ] || unverified
unit_sum=$(sha256sum "$unit_file" | cut -d ' ' -f 1)
group=$(show ControlGroup) || unverified
[ -z "$group" ] || [ -z "$(printf '%s' "$group" | grep -e '^[^/]' -e '/\.\.*/' -e '/\.\.*$' -e '//')" ] || unverified
active=$(show ActiveState) || unverified
main=$(show MainPID) || unverified
"#
    ));
    match step {
        RecoveryStep::Inspect => script.push_str(
            r#"if [ -n "$settled" ]; then
if [ -z "$busy" ] && [ "$active" = active ] && sed 's/{"id":/\n{"id":/g' "$root/service-operations.json" 2>/dev/null | grep '"action":"Update"' | grep -q '"state":"Running"'; then say unsettled; fi
say none
fi
# A helper still at work may not have dispatched its Stop yet.
if [ -n "$admitted" ]; then [ -z "$busy" ] || say busy; say admitted; fi
# A dispatched Stop still draining reads as stopping, whether or not its helper still runs.
[ "$active" != deactivating ] || say stopping
[ -z "$busy" ] || say busy
case "$active" in
inactive|failed) ;;
*) say local;;
esac
[ "$main" = 0 ] || say stopping
[ -n "$helper" ] || say local
listing=$(members | head -n 257)
[ -z "$(printf '%s\n' "$listing" | grep '^unreadable')" ] || say local
[ "$(printf '%s\n' "$listing" | grep -c .)" -le 256 ] || say local
echo stopped
printf 'unit %s %s\n' "$unit_sum" "$server"
[ -z "$listing" ] || printf '%s\n' "$listing" | sed 's/^/leftover /'
"#,
        ),
        RecoveryStep::Finish => script.push_str(&format!(
            r#"[ -z "$settled$admitted$busy" ] && [ "$main" = 0 ] && [ -n "$helper" ] || exit 76
[ "$active" = inactive ] || [ "$active" = failed ] || exit 76
input=$(head -c 16384)
expected=$(printf '%s\n' "$input" | sed -n 's/^unit \([0-9a-f]*\)$/\1/p')
listed=$(printf '%s\n' "$input" | grep -v '^unit ' || :)
[ -n "$expected" ] && [ "$expected" = "$unit_sum" ] || exit 76
outside() {{
printf '%s\n' "$1" | while read -r p s; do
[ -z "$p" ] || printf '%s\n' "$listed" | grep -qx "$p $s" || echo "$p"
done
}}
events="$cgroot$group/cgroup.events"
freezer="$cgroot$group/cgroup.freeze"
thaw() {{
[ -n "$group" ] && [ -n "$cgroot" ] && [ -d "$cgroot$group" ] || return 0
echo 0 > "$freezer" 2>/dev/null || return 1
tries=0
until grep -qx 'frozen 0' "$events" 2>/dev/null || [ "$tries" -ge 40 ]; do
sleep 0.05
tries=$((tries + 1))
done
grep -qx 'frozen 0' "$events" 2>/dev/null || [ ! -d "$cgroot$group" ]
}}
trap 'thaw; exit 1' HUP INT TERM
trap thaw EXIT
thaw || exit 76
for signal in TERM KILL; do
[ -n "$group" ] && [ -n "$(members)" ] || break
echo 1 > "$freezer" 2>/dev/null || break
tries=0
until grep -qx 'frozen 1' "$events" 2>/dev/null || [ "$tries" -ge 40 ]; do
sleep 0.05
tries=$((tries + 1))
done
if ! grep -qx 'frozen 1' "$events" 2>/dev/null; then thaw || exit 76; break; fi
current=$(members)
main=$(show MainPID) || main=unverified
if [ -n "$(outside "$current")" ] || [ "$main" != 0 ]; then thaw || exit 76; break; fi
printf '%s\n' "$current" | while read -r p s; do
if [ -n "$p" ] && present "$p" "$s"; then kill -s "$signal" "$p" 2>/dev/null || :; fi
done
thaw || exit 76
tries=0
while [ "$tries" -lt 25 ] && grep -qx 'populated 1' "$events" 2>/dev/null; do
sleep 0.2
tries=$((tries + 1))
done
done
trap - EXIT
systemd-run --user --wait --collect --quiet --unit={helper_unit} -- "$helper" internal helper --identity {identity} || :
"#
        )),
    }
    script
}

#[cfg(feature = "desktop")]
impl crate::ssh::provisioning::SshCoreBootstrap for UnixSshProcessAdapter {
    /// This script selects only the approved digest in a fixed account/build namespace.
    /// It never evaluates a path or an endpoint supplied by the remote protocol.
    fn locator(&self, identity: &str, action: &str, missing: bool) -> String {
        let (action, argument) = action
            .split_once(' ')
            .map_or((action, None), |(action, argument)| {
                (action, Some(argument))
            });
        let mut script = locate(identity, missing);
        script.push_str(&format!(
            "{}\"$path\" internal {}{}\n",
            if missing { "" } else { "exec " },
            quote(match action {
                "setup-start" => "ssh-start",
                "setup-direct-status" => "ssh-direct-status",
                "setup-direct-prepare" => "ssh-direct-prepare",
                "setup-direct" => "ssh-direct",
                "setup-direct-cancel" => "ssh-direct-cancel",
                action => action,
            }),
            argument
                .map(|argument| format!(" {}", quote(argument)))
                .unwrap_or_default()
        ));
        script
    }
    fn recovery(&self, identity: &str, step: crate::ssh::provisioning::RecoveryStep) -> String {
        recovery_script(identity, step)
    }
    fn install(
        &self,
        identity: &str,
        archive_length: usize,
        signature: &[u8],
        digest: &str,
    ) -> String {
        transfer_script("ssh-install", identity, archive_length, signature, digest)
    }
}

/// Transfer and install one client-verified server artifact. SSH preflight authorized linger
/// before this runs.
#[cfg(feature = "desktop")]
fn transfer_script(
    action: &str,
    identity: &str,
    archive_length: usize,
    signature: &[u8],
    digest: &str,
) -> String {
    use base64::Engine;
    let signature = base64::engine::general_purpose::STANDARD.encode(signature);
    let work = action.trim_start_matches("ssh-");
    let executable = executable_case(identity, "executable");
    format!(
        r#"set -eu
PATH=/usr/bin:/bin:/usr/sbin:/sbin
export PATH
unset SPACETERM_MACHINE SPACETERM_AS
umask 077
work=$(mktemp -d "${{TMPDIR:-/tmp}}/spaceterm-{work}.XXXXXXXX")
trap 'rm -rf "$work"' EXIT HUP INT TERM
cat > "$work/artifact.tar.gz"
[ "$(wc -c < "$work/artifact.tar.gz")" -eq {archive_length} ] || exit 75
printf %s {} | openssl base64 -d -A > "$work/artifact.sig"
mkdir "$work/runtime"
tar -xzf "$work/artifact.tar.gz" -C "$work/runtime"
{executable}"$work/runtime/core/$executable" internal {} "$work/artifact.tar.gz" "$work/artifact.sig" {}
"#,
        quote(&signature),
        quote(action),
        quote(digest)
    )
}

#[cfg(test)]
mod recovery_script_tests {
    use super::recovery_script;
    use crate::ssh::provisioning::RecoveryStep;

    /// The recovery script picks the unified hierarchy as systemd does, from the file system
    /// type `stat -f` reports at each of its candidate mounts.
    #[test]
    fn the_script_finds_the_unified_hierarchy_systemd_uses() {
        let script = recovery_script("spaceterm", RecoveryStep::Inspect);
        let start = script.find("\ncgroot=\n").expect("the hierarchy block") + 1;
        let end = start + script[start..].find("\nesac\n").expect("its end") + "\nesac\n".len();
        let block = &script[start..end];
        for (mounts, expected) in [
            ("/sys/fs/cgroup) echo cgroup2fs;;", "/sys/fs/cgroup"),
            (
                "/sys/fs/cgroup) echo tmpfs;; /sys/fs/cgroup/unified) echo cgroup2fs;;",
                "/sys/fs/cgroup/unified",
            ),
            (
                "/sys/fs/cgroup) echo tmpfs;; /sys/fs/cgroup/systemd) echo cgroup2fs;;",
                "/sys/fs/cgroup/systemd",
            ),
            // A legacy layout can't freeze a group, so recovery finds no hierarchy to use.
            (
                "/sys/fs/cgroup) echo tmpfs;; /sys/fs/cgroup/systemd) echo cgroup;;",
                "",
            ),
        ] {
            let output = std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(format!(
                    "stat() {{ case \"$4\" in {mounts} *) return 1;; esac; }}\n{block}printf '%s' \"$cgroot\""
                ))
                .output()
                .unwrap();
            assert!(output.status.success(), "{mounts}");
            assert_eq!(
                String::from_utf8_lossy(&output.stdout),
                expected,
                "{mounts}"
            );
        }
    }
}
