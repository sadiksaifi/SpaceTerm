//! Native Adapter integration evidence.
use super::*;
use crate::terminal::key::KeyAction;
fn native_pty_adapter_factory() -> Arc<dyn NativePtyAdapterFactory> {
    Arc::new(crate::platform::unix_pty::test_factory())
}
fn test_geometry() -> TerminalGeometry {
    super::tests::test_geometry()
}
fn test_launch_planner(startup: &std::path::Path) -> ShellLaunchPlanner {
    ShellLaunchPlanner::for_test(
        "/bin/zsh".into(),
        crate::platform::launch_host::resource_root(),
    )
    .with_environment(
        crate::platform::shell_integration::ShellIntegrationMode::Automatic,
        crate::platform::shell_integration::ShellEnvironment {
            // Retain real integration while excluding the user's prompt plugins and login hooks.
            zdotdir: Some(startup.as_os_str().to_owned()),
            ..Default::default()
        },
    )
}
// Waits end as soon as their condition holds. A loaded CI runner can take several seconds to
// start a real login shell while the rest of the suite runs.
const REAL_SHELL_DEADLINE: Duration = Duration::from_secs(30);

// Login startup can replace the line editor and discard input sent before the first prompt.
// Wait for the shell integration's observed command-input boundary, not an arbitrary delay.
fn wait_for_shell_prompt(
    session: &TerminalRuntime,
    events: &async_channel::Receiver<TerminalSessionEvent>,
) {
    let deadline = Instant::now() + REAL_SHELL_DEADLINE;
    // The last screen shows what the shell printed instead of a prompt.
    let mut screen = String::new();
    loop {
        if session.metadata_snapshot().is_some_and(|metadata| {
            metadata.prompt_zone == crate::terminal::metadata::PromptZone::CommandInput
        }) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "shell did not publish its first input prompt; screen: {:?}",
            screen.trim_end()
        );
        match events.try_recv() {
            Ok(TerminalSessionEvent::Failed(failure)) => {
                panic!("terminal session failed before prompt: {failure}")
            }
            Ok(TerminalSessionEvent::Exited(_)) | Err(async_channel::TryRecvError::Closed) => {
                panic!("shell ended before its first prompt")
            }
            Ok(TerminalSessionEvent::Screen(snapshot)) => {
                screen = super::tests::screen_text(&snapshot);
            }
            Ok(_) => {}
            Err(async_channel::TryRecvError::Empty) => thread::sleep(Duration::from_millis(10)),
        }
    }
}

fn enter_command(session: &TerminalRuntime, command: &str) {
    assert_eq!(
        session
            .request_paste(command.to_owned().into())
            .recv_blocking()
            .unwrap(),
        Ok(PasteRequestOutcome::Written)
    );
    session.key(KeyInput {
        action: KeyAction::Press,
        physical_key: PhysicalKey::Enter,
        native_key_code: None,
        logical_key: "enter".into(),
        text: None,
        unshifted_codepoint: None,
        modifiers: InputModifiers::default(),
        consumed_modifiers: InputModifiers::default(),
        option_as_alt: OptionAsAltPolicy::default(),
    });
}

