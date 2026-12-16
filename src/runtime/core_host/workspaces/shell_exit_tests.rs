//! A shell's exit closes or keeps its Pane under ADR 0053. A kept Pane presents Session Ended to
//! every client until someone starts a fresh Session or closes it.
use super::*;
use crate::runtime::core_host::tests::{Home, installed, integrated_host};
use crate::runtime::core_host::tests::{
    await_text, command, host, screen, size, workspace_inventory,
};
use spaceterm_core::hierarchy::{Axis, CloseTarget, Mutation, Outcome};
use spaceterm_core::pane::SessionEnd;

fn select(host: &mut WorkspaceHost, device: u8, pane: Id, explicit: bool) -> Reply {
    host.request(
        [device; 32],
        [device; 32],
        Request::SelectPane {
            pane,
            explicit,
            size: size(),
            style: None,
        },
    )
}

fn start(host: &mut WorkspaceHost, device: u8, pane: Id) -> Lease {
    match select(host, device, pane, true) {
        Reply::Attached { lease } => lease,
        other => panic!("explicit startup unavailable: {other:?}"),
    }
}

/// Splits the initial Workspace's Root Pane and returns the Tab and both Panes.
fn split(host: &mut WorkspaceHost) -> (Id, Id, Id, Id) {
    host.prepare_initial_organization().unwrap();
    let inventory = workspace_inventory(host);
    let workspace = &inventory.workspaces[0];
    let tab = &workspace.tabs[0];
    let reply = host.request(
        [1; 32],
        [1; 32],
        Request::Mutate {
            sequence: 1,
            mutation: Mutation::SplitPane {
                workspace: workspace.id,
                tab: tab.id,
                source: tab.root_pane,
                axis: Axis::Right,
                control: spaceterm_core::hierarchy::CreateControl::Creator,
            },
        },
    );
    let Reply::Outcome(result) = reply else {
        panic!("split unavailable: {reply:?}");
    };
    let Outcome::Accepted { target } = result.outcome else {
        panic!("split refused: {:?}", result.outcome);
    };
    (workspace.id, tab.id, tab.root_pane, target)
}

