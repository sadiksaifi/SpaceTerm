//! Native Adapter integration evidence.
use crate::platform::launch_host::resource_root;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// The variables a SpaceTerm Terminal Session gives its shell. Tests run from a SpaceTerm
/// terminal inherit them, which would mark every report with that terminal's prompt owner.
const SESSION_VARIABLES: [&str; 20] = [
    "SPACETERM",
    "SPACETERM_CLI",
    "SPACETERM_IDENTITY",
    "SPACETERM_PANE",
    "SPACETERM_MACHINE_ID",
    "SPACETERM_SESSION",
    "SPACETERM_BASH_ENV",
    "SPACETERM_BASH_HOME",
    "SPACETERM_BASH_INJECT",
    "SPACETERM_BASH_INTEGRATION",
    "SPACETERM_ELVISH_INTEGRATION",
    "SPACETERM_ELVISH_RC",
    "SPACETERM_INTEGRATION_LOADED",
    "SPACETERM_PROMPT_OWNER",
    "SPACETERM_SHELL_INTEGRATION_VERSION",
    "SPACETERM_SHELL_INTEGRATION_XDG_DIR",
    "SPACETERM_SH_ENV",
    "SPACETERM_SH_HOME",
    "SPACETERM_SH_INTEGRATION",
    "SPACETERM_ZSH_ZDOTDIR",
];

/// A command that runs without the Terminal Session variables of the terminal running the tests.
fn session_free_command(program: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut command = Command::new(program);
    for variable in SESSION_VARIABLES {
        command.env_remove(variable);
    }
    command
}

#[test]
fn zsh_reports_reserved_and_unicode_metadata_without_changing_protocol_structure() {
    use crate::terminal::metadata::{LocalMachine, MetadataTracker};
    use std::time::Instant;

    let integration = resource_root().join("shell-integration/zsh/spaceterm-integration");
    let directory = "/tmp/space #?;%20/हैलो";
    let command = "printf '%s' 'हैलो'; echo %20\n\u{7}\u{1b}]0;forged";
    let output = session_free_command("/bin/zsh")
        .args([
            "-dfi", "-c",
            r#"builtin source -- "$1"; PWD=$2; _spaceterm_report_directory; _spaceterm_before_command "$3""#,
            "spaceterm",
        ])
        .arg(integration)
        .arg(directory)
        .arg(command)
        .env("SPACETERM_SHELL_INTEGRATION_VERSION", "1")
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    let reports = osc_reports(&output.stdout);
    assert_eq!(
        reports.len(),
        2,
        "metadata must not inject additional OSC reports"
    );
    let now = Instant::now();
    let mut tracker = MetadataTracker::new("/initial", "zsh", LocalMachine::default(), now);
    assert!(tracker.set_reported_directory(reports[0].strip_prefix("7;").unwrap()));
    assert_eq!(&*tracker.snapshot().directory.path, directory);
    assert!(tracker.apply_semantic_prompt(reports[1].strip_prefix("133;").unwrap(), now));
    assert_eq!(
        &*tracker.snapshot().command.as_ref().unwrap().line,
        command
            .chars()
            .filter(|character| !character.is_control())
            .collect::<String>(),
    );
}

#[test]
fn zsh_metadata_encoding_ignores_a_user_defined_printf_function() {
    let integration = resource_root().join("shell-integration/zsh/spaceterm-integration");
    let output = session_free_command("/bin/zsh")
        .args([
            "-dfi",
            "-c",
            r#"printf() { builtin print -rn -- compromised; }; builtin source -- "$1"; _spaceterm_encode '/tmp/a b'; builtin print -rn -- "$_spaceterm_encoded""#,
            "spaceterm",
        ])
        .arg(integration)
        .env("SPACETERM_SHELL_INTEGRATION_VERSION", "1")
        .output()
        .unwrap();

    assert_eq!(
        (output.status.success(), output.stderr, output.stdout),
        (true, Vec::new(), b"/tmp/a%20b".to_vec()),
    );
}

/// Percent-encodes every byte outside the unreserved path characters, as the shell
/// integrations encode protocol fields.
fn percent_encoded(field: &str) -> String {
    field
        .bytes()
        .map(|byte| match byte {
            b'0'..=b'9' | b'A'..=b'Z' | b'a'..=b'z' | b'-' | b'.' | b'/' | b'_' | b'~' => {
                char::from(byte).to_string()
            }
            byte => format!("%{byte:02X}"),
        })
        .collect()
}

/// Runs `script` in zsh with the integration's path as `$1` and `arguments` after it, and returns
/// its whole output.
fn zsh_integration(script: &str, arguments: &[&str]) -> std::process::Output {
    let output = session_free_command("/bin/zsh")
        .args(["-dfi", "-c", script, "spaceterm"])
        .arg(resource_root().join("shell-integration/zsh/spaceterm-integration"))
        .args(arguments)
        .env("SPACETERM_SHELL_INTEGRATION_VERSION", "1")
        .env_remove("MATCH")
        .env_remove("MBEGIN")
        .env_remove("MEND")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    output
}

#[test]
fn zsh_encodes_directories_and_commands_of_any_length_without_od_or_awk() {
    // With no command search path, the integration can run no `od` or `awk`.
    let short = "/tmp/space #?;%20/हैलो";
    let long = format!("/tmp/{}", "a b%/".repeat(60));
    let command = "echo 'a b' # %20";
    let output = zsh_integration(
        r#"builtin source -- "$1"; path=(/nonexistent); PWD=$2; _spaceterm_report_directory; PWD=$3; _spaceterm_report_directory; _spaceterm_before_command "$4""#,
        &[short, &long, command],
    );
    let reports = osc_reports(&output.stdout);
    assert_eq!(
        reports[0],
        format!("7;file://localhost{}", percent_encoded(short))
    );
    assert_eq!(
        reports[1],
        format!("7;file://localhost{}", percent_encoded(&long))
    );
    assert_eq!(
        reports[2],
        format!("133;C;cmdline={}", percent_encoded(command))
    );
}