fn run_to_prompt(session: &TerminalRuntime, command: &str) {
    let before = session.metadata_snapshot().unwrap().finished_commands;
    enter_command(session, command);
    let deadline = Instant::now() + REAL_SHELL_DEADLINE;
    while !session.metadata_snapshot().is_some_and(|metadata| {
        metadata.finished_commands > before
            && metadata.prompt_zone == crate::terminal::metadata::PromptZone::CommandInput
    }) {
        assert!(
            Instant::now() < deadline,
            "the command must return to the owned prompt"
        );
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn real_shell_output_round_trips_through_the_pty_and_emulator() {
    let _isolation = crate::platform::unix_pty::lock_real_pty_test();
    if crate::platform::unix_pty::isolate_real_pty_test(
        "terminal::session::unix_adapter_tests::real_shell_output_round_trips_through_the_pty_and_emulator",
    ) {
        return;
    }
    let startup = ShellStartupDirectory::new();
    let size = test_geometry();
    let (session, events, _accessibility) = TerminalRuntime::start(
        native_pty_adapter_factory(),
        test_launch_planner(startup.path()),
        size,
        &std::env::current_dir().unwrap(),
        Some("fixture.test"),
        LocalFilesystemAuthority::testing(),
        Arc::default(),
    )
    .unwrap();
    let session = JoinedRealPtySession(session);
    wait_for_shell_prompt(&session, &events);

    // The command renders a red X. The echoed command contains an X too, but
    // only the shell's output passes through the SGR sequence and becomes red.
    enter_command(&session, "printf '\\033[31mX\\033[0m\\n'");

    let deadline = Instant::now() + REAL_SHELL_DEADLINE;
    let mut saw_red_x = false;
    while Instant::now() < deadline && !saw_red_x {
        match events.try_recv() {
            Ok(TerminalSessionEvent::Screen(screen)) => {
                saw_red_x = screen.rows.iter().flat_map(|row| row.iter()).any(|cell| {
                    cell.text == "X"
                        && cell.foreground_source == crate::terminal::TerminalColor::Palette(1)
                });
            }
            Ok(TerminalSessionEvent::Failed(failure)) => {
                panic!("terminal session failed: {failure}")
            }
            Ok(TerminalSessionEvent::Exited(status)) => panic!("shell exited early: {status}"),
            Ok(
                TerminalSessionEvent::Line(_)
                | TerminalSessionEvent::PasteUnconfirmed
                | TerminalSessionEvent::SessionPresented(_)
                | TerminalSessionEvent::MetadataChanged(_)
                | TerminalSessionEvent::SelectionCopyReady
                | TerminalSessionEvent::ClientEffectsReady
                | TerminalSessionEvent::ClientEffect(_)
                | TerminalSessionEvent::Attention(_),
            ) => {}
            Err(async_channel::TryRecvError::Empty) => {
                thread::sleep(Duration::from_millis(10));
            }
            Err(async_channel::TryRecvError::Closed) => break,
        }
    }

    assert!(
        saw_red_x,
        "did not receive colored output from the real shell"
    );
}

#[test]
fn real_shell_exit_command_emits_an_exited_event() {
    let _isolation = crate::platform::unix_pty::lock_real_pty_test();
    if crate::platform::unix_pty::isolate_real_pty_test(
        "terminal::session::unix_adapter_tests::real_shell_exit_command_emits_an_exited_event",
    ) {
        return;
    }
    let startup = ShellStartupDirectory::new();
    let size = test_geometry();
    let (session, events, _accessibility) = TerminalRuntime::start(
        native_pty_adapter_factory(),
        test_launch_planner(startup.path()),
        size,
        &std::env::current_dir().unwrap(),
        Some("fixture.test"),
        LocalFilesystemAuthority::testing(),
        Arc::default(),
    )
    .unwrap();
    let session = JoinedRealPtySession(session);
    wait_for_shell_prompt(&session, &events);

    enter_command(&session, "exit");

    let deadline = Instant::now() + REAL_SHELL_DEADLINE;
    let mut exit_status = None;
    while Instant::now() < deadline && exit_status.is_none() {
        match events.try_recv() {
            Ok(TerminalSessionEvent::Screen(_)) => {}
            Ok(TerminalSessionEvent::Exited(status)) => exit_status = Some(status),
            Ok(TerminalSessionEvent::Failed(failure)) => {
                panic!("terminal session failed: {failure}")
            }
            Ok(
                TerminalSessionEvent::Line(_)
                | TerminalSessionEvent::PasteUnconfirmed
                | TerminalSessionEvent::SessionPresented(_)
                | TerminalSessionEvent::MetadataChanged(_)
                | TerminalSessionEvent::SelectionCopyReady
                | TerminalSessionEvent::ClientEffectsReady
                | TerminalSessionEvent::ClientEffect(_)
                | TerminalSessionEvent::Attention(_),
            ) => {}
            Err(async_channel::TryRecvError::Empty) => {
                thread::sleep(Duration::from_millis(10));
            }
            Err(async_channel::TryRecvError::Closed) => break,
        }
    }

    drop(session);
    assert_eq!(exit_status, Some(TerminalSessionExit::Success));
}

/// PTY and sandbox smoke test: the system `ssh` and `osascript` start in a real pane's shell and
/// finish without a crash or a sandbox denial. It establishes nothing about privacy permissions.
/// The test runner is the responsible process here, the loopback connection needs no Local
/// Network grant and the script sends no Apple Event, so it can never cause a privacy prompt.
/// `mise run check:core-permissions:macos` checks both permissions in the signed SpaceTerm Core.
#[cfg(target_os = "macos")]
#[test]
fn macos_pane_shell_starts_ssh_and_osascript_without_a_crash_or_sandbox_denial() {
    let _isolation = crate::platform::unix_pty::lock_real_pty_test();
    if crate::platform::unix_pty::isolate_real_pty_test(
        "terminal::session::unix_adapter_tests::macos_pane_shell_starts_ssh_and_osascript_without_a_crash_or_sandbox_denial",
    ) {
        return;
    }
    let startup = ShellStartupDirectory::new();
    let (session, events, _accessibility) = TerminalRuntime::start(
        native_pty_adapter_factory(),
        test_launch_planner(startup.path()),
        test_geometry(),
        &std::env::current_dir().unwrap(),
        Some("fixture.test"),
        LocalFilesystemAuthority::testing(),
        Arc::default(),
    )
    .unwrap();
    let session = JoinedRealPtySession(session);
    wait_for_shell_prompt(&session, &events);

    // Absolute paths run the system programs, never a shell function or alias. Port 9 on
    // loopback refuses at once, which ssh reports only after it started and tried to connect.
    enter_command(
        &session,
        "/usr/bin/ssh -F /dev/null -o BatchMode=yes -o ConnectTimeout=3 -p 9 127.0.0.1 true; \
         printf 'ssh-exit:%s\\n' $?; /usr/bin/osascript -e 'return 6 * 7'; \
         printf 'osascript-exit:%s\\n' $?",
    );

    // The echoed command shows each marker followed by "%s", and the output by a status.
    let reported = |screen: &str, marker: &str| {
        screen
            .match_indices(marker)
            .any(|(at, _)| screen[at + marker.len()..].starts_with(|v: char| v.is_ascii_digit()))
    };
    let deadline = Instant::now() + REAL_SHELL_DEADLINE;
    let mut screen = String::new();
    while Instant::now() < deadline && !reported(&screen, "osascript-exit:") {
        match events.try_recv() {
            Ok(TerminalSessionEvent::Screen(snapshot)) => {
                screen = super::tests::screen_text(&snapshot);
            }
            Ok(TerminalSessionEvent::Failed(failure)) => {
                panic!("terminal session failed: {failure}")
            }
            Ok(TerminalSessionEvent::Exited(status)) => panic!("shell exited early: {status}"),
            Ok(_) => {}
            Err(async_channel::TryRecvError::Empty) => thread::sleep(Duration::from_millis(10)),
            Err(async_channel::TryRecvError::Closed) => break,
        }
    }

    let screen = screen.trim_end();
    assert!(
        screen.contains("ssh-exit:255"),
        "ssh did not fail cleanly: {screen:?}"
    );
    assert!(
        screen.contains("Connection refused"),
        "ssh did not try the connection: {screen:?}"
    );
    assert!(
        screen.contains("osascript-exit:0"),
        "osascript failed: {screen:?}"
    );
    // The command line shows "6 * 7", so only osascript's own output can contain 42.
    assert!(
        screen.contains("42"),
        "osascript did not run its script: {screen:?}"
    );
    for denial in [
        "Sandbox",
        "deny(",
        "Killed",
        "Abort trap",
        "Segmentation fault",
    ] {
        assert!(
            !screen.contains(denial),
            "the pane reported {denial:?}: {screen:?}"
        );
    }
}

struct JoinedRealPtySession(TerminalRuntime);

impl std::ops::Deref for JoinedRealPtySession {
    type Target = TerminalRuntime;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl Drop for JoinedRealPtySession {
    fn drop(&mut self) {
        self.0.shutdown_and_join();
    }
}

struct ShellStartupDirectory(std::path::PathBuf);

impl ShellStartupDirectory {
    fn new() -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "spaceterm-session-startup-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
        ));
        std::fs::create_dir(&path).unwrap();
        std::fs::write(path.join(".zshrc"), "").unwrap();
        // Debian and Ubuntu run compinit from /etc/zsh/zshrc. On a host whose function
        // directories zsh considers insecure, it waits for a y/n answer instead of prompting.
        std::fs::write(path.join(".zshenv"), "skip_global_compinit=1\n").unwrap();
        Self(path)
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for ShellStartupDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn direct_close_protects_zsh_background_and_disowned_work() {
    const NAME: &str = "terminal::session::unix_adapter_tests::direct_close_protects_zsh_background_and_disowned_work";
    if crate::platform::unix_pty::isolate_real_pty_test(NAME) {
        return;
    }
    let _isolation = crate::platform::unix_pty::lock_real_pty_test();
    let startup = ShellStartupDirectory::new();
    let (session, events, _) = TerminalRuntime::start(
        native_pty_adapter_factory(),
        test_launch_planner(startup.path()),
        test_geometry(),
        &std::env::current_dir().unwrap(),
        Some("fixture.test"),
        LocalFilesystemAuthority::testing(),
        Arc::default(),
    )
    .unwrap();
    let session = JoinedRealPtySession(session);
    wait_for_shell_prompt(&session, &events);
    assert!(
        !session.running_work(),
        "a bare shell at its first prompt closes directly"
    );

    for (command, working) in [
        (":", false),
        ("sleep 60 &", true),
        ("kill -STOP $!", true),
        ("kill -KILL $!; wait $!", false),
        ("sleep 60 &!", true),
    ] {
        run_to_prompt(&session, command);
        assert_eq!(
            session.running_work(),
            working,
            "close admission after {command}"
        );
    }
}

#[test]
#[ignore = "launched by the real zsh prompt-helper test"]
fn zsh_prompt_helper_process() {
    let Some(ready) = std::env::var_os("SPACETERM_TEST_HELPER_READY") else {
        return;
    };
    std::fs::write(ready, b"ready").unwrap();
    thread::sleep(Duration::from_secs(60));
}

#[test]
fn direct_close_distinguishes_zsh_prompt_helpers_from_disowned_work() {
    const NAME: &str = "terminal::session::unix_adapter_tests::direct_close_distinguishes_zsh_prompt_helpers_from_disowned_work";
    if crate::platform::unix_pty::isolate_real_pty_test(NAME) {
        return;
    }
    let _isolation = crate::platform::unix_pty::lock_real_pty_test();
    let startup = ShellStartupDirectory::new();
    // macOS may omit the environment of system executables. Use an ordinary same-user
    // program to exercise how the adapter identifies application helpers on both hosts.
    std::os::unix::fs::symlink(
        std::env::current_exe().unwrap(),
        startup.path().join("prompt-helper"),
    )
    .unwrap();
    std::fs::write(
        startup.path().join(".zshrc"),
        r#"
start_fixture() {
    SPACETERM_TEST_HELPER_READY="$ZDOTDIR/$1" "$ZDOTDIR/prompt-helper" \
        --exact terminal::session::unix_adapter_tests::zsh_prompt_helper_process \
        --ignored >/dev/null 2>&1 &!
}
precmd() {
    if [[ -z $prompt_helper ]]; then
        start_fixture helper-ready
        prompt_helper=$!
    fi
}
theme_precmd() {
    if [[ -n $1 ]]; then
        if (( $# > 1 )); then
            start_fixture shared-ready
        else
            start_fixture manual-ready
        fi
        manual_job=$!
    elif [[ -z $theme_helper ]]; then
        start_fixture theme-ready
        theme_helper=$!
    fi
}
add-zsh-hook precmd theme_precmd
"#,
    )
    .unwrap();
    let (session, events, _) = TerminalRuntime::start(
        native_pty_adapter_factory(),
        test_launch_planner(startup.path()),
        test_geometry(),
        &std::env::current_dir().unwrap(),
        Some("fixture.test"),
        LocalFilesystemAuthority::testing(),
        Arc::default(),
    )
    .unwrap();
    let session = JoinedRealPtySession(session);
    wait_for_shell_prompt(&session, &events);
    let wait_for_process = |name: &str| {
        let ready = startup.path().join(name);
        let deadline = Instant::now() + REAL_SHELL_DEADLINE;
        while !ready.is_file() {
            assert!(
                Instant::now() < deadline,
                "the process did not start: {name}"
            );
            thread::sleep(Duration::from_millis(10));
        }
    };
    wait_for_process("helper-ready");
    wait_for_process("theme-ready");
    assert!(
        !session.running_work(),
        "the helper alone does not require review"
    );

    assert_eq!(
        session
            .request_paste("draft".to_owned().into())
            .recv_blocking()
            .unwrap(),
        Ok(PasteRequestOutcome::Written)
    );
    assert!(
        !session.running_work(),
        "editing the prompt does not make a helper work"
    );
    run_to_prompt(&session, "=''"); // Complete the draft as an empty shell assignment.

    for (command, ready, working) in [
        (":", None, false),
        ("theme_precmd manual", Some("manual-ready"), true),
        ("kill -KILL $manual_job", None, false),
        ("add-zsh-hook preexec theme_precmd", None, false),
        (
            "add-zsh-hook -d preexec theme_precmd",
            Some("shared-ready"),
            true,
        ),
        ("kill -KILL $manual_job", None, false),
        ("(/bin/sleep 60 &)", None, true),
    ] {
        run_to_prompt(&session, command);
        if let Some(ready) = ready {
            wait_for_process(ready);
        }
        assert_eq!(
            session.running_work(),
            working,
            "close admission after {command}"
        );
    }
}

#[test]
fn a_real_integrated_shell_needs_a_quiet_hour_and_receives_input_after_a_lease() {
    const NAME: &str = "terminal::session::unix_adapter_tests::a_real_integrated_shell_needs_a_quiet_hour_and_receives_input_after_a_lease";
    let _isolation = crate::platform::unix_pty::lock_real_pty_test();
    if crate::platform::unix_pty::isolate_real_pty_test(NAME) {
        return;
    }
    let startup = ShellStartupDirectory::new();
    let (session, events, _) = TerminalRuntime::start(
        native_pty_adapter_factory(),
        test_launch_planner(startup.path()),
        test_geometry(),
        &std::env::current_dir().unwrap(),
        Some("fixture.test"),
        LocalFilesystemAuthority::testing(),
        Arc::default(),
    )
    .unwrap();
    let session = JoinedRealPtySession(session);
    wait_for_shell_prompt(&session, &events);
    let observed = session.idle_session().expect("native receipt tracking");
    assert!(
        observed
            .activity()
            .generation()
            .is_some_and(|generation| generation > 0),
        "the real PTY read stamped output"
    );
    let hour = spaceterm_core::service::updates::IDLE_PERIOD;
    assert!(
        spaceterm_core::idle_restart::Lease::scan(
            std::slice::from_ref(&observed),
            Instant::now() + hour / 2,
            hour
        )
        .is_none()
    );
    let deadline = Instant::now() + REAL_SHELL_DEADLINE;
    let lease = loop {
        if let Some(lease) = spaceterm_core::idle_restart::Lease::scan(
            std::slice::from_ref(&observed),
            Instant::now() + hour * 2,
            hour,
        ) {
            break lease;
        }
        assert!(
            Instant::now() < deadline,
            "the integrated shell never became bare at its empty prompt"
        );
        thread::sleep(Duration::from_millis(10));
    };
    session.key(KeyInput::input_method_commit("x"));
    assert_eq!(
        lease.freeze_and_grant(),
        Err(spaceterm_core::idle_restart::Restarting)
    );
    lease.release();
}

#[test]
fn a_real_integrated_shell_computing_in_a_builtin_trap_is_refused_and_finishes_after_thaw() {
    const NAME: &str = "terminal::session::unix_adapter_tests::a_real_integrated_shell_computing_in_a_builtin_trap_is_refused_and_finishes_after_thaw";
    if crate::platform::unix_pty::isolate_real_pty_test(NAME) {
        return;
    }
    let _lock = crate::platform::unix_pty::lock_real_pty_test();
    let startup = ShellStartupDirectory::new();
    let quoted = startup.path().to_string_lossy().replace('\'', "'\\''");
    std::fs::write(startup.path().join(".zshrc"), format!("typeset -g TRAP_FIXTURE='{}'\nprint -r -- $$ > \"$TRAP_FIXTURE/pid\"\nTRAPALRM() {{ integer n=0; repeat 1000000 {{ (( ++n )); }}; print busy > \"$TRAP_FIXTURE/computing\"; while [[ ! -e \"$TRAP_FIXTURE/finish\" ]]; do (( ++n )); done; print done > \"$TRAP_FIXTURE/done\"; }}\n", quoted)).unwrap();
    let (session, events, _) = TerminalRuntime::start(
        Arc::new(crate::platform::unix_pty::freeze_test_factory()),
        test_launch_planner(startup.path()),
        test_geometry(),
        &std::env::current_dir().unwrap(),
        Some("fixture.test"),
        LocalFilesystemAuthority::testing(),
        Arc::default(),
    )
    .unwrap();
    let session = JoinedRealPtySession(session);
    wait_for_shell_prompt(&session, &events);
    session.event_publisher.note_activity(
        Instant::now() - Duration::from_secs(7200),
        true,
        Default::default(),
    );
    let observed = session.idle_session().unwrap();
    let scan = || {
        let deadline = Instant::now() + REAL_SHELL_DEADLINE;
        loop {
            // Advance the test's quiet period after real startup and resume output drained.
            session.event_publisher.note_activity(
                Instant::now() - Duration::from_secs(7200),
                true,
                Default::default(),
            );
            if let Some(lease) = spaceterm_core::idle_restart::Lease::scan(
                std::slice::from_ref(&observed),
                Instant::now() + Duration::from_secs(7200),
                Duration::from_secs(3600),
            ) {
                break lease;
            }
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }
    };
    // Startup can still note activity after the scan, for example output or a command the
    // session worker handles late under load. The grant then rightly refuses, so scan again
    // until the idle prompt grants.
    let deadline = Instant::now() + REAL_SHELL_DEADLINE;
    let healthy = loop {
        let lease = scan();
        if lease.freeze_and_grant().is_ok() {
            break lease;
        }
        lease.release();
        assert!(
            Instant::now() < deadline,
            "the real integrated idle prompt must grant"
        );
    };
    healthy.verify_frozen().unwrap();
    healthy.release();
    let lease = scan();
    let deadline = Instant::now() + REAL_SHELL_DEADLINE;
    let generation = observed.activity().generation();
    let pid: i32 = std::fs::read_to_string(startup.path().join("pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    // Deliver the timer's alarm after the idle scan, without Core input or output. Its handler
    // performs only shell builtins and signals progress through files, never the terminal.
    assert_eq!(unsafe { libc::kill(pid, libc::SIGALRM) }, 0);

    while !startup.path().join("computing").exists() {
        assert!(
            Instant::now() < deadline,
            "the builtin trap never reached its computing boundary"
        );
        thread::sleep(Duration::from_millis(5));
    }
    let unchanged = observed.activity().generation() == generation;
    let result = lease.freeze_and_grant();
    lease.release();
    std::fs::write(startup.path().join("finish"), b"go").unwrap();
    while !startup.path().join("done").exists() {
        assert!(
            Instant::now() < deadline,
            "the original builtin work did not finish after thaw"
        );
        thread::sleep(Duration::from_millis(5));
    }
    assert!(
        unchanged,
        "the trap schedule must not change receipt generations"
    );
    assert_eq!(
        result,
        Err(spaceterm_core::idle_restart::Restarting),
        "the shell is working even with an unchanged empty prompt and no child"
    );
}