/// Runs `line` in the shell behind `lease` and returns its channel's last event once it exits.
fn exit_with(host: &mut WorkspaceHost, device: u8, lease: Lease, line: &str) -> PaneEvent {
    command(host, device, lease, line);
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        host.tick(Instant::now());
        if let Err(event) = screen(host, [device; 32], lease) {
            return event;
        }
        assert!(Instant::now() < deadline, "the shell did not exit");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn panes(host: &mut WorkspaceHost) -> Vec<Id> {
    workspace_inventory(host)
        .workspaces
        .iter()
        .flat_map(|w| &w.tabs)
        .flat_map(|t| &t.panes)
        .map(|p| p.id)
        .collect()
}

fn session(host: &mut WorkspaceHost, pane: Id) -> Option<Id> {
    workspace_inventory(host)
        .close
        .unwrap()
        .sessions
        .iter()
        .find(|p| p.id == pane)
        .unwrap()
        .session
}

#[test]
fn a_zero_exit_closes_only_its_pane_even_without_a_connected_client() {
    let mut host = WorkspaceHost::new(host());
    let (_, tab, root, second) = split(&mut host);
    let lease = start(&mut host, 1, second);

    command(&mut host, 1, lease, "exit 0");
    host.disconnected([1; 32]);
    // Only the host's own ticks run. No client observes the Pane.
    let deadline = Instant::now() + Duration::from_secs(15);
    while panes(&mut host) != vec![root] {
        assert!(Instant::now() < deadline, "the exited Pane did not close");
        host.tick(Instant::now());
        std::thread::sleep(Duration::from_millis(10));
    }

    assert_eq!(workspace_inventory(&mut host).workspaces[0].tabs[0].id, tab);
    assert!(matches!(
        screen(&mut host, [1; 32], lease),
        Err(PaneEvent::Ended)
    ));
    host.shutdown().unwrap();
}

#[test]
fn a_nonzero_exit_keeps_the_last_pane_and_says_why_to_every_client() {
    let mut host = WorkspaceHost::new(host());
    host.prepare_initial_organization().unwrap();
    let before = workspace_inventory(&mut host).workspaces;
    let pane = before[0].tabs[0].root_pane;
    let lease = start(&mut host, 1, pane);

    assert!(matches!(
        exit_with(&mut host, 1, lease, "exit 3"),
        PaneEvent::SessionEnded
    ));
    host.tick(Instant::now());

    let after = workspace_inventory(&mut host);
    assert_eq!(after.workspaces.len(), 1, "the Workspace stays");
    assert_eq!(after.workspaces[0].tabs.len(), 1, "the Tab stays");
    assert_eq!(panes(&mut host), vec![pane], "the Pane stays");
    assert_eq!(session(&mut host, pane), None, "no shell runs");
    let ended = Some(SessionEnd::Exited { code: 3 });
    assert!(
        matches!(select(&mut host, 1, pane, false), Reply::Restored {
            session_ended, fresh: false, ..
        } if session_ended == ended),
        "the Active Client presents Session Ended"
    );
    assert!(
        matches!(select(&mut host, 2, pane, false), Reply::Restored {
            session_ended, fresh: false, ..
        } if session_ended == ended),
        "another client learns why the Session ended"
    );
    assert_eq!(session(&mut host, pane), None, "observing starts nothing");
    host.shutdown().unwrap();
}

/// Waits until the host's Panes are `expected`.
fn await_panes(host: &mut WorkspaceHost, expected: &[Id], what: &str) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while panes(host) != expected {
        assert!(Instant::now() < deadline, "{what}");
        host.tick(Instant::now());
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// A shell quit with `exit` after a failed command exits with that command's code, which says
/// nothing about why it ended, so its Pane closes.
#[test]
#[cfg_attr(
    not(feature = "native-tests"),
    ignore = "starts installed shells; run mise run cli:shells:native"
)]
fn quitting_an_integrated_shell_after_a_failed_command_closes_its_pane() {
    for name in ["zsh", "bash", "fish"] {
        let Some(shell) = installed(name) else {
            continue;
        };
        let home = Home::with_short_prompts();
        let mut host = WorkspaceHost::new(integrated_host(&shell, &home));
        let (_, _, root, second) = split(&mut host);
        let lease = start(&mut host, 1, second);

        command(&mut host, 1, lease, "false; exit");

        await_panes(
            &mut host,
            &[root],
            &format!("{name}: the quit shell's Pane stayed"),
        );
        host.shutdown().unwrap();
    }
}

/// An integrated shell that exits before its first prompt, as from a failing startup file, keeps
/// its Pane and says why.
#[test]
#[cfg_attr(
    not(feature = "native-tests"),
    ignore = "starts installed shells; run mise run cli:shells:native"
)]
fn an_integrated_shell_whose_startup_file_fails_keeps_its_pane() {
    // fish only leaves a sourced file on `exit`, so its startup file replaces the shell instead.
    for (name, startup, contents) in [
        ("zsh", ".zshrc", "exit 3\n"),
        ("bash", ".bash_profile", "exit 3\n"),
        ("fish", ".config/fish/config.fish", "exec sh -c 'exit 3'\n"),
    ] {
        let Some(shell) = installed(name) else {
            continue;
        };
        let home = Home::new();
        let startup = home.0.join(startup);
        std::fs::create_dir_all(startup.parent().unwrap()).unwrap();
        std::fs::write(startup, contents).unwrap();
        let mut host = WorkspaceHost::new(integrated_host(&shell, &home));
        let (_, _, _, second) = split(&mut host);
        let lease = start(&mut host, 1, second);

        let deadline = Instant::now() + Duration::from_secs(20);
        let ended = loop {
            host.tick(Instant::now());
            if let Err(event) = screen(&mut host, [1; 32], lease) {
                break event;
            }
            assert!(Instant::now() < deadline, "{name}: the shell did not exit");
            std::thread::sleep(Duration::from_millis(10));
        };

        assert!(
            matches!(ended, PaneEvent::SessionEnded),
            "{name}: {ended:?}"
        );
        assert!(
            matches!(
                select(&mut host, 1, second, false),
                Reply::Restored {
                    session_ended: Some(SessionEnd::Exited { code: 3 }),
                    ..
                }
            ),
            "{name}: the Pane says the shell exited with code 3"
        );
        host.shutdown().unwrap();
    }
}

