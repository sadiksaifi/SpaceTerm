use std::process::{Command, Output};

fn spaceterm(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_spaceterm"))
        .args(args)
        .env_clear()
        .output()
        .unwrap()
}

#[test]
fn bad_values_are_usage_errors_without_the_value() {
    let identity = "private-identity-must-not-appear";
    for args in [
        &["list", "--timeout", identity][..],
        &["--private-flag-must-not-appear", "list"],
    ] {
        let output = spaceterm(args);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(output.stdout.is_empty());
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(stderr.starts_with("error: "), "{stderr}");
        assert!(!stderr.contains("must-not-appear"), "{stderr}");
    }
    let output = spaceterm(&["list", "--json", "--timeout", identity]);
    assert_eq!(output.status.code(), Some(2));
    let envelope: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(envelope["command"], "list");
    assert_eq!(envelope["error"]["code"], "invalid_arguments");
    assert_eq!(envelope["error"]["details"]["argument"], "--timeout");
    assert!(!String::from_utf8_lossy(&output.stdout).contains("must-not-appear"));
}

#[test]
fn help_and_version_exit_successfully_on_stdout() {
    for args in [&["--help"][..], &["machine", "--help"], &["--version"]] {
        let output = spaceterm(args);
        assert!(output.status.success(), "{args:?}");
        assert!(output.stderr.is_empty(), "{args:?}");
        assert!(!output.stdout.is_empty(), "{args:?}");
        if args == ["--version"] {
            assert_eq!(
                String::from_utf8(output.stdout).unwrap(),
                format!("spaceterm {}\n", env!("SPACETERM_CLI_VERSION"))
            );
        }
    }
}

/// `--version` names the version of this executable, which the launcher keeps on the running
/// SpaceTerm Core until a restart moves it to the Pending Version. It reaches no machine.
#[test]
fn version_names_this_executable_and_reaches_no_machine() {
    for args in [
        &["--version"][..],
        &["--machine", "no-such-machine", "--version"],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_spaceterm"))
            .args(args)
            .env_clear()
            .env("HOME", "/nonexistent")
            .env("SPACETERM_MACHINE", "no-such-machine")
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?}");
        assert!(output.stderr.is_empty(), "{args:?}");
        assert_eq!(
            String::from_utf8(output.stdout).unwrap(),
            format!("spaceterm {}\n", env!("SPACETERM_CLI_VERSION")),
            "{args:?}"
        );
    }
}

#[test]
fn machine_usage_is_validated_before_input_or_native_credentials() {
    for (args, exit, code, argument) in [
        (
            &["machine", "add", "--json"][..],
            3,
            "interaction_required",
            None,
        ),
        (
            &["--machine", "remote-fixture", "machine", "list", "--json"],
            2,
            "invalid_arguments",
            Some("--machine"),
        ),
        (
            &[
                "machine",
                "add",
                "--trust",
                "--address",
                "private-invalid/address",
                "--json",
            ],
            2,
            "invalid_arguments",
            Some("--address"),
        ),
    ] {
        let output = spaceterm(args);
        assert_eq!(output.status.code(), Some(exit));
        assert!(output.stderr.is_empty());
        let envelope: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(envelope["error"]["code"], code);
        if let Some(argument) = argument {
            assert_eq!(envelope["error"]["details"]["argument"], argument);
        }
        assert!(!String::from_utf8_lossy(&output.stdout).contains("private-invalid"));
    }
}

#[test]
fn local_only_commands_reject_a_paired_machine_before_contacting_it() {
    for (args, command) in [
        (&["setup"][..], "setup"),
        (&["start"][..], "start"),
        (&["stop"][..], "stop"),
        (&["stop", "--confirm", "c1-00"][..], "stop"),
        (&["pair"][..], "pair"),
        (&["unpair", "id:9c1d44e0"][..], "unpair"),
        (&["end-all-sessions"][..], "end-all-sessions"),
        (&["uninstall"][..], "uninstall"),
        (&["permissions"][..], "permissions"),
        (
            &["permissions", "request", "microphone"][..],
            "permissions.request",
        ),
        (
            &["permissions", "settings", "accessibility"][..],
            "permissions.settings",
        ),
        (&["internal", "build-info"][..], "internal.build-info"),
    ] {
        assert_local_only(args, command);
    }
}