/// The person's own DEBUG trap runs as often for a long field as for a short one: encoding runs
/// no command per byte.
#[test]
fn zsh_runs_a_debug_trap_no_more_often_for_a_longer_field() {
    let output = zsh_integration(
        r#"builtin source -- "$1"; probes=0; TRAPDEBUG() { (( ++probes )); }; PWD=$2; _spaceterm_report_directory; short=$probes; probes=0; PWD=$3; _spaceterm_report_directory; unfunction TRAPDEBUG; builtin print -rn -- "|$short $probes""#,
        &["/tmp/a b", &format!("/tmp/{}", "a b ".repeat(30))],
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    let (short, long) = stdout.rsplit_once('|').unwrap().1.split_once(' ').unwrap();
    assert_eq!(short, long);
}

/// Under `set -a`, the encoded field stays out of the environment, even of a command a DEBUG
/// trap runs inside the reporting hook.
#[test]
fn zsh_keeps_the_encoded_field_out_of_the_environment_under_allexport() {
    let output = zsh_integration(
        r#"set -a; builtin source -- "$1"; TRAPDEBUG() { [[ $ZSH_DEBUG_CMD == *printf* ]] && /usr/bin/env; }; _spaceterm_before_command 'a b'; unfunction TRAPDEBUG"#,
        &[],
    );
    let environment = String::from_utf8_lossy(&output.stdout);
    assert!(
        environment.contains("SPACETERM_SHELL_INTEGRATION_VERSION="),
        "the trap printed no environment"
    );
    for name in ["_spaceterm_encoded", "MATCH", "MBEGIN", "MEND"] {
        assert!(
            !environment
                .lines()
                .any(|line| line.starts_with(&format!("{name}="))),
            "{name} was exported"
        );
    }
}

/// A DEBUG trap set before the integration loads runs once for the encoding table, not once for
/// each of its entries.
#[test]
fn zsh_loading_the_encoding_table_runs_a_debug_trap_once_for_it() {
    let output = zsh_integration(
        r#"probes=0; TRAPDEBUG() { (( ++probes )); }; builtin source -- "$1"; unfunction TRAPDEBUG; builtin print -rn -- "|$probes""#,
        &[],
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    let probes: usize = stdout.rsplit_once('|').unwrap().1.parse().unwrap();
    // The table holds 190 entries; one command for each would exceed this bound.
    assert!(probes < 190, "{probes} DEBUG trap runs while loading");
}

/// A NUL byte in a command line is reported as `%00`, and a field far over the in-shell limit is
/// encoded exactly and in linear time.
#[test]
fn zsh_encodes_a_nul_byte_and_a_very_long_command_line() {
    // Zsh builds the field itself, as it does for a typed command line. Linux refuses to exec a
    // single argument of 128 KiB or more.
    let length = 131_072;
    let long = "!".repeat(length);
    let began = std::time::Instant::now();
    let output = zsh_integration(
        r#"builtin source -- "$1"; _spaceterm_before_command $'a\0b'; _spaceterm_before_command "${(l:$2::!:)}""#,
        &[&length.to_string()],
    );
    let elapsed = began.elapsed();
    let reports = osc_reports(&output.stdout);
    assert_eq!(reports[0], "133;C;cmdline=a%00b");
    assert_eq!(
        reports[1],
        format!("133;C;cmdline={}", percent_encoded(&long))
    );
    // The pipeline takes about 0.2 s; a substitution per byte took over 2 s.
    assert!(elapsed < Duration::from_secs(2), "{elapsed:?}");
}

#[test]
fn bash_reports_reserved_and_unicode_directory_without_losing_exit_status() {
    use crate::terminal::metadata::{LocalMachine, MetadataTracker};
    use std::time::Instant;

    let integration = resource_root().join("shell-integration/bash/spaceterm.bash");
    let directory = "/tmp/space #?;%20/हैलो";
    let output = session_free_command("/bin/bash")
        .args([
            "--noprofile",
            "--norc",
            "-ic",
            r#"source "$1"; PWD=$2; _spaceterm_command_active=1; (exit 7); _spaceterm_prompt"#,
            "spaceterm",
        ])
        .arg(integration)
        .arg(directory)
        .env("SPACETERM_SHELL_INTEGRATION_VERSION", "1")
        .output()
        .unwrap();
    // The hook hands the command's status on.
    assert_eq!(output.status.code(), Some(7), "{output:?}");
    let reports = osc_reports(&output.stdout);
    assert_eq!(reports.len(), 3);
    assert_eq!(reports[0], "133;D;7");
    assert_eq!(reports[2], "133;A;redraw=last");
    let mut tracker =
        MetadataTracker::new("/initial", "bash", LocalMachine::default(), Instant::now());
    assert!(tracker.set_reported_directory(reports[1].strip_prefix("7;").unwrap()));
    assert_eq!(&*tracker.snapshot().directory.path, directory);
}

/// Runs `script` in an interactive Bash that reads it from stdin, so the shell runs
/// PROMPT_COMMAND before each line as it would at a prompt. Returns its stdout and stderr.
fn bash_prompts(bash: &str, script: &str) -> (String, String) {
    use std::io::Write;
    let integration = resource_root().join("shell-integration/bash/spaceterm.bash");
    let mut child = session_free_command(bash)
        .args(["--noprofile", "--norc", "-i"])
        .env("SPACETERM_SHELL_INTEGRATION_VERSION", "1")
        .env("SPACETERM_TEST_INTEGRATION", integration)
        // A prompt hook that calls itself fails instead of hanging the test.
        .env("FUNCNEST", "50")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(script.as_bytes())
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() > deadline {
            child.kill().unwrap();
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let output = child.wait_with_output().unwrap();
    (
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

/// The Bash versions on this host that the prompt hook checks run.
fn bash_versions() -> impl Iterator<Item = &'static str> {
    ["/bin/bash", "/opt/homebrew/bin/bash", "/usr/bin/bash"]
        .into_iter()
        .filter(|bash| std::path::Path::new(bash).is_file())
}

/// The person's own PROMPT_COMMAND reads the command's status, and their ERR trap fires once
/// for a failed command, with or without errtrace, not again for SpaceTerm's prompt hook.
#[test]
fn bash_prompt_hook_keeps_the_status_without_firing_the_err_trap_again() {
    for bash in bash_versions() {
        for errtrace in ["", "set -E"] {
            let (stdout, stderr) = bash_prompts(
                bash,
                &format!(
                    "mine() {{ printf 'MINE=%s;' \"$?\"; }}\nPROMPT_COMMAND=mine\n\
                     source \"$SPACETERM_TEST_INTEGRATION\"\n{errtrace}\n\
                     trap 'printf TRAP\\;' ERR\nfalse\nexit 0\n"
                ),
            );
            assert_eq!(
                stdout.matches("TRAP;").count(),
                1,
                "{bash} {errtrace:?}: {stdout:?} {stderr:?}"
            );
            assert!(
                stdout.contains("MINE=1;"),
                "{bash} {errtrace:?}: {stdout:?}"
            );
        }
    }
}

/// A `set -e` shell keeps running after a failed command that `set -e` allowed, and the person's
/// PROMPT_COMMAND still reads its status.
#[test]
fn bash_prompt_hook_keeps_an_errexit_shell_running() {
    for bash in bash_versions() {
        let (stdout, stderr) = bash_prompts(
            bash,
            "mine() { printf 'MINE=%s;' \"$?\"; }\nPROMPT_COMMAND=mine\n\
             source \"$SPACETERM_TEST_INTEGRATION\"\nset -e\nfalse && true\n\
             printf ALIVE\\;\nexit 0\n",
        );
        assert!(stdout.contains("MINE=1;"), "{bash}: {stdout:?} {stderr:?}");
        assert!(stdout.contains("ALIVE;"), "{bash}: {stdout:?} {stderr:?}");
    }
}

/// A prompt tool that wraps PROMPT_COMMAND unless it finds its own hook there, as starship does,
/// still finds it after SpaceTerm's hook joined, so initializing it again changes nothing.
#[test]
fn bash_prompt_hook_keeps_the_persons_hooks_in_prompt_command() {
    for bash in bash_versions() {
        let (stdout, stderr) = bash_prompts(
            bash,
            "init() {\n\
               if [[ \"${PROMPT_COMMAND-}\" != *tool_precmd* ]]; then\n\
                 TOOL_SAVED=${PROMPT_COMMAND-}\n\
                 tool_precmd() { eval \"$TOOL_SAVED\"; printf 'TOOL;'; }\n\
                 PROMPT_COMMAND=tool_precmd\n\
               fi\n\
             }\n\
             init\nsource \"$SPACETERM_TEST_INTEGRATION\"\ninit\ntrue\nexit 0\n",
        );
        assert!(
            !stderr.contains("nesting level"),
            "{bash}: {stdout:?} {stderr:?}"
        );
        assert!(stdout.contains("TOOL;"), "{bash}: {stdout:?}");
        assert!(stdout.contains("133;A"), "{bash}: {stdout:?}");
    }
}

/// A nested interactive Bash does not inherit SpaceTerm's prompt hook through an exported
/// PROMPT_COMMAND, where the hook's function does not exist.
#[test]
fn bash_prompt_hook_stays_out_of_nested_shells() {
    for bash in bash_versions() {
        let (stdout, stderr) = bash_prompts(
            bash,
            &format!(
                "export PROMPT_COMMAND='history -a'\nsource \"$SPACETERM_TEST_INTEGRATION\"\n\
                 printf 'true\\n' | {bash} --noprofile --norc -i 2>&1 \\\n\
                 | grep -c 'not found' | sed 's/^/NESTED_ERRORS=/'\nexit 0\n"
            ),
        );
        assert!(
            stdout.contains("NESTED_ERRORS=0\n"),
            "{bash}: {stdout:?} {stderr:?}"
        );
    }
}

/// A Bash before 4.4 turns a stale bracketed paste mode off at its prompt, unless ble.sh, which
/// reads bracketed pastes itself, turned it on for the person's own pastes.
#[test]
fn old_bash_turns_bracketed_paste_off_at_prompts_unless_ble_sh_is_attached() {
    for bash in bash_versions() {
        let output = session_free_command(bash)
            .args(["-c", "echo $((BASH_VERSINFO[0] * 100 + BASH_VERSINFO[1]))"])
            .output()
            .unwrap();
        let version: u32 = String::from_utf8_lossy(&output.stdout)
            .trim()
            .parse()
            .unwrap();
        if version >= 404 {
            continue;
        }
        for (ble, expected) in [("", true), ("BLE_ATTACHED=1", false)] {
            let (stdout, stderr) = bash_prompts(
                bash,
                &format!("source \"$SPACETERM_TEST_INTEGRATION\"\n{ble}\ntrue\nexit 0\n"),
            );
            // The reset after ble.sh attached, at the prompt after `true`.
            let after = stdout.rsplit_once("133;A").map_or("", |(before, _)| before);
            let last_prompt = after.rsplit_once("133;D").map_or(after, |(_, last)| last);
            assert_eq!(
                last_prompt.contains("\u{1b}[?2004l"),
                expected,
                "{bash} {ble:?}: {stdout:?} {stderr:?}"
            );
        }
    }
}

/// A login profile with `set -u` loads SpaceTerm's Bash file without an error when shell
/// integration is off.
#[test]
fn bash_file_loads_under_nounset_with_integration_off() {
    let integration = resource_root().join("shell-integration/bash/spaceterm.bash");
    let output = session_free_command("/bin/bash")
        .args([
            "--noprofile",
            "--norc",
            "-ic",
            r#"set -u; source "$1"; printf LOADED"#,
            "spaceterm",
        ])
        .arg(integration)
        .env_remove("SPACETERM_SHELL_INTEGRATION_VERSION")
        .output()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&output.stdout).ends_with("LOADED")
            && !String::from_utf8_lossy(&output.stderr).contains("unbound"),
        "{output:?}"
    );
}

/// Runs a bash or zsh snippet after sourcing the integration with a Prompt Owner set, and
/// returns its OSC reports and its whole output.
fn owned_prompt_reports(
    shell: &str,
    integration: &str,
    snippet: &str,
    owner: &str,
) -> (Vec<String>, String) {
    let integration = resource_root().join(integration);
    let flags: &[&str] = if shell == "/bin/zsh" {
        &["-dfi", "-c"]
    } else {
        &["--noprofile", "--norc", "-ic"]
    };
    let output = session_free_command(shell)
        .args(flags)
        .arg(format!(r#"source "$1"; {snippet}"#))
        .arg("spaceterm")
        .arg(integration)
        .env("SPACETERM_SHELL_INTEGRATION_VERSION", "1")
        .env("SPACETERM_PROMPT_OWNER", owner)
        .output()
        .unwrap();
    assert!(output.status.success(), "{shell} failed");
    (
        osc_reports(&output.stdout)
            .into_iter()
            .map(str::to_owned)
            .collect(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
    )
}

#[test]
fn bash_and_zsh_should_mark_their_own_prompt_markers_with_the_prompt_owner() {
    let (zsh, _) = owned_prompt_reports(
        "/bin/zsh",
        "shell-integration/zsh/spaceterm-integration",
        r#"_spaceterm_before_command "ls"; (exit 3); _spaceterm_before_prompt; print -rn -- "${(%)PS1}""#,
        "0f1e",
    );
    assert_eq!(
        zsh,
        [
            "133;C;cmdline=ls;spaceterm=0f1e",
            "133;D;3;spaceterm=0f1e",
            zsh[2].as_str(),
            "133;A;redraw=1;spaceterm=0f1e",
            "133;B",
        ]
    );
    // Bash 3.2 cannot expand PS0, so its text is checked as written.
    let (bash, output) = owned_prompt_reports(
        "/bin/bash",
        "shell-integration/bash/spaceterm.bash",
        r#"_spaceterm_command_active=1; (exit 7); _spaceterm_prompt; printf '%s' "$PS0""#,
        "0f1e",
    );
    assert_eq!(
        bash,
        [
            "133;D;7;spaceterm=0f1e",
            bash[1].as_str(),
            "133;A;redraw=last;spaceterm=0f1e",
        ]
    );
    assert!(output.ends_with(r"\[\e]133;C;spaceterm=0f1e\a\]"));
    // A value that is not hex never reaches a marker or the prompt.
    let (forged, _) = owned_prompt_reports(
        "/bin/bash",
        "shell-integration/bash/spaceterm.bash",
        r#"_spaceterm_command_active=1; (exit 7); _spaceterm_prompt; :"#,
        "$(touch x)",
    );
    assert_eq!(forged[0], "133;D;7");
}

#[test]
fn bash_encodes_a_long_directory_without_blocking_prompt_rendering() {
    let integration = resource_root().join("shell-integration/bash/spaceterm.bash");
    let directory = format!("/tmp/{}", "a".repeat(4000));
    let mut child = session_free_command("/bin/bash")
        .args([
            "--noprofile",
            "--norc",
            "-ic",
            r#"source "$1"; PWD=$2; _spaceterm_prompt"#,
            "spaceterm",
        ])
        .arg(integration)
        .arg(&directory)
        .env("SPACETERM_SHELL_INTEGRATION_VERSION", "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if child.try_wait().unwrap().is_some() {
            break;
        }
        if Instant::now() >= deadline {
            child.kill().unwrap();
            let output = child.wait_with_output().unwrap();
            panic!(
                "long directory encoding exceeded five seconds: {}",
                String::from_utf8_lossy(&output.stderr),
            );
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let output = child.wait_with_output().unwrap();

    assert!(output.status.success(), "{output:?}");
    let reports = osc_reports(&output.stdout);
    assert_eq!(reports[0], format!("7;file://localhost{directory}"));
}

fn osc_reports(bytes: &[u8]) -> Vec<&str> {
    std::str::from_utf8(bytes)
        .unwrap()
        .split("\u{1b}]")
        .skip(1)
        .map(|report| report.split_once('\u{7}').unwrap().0)
        .collect()
}

#[test]
fn sh_reports_reserved_and_unicode_directory_through_its_tty() {
    let integration = resource_root().join("shell-integration/sh/spaceterm.sh");
    let command = controlling_terminal_command(&[
        "/bin/sh".as_ref(),
        "-ic".as_ref(),
        r#". "$1"; _spaceterm_report_directory"#.as_ref(),
        "spaceterm".as_ref(),
        integration.as_os_str(),
    ]);
    assert_directory_report(command);
}

#[test]
fn fish_reports_reserved_and_unicode_metadata() {
    let Some(mut command) = installed_shell("fish") else {
        return;
    };
    let integration = resource_root()
        .join("shell-integration/fish/vendor_conf.d/spaceterm-shell-integration.fish");
    command.args([
        "--no-config",
        "-ic",
        r#"source "$argv[1]"; _spaceterm_prompt; _spaceterm_preexec "printf '%s' हैलो; echo %20""#,
    ]);
    command.arg(integration);
    let reports = assert_directory_report(command);
    use crate::terminal::metadata::{LocalMachine, MetadataTracker};
    let report = reports
        .iter()
        .find_map(|report| report.strip_prefix("133;C;"))
        .unwrap();
    let now = std::time::Instant::now();
    let mut tracker = MetadataTracker::new("/initial", "fish", LocalMachine::default(), now);
    assert!(tracker.apply_semantic_prompt(&format!("C;{report}"), now));
    assert_eq!(
        &*tracker.snapshot().command.as_ref().unwrap().line,
        "printf '%s' हैलो; echo %20"
    );
}

#[test]
fn nushell_reports_reserved_and_unicode_directory() {
    let Some(mut command) = installed_shell("nu") else {
        return;
    };
    let integration =
        resource_root().join("shell-integration/nushell/vendor/autoload/spaceterm.nu");
    command.args(["--no-config-file", "-c"]);
    command.arg(format!(
        "source '{}'; use spaceterm install; install; do ($env.config.hooks.pre_prompt | last)",
        integration.display()
    ));
    assert_directory_report(command);
}

#[test]
fn elvish_reports_reserved_and_unicode_directory() {
    let Some(shell) = installed_shell("elvish") else {
        return;
    };
    let integration =
        resource_root().join("shell-integration/elvish/lib/spaceterm-integration.elv");
    let fixture = DirectoryFixture::new();
    let rc = fixture.path().join("rc.elv");
    std::fs::write(
        &rc,
        format!(
            "eval (slurp < '{}'); $edit:before-readline[-1]; exit",
            integration.display()
        ),
    )
    .unwrap();
    let socket = fixture.path().join("sock");
    let database = fixture.path().join("db");
    let command = controlling_terminal_command(&[
        shell.get_program(),
        "-rc".as_ref(),
        rc.as_os_str(),
        "-sock".as_ref(),
        socket.as_os_str(),
        "-db".as_ref(),
        database.as_os_str(),
    ]);
    assert_directory_report(command);
}

/// The CLI a fixture Session names, and the PATH its shell starts with. The CLI's directory
/// is already on that PATH, last, as a login profile might leave it.
const FIXTURE_CLI: &str = "/fixture cli/bin/spaceterm";
const FIXTURE_PATH: &str = "/usr/bin:/bin:/fixture cli/bin";

/// Runs `command`, whose script prints `PATH=` and the shell's PATH, in a fixture Session.
/// Returns that PATH.
fn session_path(mut command: Command, integration: bool) -> String {
    command
        .env("SPACETERM_CLI", FIXTURE_CLI)
        .env("PATH", FIXTURE_PATH)
        .env_remove("_SPACETERM_INTEGRATION_LOADED")
        .stdin(Stdio::null());
    if integration {
        command.env("SPACETERM_SHELL_INTEGRATION_VERSION", "1");
    }
    let output = command.output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    let start = stdout.rfind("PATH=").expect("the shell prints its PATH") + "PATH=".len();
    stdout[start..]
        .split(['\r', '\n', '\u{7}', '\u{1b}'])
        .next()
        .unwrap()
        .to_owned()
}

/// `name`'s absolute path on the test's own PATH, since a fixture Session replaces PATH. `None`
/// skips the shell when it is not installed. A version manager's launcher, such as a mise shim, is
/// a link to the manager. It reads its own configuration and changes PATH before it starts the
/// shell, so the shell itself is looked for further along.
fn installed_shell_path(name: &str) -> Option<std::path::PathBuf> {
    let is_shell = |candidate: &std::path::PathBuf| {
        candidate.is_file()
            && candidate.canonicalize().is_ok_and(|program| {
                program
                    .file_name()
                    .is_some_and(|file| file.to_string_lossy().starts_with(name))
            })
    };
    let found = std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|directory| directory.join(name))
        .find(is_shell);
    if found.is_none() {
        eprintln!("{name} is not installed; skipping its PATH check");
    }
    found
}

/// Each shell's startup files put the Session's CLI first on PATH once, after the user's startup
/// files ran, with or without the rest of shell integration.
#[test]
fn each_shell_puts_the_session_cli_first_on_path_with_or_without_integration() {
    let integration = resource_root().join("shell-integration");
    let first = "/fixture cli/bin:/usr/bin:/bin";
    let home = DirectoryFixture::new();
    let bash = |enabled| {
        let mut command = session_free_command("/bin/bash");
        command
            .args([
                "--noprofile",
                "--norc",
                "-ic",
                r#"source "$1"; builtin printf 'PATH=%s\n' "$PATH""#,
                "spaceterm",
            ])
            .arg(integration.join("bash/spaceterm.bash"));
        session_path(command, enabled)
    };
    assert_eq!(bash(true), first);
    assert_eq!(bash(false), first);
    let zsh = |enabled| {
        let mut command = session_free_command("/bin/zsh");
        command
            .args([
                "-dfi",
                "-c",
                r#"builtin source -- "$1"; (( $+functions[_spaceterm_cli_path] )) && _spaceterm_cli_path; builtin print -r -- "PATH=$PATH""#,
                "spaceterm",
            ])
            .arg(integration.join("zsh/.zshenv"))
            .env("HOME", home.path());
        session_path(command, enabled)
    };
    assert_eq!(zsh(true), first);
    assert_eq!(zsh(false), first);
    if let Some(fish) = installed_shell_path("fish") {
        for enabled in [true, false] {
            let mut command = session_free_command(&fish);
            command
                .args([
                    "--no-config",
                    "-ic",
                    r#"source "$argv[1]"; functions -q _spaceterm_cli_path; and _spaceterm_cli_path; printf 'PATH=%s\n' "$PATH""#,
                ])
                .arg(integration.join("fish/vendor_conf.d/spaceterm-shell-integration.fish"));
            assert_eq!(session_path(command, enabled), first, "fish {enabled}");
        }
    }
    if let Some(nu) = installed_shell_path("nu") {
        for enabled in [true, false] {
            let mut command = session_free_command(&nu);
            command.args(["--no-config-file", "-c"]).arg(format!(
                "source '{}'; use spaceterm install; install; print $\"PATH=($env.PATH | str join (char esep))\"",
                integration
                    .join("nushell/vendor/autoload/spaceterm.nu")
                    .display()
            ));
            assert_eq!(session_path(command, enabled), first, "nu {enabled}");
        }
    }
    if let Some(elvish) = installed_shell_path("elvish") {
        use crate::platform::shell_integration::{ShellEnvironment, ShellIntegrationMode};
        use crate::platform::shell_launch::ShellLaunchPlanner;

        for enabled in [true, false] {
            for config in [None, Some("custom config हैलो")] {
                let fixture = DirectoryFixture::new();
                let config_root = config
                    .map(|directory| fixture.path().join(directory))
                    .unwrap_or_else(|| fixture.path().join(".config"));
                let rc = config_root.join("elvish/rc.elv");
                std::fs::create_dir_all(rc.parent().unwrap()).unwrap();
                // User startup changes PATH and defines a function used at the first prompt.
                // It never loads SpaceTerm's integration.
                std::fs::write(
                    &rc,
                    r#"use ./user-config
set-env PATH '/usr/bin:/bin:/fixture cli/bin'
fn user-path { user-config:show-path }
set edit:before-readline = (conj $edit:before-readline { user-path; exit })
"#,
                )
                .unwrap();
                std::fs::write(
                    config_root.join("elvish/user-config.elv"),
                    "use str\nfn show-path { echo PATH=(str:join : $paths) }\n",
                )
                .unwrap();
                let mode = if enabled {
                    ShellIntegrationMode::Automatic
                } else {
                    ShellIntegrationMode::Disabled
                };
                let launch = ShellLaunchPlanner::for_test(elvish.clone(), resource_root())
                    .with_environment(mode, ShellEnvironment::default())
                    .local(fixture.path())
                    .unwrap();
                let socket = fixture.path().join("sock");
                let database = fixture.path().join("db");
                let mut argv = vec![launch.executable()];
                argv.extend(launch.arguments().iter().map(std::ffi::OsString::as_os_str));
                argv.extend([
                    "-sock".as_ref(),
                    socket.as_os_str(),
                    "-db".as_ref(),
                    database.as_os_str(),
                ]);
                let mut command = controlling_terminal_command(&argv);
                command
                    .env_remove("XDG_CONFIG_HOME")
                    .env("HOME", fixture.path())
                    .envs(launch.environment().iter().cloned());
                if config.is_some() {
                    command.env("XDG_CONFIG_HOME", &config_root);
                }
                assert_eq!(
                    session_path(command, enabled),
                    first,
                    "Elvish integration={enabled}, config={config:?}",
                );
            }
        }
    }
}

/// A login shell whose profile replaces PATH still finds the Session's own `spaceterm`, for Bash
/// with shell integration on or off and for `/bin/sh`, which has no integration. On macOS,
/// `/bin/bash` is Bash 3.2, which runs SpaceTerm's file as its login profile and keeps the
/// person's HOME.
#[test]
fn a_login_shell_whose_profile_replaces_path_still_finds_the_session_cli() {
    use crate::platform::launch_host::shell_launch_planner_with;
    use crate::platform::shell_launch::SessionEnvironment;
    use std::os::unix::fs::PermissionsExt;

    let fixture = DirectoryFixture::new();
    let home = fixture.path().join("home");
    let cli = fixture.path().join("core bin/spaceterm");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(cli.parent().unwrap()).unwrap();
    std::fs::write(&cli, "#!/bin/sh\n").unwrap();
    std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
    for profile in [".bash_profile", ".profile"] {
        std::fs::write(home.join(profile), "PATH=/usr/bin:/bin\nexport PATH\n").unwrap();
    }
    let session = SessionEnvironment {
        identity: "spaceterm".into(),
        core: [0; 32],
        pane: [1; 32],
        session: [2; 32],
        cli: cli.clone(),
    };
    for (shell, integration) in [
        ("/bin/bash", None),
        ("/bin/bash", Some("0")),
        ("/bin/sh", None),
    ] {
        let launch = shell_launch_planner_with(shell.into(), resource_root(), |key| match key {
            "PATH" => Some("/usr/bin:/bin".into()),
            "HOME" => Some(home.clone().into_os_string()),
            "SPACETERM_SHELL_INTEGRATION" => integration.map(Into::into),
            _ => None,
        })
        .local(&home)
        .unwrap()
        .with_session_environment(&session);
        let mut argv = vec![launch.executable()];
        argv.extend(launch.arguments().iter().map(std::ffi::OsString::as_os_str));
        argv.extend(
            [
                "-i",
                "-c",
                r#"printf 'HOME=%s\nFOUND=%s\n' "$HOME" "$(command -v spaceterm)""#,
            ]
            .map(std::ffi::OsStr::new),
        );
        let mut command = controlling_terminal_command(&argv);
        for name in launch.environment_removals() {
            command.env_remove(name);
        }
        command
            .current_dir(&home)
            .env("HOME", &home)
            .envs(launch.environment().iter().cloned());
        let output = bounded_shell_output(&mut command, &fixture, shell, integration);
        assert!(
            output.status.success(),
            "{shell} {integration:?}: {output:?}"
        );
        let stdout = String::from_utf8(output.stdout).unwrap();
        let start = stdout
            .rfind("FOUND=")
            .expect("the shell reports its lookup")
            + "FOUND=".len();
        let found = stdout[start..].split(['\r', '\n']).next().unwrap();
        assert_eq!(
            found,
            cli.to_str().unwrap(),
            "{shell} with SPACETERM_SHELL_INTEGRATION={integration:?}"
        );
        let start = stdout.rfind("HOME=").expect("the shell reports its HOME") + "HOME=".len();
        assert_eq!(
            stdout[start..].split(['\r', '\n']).next().unwrap(),
            home.to_str().unwrap(),
            "{shell} with SPACETERM_SHELL_INTEGRATION={integration:?} keeps the person's HOME"
        );
    }
}

/// Run `argv` with a controlling terminal through the host `script(1)`.
#[cfg(target_os = "macos")]
fn controlling_terminal_command(argv: &[&std::ffi::OsStr]) -> Command {
    let mut command = session_free_command("/usr/bin/script");
    command.args(["-q", "/dev/null"]).args(argv);
    command
}

/// Run `argv` with a controlling terminal through the host `script(1)`.
#[cfg(target_os = "linux")]
fn controlling_terminal_command(argv: &[&std::ffi::OsStr]) -> Command {
    use std::os::unix::ffi::OsStrExt;

    let quoted = argv
        .iter()
        .map(|argument| {
            let bytes = argument.as_bytes();
            let text = String::from_utf8(bytes.to_vec()).unwrap();
            format!("'{}'", text.replace('\'', r"'\''"))
        })
        .collect::<Vec<_>>()
        .join(" ");
    let mut command = session_free_command("/usr/bin/script");
    command
        .args(["-q", "-e", "-c"])
        .arg(quoted)
        .arg("/dev/null");
    command
}

fn installed_shell(name: &str) -> Option<Command> {
    match session_free_command(name).arg("--version").output() {
        Ok(_) => Some(session_free_command(name)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            eprintln!("{name} is not installed; skipping its runtime protocol check");
            None
        }
        Err(error) => panic!("failed to start {name}: {error}"),
    }
}

fn assert_directory_report(mut command: Command) -> Vec<String> {
    use crate::terminal::metadata::{LocalMachine, MetadataTracker};
    use std::time::Instant;

    let fixture = DirectoryFixture::new();
    let directory = fixture.path().join("space #?;%20").join("हैलो");
    std::fs::create_dir_all(&directory).unwrap();
    let directory = directory.canonicalize().unwrap();
    let output = command
        .current_dir(&directory)
        .env("SPACETERM_SHELL_INTEGRATION_VERSION", "1")
        .env_remove("_SPACETERM_INTEGRATION_LOADED")
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert!(output.status.success(), "{:?}", output);
    let reports = osc_reports(&output.stdout);
    let directory_report = reports
        .iter()
        .find_map(|report| report.strip_prefix("7;"))
        .expect("shell must report its directory");
    let mut tracker =
        MetadataTracker::new("/initial", "shell", LocalMachine::default(), Instant::now());
    assert!(
        tracker.set_reported_directory(directory_report),
        "{directory_report}"
    );
    assert_eq!(
        &*tracker.snapshot().directory.path,
        directory.to_str().unwrap()
    );
    reports.into_iter().map(str::to_owned).collect()
}

struct DirectoryFixture(std::path::PathBuf);

impl DirectoryFixture {
    fn new() -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "spaceterm-shell-protocol-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
        ));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for DirectoryFixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
#[cfg(target_os = "linux")]
use crate::platform::linux_pty_host::LinuxPtyHost as ShellPtyHost;
#[cfg(target_os = "macos")]
use crate::platform::macos_pty_host::MacosPtyHost as ShellPtyHost;
use crate::platform::unix_pty::{ProcessIdentity, ProcessObservation, UnixPtyHost};

fn live_shell_process(process: i32) -> Option<ProcessObservation> {
    shell_parent(process)?;
    ShellPtyHost.observe_process(process)
}

#[cfg(target_os = "linux")]
fn shell_parent(process: i32) -> Option<i32> {
    let stat = std::fs::read_to_string(format!("/proc/{process}/stat")).ok()?;
    let (_, fields) = stat.rsplit_once(')')?;
    let mut fields = fields.split_ascii_whitespace();
    if matches!(fields.next()?, "Z" | "X" | "x") {
        return None;
    }
    fields.next()?.parse().ok()
}

#[cfg(target_os = "macos")]
fn shell_parent(process: i32) -> Option<i32> {
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::zeroed();
    let size = i32::try_from(std::mem::size_of::<libc::proc_bsdinfo>()).unwrap();
    // SAFETY: proc_pidinfo fills at most size bytes in the live output buffer.
    let read = unsafe {
        libc::proc_pidinfo(
            process,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        )
    };
    if read != size {
        return None;
    }
    // SAFETY: proc_pidinfo returned the complete initialized structure.
    let info = unsafe { info.assume_init() };
    if info.pbi_status == libc::SZOMB {
        return None;
    }
    i32::try_from(info.pbi_ppid).ok()
}

/// Capture the private session created for script's child, while its ancestry is still intact.
fn script_pty_session(script: i32) -> Option<ProcessIdentity> {
    let recorder = live_shell_process(script)?;
    for process in ShellPtyHost.process_ids().ok()? {
        if shell_parent(process) != Some(script) {
            continue;
        }
        let Some(child) = live_shell_process(process) else {
            continue;
        };
        if child.session == recorder.session {
            continue;
        }
        let Some(leader) = live_shell_process(child.session) else {
            continue;
        };
        if leader.session == leader.identity.process && shell_parent(process) == Some(script) {
            return Some(leader.identity);
        }
    }
    None
}

fn kill_pty_session(leader: ProcessIdentity) -> bool {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        // A reused PID does not grant authority over a different session.
        if live_shell_process(leader.process).is_some_and(|current| current.identity != leader) {
            return true;
        }
        let Ok(processes) = ShellPtyHost.process_ids() else {
            return false;
        };
        let members = processes
            .into_iter()
            .filter_map(live_shell_process)
            .filter(|process| process.session == leader.process)
            .collect::<Vec<_>>();
        if members.is_empty() {
            return true;
        }
        let mut groups = members
            .iter()
            .map(|process| process.process_group)
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        // Keep the session leader until the other job groups have been signalled.
        groups.sort_by_key(|group| *group == leader.process);
        for group in groups {
            let owned = members
                .iter()
                .filter(|member| member.process_group == group)
                .any(|member| {
                    live_shell_process(member.identity.process).is_some_and(|current| {
                        current.identity == member.identity
                            && current.session == leader.process
                            && current.process_group == group
                    })
                });
            if owned {
                // SAFETY: a matching process start, session and group identify our PTY job group.
                unsafe { libc::kill(-group, libc::SIGKILL) };
            }
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn a_shell_timeout_kills_hup_ignoring_descendants_in_the_pty_session() {
    struct Descendants(Vec<ProcessObservation>);
    impl Drop for Descendants {
        fn drop(&mut self) {
            for before in &self.0 {
                if live_shell_process(before.identity.process)
                    .is_some_and(|after| after.identity == before.identity)
                {
                    // SAFETY: the matching start identity identifies our still-live fixture session.
                    unsafe {
                        libc::kill(-before.process_group, libc::SIGKILL);
                        libc::kill(-before.session, libc::SIGKILL);
                    }
                }
            }
        }
    }
    let fixture = DirectoryFixture::new();
    let script = r#"
trap '' HUP
set -m
/bin/sh -c '
    trap "" HUP
    sleep 300 &
    printf "%s\n%s\n" "$$" "$!" > "$1/pids"
    : > "$1/ready"
    wait
' descendant "$1" &
wait
"#;
    let mut command = controlling_terminal_command(&[
        "/bin/sh".as_ref(),
        "-c".as_ref(),
        script.as_ref(),
        "parent".as_ref(),
        fixture.path().as_os_str(),
    ]);
    std::thread::scope(|scope| {
        let running = scope.spawn(|| {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                bounded_shell_output(&mut command, &fixture, "HUP-ignoring fixture", None)
            }))
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while !fixture.path().join("ready").is_file() {
            assert!(
                Instant::now() < deadline,
                "the HUP-ignoring descendant never became ready"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        let descendants = Descendants(
            std::fs::read_to_string(fixture.path().join("pids"))
                .unwrap()
                .lines()
                .map(|line| {
                    live_shell_process(line.parse().unwrap())
                        .expect("ready descendant must be live")
                })
                .collect::<Vec<_>>(),
        );
        assert_eq!(descendants.0.len(), 2);
        assert!(
            descendants
                .0
                .iter()
                .all(|process| process.process_group != process.session),
            "job control must put the descendants outside the session leader's process group"
        );
        let failure = running
            .join()
            .unwrap()
            .expect_err("the held shell must time out");
        let message = failure
            .downcast_ref::<String>()
            .expect("timeout has a diagnostic");
        assert!(message.contains("failed to finish within 10s"), "{message}");
        let deadline = Instant::now() + Duration::from_secs(2);
        let survivors = loop {
            let survivors = descendants
                .0
                .iter()
                .filter(|before| {
                    live_shell_process(before.identity.process)
                        .is_some_and(|after| after.identity == before.identity)
                })
                .collect::<Vec<_>>();
            if survivors.is_empty() || Instant::now() >= deadline {
                break survivors;
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        assert!(
            survivors.is_empty(),
            "HUP-ignoring descendants survived timeout: {survivors:?}"
        );
    });
}

/// Capture to files so a descendant holding stdout cannot keep cleanup waiting for pipe EOF.
fn bounded_shell_output(
    command: &mut Command,
    fixture: &DirectoryFixture,
    shell: &str,
    version: Option<&str>,
) -> std::process::Output {
    use std::os::unix::process::CommandExt;

    let stdout = fixture.path().join("stdout");
    let stderr = fixture.path().join("stderr");
    command
        .stdin(Stdio::null())
        .stdout(std::fs::File::create(&stdout).unwrap())
        .stderr(std::fs::File::create(&stderr).unwrap())
        .process_group(0);
    let uses_pty = command.get_program() == "/usr/bin/script";
    let mut pty_session = None;
    let mut child = command.spawn().unwrap();
    let limit = Duration::from_secs(10);
    let deadline = Instant::now() + limit;
    let status = loop {
        if uses_pty && pty_session.is_none() {
            pty_session = script_pty_session(i32::try_from(child.id()).unwrap());
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            result => {
                let pty_stopped = pty_session.map(kill_pty_session).unwrap_or(!uses_pty);
                // SAFETY: spawn put the recorder or direct shell in a private group with this PID.
                unsafe { libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL) };
                let _ = child.kill();
                let _ = child.wait();
                panic!(
                    "{shell} protocol version {version:?} failed to finish within {limit:?}: {result:?}; PTY session stopped: {pty_stopped}"
                );
            }
        }
    };
    std::process::Output {
        status,
        stdout: std::fs::read(stdout).unwrap(),
        stderr: std::fs::read(stderr).unwrap(),
    }
}

#[test]
fn every_supported_resource_uses_the_same_version_and_protocol_marks() {
    let root = resource_root().join("shell-integration");
    assert_eq!(
        std::fs::read_to_string(root.join("VERSION"))
            .unwrap()
            .trim(),
        "1"
    );
    for shell in ["bash", "zsh", "fish", "nu", "elvish"] {
        let Some(program) = installed_shell_path(shell) else {
            continue;
        };
        for version in [Some("1"), Some("0"), Some("2"), None] {
            let fixture = DirectoryFixture::new();
            let mut command = match shell {
                "bash" => {
                    let mut command = session_free_command(&program);
                    command.args(["--noprofile", "--norc", "-ic",
                        r#"source "$1"; if declare -F _spaceterm_prompt >/dev/null; then _spaceterm_prompt; fi"#, "spaceterm"])
                        .arg(root.join("bash/spaceterm.bash"));
                    command
                }
                "zsh" => {
                    let mut command = session_free_command(&program);
                    command.args(["-dfi", "-c",
                        r#"PS1='SPACE> '; builtin source -- "$1"; if (( $+functions[_spaceterm_before_prompt] )); then _spaceterm_before_prompt; builtin print -nrP -- "$PS1"; fi"#, "spaceterm"])
                        .arg(root.join("zsh/spaceterm-integration"));
                    command
                }
                "fish" => {
                    let mut command = session_free_command(&program);
                    command.args(["--no-config", "-ic",
                        r#"source "$argv[1]"; if functions --query _spaceterm_prompt; _spaceterm_prompt; end"#])
                        .arg(root.join("fish/vendor_conf.d/spaceterm-shell-integration.fish"));
                    command
                }
                "nu" => {
                    let mut command = session_free_command(&program);
                    command.args(["--no-config-file", "-c"]).arg(format!(
                        "source '{}'; use spaceterm install; install; if (($env.config.hooks.pre_prompt? | default [] | length) > 0) {{ do ($env.config.hooks.pre_prompt | last) }}",
                        root.join("nushell/vendor/autoload/spaceterm.nu").display()));
                    command
                }
                "elvish" => {
                    let rc = fixture.path().join("rc.elv");
                    // Load the shipped bootstrap as a real rc file, including its module import.
                    let mut startup = std::fs::read_to_string(root.join("elvish/rc.elv")).unwrap();
                    startup.push_str(
                        "\nif (> (count $edit:before-readline) 0) { $edit:before-readline[-1] }; printf \"\\nSPACETERM_RC_READY\\n\"; exit\n",
                    );
                    std::fs::write(&rc, startup).unwrap();
                    // Elvish's editor hooks require a controlling terminal.
                    controlling_terminal_command(&[
                        program.as_os_str(),
                        "-rc".as_ref(),
                        rc.as_os_str(),
                        "-sock".as_ref(),
                        fixture.path().join("sock").as_os_str(),
                        "-db".as_ref(),
                        fixture.path().join("db").as_os_str(),
                    ])
                }
                _ => unreachable!(),
            };
            command
                .env_clear()
                .env("HOME", fixture.path())
                .env("PATH", "/usr/bin:/bin");
            if let Some(version) = version {
                command.env("SPACETERM_SHELL_INTEGRATION_VERSION", version);
            }
            if shell == "elvish" {
                command.env("XDG_DATA_DIRS", &root);
            }
            let output = bounded_shell_output(&mut command, &fixture, shell, version);
            assert!(output.status.success(), "{shell} {version:?}: {output:?}");
            if shell == "elvish" {
                let stdout = String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n");
                assert!(
                    stdout.contains("\nSPACETERM_RC_READY\n"),
                    "Elvish rc did not resume after version {version:?}: {output:?}"
                );
            }
            let reports = osc_reports(&output.stdout);
            if version == Some("1") {
                let expected = if shell == "bash" {
                    "133;A;redraw=last"
                } else {
                    "133;A;redraw=1"
                };
                assert!(reports.contains(&expected), "{shell}: {reports:?}");
                assert!(
                    reports.iter().any(|report| report.starts_with("7;file://")),
                    "{shell}: {reports:?}"
                );
            } else {
                assert!(
                    reports.is_empty(),
                    "{shell} accepted version {version:?}: {reports:?}"
                );
            }
        }
    }
}

#[test]
fn zsh_prompt_hook_renders_protocol_marker_once_without_changing_printable_prompt() {
    let integration = resource_root().join("shell-integration/zsh/spaceterm-integration");
    let output = session_free_command("/bin/zsh")
        .args([
            "-dfi",
            "-c",
            r#"PS1='SPACE> '; builtin source -- "$1"; _spaceterm_command_active=1; (builtin exit 7); "$precmd_functions[-1]"; "$precmd_functions[-1]"; builtin print -nrP -- "$PS1"; builtin print -nrP -- "$PS1""#,
            "spaceterm",
        ])
        .arg(integration)
        .env("SPACETERM_SHELL_INTEGRATION_VERSION", "1")
        .output()
        .unwrap();
    let completion = b"\x1b]133;D;7\x07";
    let prompt_start = b"\x1b]133;A;redraw=1\x07";
    let prompt_marker = b"\x1b]133;B\x07";
    let literal_prompt_marker = br"\e]133;B\a";
    let reported_prior_status = output
        .stdout
        .windows(completion.len())
        .any(|window| window == completion);
    let rendered_prompt_markers = output
        .stdout
        .windows(prompt_marker.len())
        .filter(|window| *window == prompt_marker)
        .count();
    let redrawable_prompt_starts = output
        .stdout
        .windows(prompt_start.len())
        .filter(|window| *window == prompt_start)
        .count();
    let rendered_literal_marker = output
        .stdout
        .windows(literal_prompt_marker.len())
        .any(|window| window == literal_prompt_marker);
    let rendered_prompt_is_preserved = output.stdout.ends_with(
        b"\x1b]133;A;redraw=1\x07SPACE> \x1b]133;B\x07\x1b]133;A;redraw=1\x07SPACE> \x1b]133;B\x07",
    );

    assert_eq!(
        (
            output.status.success(),
            output.stderr.as_slice(),
            reported_prior_status,
            redrawable_prompt_starts,
            rendered_prompt_markers,
            rendered_literal_marker,
            rendered_prompt_is_preserved,
        ),
        (true, &[][..], true, 2, 2, false, true),
        "stdout: {:?}",
        String::from_utf8_lossy(&output.stdout),
    );
}

/// A path that a paste or drop inserts reaches the program unchanged in every installed shell.
#[test]
fn every_shell_passes_an_inserted_path_to_the_program_unchanged() {
    let paths = [
        "/plain name",
        r"/one\backslash",
        r"/two\\backslashes",
        r"/three\\\backslashes",
        r"/before\'an apostrophe",
        r"/at the end\",
        r"/at the end\\",
        "/it's $HOME `x` ! * ~ \"quoted\" \u{939}\u{948}",
    ];
    let inserted = crate::terminal::native_services::PastePayload::remote_paths(&paths)
        .unwrap()
        .into_text();
    let expected: String = paths.iter().map(|path| format!("[{path}]\n")).collect();
    let fixture = DirectoryFixture::new();
    let script = fixture.path().join("script");
    std::fs::write(&script, format!("/usr/bin/printf '[%s]\\n' {inserted}\n")).unwrap();
    for shell in ["bash", "zsh", "fish", "nu", "elvish"] {
        let Some(program) = installed_shell_path(shell) else {
            continue;
        };
        let output = session_free_command(&program)
            .arg(&script)
            .env("HOME", fixture.path())
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(output.status.success(), "{shell}: {output:?}");
        assert_eq!(
            String::from_utf8(output.stdout).unwrap(),
            expected,
            "{shell}"
        );
    }
}
