//! `pane run` and observation through the protocol, on real headless PTYs. Runs use each installed
//! shell with SpaceTerm shell integration; shells that are not installed are skipped.
use super::dispatch::Served;
use super::pane_host::decode_key;
use super::tests::{create_workspace, size, workspace_inventory};
use super::*;
use spaceterm_core::attachments::Attachment;
use spaceterm_core::connection::outbox::Outbox;
use spaceterm_core::connection::service::{Dispatch, PaneService as _, Peer};
use spaceterm_core::protocol::{
    self, Channel, ClaimReply, CoreMessage, InputEvent, Operation, PaneEvent, ReplyBody, RequestId,
    RunDoubt, RunId, RunReceipt, RunRefusal, RunReply, RunState, frame::Assembler,
};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

const AGENT: Peer = Peer {
    client: [1; 32],
    connection: [1; 32],
    pairing: None,
};
const PERSON: Peer = Peer {
    client: [2; 32],
    connection: [2; 32],
    pairing: None,
};
const CHANNEL: Channel = Channel(1);
/// Generous, because a shell's first prompt waits for its startup files.
const DEADLINE: Duration = Duration::from_secs(20);

/// Starts every shell with an empty home, so only SpaceTerm's integration and the system's
/// startup files run.
struct EmptyHome {
    pty: Arc<dyn NativePtyAdapterFactory>,
    home: String,
}

impl NativePtyAdapterFactory for EmptyHome {
    fn create(
        &self,
        launch: crate::platform::shell_launch::PreparedShellLaunch,
        size: crate::platform::native_pty::NativePtySize,
    ) -> Result<
        crate::platform::native_pty::NativePtyAdapterParts,
        crate::platform::native_pty::NativePtyAdapterConstructionFailure,
    > {
        self.pty
            .create(launch.with_environment_value("HOME", &self.home), size)
    }
}

/// A temporary home directory, removed on drop.
pub(super) struct Home(pub(super) std::path::PathBuf);

impl Home {
    pub(super) fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "spaceterm-run-home-{}-{:x}",
            std::process::id(),
            u64::from_ne_bytes(nonce().unwrap()[..8].try_into().unwrap())
        ));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }

    /// A home whose startup files give zsh, bash and fish a short prompt. The system's default
    /// prompts hold the user and host names, and a long host name, as on CI runners, wraps typed
    /// input across rows.
    pub(super) fn with_short_prompts() -> Self {
        let home = Self::new();
        std::fs::write(home.0.join(".zshrc"), "PROMPT='%# '\nRPROMPT=''\n").unwrap();
        std::fs::write(home.0.join(".bash_profile"), "PS1='\\$ '\n").unwrap();
        let fish = home.0.join(".config/fish");
        std::fs::create_dir_all(&fish).unwrap();
        std::fs::write(
            fish.join("config.fish"),
            "function fish_prompt\n    printf '> '\nend\n",
        )
        .unwrap();
        home
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The shell named `SPACETERM_TEST_<SHELL>`, such as `SPACETERM_TEST_FISH`, else the first one
/// on PATH.
pub(super) fn installed(shell: &str) -> Option<std::path::PathBuf> {
    let found = std::env::var_os(format!("SPACETERM_TEST_{}", shell.to_ascii_uppercase()))
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::split_paths(&std::env::var_os("PATH")?)
                .map(|directory| directory.join(shell))
                .find(|candidate| candidate.is_file())
        })
        .filter(|path| path.is_file());
    if found.is_none() {
        eprintln!("{shell} is not installed; skipping its run checks");
    }
    found
}

pub(super) fn integrated_host(shell: &std::path::Path, home: &Home) -> CorePaneHost {
    let filesystem = local_filesystem();
    let directory = filesystem.validate_directory(&home.0).unwrap();
    let factory = NativeTerminalSessionFactory::new(
        Arc::new(EmptyHome {
            pty: native_pty_factory(Arc::default()),
            home: home.0.to_str().unwrap().into(),
        }),
        ShellLaunchPlanner::new(
            shell.into(),
            crate::platform::launch_host::resource_root(),
            ShellIntegrationMode::Automatic,
            ShellEnvironment::default(),
            ShellIntegrationPolicy {
                legacy_bash: false,
                path_list_separator: ':',
                fallback_xdg_data_dirs: "/usr/local/share:/usr/share".into(),
            },
            &[],
        ),
        filesystem,
        LocalMachine::default(),
        Arc::default(),
    );
    CorePaneHost::new(factory, directory).unwrap()
}

/// One server, one Pane, and the clients that use it.
struct Bench {
    served: Served<WorkspaceHost>,
    workspace: [u8; 32],
    pane: [u8; 32],
    outbox: Outbox,
    assembler: Assembler,
    rows: Vec<String>,
    receipts: Vec<RunReceipt>,
    replies: Vec<Result<ReplyBody, Refusal>>,
    serial: u32,
    _home: Home,
}

impl Bench {
    fn new(shell: &std::path::Path) -> Self {
        Self::with_home(shell, Home::with_short_prompts())
    }

    fn with_home(shell: &std::path::Path, home: Home) -> Self {
        let mut binding = WorkspaceHost::new(integrated_host(shell, &home));
        let workspace = create_workspace(&mut binding, 1);
        let pane = workspace_inventory(&mut binding)
            .workspaces
            .iter()
            .find(|candidate| candidate.id == workspace)
            .and_then(|workspace| workspace.tabs.first())
            .and_then(|tab| tab.panes.first())
            .unwrap()
            .id;
        let mut served = Served::new(binding);
        served.ticker(Arc::new(|| {}));
        let outbox = Outbox::new(Arc::new(|| {}), spaceterm_core::protocol::version::WORK);
        served.admitted(&AGENT, "Agent".into(), outbox.clone());
        let mut bench = Self {
            served,
            workspace,
            pane,
            outbox,
            assembler: Assembler::default(),
            rows: Vec::new(),
            receipts: Vec::new(),
            replies: Vec::new(),
            serial: 0,
            _home: home,
        };
        let claim = bench.reply(
            &AGENT,
            bench.claim(CHANNEL, AttachmentClaim::Select { explicit: true }),
        );
        assert!(matches!(
            claim,
            Ok(ReplyBody::Claim(ClaimReply::Attached { .. }))
        ));
        bench.outbox.view(CHANNEL, true);
        bench.served.view(
            &AGENT,
            protocol::View {
                channel: CHANNEL,
                visible: true,
                max_hz: 60,
            },
        );
        bench.input(vec![InputEvent::Focus(FocusTarget::Terminal)]);
        bench
    }