#[cfg(target_os = "macos")]
#[test]
fn desktop_commands_reject_a_paired_machine() {
    assert_local_only(&["open", "notes.md"], "open");
    assert_local_only(&["show"], "show");
    assert_local_only(&["diagnostics"], "diagnostics");
}

fn assert_local_only(args: &[&str], command: &str) {
    let mut argv = vec!["--machine", "remote-fixture"];
    argv.extend(args);
    argv.push("--json");
    let output = spaceterm(&argv);
    assert_eq!(output.status.code(), Some(5), "{args:?}");
    let envelope: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(envelope["error"]["code"], "local_only");
    assert_eq!(envelope["command"], command);
    assert_eq!(envelope["machine"], serde_json::Value::Null);
}

#[test]
fn remote_admin_verbs_and_work_commands_reach_machine_resolution() {
    for (args, command) in [
        (&["status"][..], "status"),
        (&["restart"][..], "restart"),
        (&["restart", "--confirm", "c1-00"][..], "restart"),
        (&["update"][..], "update"),
        (
            &["update", "--archive", "a.tar", "--signature", "a.sig"][..],
            "update",
        ),
        (&["network"][..], "network"),
        (&["network", "off", "--confirm", "c1-00"][..], "network"),
        (&["list"][..], "list"),
        (
            &["workspace", "create", "api", "--directory", "/srv/api"][..],
            "workspace.create",
        ),
        (&["tab", "create"][..], "tab.create"),
        (&["pane", "split"][..], "pane.split"),
        (&["pane", "read"][..], "pane.read"),
    ] {
        let mut argv = vec!["--machine", "remote-fixture"];
        argv.extend(args);
        argv.push("--json");
        let output = spaceterm(&argv);
        let envelope: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(envelope["command"], command);
        assert_eq!(envelope["error"]["code"], "not_found", "{args:?}");
        assert_eq!(envelope["error"]["details"]["level"], "machine", "{args:?}");
        assert_eq!(output.status.code(), Some(4), "{args:?}");
    }
}

#[test]
fn spaceterm_machine_selects_the_route_like_the_flag() {
    let output = Command::new(env!("CARGO_BIN_EXE_spaceterm"))
        .args(["stop", "--json"])
        .env_clear()
        .env("SPACETERM_MACHINE", "remote-fixture")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(5));
    let envelope: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(envelope["error"]["code"], "local_only");
}

#[test]
fn remote_work_paths_are_rejected_before_route_or_credential_access() {
    let output = spaceterm(&[
        "--machine",
        "remote-fixture",
        "workspace",
        "create",
        "api",
        "--directory",
        "private-relative-directory",
        "--json",
    ]);
    assert_eq!(output.status.code(), Some(2));
    let envelope: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(envelope["error"]["code"], "invalid_arguments");
    assert!(!String::from_utf8_lossy(&output.stdout).contains("private-relative-directory"));
}

