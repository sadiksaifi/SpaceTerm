//! `open`, `show` and `diagnostics`: requests to the desktop on this machine over its
//! account-local channel. `open` needs no server connection; the desktop checks the Session
//! context against what it presents. `show` resolves its target in
//! [the work executor](crate::work::execute). `diagnostics` reads the desktop's Terminal
//! Diagnostics counters and changes nothing.
use crate::args::{Cli, Command, Scope};
use crate::contract::*;
use crate::work::output::{Output, value};
use clap::{Args, Subcommand};
use spaceterm::desktop_channel::{ChannelError, Refusal, Reply, Request, SessionContext};
use spaceterm_core::protocol::version::Incompatible;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The commands that ask the desktop on this machine.
#[derive(Debug, Subcommand)]
pub enum DesktopCommand {
    /// Open a local file, or its File Preview, in the desktop showing this Terminal Session.
    Open(OpenArgs),
    /// Bring the desktop's own view to a Workspace, Tab or Pane.
    Show(ShowArgs),
    /// Report the desktop's Terminal Diagnostics counters.
    #[command(hide = true)]
    Diagnostics,
}

impl DesktopCommand {
    pub const fn path(&self) -> &'static str {
        match self {
            Self::Open(_) => "open",
            Self::Show(_) => "show",
            Self::Diagnostics => "diagnostics",
        }
    }
}

#[derive(Debug, Args)]
pub struct OpenArgs {
    /// A local file. Relative paths start at the current directory.
    #[arg(value_name = "PATH")]
    pub path: PathBuf,
    /// Show its File Preview instead of opening it.
    #[arg(long)]
    pub preview: bool,
}

#[derive(Debug, Args)]
pub struct ShowArgs {
    #[command(flatten)]
    pub scope: Scope,
}

/// The desktop on this machine. Tests inject a double so they never reach a running desktop.
pub trait Desktop {
    fn request(&self, request: &Request) -> Result<Reply, ChannelError>;
}

/// This account's desktop of one application identity, asked by `deadline`. An interrupt
/// brings the deadline to the interrupt's settlement instant.
pub struct LocalDesktop<'a> {
    pub identity: &'a str,
    pub deadline: Instant,
}

impl Desktop for LocalDesktop<'_> {
    fn request(&self, request: &Request) -> Result<Reply, ChannelError> {
        spaceterm::desktop_channel::request(self.identity, request, &|| {
            crate::interrupt::limit(self.deadline)
        })
    }
}

/// How long `open` and `diagnostics` wait without `--timeout`.
pub const DESKTOP_TIMEOUT: Duration = Duration::from_secs(10);

/// A desktop that commands other than `open`, `show` and `diagnostics` never ask.
#[cfg(test)]
pub(crate) struct NoDesktop;

#[cfg(test)]
impl Desktop for NoDesktop {
    fn request(&self, _: &Request) -> Result<Reply, ChannelError> {
        panic!("only open, show and diagnostics ask the desktop")
    }
}

/// Asks the desktop one request, mapping each refusal and channel failure to its fixed code.
/// The request is the command's dispatched effect: after it, an interrupt waits for the answer
/// within the interrupt grace, and an answer that does not arrive leaves the outcome
/// unconfirmed.
pub fn ask(desktop: &dyn Desktop, request: &Request) -> Result<(), Failure> {
    crate::interrupt::dispatch()?;
    // An interrupt during the exchange shortens its wait, so it is read only after the answer.
    let result = desktop.request(request);
    let asked = Asked::Effect {
        interrupted: crate::interrupt::interrupted(),
    };
    match failure(result, asked) {
        None => Ok(()),
        Some(failure) => Err(failure),
    }
}

/// What a request asked the desktop for, which decides what a missing answer means.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Asked {
    /// A read, which changes nothing, so no outcome is ever left to confirm.
    Read,
    /// An effect. `interrupted` when an interrupt ended the wait for its answer.
    Effect { interrupted: bool },
}