    fn claim(&self, channel: Channel, claim: AttachmentClaim) -> Operation {
        Operation::Claim(protocol::Claim {
            channel,
            attachment: Attachment {
                workspace: self.workspace,
                generation: 1,
            },
            pane: self.pane,
            claim,
            // An agent keeps the running size; a fresh Session starts at the default.
            size: None,
            style: None,
        })
    }

    fn reply(&mut self, peer: &Peer, operation: Operation) -> Result<ReplyBody, Refusal> {
        let id = RequestId(1);
        if !matches!(operation, Operation::Run { .. }) {
            return match self.served.request(peer, id, operation) {
                Dispatch::Reply(result) => *result,
                _ => panic!("the operation replies at once"),
            };
        }
        self.outbox.begin(id).unwrap();
        match self.served.request(peer, id, operation) {
            Dispatch::Reply(result) => self.outbox.reply_or_refuse(id, *result).unwrap(),
            Dispatch::Deferred => {}
            Dispatch::After(_) => panic!("no disk work in this fixture"),
        }
        let until = Instant::now() + DEADLINE;
        loop {
            self.pump();
            if let Some(reply) = self.replies.pop() {
                return reply;
            }
            assert!(Instant::now() < until, "the worker answers admission");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn input(&mut self, events: Vec<InputEvent>) {
        self.serial += 1;
        self.served.input(
            &AGENT,
            protocol::Input {
                channel: CHANNEL,
                serial: self.serial,
                generation: 1,
                events,
            },
        );
    }

    fn session(&self) -> [u8; 32] {
        self.served.host().running_lease(self.pane).unwrap().session
    }

    fn run(&mut self, run: u8, command: &str) -> RunReply {
        let session = self.session();
        match self.reply(
            &AGENT,
            Operation::Run {
                channel: CHANNEL,
                run: RunId([run; 16]),
                command: command.into(),
                session,
            },
        ) {
            Ok(ReplyBody::Run(reply)) => reply,
            other => panic!("unexpected run reply {other:?}"),
        }
    }

    /// Runs `command` once the owning shell's first prompt arrived.
    fn run_at_prompt(&mut self, run: u8, command: &str) -> RunReply {
        self.run_within(run, command, DEADLINE)
    }

    fn run_within(&mut self, run: u8, command: &str, wait: Duration) -> RunReply {
        let deadline = Instant::now() + wait;
        loop {
            match self.run(run, command) {
                // A shell may mark its prompt before its line editor turns on bracketed paste.
                RunReply::Refused(
                    RunRefusal::NoIntegration { .. }
                    | RunRefusal::NotAtPrompt
                    | RunRefusal::NoBracketedPaste,
                ) if Instant::now() < deadline => {
                    self.pump();
                    std::thread::sleep(Duration::from_millis(20));
                }
                reply => return reply,
            }
        }
    }

    /// Publishes and reads everything the channel received, as the connection's I/O thread and
    /// its client would.
    fn pump(&mut self) {
        if self.outbox.take_publication() {
            self.served.publish(&AGENT);
        }
        self.served.tick(Instant::now());
        while let Some((frame, _)) = self.outbox.next_frame() {
            let frame = protocol::RawFrame::parse(&frame).unwrap();
            match self.assembler.core(frame).unwrap() {
                Some(CoreMessage::Frame(frame)) => {
                    if let Some(geometry) = frame.update.geometry
                        && self.rows.len() != usize::from(geometry.rows)
                    {
                        self.rows = vec![String::new(); usize::from(geometry.rows)];
                    }
                    if let Some(shift) = frame.update.shift {
                        shift.apply(&mut self.rows, String::new).unwrap();
                    }
                    for row in &frame.update.rows {
                        self.rows[usize::from(row.index)] =
                            row.runs.iter().map(|run| run.text.as_str()).collect();
                    }
                    self.outbox.acknowledge(frame.channel, frame.frame).unwrap();
                }
                Some(CoreMessage::Reply(reply)) => self.replies.push(reply.result),
                Some(CoreMessage::Pane(message)) => {
                    if let PaneEvent::RunFinished(receipt) = message.event {
                        self.receipts.push(*receipt);
                    }
                }
                _ => {}
            }
        }
    }

    fn await_receipt(&mut self) -> RunReceipt {
        let deadline = Instant::now() + DEADLINE;
        loop {
            self.pump();
            if let Some(receipt) = self.receipts.pop() {
                return receipt;
            }
            assert!(
                Instant::now() < deadline,
                "no receipt; screen: {:?}",
                self.rows
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn await_row(&mut self, text: &str) {
        let deadline = Instant::now() + DEADLINE;
        while !self.rows.iter().any(|row| row.contains(text)) {
            assert!(
                Instant::now() < deadline,
                "expected {text:?}; screen: {:?}",
                self.rows
            );
            self.pump();
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for Bench {
    fn drop(&mut self) {
        let _ = self.served.shutdown();
    }
}

/// Whether this Bash enables bracketed paste by default: 5.1 or later.
fn bash_has_bracketed_paste(shell: &std::path::Path) -> bool {
    let output = std::process::Command::new(shell)
        .args(["-c", "echo $((BASH_VERSINFO[0] * 100 + BASH_VERSINFO[1]))"])
        .output()
        .unwrap();
    String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse::<u32>()
        .is_ok_and(|version| version >= 501)
}

fn text(text: &str) -> InputEvent {
    let InteractiveInput::Key(key) = super::tests::text_key(text, false) else {
        unreachable!()
    };
    InputEvent::Key(key)
}

/// Every installed integrated shell runs a quoted command verbatim and binds its exit status,
/// and refuses a second run until it settles, typed input, and a running command.
#[test]
#[cfg_attr(
    not(feature = "native-tests"),
    ignore = "starts installed shells; run mise run cli:shells:native"
)]
fn integrated_shells_run_one_command_and_bind_its_status() {
    for name in ["zsh", "bash", "fish", "elvish", "nu"] {
        let Some(shell) = installed(name) else {
            continue;
        };
        let mut bench = Bench::new(&shell);
        if name == "bash" && !bash_has_bracketed_paste(&shell) {
            // Readline enables bracketed paste by default only from Bash 5.1, and Bash before
            // 4.4 marks no command start.
            let reply = bench.run_within(1, "true", Duration::from_secs(5));
            assert!(
                matches!(
                    reply,
                    RunReply::Refused(
                        RunRefusal::NoBracketedPaste | RunRefusal::NoIntegration { .. }
                    )
                ),
                "an old bash is unsupported, not {reply:?}"
            );
            continue;
        }
        // Keep the command pending while the second call checks admission.
        // Single quotes, double spaces and a dollar sign arrive exactly as given.
        let command = match name {
            "nu" => "print 'RUN-[a  $b]'; ^sleep 1; exit 3",
            "elvish" => "echo 'RUN-[a  $b]'; sleep 1; fail x",
            _ => "printf '%s\\n' 'RUN-[a  $b]'; sleep 1; false",
        };
        let command = command.replace("; exit 3", "; ^sh -c 'exit 3'");
        match bench.run_at_prompt(1, &command) {
            RunReply::Admitted { .. } => {}
            reply => panic!(
                "{name}: unexpected admission {reply:?}; screen: {:?}",
                bench.rows
            ),
        }
        assert_eq!(
            bench.run(2, "true"),
            RunReply::Refused(RunRefusal::RunPending),
            "{name}: a second run waits"
        );
        let receipt = bench.await_receipt();
        bench.await_row("RUN-[a  $b]");
        match receipt.state {
            RunState::Finished {
                exit_status: Some(status),
                ..
            } => assert_ne!(status, 0, "{name}: the failure is bound"),
            state => panic!("{name}: unexpected receipt {state:?}"),
        }
        assert!(receipt.end.is_some());
        assert!(matches!(
            bench.reply(&AGENT, Operation::RunStatus { run: RunId([1; 16]) }),
            Ok(ReplyBody::Run(RunReply::Receipt(status))) if status == receipt
        ));
        assert!(
            bench
                .reply(
                    &AGENT,
                    Operation::RunAcknowledge {
                        run: RunId([1; 16])
                    }
                )
                .is_ok()
        );
        assert!(matches!(
            bench.reply(
                &AGENT,
                Operation::RunStatus {
                    run: RunId([1; 16])
                }
            ),
            Err(Refusal::Missing)
        ));

        // Typed input makes the line nonempty.
        bench.input(vec![text("echo typed")]);
        bench.await_row("echo typed");
        assert_eq!(
            bench.run(3, "true"),
            RunReply::Refused(RunRefusal::InputPending),
            "{name}: typed input is never run over"
        );
    }
}

/// The real launch keeps the user's rc definitions available to commands in the REPL.
#[test]
#[cfg_attr(
    not(feature = "native-tests"),
    ignore = "starts installed shells; run mise run cli:shells:native"
)]
fn elvish_launch_preserves_user_rc_definitions_and_relative_imports() {
    let Some(shell) = installed("elvish") else {
        return;
    };
    let home = Home::new();
    let config = home.0.join(".config/elvish");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(
        config.join("rc.elv"),
        "use ./user-config\nvar message = USER-RC-LOADED\nfn user-command { echo $message; user-config:report }\n",
    )
    .unwrap();
    std::fs::write(
        config.join("user-config.elv"),
        "fn report { echo RELATIVE-IMPORT-LOADED }\n",
    )
    .unwrap();
    let mut bench = Bench::with_home(&shell, home);
    assert!(matches!(
        bench.run_at_prompt(1, "user-command"),
        RunReply::Admitted { .. }
    ));
    assert!(matches!(
        bench.await_receipt().state,
        RunState::Finished {
            exit_status: Some(0),
            ..
        }
    ));
    bench.await_row("USER-RC-LOADED");
    bench.await_row("RELATIVE-IMPORT-LOADED");
}

/// A shell without SpaceTerm's prompt markers is never run in.
#[test]
#[cfg_attr(
    not(feature = "native-tests"),
    ignore = "starts installed shells; run mise run cli:shells:native"
)]
fn shells_without_prompt_markers_are_unsupported() {
    for name in ["sh", "dash"] {
        let Some(shell) = installed(name) else {
            continue;
        };
        let mut bench = Bench::new(&shell);
        bench.input(vec![text("printf 'READY\\n'\r")]);
        bench.await_row("READY");
        assert_eq!(
            bench.run(1, "true"),
            RunReply::Refused(RunRefusal::NoIntegration {
                first_prompt_pending: false
            }),
            "{name}"
        );
    }
}

/// A silent read is a running command, a shell that exits ends its run, and a take over leaves
/// the run following its command.
#[test]
#[cfg_attr(
    not(feature = "native-tests"),
    ignore = "starts installed shells; run mise run cli:shells:native"
)]
fn zsh_runs_settle_when_the_session_ends_or_control_moves() {
    let Some(shell) = installed("zsh") else {
        return;
    };
    let mut bench = Bench::new(&shell);
    assert!(matches!(
        bench.run_at_prompt(1, "true"),
        RunReply::Admitted { .. }
    ));
    bench.await_receipt();
    // The receipt arrives with the finish; input before the next prompt would be typeahead.
    let prompted = Instant::now() + DEADLINE;
    while matches!(
        bench.run(9, "true"),
        RunReply::Refused(RunRefusal::NotAtPrompt)
    ) {
        assert!(Instant::now() < prompted, "the prompt never returned");
        bench.pump();
        std::thread::sleep(Duration::from_millis(10));
    }
    bench.await_receipt();
    std::thread::sleep(Duration::from_millis(300));
    bench.input(vec![text("read -s secret\r")]);
    let deadline = Instant::now() + DEADLINE;
    loop {
        match bench.run(2, "true") {
            RunReply::Refused(RunRefusal::NotAtPrompt) => break,
            RunReply::Refused(RunRefusal::InputPending) if Instant::now() < deadline => {
                bench.pump();
                std::thread::sleep(Duration::from_millis(10));
            }
            reply => panic!("a silent read refuses runs, not {reply:?}"),
        }
    }
    bench.input(vec![text("x\r")]);
    assert!(matches!(
        bench.run_at_prompt(3, "sleep 30"),
        RunReply::Admitted { .. }
    ));
    let outbox = Outbox::new(Arc::new(|| {}), spaceterm_core::protocol::version::WORK);
    bench.served.admitted(&PERSON, "Person".into(), outbox);
    // Another client binds and uses the Pane while the run follows its command.
    let selection = bench.claim(Channel(1), AttachmentClaim::Select { explicit: true });
    assert!(matches!(
        bench.reply(&PERSON, selection),
        Ok(ReplyBody::Claim(ClaimReply::Attached { .. }))
    ));
    assert_eq!(
        bench.served.host().session_size(bench.pane),
        Some(super::dispatch::DEFAULT_SIZE),
        "a claim without a size keeps the running size"
    );
    bench.pump();
    let Ok(ReplyBody::Run(RunReply::Receipt(receipt))) = bench.reply(
        &AGENT,
        Operation::RunStatus {
            run: RunId([3; 16]),
        },
    ) else {
        panic!("the run stays resolvable")
    };
    assert!(
        matches!(receipt.state, RunState::Admitted | RunState::Running),
        "another client's use leaves the run running, not {:?}",
        receipt.state
    );
}