#[test]
fn machine_rename_help_and_parse_failures_describe_only_this_cli() {
    let help = spaceterm(&["machine", "rename", "--help"]);
    assert!(help.status.success());
    let help = String::from_utf8(help.stdout).unwrap();
    assert!(help.contains("for this CLI only"));
    assert!(help.contains("<OLD> <NEW>"));
    let output = spaceterm(&["machine", "rename", "private-name", "--json"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stderr.is_empty());
    let envelope: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(envelope["command"], "machine.rename");
    assert_eq!(envelope["error"]["details"]["argument"], "<NEW>");
    assert!(!String::from_utf8_lossy(&output.stdout).contains("private-name"));
}

#[test]
fn workspace_pin_rejects_relative_remote_paths_before_route_or_credential_access() {
    for json in [false, true] {
        let mut args = vec![
            "--machine",
            "remote-fixture",
            "workspace",
            "pin",
            "private-relative-directory",
        ];
        if json {
            args.push("--json");
        }
        let output = spaceterm(&args);
        assert_eq!(output.status.code(), Some(2));
        if json {
            let envelope: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(envelope["command"], "workspace.pin");
            assert_eq!(envelope["error"]["code"], "invalid_arguments");
            assert_eq!(envelope["error"]["details"]["argument"], "<DIR>");
            assert!(output.stderr.is_empty());
        } else {
            assert!(output.stdout.is_empty());
            assert_eq!(
                String::from_utf8_lossy(&output.stderr),
                include_str!("../golden/work_workspace_pin_invalid.stderr")
            );
        }
        assert!(!String::from_utf8_lossy(&output.stdout).contains("private-relative-directory"));
        assert!(!String::from_utf8_lossy(&output.stderr).contains("private-relative-directory"));
    }
}

/// A pipe that is already full, whose reader stays open and never reads.
fn full_pipe() -> (std::io::PipeReader, std::io::PipeWriter) {
    use std::io::Write;
    use std::time::Duration;

    let (reader, writer) = std::io::pipe().unwrap();
    let mut filler = writer.try_clone().unwrap();
    let (filled, full) = std::sync::mpsc::channel();
    // Blocks once the pipe is full, and stays blocked while the reader lives.
    std::thread::spawn(move || {
        while filler.write_all(b"x").is_ok() {
            let _ = filled.send(());
        }
    });
    while full.recv_timeout(Duration::from_millis(500)).is_ok() {}
    (reader, writer)
}

/// Waits for `child`, and sends it `SIGINT` once `interrupt` passed. Returns its exit status.
fn ends_with(mut child: std::process::Child, interrupt: Option<std::time::Duration>) -> i32 {
    use std::time::{Duration, Instant};

    let started = Instant::now();
    let mut interrupt = interrupt;
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status.code().expect("the command exits by itself");
        }
        if interrupt.is_some_and(|after| started.elapsed() >= after) {
            interrupt = None;
            // SAFETY: signals only the child this test started and has not reaped.
            assert_eq!(
                unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGINT) },
                0
            );
        }
        if started.elapsed() > Duration::from_secs(10) {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("the command never ended");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A script can keep a command's stderr open and never read it. Once the pipe is full, the command
/// still ends on its `--timeout` with that status, or with 130 when Ctrl-C reaches it meanwhile.
#[test]
fn a_full_stderr_pipe_nobody_reads_does_not_outlast_the_timeout() {
    use std::process::Stdio;
    use std::time::Duration;

    for (interrupt, expected) in [(None, 6), (Some(Duration::from_millis(1500)), 130)] {
        let (_reader, writer) = full_pipe();
        // The open stdin holds an Invitation Link that never comes, so the command reaches no
        // Machine and no saved credentials.
        let child = Command::new(env!("CARGO_BIN_EXE_spaceterm"))
            .args(["machine", "add", "--trust", "--timeout", "1s"])
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(writer)
            .spawn()
            .unwrap();
        assert_eq!(ends_with(child, interrupt), expected);
    }
}

/// Ctrl-C ends a command that dispatched nothing, even while it waits for its stdout's reader.
#[test]
fn ctrl_c_ends_a_command_whose_stdout_nobody_reads() {
    use std::process::Stdio;
    use std::time::Duration;

    let (_reader, writer) = full_pipe();
    let child = Command::new(env!("CARGO_BIN_EXE_spaceterm"))
        .args(["completion", "bash"])
        .env_clear()
        .stdin(Stdio::null())
        .stdout(writer)
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    assert_eq!(ends_with(child, Some(Duration::from_secs(1))), 130);
}