/// The fixed code of one exchange's result, or `None` when the desktop did what was asked.
fn classify(result: Result<Reply, ChannelError>, asked: Asked) -> Option<Code> {
    Some(match result {
        Ok(Reply::Done) => return None,
        // Only a Diagnostics request is answered with counters.
        Ok(Reply::Diagnostics(_)) => Code::DesktopIncompatible,
        Ok(Reply::Refused(refusal)) => match refusal {
            Refusal::NotShown => Code::NotShown,
            Refusal::RemoteSession => Code::RemoteSession,
            Refusal::FileUnavailable => Code::FileUnavailable,
            Refusal::PreviewUnavailable => Code::PreviewUnavailable,
            Refusal::Busy => Code::DesktopBusy,
            Refusal::OtherIdentity => Code::DesktopIncompatible,
        },
        Err(error) => match error {
            ChannelError::Unavailable => Code::DesktopUnavailable,
            ChannelError::UnsafeEndpoint => Code::UnsafeStorage,
            ChannelError::AccountMismatch => Code::AuthenticationRefused,
            // The desktop acts on nothing after the deadline its request carried, unless an
            // interrupt ended the wait sooner.
            ChannelError::Timeout if asked == (Asked::Effect { interrupted: true }) => {
                Code::OutcomeUnconfirmed
            }
            ChannelError::Timeout => Code::Timeout,
            // An empty, malformed or other-schema reply. To a read it only means the desktop
            // does not speak this channel.
            ChannelError::Unanswered if asked == Asked::Read => Code::DesktopIncompatible,
            ChannelError::Unanswered => Code::OutcomeUnconfirmed,
            ChannelError::Protocol | ChannelError::Incompatible(_) => Code::DesktopIncompatible,
        },
    })
}

/// The failure of one exchange's result. With no shared Desktop Channel major, `details.update`
/// names what to update: `"desktop"` when the desktop is older, `"core"` when this CLI is.
fn failure(result: Result<Reply, ChannelError>, asked: Asked) -> Option<Failure> {
    let update = match &result {
        Err(ChannelError::Incompatible(Incompatible::ListenerTooOld)) => Some(Update::Desktop),
        Err(ChannelError::Incompatible(Incompatible::CallerTooOld)) => Some(Update::Core),
        _ => None,
    };
    let code = classify(result, asked)?;
    Some(match update {
        Some(update) => Failure::with(code, Details::Incompatible(IncompatibleDetails { update })),
        None => Failure::new(code),
    })
}

/// The Session context `spaceterm` inherited from the Terminal Session it runs in.
pub struct Session<'a> {
    pub identity: Option<&'a str>,
    pub core: Option<&'a str>,
    pub pane: Option<&'a str>,
    pub session: Option<&'a str>,
}

impl Session<'_> {
    /// The context, when it names this executable's identity and three full IDs.
    fn context(&self, executable_identity: &str) -> Option<SessionContext> {
        if self.identity != Some(executable_identity) {
            return None;
        }
        Some(SessionContext {
            core: full_id(self.core?)?,
            pane: full_id(self.pane?)?,
            session: full_id(self.session?)?,
        })
    }
}

fn full_id(text: &str) -> Option<[u8; 32]> {
    if text.len() != 64 {
        return None;
    }
    let mut id = [0; 32];
    for (index, byte) in id.iter_mut().enumerate() {
        *byte = u8::from_str_radix(text.get(index * 2..index * 2 + 2)?, 16).ok()?;
    }
    Some(id)
}