/// The shell's own `exit` ends its Session, and the run settles as ended.
#[test]
#[cfg_attr(
    not(feature = "native-tests"),
    ignore = "starts installed shells; run mise run cli:shells:native"
)]
fn a_run_that_exits_its_shell_settles_as_session_ended() {
    let Some(shell) = installed("zsh") else {
        return;
    };
    let mut bench = Bench::new(&shell);
    assert!(matches!(
        bench.run_at_prompt(1, "exit 4"),
        RunReply::Admitted { .. }
    ));
    let deadline = Instant::now() + DEADLINE;
    let receipt = loop {
        bench.pump();
        if let Ok(ReplyBody::Run(RunReply::Receipt(receipt))) = bench.reply(
            &AGENT,
            Operation::RunStatus {
                run: RunId([1; 16]),
            },
        ) && receipt.state != RunState::Admitted
            && receipt.state != RunState::Running
        {
            break receipt;
        }
        assert!(Instant::now() < deadline, "the run never settled");
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(
        matches!(
            receipt.state,
            RunState::SessionEnded | RunState::Unconfirmed(RunDoubt::NoExitStatus)
        ),
        "unexpected {receipt:?}"
    );
}

/// One connection, and what it received on each channel.
struct Client {
    peer: Peer,
    outbox: Outbox,
    assembler: Assembler,
    rows: BTreeMap<Channel, Vec<String>>,
    events: Vec<(Channel, PaneEvent)>,
    pages: usize,
}

impl Client {
    fn admit(served: &mut Served<WorkspaceHost>, peer: Peer, name: &str) -> Self {
        let outbox = Outbox::new(Arc::new(|| {}), protocol::version::WORK);
        served.admitted(&peer, name.into(), outbox.clone());
        Self {
            peer,
            outbox,
            assembler: Assembler::default(),
            rows: BTreeMap::new(),
            events: Vec::new(),
            pages: 0,
        }
    }

    fn reply(
        &self,
        served: &mut Served<WorkspaceHost>,
        operation: Operation,
    ) -> Result<ReplyBody, Refusal> {
        match served.request(&self.peer, RequestId(1), operation) {
            Dispatch::Reply(result) => *result,
            _ => panic!("the operation replies at once"),
        }
    }

    fn show(&self, served: &mut Served<WorkspaceHost>, channel: Channel, visible: bool) {
        self.outbox.view(channel, visible);
        served.view(
            &self.peer,
            protocol::View {
                channel,
                visible,
                max_hz: 60,
            },
        );
    }

    fn pump(&mut self, served: &mut Served<WorkspaceHost>) {
        if self.outbox.take_publication() {
            served.publish(&self.peer);
        }
        while let Some((frame, _)) = self.outbox.next_frame() {
            let frame = protocol::RawFrame::parse(&frame).unwrap();
            match self.assembler.core(frame).unwrap() {
                Some(CoreMessage::Frame(frame)) => {
                    let rows = self.rows.entry(frame.channel).or_default();
                    if let Some(geometry) = frame.update.geometry
                        && rows.len() != usize::from(geometry.rows)
                    {
                        *rows = vec![String::new(); usize::from(geometry.rows)];
                    }
                    if let Some(shift) = frame.update.shift {
                        shift.apply(rows, String::new).unwrap();
                    }
                    for row in &frame.update.rows {
                        rows[usize::from(row.index)] =
                            row.runs.iter().map(|run| run.text.as_str()).collect();
                    }
                    self.outbox.acknowledge(frame.channel, frame.frame).unwrap();
                }
                Some(CoreMessage::Pane(message)) => {
                    self.events.push((message.channel, message.event));
                }
                Some(CoreMessage::Reply(reply)) => match reply.result {
                    Ok(ReplyBody::Page(_)) => self.pages += 1,
                    other => panic!("unexpected reply {other:?}"),
                },
                _ => {}
            }
        }
    }

    fn shows(&self, channel: Channel, text: &str) -> bool {
        self.rows
            .get(&channel)
            .is_some_and(|rows| rows.iter().any(|row| row.contains(text)))
    }
}

fn pump_until(
    served: &mut Served<WorkspaceHost>,
    clients: &mut [&mut Client],
    done: impl Fn(&[&mut Client]) -> bool,
) {
    let deadline = Instant::now() + DEADLINE;
    while !done(clients) {
        assert!(
            Instant::now() < deadline,
            "the condition never held; screens: {:?}; events: {:?}",
            clients
                .iter()
                .map(|client| &client.rows)
                .collect::<Vec<_>>(),
            clients
                .iter()
                .map(|client| &client.events)
                .collect::<Vec<_>>()
        );
        served.tick(Instant::now());
        for client in clients.iter_mut() {
            client.pump(served);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The Pane's creator controls it; another client observes it.
const CONTROLLER: Peer = Peer {
    client: [1; 32],
    connection: [3; 32],
    pairing: None,
};
const OBSERVER: Peer = Peer {
    client: [2; 32],
    connection: [4; 32],
    pairing: None,
};

#[test]
fn pane_preview_windows_read_hidden_output_and_discard_it_when_the_shell_fails() {
    use spaceterm_core::connection::link::{CoreLink, PendingReply};
    use spaceterm_core::protocol::preview::{
        Anchor, Capture, PaneWindow, Stamp, Target, Window, WindowState,
    };
    use spaceterm_core::protocol::screen::StyleRef;

    fn target(pane: [u8; 32], columns: u16, rows: u16, known: Option<Stamp>) -> Target {
        Target {
            pane,
            anchor: Anchor::TopLeft,
            columns,
            rows,
            known,
        }
    }

    fn request(
        served: &mut Served<WorkspaceHost>,
        agent: &Client,
        link: &CoreLink,
        targets: Vec<Target>,
    ) -> PendingReply {
        let pending = link.read_pane_preview_windows(targets).unwrap();
        let (frame, _) = link.next_frame().unwrap();
        let decoded = Assembler::default()
            .client(protocol::RawFrame::parse(&frame).unwrap())
            .unwrap();
        let Some(protocol::ClientMessage::Request(request)) = decoded else {
            panic!("the link sends one read request");
        };
        agent.outbox.begin(request.id).unwrap();
        match served.request(&agent.peer, request.id, request.operation) {
            Dispatch::After(work) => agent.outbox.reply_or_refuse(request.id, work()).unwrap(),
            Dispatch::Deferred => {}
            Dispatch::Reply(_) => panic!("the preview encodes outside the service lock"),
        }
        pending
    }

    fn pump(agent: &Client, link: &CoreLink) {
        while let Some((frame, _)) = agent.outbox.next_frame() {
            let frame = protocol::RawFrame::parse(&frame).unwrap();
            link.receive(frame, Instant::now()).unwrap();
        }
    }

    fn receive(
        served: &mut Served<WorkspaceHost>,
        agent: &Client,
        link: &CoreLink,
        pending: PendingReply,
    ) -> Vec<PaneWindow> {
        let until = Instant::now() + DEADLINE;
        loop {
            pump(agent, link);
            if let Some(result) = pending.try_take() {
                let Ok(ReplyBody::PanePreviewWindows(windows)) = result else {
                    panic!("preview failed: {result:?}");
                };
                return windows;
            }
            assert!(Instant::now() < until, "the preview did not settle");
            served.tick(Instant::now());
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn read(
        served: &mut Served<WorkspaceHost>,
        agent: &Client,
        link: &CoreLink,
        targets: Vec<Target>,
    ) -> Vec<PaneWindow> {
        let pending = request(served, agent, link, targets);
        receive(served, agent, link, pending)
    }

    fn screen(window: &PaneWindow) -> Option<&Window> {
        match &window.state {
            WindowState::Live {
                capture: Capture::Screen(screen),
                ..
            } => Some(screen),
            _ => None,
        }
    }

    let mut binding = WorkspaceHost::new(super::tests::host());
    let workspace = create_workspace(&mut binding, 1);
    let pane = workspace_inventory(&mut binding)
        .workspaces
        .into_iter()
        .find(|candidate| candidate.id == workspace)
        .unwrap()
        .tabs[0]
        .root_pane;
    let cold_workspace = create_workspace(&mut binding, 2);
    let cold = workspace_inventory(&mut binding)
        .workspaces
        .into_iter()
        .find(|workspace| workspace.id == cold_workspace)
        .unwrap()
        .tabs[0]
        .root_pane;
    let neighbor_workspace = create_workspace(&mut binding, 3);
    let neighbor = workspace_inventory(&mut binding)
        .workspaces
        .into_iter()
        .find(|workspace| workspace.id == neighbor_workspace)
        .unwrap()
        .tabs[0]
        .root_pane;
    let missing = [9; 32];
    let mut served = Served::new(binding);
    served.ticker(Arc::new(|| {}));
    let person = Client::admit(&mut served, CONTROLLER, "Person");
    let agent = Client::admit(&mut served, OBSERVER, "Agent");
    let link = CoreLink::new(Arc::new(|_| {}), Arc::new(|| {}), Instant::now());
    link.select_work(protocol::version::WORK);

    let started = person.reply(
        &mut served,
        Operation::Claim(protocol::Claim {
            channel: CHANNEL,
            attachment: Attachment {
                workspace,
                generation: 1,
            },
            pane,
            claim: AttachmentClaim::Select { explicit: true },
            size: Some(size()),
            style: None,
        }),
    );
    let Ok(ReplyBody::Claim(ClaimReply::Attached { lease })) = started else {
        panic!("the person claims the Pane");
    };
    person.show(&mut served, CHANNEL, false);
    fn write_to(
        served: &mut Served<WorkspaceHost>,
        channel: Channel,
        serial: u32,
        events: Vec<InputEvent>,
    ) {
        served.input(
            &CONTROLLER,
            protocol::Input {
                channel,
                serial,
                generation: 1,
                events,
            },
        );
    }
    let write = |served: &mut Served<WorkspaceHost>, serial, events| {
        write_to(served, CHANNEL, serial, events);
    };
    write(
        &mut served,
        1,
        vec![InputEvent::Focus(FocusTarget::Terminal)],
    );
    write(
        &mut served,
        2,
        vec![text(concat!(
            "printf '\\033]4;1;#123456\\007\\033[31;41;4;58;5;1mPREVIEW-%s\\033[0m\\n",
            "\\033[38;2;18;52;86mPREVIEW-%s\\033[0m\\n' hidden rgb\r",
        ))],
    );

    let style_for = |screen: &Window, marker: &str| {
        screen
            .rows
            .iter()
            .flat_map(|row| &row.runs)
            .find_map(|run| {
                if run.text.contains(marker)
                    && let StyleRef::Inline(style) = run.style
                {
                    Some(style)
                } else {
                    None
                }
            })
    };
    // A size beyond any grid is clamped to the session's grid.
    let all = |known| target(pane, u16::MAX, u16::MAX, known);
    let until = Instant::now() + DEADLINE;
    let shown = loop {
        let windows = read(
            &mut served,
            &agent,
            &link,
            vec![
                target(cold, 1, 1, None),
                all(None),
                target(missing, 1, 1, None),
            ],
        );
        assert_eq!(
            windows.iter().map(|window| window.pane).collect::<Vec<_>>(),
            [cold, pane, missing]
        );
        assert_eq!(windows[0].state, WindowState::NotStarted);
        assert_eq!(windows[2].state, WindowState::Missing);
        if let WindowState::Live { session, .. } = &windows[1].state
            && let Some(shown) = screen(&windows[1])
            && style_for(shown, "PREVIEW-hidden").is_some()
            && style_for(shown, "PREVIEW-rgb").is_some()
        {
            assert_eq!(*session, lease.session);
            break shown.clone();
        }
        assert!(Instant::now() < until, "the hidden output is readable");
        std::thread::sleep(Duration::from_millis(5));
    };
    let grid = size();
    assert_eq!(
        [
            shown.source_columns,
            shown.source_rows,
            shown.columns,
            shown.row_count
        ],
        [grid.columns, grid.rows, grid.columns, grid.rows]
    );
    // Indexed colors stay palette entries, and the program's palette override travels with the
    // session's real colors.
    let indexed = style_for(&shown, "PREVIEW-hidden").unwrap();
    assert_eq!(
        [
            indexed.foreground,
            indexed.background,
            indexed.underline_color
        ],
        [pane::Color::Palette(1); 3]
    );
    let rgb = [18, 52, 86];
    assert_eq!(
        style_for(&shown, "PREVIEW-rgb").unwrap().foreground,
        pane::Color::Rgb(rgb)
    );
    assert_eq!(shown.colors.palette[1], rgb);
    assert_eq!(shown.colors.palette_overrides[0] & 0b10, 0b10);
    // Rows below the output are blank, so they are not sent.
    assert!(shown.rows.len() < usize::from(grid.rows));
    assert_eq!(served.host().running_lease(pane), Some(lease));
    assert_eq!(served.host().session_size(pane), Some(grid));
    assert_eq!(served.host().running_lease(cold), None);

    // The shell may still be drawing its prompt, so follow the screen until it settles.
    let mut stamp = shown.stamp;
    let until = Instant::now() + DEADLINE;
    loop {
        let known = read(&mut served, &agent, &link, vec![all(Some(stamp))]);
        match &known[0].state {
            WindowState::Live {
                capture: Capture::Unchanged,
                ..
            } => break,
            WindowState::Live {
                capture: Capture::Screen(screen),
                ..
            } => stamp = screen.stamp,
            state => panic!("the Pane has a live screen: {state:?}"),
        }
        assert!(
            Instant::now() < until,
            "the screen the client holds is not sent again"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    let small = read(&mut served, &agent, &link, vec![target(pane, 10, 2, None)]);
    let small = screen(&small[0]).expect("a small window has a screen");
    assert_eq!(
        [
            small.source_columns,
            small.source_rows,
            small.columns,
            small.row_count
        ],
        [grid.columns, grid.rows, 10, 2]
    );
    assert_ne!(small.stamp, shown.stamp);

    // A second running Pane, read beside the first at a size of its own.
    const NEIGHBOR: Channel = Channel(2);
    let claimed = person.reply(
        &mut served,
        Operation::Claim(protocol::Claim {
            channel: NEIGHBOR,
            attachment: Attachment {
                workspace: neighbor_workspace,
                generation: 1,
            },
            pane: neighbor,
            claim: AttachmentClaim::Select { explicit: true },
            size: Some(size()),
            style: None,
        }),
    );
    let Ok(ReplyBody::Claim(ClaimReply::Attached { .. })) = claimed else {
        panic!("the person claims the neighbor Pane");
    };
    person.show(&mut served, NEIGHBOR, false);
    write_to(
        &mut served,
        NEIGHBOR,
        1,
        vec![InputEvent::Focus(FocusTarget::Terminal)],
    );
    let extent = |window: &PaneWindow| screen(window).map(|shown| (shown.columns, shown.row_count));
    let side_by_side = || vec![target(pane, 10, 2, None), target(neighbor, 20, 3, None)];
    let windows = read(&mut served, &agent, &link, side_by_side());
    assert_eq!(
        windows.iter().map(extent).collect::<Vec<_>>(),
        [Some((10, 2)), Some((20, 3))]
    );

    // Holds a Pane's screen in synchronized output until its shell reads a line. The title
    // proves that the worker consumed the synchronized-update start, so a later preview request
    // enters the same worker queue as the shell's input.
    fn hold(
        served: &mut Served<WorkspaceHost>,
        agent: &Client,
        link: &CoreLink,
        channel: Channel,
        serial: u32,
        pane: [u8; 32],
        title: &str,
    ) {
        write_to(
            served,
            channel,
            serial,
            vec![text(&format!(
                "printf '\\033[?2026h\\033]2;{title}\\007'; read -r release; \
                 printf '\\033[32mPREVIEW-%s\\033[0m\\033[?2026l\\n' settled\r"
            ))],
        );
        let until = Instant::now() + DEADLINE;
        loop {
            served.tick(Instant::now());
            pump(agent, link);
            if link.inventory().is_some_and(|(_, revision)| {
                revision
                    .inventory
                    .workspaces
                    .iter()
                    .flat_map(|workspace| &workspace.tabs)
                    .flat_map(|tab| &tab.panes)
                    .any(|entry| {
                        entry.id == pane
                            && entry
                                .presentation
                                .as_ref()
                                .is_some_and(|metadata| metadata.title == title)
                    })
            }) {
                return;
            }
            assert!(
                Instant::now() < until,
                "the terminal starts synchronized output"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    hold(&mut served, &agent, &link, CHANNEL, 3, pane, "PREVIEW-HOLD");
    let pending = request(&mut served, &agent, &link, vec![all(None)]);
    // While that read waits on the session, another read of it answers that Pane alone, and the
    // neighbor still sends its screen at its own size.
    let busy = read(&mut served, &agent, &link, side_by_side());
    assert_eq!(
        busy[0].state,
        WindowState::Live {
            session: lease.session,
            capture: Capture::Unavailable,
        }
    );
    assert_eq!(extent(&busy[1]), Some((20, 3)));
    write(&mut served, 4, vec![text("done\r")]);
    let windows = receive(&mut served, &agent, &link, pending);
    assert!(
        screen(&windows[0]).is_some_and(|screen| style_for(screen, "PREVIEW-settled").is_some()),
        "a held read needs the complete synchronized screen: {windows:?}"
    );

    // The first Pane is captured while the reply waits on its neighbor, then its shell fails.
    // The reply sends none of its output (ADR 0053).
    hold(
        &mut served,
        &agent,
        &link,
        NEIGHBOR,
        2,
        neighbor,
        "PREVIEW-WAIT",
    );
    let pending = request(
        &mut served,
        &agent,
        &link,
        vec![all(None), target(neighbor, 20, 3, None)],
    );
    write(&mut served, 5, vec![text("exit 7\r")]);
    let ended = WindowState::EndedWithCause {
        session: Some(lease.session),
        cause: Some(spaceterm_core::pane::SessionEnd::Exited { code: 7 }),
    };
    let until = Instant::now() + DEADLINE;
    loop {
        served.tick(Instant::now());
        let windows = read(&mut served, &agent, &link, vec![all(None)]);
        // The session can read as ended before the worker records why.
        match &windows[0].state {
            WindowState::EndedWithCause { cause: None, .. } => {}
            WindowState::EndedWithCause { .. } => {
                assert_eq!(windows[0].state, ended);
                break;
            }
            _ => {}
        }
        assert!(
            Instant::now() < until,
            "the preview did not report the shell exit"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(
        pending.try_take().is_none(),
        "the neighbor's held read outlived its deadline before the shell exit was seen"
    );
    write_to(&mut served, NEIGHBOR, 3, vec![text("done\r")]);
    let windows = receive(&mut served, &agent, &link, pending);
    assert_eq!(windows[0].state, ended);
    assert_eq!(extent(&windows[1]), Some((20, 3)));
    served.tick(Instant::now());
    assert_eq!(served.host().running_lease(pane), None);
    let windows = read(&mut served, &agent, &link, vec![all(None)]);
    assert_eq!(windows[0].state, ended);
    served.shutdown().unwrap();
}

/// An observer sees a Pane another client controls, even while that client hides it, and never
/// changes its size, control or effects. Its channel refuses input and every terminal command,
/// reads Scrollback, and ends with Release or with the Session.
#[test]
fn observing_a_controlled_pane_changes_nothing_about_it() {
    let mut binding = WorkspaceHost::new(super::tests::host());
    let workspace = create_workspace(&mut binding, 1);
    let pane = workspace_inventory(&mut binding)
        .workspaces
        .iter()
        .find(|candidate| candidate.id == workspace)
        .and_then(|workspace| workspace.tabs.first())
        .and_then(|tab| tab.panes.first())
        .unwrap()
        .id;
    let mut served = Served::new(binding);
    served.ticker(Arc::new(|| {}));
    let mut person = Client::admit(&mut served, CONTROLLER, "Person");
    let mut agent = Client::admit(&mut served, OBSERVER, "Agent");
    let observed_before = agent.reply(
        &mut served,
        Operation::Observe {
            channel: Channel(1),
            pane,
            session: None,
        },
    );
    assert!(matches!(
        observed_before,
        Ok(ReplyBody::Observe(protocol::ObserveReply::NoSession {
            state: protocol::SessionState::NotStarted
        }))
    ));

    // A fence names what `list` expects; where nothing runs the reply says so all the same.
    let fenced_before = agent.reply(
        &mut served,
        Operation::Observe {
            channel: Channel(3),
            pane,
            session: Some([7; 32]),
        },
    );
    assert!(matches!(
        fenced_before,
        Ok(ReplyBody::Observe(protocol::ObserveReply::NoSession {
            state: protocol::SessionState::NotStarted
        }))
    ));

    let claimed = person.reply(
        &mut served,
        Operation::Claim(protocol::Claim {
            channel: CHANNEL,
            attachment: Attachment {
                workspace,
                generation: 1,
            },
            pane,
            claim: AttachmentClaim::Select { explicit: true },
            size: Some(size()),
            style: None,
        }),
    );
    let Ok(ReplyBody::Claim(ClaimReply::Attached { lease })) = claimed else {
        panic!("the person claims the Pane")
    };
    person.show(&mut served, CHANNEL, true);
    served.input(
        &CONTROLLER,
        protocol::Input {
            channel: CHANNEL,
            serial: 1,
            generation: 1,
            events: vec![InputEvent::Focus(FocusTarget::Terminal)],
        },
    );

    // Another running Session than the fence names is refused.
    assert!(matches!(
        agent.reply(
            &mut served,
            Operation::Observe {
                channel: Channel(4),
                pane,
                session: Some([7; 32]),
            },
        ),
        Err(Refusal::Stale)
    ));
    let observed = agent.reply(
        &mut served,
        Operation::Observe {
            channel: Channel(5),
            pane,
            session: Some(lease.session),
        },
    );
    assert!(matches!(
        observed,
        Ok(ReplyBody::Observe(protocol::ObserveReply::Observing { session, .. }))
            if session == lease.session
    ));
    agent.show(&mut served, Channel(5), true);
    // The person hides the Pane; the visible observer still receives its frames.
    person.show(&mut served, CHANNEL, false);
    served.input(
        &CONTROLLER,
        protocol::Input {
            channel: CHANNEL,
            serial: 2,
            generation: 1,
            events: vec![text("printf 'OBS-%s\\a\\n' seen\r")],
        },
    );
    pump_until(&mut served, &mut [&mut person, &mut agent], |clients| {
        clients[1].shows(Channel(5), "OBS-seen")
    });

    // Every terminal command on the observer channel is refused; input is discarded.
    for operation in [
        Operation::ClearScrollback {
            channel: Channel(5),
        },
        Operation::Close {
            channel: Channel(5),
        },
        Operation::AccessibilityDemand {
            channel: Channel(5),
            demand: pane::accessibility::Demand::Start { generation: 1 },
        },
        Operation::AccessibilityDemand {
            channel: Channel(5),
            demand: pane::accessibility::Demand::End,
        },
    ] {
        assert!(matches!(
            agent.reply(&mut served, operation),
            Err(Refusal::Unsupported)
        ));
    }
    assert_eq!(
        agent.outbox.acknowledge_semantics(Channel(5), 1, 1),
        Err(spaceterm_core::connection::outbox::OutboxError::Violation),
        "an observer never starts demand, so its acknowledgements are violations"
    );
    served.input(
        &OBSERVER,
        protocol::Input {
            channel: Channel(5),
            serial: 1,
            generation: 1,
            events: vec![InputEvent::Resize(PaneSize {
                columns: 40,
                ..size()
            })],
        },
    );
    agent.pump(&mut served);
    assert!(
        agent
            .events
            .iter()
            .any(|(channel, event)| *channel == Channel(5)
                && matches!(
                    event,
                    PaneEvent::Input {
                        outcome: protocol::InputOutcome::Discarded(Refusal::Unsupported),
                        ..
                    }
                ))
    );
    assert!(
        !agent
            .events
            .iter()
            .any(|(_, event)| matches!(event, PaneEvent::Effect(_))),
        "an observer receives no effects"
    );
    assert_eq!(
        served.host().running_lease(pane),
        Some(lease),
        "control and Session are unchanged"
    );
    assert_eq!(served.host().session_size(pane), Some(size()));

    // Scrollback pages answer on the observer channel.
    agent.outbox.begin(RequestId(2)).unwrap();
    assert!(matches!(
        served.request(
            &OBSERVER,
            RequestId(2),
            Operation::ScrollbackPage {
                channel: Channel(5),
                epoch: 1,
                start: 0,
                rows: 10,
            },
        ),
        Dispatch::Deferred
    ));
    pump_until(&mut served, &mut [&mut agent], |clients| {
        clients[0].pages == 1
    });

    // Release ends only the observation.
    assert!(matches!(
        agent.reply(
            &mut served,
            Operation::Release {
                channel: Channel(5)
            }
        ),
        Ok(ReplyBody::Done)
    ));
    assert_eq!(served.host().running_lease(pane), Some(lease));
    served.shutdown().unwrap();
}

#[test]
fn named_keys_decode_to_the_terminals_own_keys() {
    use crate::terminal::key::PhysicalKey;
    use spaceterm_core::pane::keys::named;
    let expected = [
        ("Enter", PhysicalKey::Enter),
        ("Tab", PhysicalKey::Tab),
        ("Escape", PhysicalKey::Escape),
        ("BSpace", PhysicalKey::Backspace),
        ("Up", PhysicalKey::ArrowUp),
        ("Down", PhysicalKey::ArrowDown),
        ("Left", PhysicalKey::ArrowLeft),
        ("Right", PhysicalKey::ArrowRight),
        ("Home", PhysicalKey::Home),
        ("End", PhysicalKey::End),
        ("PageUp", PhysicalKey::PageUp),
        ("PageDown", PhysicalKey::PageDown),
        ("F1", PhysicalKey::F1),
        ("F12", PhysicalKey::F12),
        ("C-a", PhysicalKey::A),
        ("C-z", PhysicalKey::Z),
        ("M-x", PhysicalKey::Escape),
    ];
    for (name, physical) in expected {
        let keys = named(name).unwrap();
        for key in &keys {
            assert!(decode_key(key.clone()).is_some(), "{name} decodes");
        }
        assert_eq!(
            decode_key(keys[0].clone()).unwrap().physical_key,
            physical,
            "{name}"
        );
    }
    let control = decode_key(named("C-c").unwrap().remove(0)).unwrap();
    assert!(control.modifiers.control);
}

/// Zsh's correction changes the command the shell starts, so the original run is unconfirmed.
#[test]
#[cfg_attr(
    not(feature = "native-tests"),
    ignore = "starts installed shells; run mise run cli:shells:native"
)]
fn zsh_autocorrect_reports_cmdline_mismatch() {
    let Some(shell) = installed("zsh") else {
        return;
    };
    let mut bench = Bench::new(&shell);
    assert!(matches!(
        bench.run_at_prompt(1,
            "function spaceterm_correct_target() { print CORRECTED-$((40+2)); }; SPROMPT='CLI-'CORRECTION'? '; setopt CORRECT"),
        RunReply::Admitted { .. }
    ));
    assert!(matches!(
        bench.await_receipt().state,
        RunState::Finished {
            exit_status: Some(0),
            ..
        }
    ));
    assert!(matches!(
        bench.run_at_prompt(2, "spaceterm_correct_targte"),
        RunReply::Admitted { .. }
    ));
    bench.await_row("CLI-CORRECTION?");
    bench.input(vec![text("y")]);
    let receipt = bench.await_receipt();
    assert_eq!(receipt.run, RunId([2; 16]));
    assert_eq!(
        receipt.state,
        RunState::Unconfirmed(RunDoubt::CmdlineMismatch)
    );
    bench.await_row("CORRECTED-42");
}