#[test]
fn a_signal_keeps_the_pane() {
    let mut host = WorkspaceHost::new(host());
    host.prepare_initial_organization().unwrap();
    let pane = workspace_inventory(&mut host).workspaces[0].tabs[0].root_pane;
    let lease = start(&mut host, 1, pane);

    assert!(matches!(
        exit_with(&mut host, 1, lease, "kill -KILL $$"),
        PaneEvent::SessionEnded
    ));

    assert!(matches!(
        select(&mut host, 1, pane, false),
        Reply::Restored {
            session_ended: Some(SessionEnd::Signaled),
            ..
        }
    ));
    host.shutdown().unwrap();
}

#[test]
fn start_session_replaces_an_exited_shell_for_its_controller() {
    let mut host = WorkspaceHost::new(host());
    host.prepare_initial_organization().unwrap();
    let pane = workspace_inventory(&mut host).workspaces[0].tabs[0].root_pane;
    let old = start(&mut host, 1, pane);
    exit_with(&mut host, 1, old, "exit 1");
    let Reply::Restored { core, .. } = select(&mut host, 1, pane, false) else {
        panic!("the ended Pane waits");
    };

    let Reply::Attached { lease: fresh } = host.request(
        [1; 32],
        [1; 32],
        Request::StartRestored {
            core,
            pane,
            size: size(),
            style: None,
        },
    ) else {
        panic!("Start Session starts a fresh shell");
    };

    assert_ne!(fresh.session, old.session);
    assert_eq!(session(&mut host, pane), Some(fresh.session));
    command(
        &mut host,
        1,
        fresh,
        "stty -echo; printf '\\033[2J\\033[HFRESH\\n'",
    );
    await_text(&mut host, fresh, "FRESH");
    host.shutdown().unwrap();
}

#[test]
fn start_session_from_another_client_starts_the_exited_pane() {
    let mut host = WorkspaceHost::new(host());
    host.prepare_initial_organization().unwrap();
    let pane = workspace_inventory(&mut host).workspaces[0].tabs[0].root_pane;
    let old = start(&mut host, 1, pane);
    exit_with(&mut host, 1, old, "exit 2");
    let Reply::Restored { core, .. } = select(&mut host, 2, pane, false) else {
        panic!("every client sees the ended Pane");
    };

    let Reply::Attached { lease: fresh } = host.request(
        [2; 32],
        [2; 32],
        Request::StartRestored {
            core,
            pane,
            size: size(),
            style: None,
        },
    ) else {
        panic!("Start Session of an ended Pane starts its Session");
    };

    assert_ne!(fresh.session, old.session);
    assert!(
        matches!(select(&mut host, 1, pane, false), Reply::Attached { lease } if lease.session == fresh.session),
        "the first client binds the new shell"
    );
    host.shutdown().unwrap();
}

#[test]
fn close_pane_from_another_client_removes_an_exited_pane() {
    let mut host = WorkspaceHost::new(host());
    let (workspace, tab, root, second) = split(&mut host);
    let lease = start(&mut host, 1, second);
    exit_with(&mut host, 1, lease, "exit 1");
    host.tick(Instant::now());
    let target = CloseTarget::Pane {
        workspace,
        tab,
        pane: second,
    };
    let confirmation = workspace_inventory(&mut host)
        .close_confirmation(target)
        .unwrap();
    assert!(!confirmation.removes_tab);

    assert!(matches!(host.request([2; 32], [2; 32], Request::Mutate {
        sequence: 1, mutation: Mutation::Close { target, confirmation },
    }), Reply::Outcome(result) if matches!(result.outcome, Outcome::Accepted { .. })));
    host.tick(Instant::now());

    assert_eq!(panes(&mut host), vec![root]);
    assert!(
        matches!(
            select(&mut host, 1, second, false),
            Reply::Refused(Refusal::Missing)
        ),
        "nothing of the closed Pane remains"
    );
    host.shutdown().unwrap();
}