fn hex(id: &[u8; 32]) -> String {
    id.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Process entry for `open` and `diagnostics`.
pub fn start(cli: &Cli) -> Option<Output> {
    let desktop = LocalDesktop {
        identity: env!("SPACETERM_CLI_IDENTITY"),
        deadline: Instant::now() + cli.global.timeout.unwrap_or(DESKTOP_TIMEOUT),
    };
    match &cli.command {
        Command::Desktop(DesktopCommand::Open(args)) => Some(start_open(args, &desktop)),
        Command::Desktop(DesktopCommand::Diagnostics) => Some(diagnostics(&desktop)),
        _ => None,
    }
}

fn start_open(args: &OpenArgs, desktop: &LocalDesktop<'_>) -> Output {
    let identity = std::env::var("SPACETERM_IDENTITY").ok();
    let core = std::env::var("SPACETERM_MACHINE_ID").ok();
    let pane = std::env::var("SPACETERM_PANE").ok();
    let session = std::env::var("SPACETERM_SESSION").ok();
    let session = Session {
        identity: identity.as_deref(),
        core: core.as_deref(),
        pane: pane.as_deref(),
        session: session.as_deref(),
    };
    match std::env::current_dir() {
        Ok(cwd) => open(args, desktop.identity, &session, &cwd, desktop),
        Err(_) => failed(Failure::new(Code::DirectoryUnavailable)),
    }
}

/// Reads the desktop's Terminal Diagnostics counters. The request has no effect, so it marks no
/// dispatch, an interrupt ends it as any read does, and a reply it cannot use, including none,
/// is `desktop_incompatible`.
pub fn diagnostics(desktop: &dyn Desktop) -> Output {
    let counters = match desktop.request(&Request::Diagnostics) {
        Ok(Reply::Diagnostics(counters)) => counters,
        result => {
            let failure =
                failure(result, Asked::Read).unwrap_or(Failure::new(Code::DesktopIncompatible));
            return Output::failed(
                "diagnostics",
                None,
                failure,
                serde_json::json!({}),
                String::new(),
            );
        }
    };
    Output {
        envelope: Envelope::ok(
            "diagnostics",
            None,
            value(DesktopDiagnostics {
                terminal_counters: counters,
            }),
        ),
        text: counters.lines(),
        diagnostics: String::new(),
        notice: None,
    }
}

/// Opens `args.path`, or its File Preview, in the desktop showing the current Session.
pub fn open(
    args: &OpenArgs,
    identity: &str,
    session: &Session<'_>,
    cwd: &Path,
    desktop: &dyn Desktop,
) -> Output {
    let usage = |kind| {
        failed(Failure::with(
            Code::InvalidArguments,
            Details::Usage(UsageDetails {
                argument: Some("<PATH>".into()),
                kind,
            }),
        ))
    };
    let bytes = args.path.as_os_str().as_encoded_bytes();
    if bytes.is_empty() || bytes.contains(&0) {
        return usage(UsageKind::Other);
    }
    let path = cwd.join(&args.path);
    let Some(text) = path.to_str().map(str::to_owned) else {
        return usage(UsageKind::InvalidUtf8);
    };
    let Some(context) = session.context(identity) else {
        return failed(Failure::new(Code::ContextUnavailable));
    };
    let request = Request::Open {
        session: context,
        path,
        preview: args.preview,
    };
    if let Err(failure) = ask(desktop, &request) {
        return failed(failure);
    }
    let core = MachineRef {
        name: "local".into(),
        route: "local".into(),
        id: hex(&context.core),
    };
    let text_output = if args.preview {
        "Showed File Preview in the desktop.\n"
    } else {
        "Opened in the desktop.\n"
    };
    Output {
        envelope: Envelope::ok(
            "open",
            Some(core),
            value(Opened {
                path: text,
                preview: args.preview,
                pane: hex(&context.pane),
                session: hex(&context.session),
            }),
        ),
        text: text_output.into(),
        diagnostics: String::new(),
        notice: None,
    }
}

fn failed(failure: Failure) -> Output {
    Output::failed("open", None, failure, serde_json::json!({}), String::new())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::golden::assert_golden;
    use std::cell::RefCell;

    const IDENTITY: &str = "spaceterm-development";

    /// `show` alone is a work command: it resolves its target in SpaceTerm Core.
    #[test]
    fn each_command_parses_and_only_show_is_a_work_command() {
        use clap::Parser;
        let parse = |args: &[&str]| {
            Cli::try_parse_from(std::iter::once("spaceterm").chain(args.iter().copied()))
        };
        for (args, path) in [
            (&["open", "notes.md", "--preview"][..], "open"),
            (&["show", "--tab", "id:0be4f3"], "show"),
            (&["diagnostics"], "diagnostics"),
        ] {
            let command = parse(args).unwrap().command;
            assert_eq!(command.path(), path);
            assert_eq!(command.is_show(), path == "show");
            assert_eq!(crate::work::execute::handles(&command), path == "show");
        }
        assert!(parse(&["show", "--worktree", "feature-x"]).is_err());
    }

    struct Recorded {
        answer: Result<Reply, ChannelError>,
        requests: RefCell<Vec<Request>>,
    }

    impl Recorded {
        fn answering(answer: Result<Reply, ChannelError>) -> Self {
            Self {
                answer,
                requests: RefCell::default(),
            }
        }
    }

    impl Desktop for Recorded {
        fn request(&self, request: &Request) -> Result<Reply, ChannelError> {
            self.requests.borrow_mut().push(request.clone());
            self.answer
        }
    }

    fn session() -> (String, String, String) {
        ("01".repeat(32), "02".repeat(32), "03".repeat(32))
    }

    fn run(path: &str, preview: bool, desktop: &Recorded) -> Output {
        let (core, pane, session) = session();
        open(
            &OpenArgs {
                path: path.into(),
                preview,
            },
            IDENTITY,
            &Session {
                identity: Some(IDENTITY),
                core: Some(&core),
                pane: Some(&pane),
                session: Some(&session),
            },
            Path::new("/work/api"),
            desktop,
        )
    }

    fn code(output: &Output) -> Option<&'static str> {
        output
            .envelope
            .error
            .as_ref()
            .map(|error| error.code.as_str())
    }

    /// A desktop whose exchange receives a real `SIGINT` and then times out, as the channel does
    /// when the interrupt brings its deadline forward.
    struct InterruptedExchange;

    impl Desktop for InterruptedExchange {
        fn request(&self, _: &Request) -> Result<Reply, ChannelError> {
            // SAFETY: signals only this test process, whose handler only records the signal.
            assert_eq!(unsafe { libc::raise(libc::SIGINT) }, 0);
            assert!(crate::interrupt::interrupted());
            Err(ChannelError::Timeout)
        }
    }

    // The child installs the real signal handler, which is process-wide, so it runs alone.
    #[test]
    #[ignore = "child process for an_interrupt_during_the_exchange_leaves_the_outcome_unconfirmed"]
    fn interrupted_exchange_child() {
        if std::env::var_os("SPACETERM_TEST_INTERRUPTED_EXCHANGE").is_none() {
            return;
        }
        let mode = Mode {
            json: true,
            ..Default::default()
        };
        crate::interrupt::install("show", mode).unwrap();
        let request = Request::Show {
            core: [1; 32],
            workspace: [2; 32],
            tab: None,
            pane: None,
        };
        let code = ask(&InterruptedExchange, &request).unwrap_err().code;
        println!("code={}", code.as_str());
    }

    #[test]
    fn an_interrupt_during_the_exchange_leaves_the_outcome_unconfirmed() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "desktop::tests::interrupted_exchange_child",
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .env("SPACETERM_TEST_INTERRUPTED_EXCHANGE", "1")
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success(), "{stdout}");
        assert!(stdout.contains("code=outcome_unconfirmed\n"), "{stdout}");
    }

    #[test]
    fn open_and_preview_send_the_absolute_path_and_session_to_the_desktop() {
        for preview in [false, true] {
            let desktop = Recorded::answering(Ok(Reply::Done));
            let output = run("notes/plan.md", preview, &desktop);
            assert_eq!(output.envelope.exit(), 0);
            assert_eq!(
                desktop.requests.into_inner(),
                vec![Request::Open {
                    session: SessionContext {
                        core: [1; 32],
                        pane: [2; 32],
                        session: [3; 32],
                    },
                    path: PathBuf::from("/work/api/notes/plan.md"),
                    preview,
                }]
            );
            assert_golden(
                if preview { "open_preview" } else { "open" },
                &output.envelope,
            );
        }
    }

    #[test]
    fn open_outside_a_session_of_this_identity_asks_no_desktop() {
        let desktop = Recorded::answering(Ok(Reply::Done));
        let (core, pane, session) = session();
        for context in [
            Session {
                identity: None,
                core: Some(&core),
                pane: Some(&pane),
                session: Some(&session),
            },
            Session {
                identity: Some("spaceterm"),
                core: Some(&core),
                pane: Some(&pane),
                session: Some(&session),
            },
            Session {
                identity: Some(IDENTITY),
                core: Some(&core),
                pane: Some(&pane),
                session: None,
            },
            Session {
                identity: Some(IDENTITY),
                core: Some("0102"),
                pane: Some(&pane),
                session: Some(&session),
            },
        ] {
            let output = open(
                &OpenArgs {
                    path: "/work/plan.md".into(),
                    preview: false,
                },
                IDENTITY,
                &context,
                Path::new("/work"),
                &desktop,
            );
            assert_eq!(code(&output), Some("context_unavailable"));
            assert_eq!(output.envelope.exit(), 4);
        }
        assert!(desktop.requests.borrow().is_empty());
    }

    #[test]
    fn desktop_failures_and_refusals_have_fixed_codes_and_exits() {
        for (answer, expected, exit) in [
            (Err(ChannelError::Unavailable), "desktop_unavailable", 5),
            (
                Err(ChannelError::AccountMismatch),
                "authentication_refused",
                3,
            ),
            (Err(ChannelError::UnsafeEndpoint), "unsafe_storage", 5),
            (Err(ChannelError::Timeout), "timeout", 6),
            (Err(ChannelError::Unanswered), "outcome_unconfirmed", 7),
            (Ok(Reply::Refused(Refusal::Busy)), "desktop_busy", 5),
            (Ok(Reply::Refused(Refusal::NotShown)), "not_shown", 4),
            (
                Ok(Reply::Refused(Refusal::RemoteSession)),
                "remote_session",
                4,
            ),
            (
                Ok(Reply::Refused(Refusal::FileUnavailable)),
                "file_unavailable",
                4,
            ),
            (
                Ok(Reply::Refused(Refusal::PreviewUnavailable)),
                "preview_unavailable",
                5,
            ),
            (
                Ok(Reply::Refused(Refusal::OtherIdentity)),
                "desktop_incompatible",
                5,
            ),
        ] {
            let output = run(
                "/private/secret-plan.md",
                true,
                &Recorded::answering(answer),
            );
            assert_eq!(code(&output), Some(expected));
            assert_eq!(output.envelope.exit(), exit, "{expected}");
            let rendered = serde_json::to_string(&output.envelope).unwrap();
            assert!(!rendered.contains("secret-plan"), "{rendered}");
        }
        assert_golden(
            "open_desktop_unavailable",
            &run(
                "plan.md",
                false,
                &Recorded::answering(Err(ChannelError::Unavailable)),
            )
            .envelope,
        );
    }

    #[test]
    fn an_interrupt_that_ends_the_wait_leaves_the_outcome_unconfirmed() {
        assert_eq!(
            classify(
                Err(ChannelError::Timeout),
                Asked::Effect { interrupted: true }
            ),
            Some(Code::OutcomeUnconfirmed)
        );
        assert_eq!(
            classify(
                Err(ChannelError::Timeout),
                Asked::Effect { interrupted: false }
            ),
            Some(Code::Timeout)
        );
        assert_eq!(
            classify(Ok(Reply::Done), Asked::Effect { interrupted: true }),
            None
        );
    }

    #[test]
    fn diagnostics_reports_the_desktops_counters() {
        let counters = spaceterm_core::diagnostics::TerminalCounterSnapshot {
            pty_read_attempts: 9,
            pty_data_reads: 4,
            pty_read_bytes: 12_000,
            frames_decoded: 7,
            frames_painted: 5,
            ..Default::default()
        };
        let desktop = Recorded::answering(Ok(Reply::Diagnostics(counters)));

        let output = diagnostics(&desktop);

        assert_eq!(desktop.requests.into_inner(), vec![Request::Diagnostics]);
        assert_eq!(output.envelope.exit(), 0);
        assert_eq!(output.text, counters.lines());
        assert_golden("diagnostics", &output.envelope);
    }

    #[test]
    fn diagnostics_without_counters_has_a_fixed_code() {
        for (answer, expected, exit) in [
            (Err(ChannelError::Unavailable), "desktop_unavailable", 5),
            (Err(ChannelError::Timeout), "timeout", 6),
            (Ok(Reply::Done), "desktop_incompatible", 5),
            (
                Ok(Reply::Refused(Refusal::OtherIdentity)),
                "desktop_incompatible",
                5,
            ),
        ] {
            let output = diagnostics(&Recorded::answering(answer));
            assert_eq!(code(&output), Some(expected));
            assert_eq!(output.envelope.exit(), exit, "{expected}");
        }
        assert_golden(
            "diagnostics_desktop_unavailable",
            &diagnostics(&Recorded::answering(Err(ChannelError::Unavailable))).envelope,
        );
    }

    /// A desktop at the other end of a real channel connection that reads the client's Hello,
    /// then writes `reply` in place of its Offer and closes.
    struct Replying(&'static [u8]);

    impl Desktop for Replying {
        fn request(&self, request: &Request) -> Result<Reply, ChannelError> {
            use std::io::{Read, Write};
            let (client, mut desktop) = std::os::unix::net::UnixStream::pair().unwrap();
            let reply = self.0;
            let peer = std::thread::spawn(move || {
                let mut length = [0; 4];
                desktop.read_exact(&mut length).unwrap();
                desktop
                    .read_exact(&mut vec![0; u32::from_be_bytes(length) as usize])
                    .unwrap();
                desktop.write_all(reply).unwrap();
            });
            let deadline = Instant::now() + Duration::from_secs(5);
            let answer =
                spaceterm::desktop_channel::exchange(client, IDENTITY, request, &|| deadline);
            peer.join().unwrap();
            answer
        }
    }

    /// A Diagnostics request has no effect to confirm, so a reply it cannot use, including
    /// none, means the desktop does not speak this channel.
    #[test]
    fn diagnostics_reports_an_unusable_reply_as_an_incompatible_desktop() {
        for reply in [
            // A desktop of an earlier format answers without the frozen Offer's framing.
            &br#"{"schema":"spaceterm.desktop.v2","identity":"spaceterm-development","body":{"refused":"incompatible"}}"#[..],
            b"",
            b"{\"schema\":",
        ] {
            let output = diagnostics(&Replying(reply));
            assert_eq!(code(&output), Some("desktop_incompatible"));
            assert_eq!(output.envelope.exit(), 5);
        }
    }

    /// With no shared Desktop Channel major, the failure names the older side to update.
    #[test]
    fn an_incompatible_desktop_names_the_side_to_update() {
        for (older, update) in [
            (Incompatible::ListenerTooOld, "desktop"),
            (Incompatible::CallerTooOld, "core"),
        ] {
            let answer = || Err(ChannelError::Incompatible(older));
            let output = diagnostics(&Recorded::answering(answer()));
            assert_eq!(code(&output), Some("desktop_incompatible"));
            assert_eq!(output.envelope.exit(), 5);
            let envelope = serde_json::to_value(&output.envelope).unwrap();
            assert_eq!(envelope["error"]["details"]["update"], update, "{envelope}");
            let failure = ask(&Recorded::answering(answer()), &Request::Diagnostics).unwrap_err();
            assert_eq!(
                failure.details,
                Details::Incompatible(IncompatibleDetails {
                    update: if update == "desktop" {
                        Update::Desktop
                    } else {
                        Update::Core
                    }
                })
            );
        }
    }

    #[test]
    fn an_empty_path_is_a_usage_error_before_any_request() {
        let desktop = Recorded::answering(Ok(Reply::Done));
        let output = run("", false, &desktop);
        assert_eq!(code(&output), Some("invalid_arguments"));
        assert!(desktop.requests.borrow().is_empty());
    }
}