/// The exit's reason belongs to the running server. A restart ended every Session, so the Pane
/// waits for first use like every other retained Pane.
#[test]
fn a_core_restart_keeps_the_exited_pane_but_not_its_exit() {
    let mut host = WorkspaceHost::new(host());
    host.prepare_initial_organization().unwrap();
    let pane = workspace_inventory(&mut host).workspaces[0].tabs[0].root_pane;
    let lease = start(&mut host, 1, pane);
    exit_with(&mut host, 1, lease, "exit 4");
    host.tick(Instant::now());
    let record: Organization =
        serde_json::from_slice(&serde_json::to_vec(&host.state.envelope()).unwrap()).unwrap();
    host.shutdown().unwrap();

    let mut restarted = WorkspaceHost::new(super::super::tests::host());
    restarted.restore_organization(Some(&record));

    assert_eq!(panes(&mut restarted), vec![pane]);
    assert!(matches!(
        select(&mut restarted, 1, pane, false),
        Reply::Restored {
            fresh: false,
            session_ended: None,
            ..
        }
    ));
    assert!(
        matches!(
            select(&mut restarted, 1, pane, true),
            Reply::Attached { .. }
        ),
        "after a restart the retained Pane starts on first use"
    );
    restarted.shutdown().unwrap();
}

/// Switching back to an ended Pane or opening its Tab selects it explicitly. That keeps the
/// Session Ended screen and its cause on every client. Only Start Session starts a shell.
#[test]
fn selecting_an_ended_pane_keeps_its_cause_until_start_session() {
    let mut host = WorkspaceHost::new(host());
    host.prepare_initial_organization().unwrap();
    let workspace = workspace_inventory(&mut host).workspaces[0].id;
    let pane = workspace_inventory(&mut host).workspaces[0].tabs[0].root_pane;
    let lease = start(&mut host, 1, pane);
    exit_with(&mut host, 1, lease, "exit 5");
    let ended = Some(SessionEnd::Exited { code: 5 });

    for _ in 0..2 {
        assert!(
            matches!(select(&mut host, 1, pane, true), Reply::Restored {
                session_ended, ..
            } if session_ended == ended),
            "the controlling client's selection keeps Session Ended"
        );
        assert!(
            matches!(select(&mut host, 2, pane, true), Reply::Restored {
                session_ended, ..
            } if session_ended == ended),
            "another client's selection keeps Session Ended"
        );
    }
    let attached = Request::ClaimPane {
        attachment: spaceterm_core::attachments::Attachment {
            workspace,
            generation: 1,
        },
        pane,
        claim: AttachmentClaim::Select { explicit: true },
        size: Some(size()),
        style: None,
    };
    assert!(matches!(
        host.request([1; 32], [1; 32], attached),
        Reply::Restored { session_ended, .. } if session_ended == ended
    ));
    assert_eq!(
        session(&mut host, pane),
        None,
        "no selection started a shell"
    );

    let Reply::Restored { core, .. } = select(&mut host, 1, pane, false) else {
        panic!("the ended Pane waits");
    };
    assert!(matches!(
        host.request(
            [1; 32],
            [1; 32],
            Request::StartRestored {
                core,
                pane,
                size: size(),
                style: None,
            },
        ),
        Reply::Attached { .. }
    ));
    host.shutdown().unwrap();
}

/// End All Sessions leaves the same Session Ended screen, which selection keeps too.
#[test]
fn selecting_a_pane_end_all_sessions_ended_starts_nothing() {
    let mut host = WorkspaceHost::new(host());
    host.prepare_initial_organization().unwrap();
    let pane = workspace_inventory(&mut host).workspaces[0].tabs[0].root_pane;
    start(&mut host, 1, pane);
    let confirmation = workspace_inventory(&mut host).close.unwrap();
    assert!(matches!(
        host.request(
            [1; 32],
            [1; 32],
            Request::Mutate {
                sequence: 1,
                mutation: Mutation::EndAllSessions { confirmation },
            },
        ),
        Reply::Outcome(_)
    ));
    host.tick(Instant::now());

    assert!(matches!(
        select(&mut host, 1, pane, true),
        Reply::Restored {
            session_ended: Some(SessionEnd::EndAllSessions),
            ..
        }
    ));
    assert_eq!(session(&mut host, pane), None);
    host.shutdown().unwrap();
}

/// Another client's selection can reach the Pane after its shell exited and before the server
/// noticed. It starts nothing, and that client sees Session Ended.
#[test]
fn a_selection_racing_a_shell_exit_leads_to_session_ended() {
    let mut host = WorkspaceHost::new(host());
    host.prepare_initial_organization().unwrap();
    let pane = workspace_inventory(&mut host).workspaces[0].tabs[0].root_pane;
    let lease = start(&mut host, 1, pane);
    command(&mut host, 1, lease, "exit 1");
    // Wait for the exit without draining it, as no tick or observation has run yet.
    let deadline = Instant::now() + Duration::from_secs(15);
    while !host.panes[&pane]
        .pane
        .as_ref()
        .unwrap()
        .subscription
        .events
        .is_closed()
    {
        assert!(Instant::now() < deadline, "the shell did not exit");
        std::thread::sleep(Duration::from_millis(10));
    }

    for _ in 0..2 {
        assert!(matches!(
            select(&mut host, 2, pane, true),
            Reply::Restored {
                session_ended: Some(SessionEnd::Exited { code: 1 }),
                ..
            }
        ));
    }
    assert_eq!(
        session(&mut host, pane),
        None,
        "the selection started nothing"
    );
    host.shutdown().unwrap();
}

/// A zero exit closes the Pane, and every client bound to it still receives its final screen.
#[test]
fn every_bound_client_receives_the_final_screen_of_a_zero_exit() {
    let mut host = WorkspaceHost::new(host());
    host.prepare_initial_organization().unwrap();
    let pane = workspace_inventory(&mut host).workspaces[0].tabs[0].root_pane;
    let desk = start(&mut host, 1, pane);
    let Reply::Attached { lease: laptop } = select(&mut host, 2, pane, false) else {
        panic!("the second client binds");
    };
    command(&mut host, 1, desk, "printf 'BYE\\n'; exit 0");
    for (device, lease) in [(1, desk), (2, laptop)] {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            host.tick(Instant::now());
            if let crate::runtime::core_host::Observed::Gone { last, event } =
                HostCommands::observe(&mut host, [device; 32], &lease)
            {
                assert!(matches!(event, PaneEvent::Ended));
                assert!(last.is_some(), "client {device} received the final screen");
                break;
            }
            assert!(Instant::now() < deadline, "the shell did not exit");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    host.shutdown().unwrap();
}

/// A client without a size, such as the CLI, starts an ended Session without taking the
/// Active Client grant.
#[test]
fn a_start_session_without_a_size_keeps_the_active_client() {
    let mut host = WorkspaceHost::new(host());
    host.prepare_initial_organization().unwrap();
    let inventory = workspace_inventory(&mut host);
    let workspace = inventory.workspaces[0].id;
    let pane = inventory.workspaces[0].tabs[0].root_pane;
    let old = start(&mut host, 1, pane);
    exit_with(&mut host, 1, old, "exit 3");
    let core = host.prototype.boot;
    let Reply::Attached { lease } = host.request(
        [9; 32],
        [9; 32],
        Request::ClaimPane {
            attachment: spaceterm_core::attachments::Attachment {
                workspace,
                generation: 1,
            },
            pane,
            claim: AttachmentClaim::Start { core },
            size: None,
            style: None,
        },
    ) else {
        panic!("Start Session without a size starts the Session");
    };
    assert_ne!(lease.session, old.session);
    assert_eq!(
        workspace_inventory(&mut host).close.unwrap().controls[0].owner,
        [1; 32]
    );
    host.shutdown().unwrap();
}

/// A preview reply still waiting to be written when its Pane's shell exits answers that Pane
/// `Ended` with the exit's cause, never with the screen it captured (ADR 0053).
#[test]
fn a_preview_waiting_to_be_written_when_its_shell_exits_says_why_instead() {
    use spaceterm_core::protocol::frame::Assembler;
    use spaceterm_core::protocol::preview::{Anchor, Capture, Target, WindowState};
    use spaceterm_core::protocol::{CoreMessage, RawFrame};

    let read = |host: &WorkspaceHost, outbox: &Outbox, pane: Id| {
        outbox.begin(RequestId(1)).unwrap();
        let target = Target {
            pane,
            anchor: Anchor::TopLeft,
            columns: 80,
            rows: 24,
            known: None,
        };
        assert!(matches!(
            host.pane_previews(vec![target], RequestId(1), outbox),
            Dispatch::Deferred
        ));
    };
    let reply = |outbox: &Outbox| {
        let until = Instant::now() + Duration::from_secs(12);
        let mut assembler = Assembler::default();
        loop {
            while let Some((frame, _)) = outbox.next_frame() {
                let frame = RawFrame::parse(&frame).unwrap();
                if let Some(CoreMessage::Reply(reply)) = assembler.core(frame).unwrap() {
                    let Ok(ReplyBody::PanePreviewWindows(mut windows)) = reply.result else {
                        panic!("expected a preview: {:?}", reply.result);
                    };
                    return windows.remove(0).state;
                }
            }
            assert!(Instant::now() < until, "the preview did not settle");
            std::thread::sleep(Duration::from_millis(5));
        }
    };

    let mut host = WorkspaceHost::new(host());
    host.prepare_initial_organization().unwrap();
    let pane = workspace_inventory(&mut host).workspaces[0].tabs[0].root_pane;
    let lease = start(&mut host, 1, pane);
    // The command can arrive before the shell's first prompt. dash then prints `$ ` after the
    // echoed line and the output follows it on the same row, so start the output on its own row.
    command(&mut host, 1, lease, "printf '\\nPREVIEW-BEFORE-EXIT\\n'");
    await_text(&mut host, lease, "PREVIEW-BEFORE-EXIT");
    let queued = Outbox::new(Arc::new(|| {}), spaceterm_core::protocol::version::WORK);
    let probe = Outbox::new(Arc::new(|| {}), spaceterm_core::protocol::version::WORK);
    host.connected([3; 32], [3; 32], &queued);
    host.connected([4; 32], [4; 32], &probe);
    read(&host, &queued, pane);
    // The terminal worker runs both reads in order. Once it answers the probe with a screen,
    // the first reply waits in its own connection's outbox, whose writer takes nothing.
    let until = Instant::now() + Duration::from_secs(12);
    loop {
        read(&host, &probe, pane);
        match reply(&probe) {
            WindowState::Live {
                capture: Capture::Screen(_),
                ..
            } => break,
            WindowState::Live {
                capture: Capture::Unavailable,
                ..
            } if Instant::now() < until => continue,
            state => panic!("expected a screen: {state:?}"),
        }
    }

    assert!(matches!(
        exit_with(&mut host, 1, lease, "exit 3"),
        PaneEvent::SessionEnded
    ));
    assert_eq!(
        reply(&queued),
        WindowState::EndedWithCause {
            session: Some(lease.session),
            cause: Some(SessionEnd::Exited { code: 3 }),
        }
    );
    host.shutdown().unwrap();
}
