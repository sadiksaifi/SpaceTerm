use super::*;
use crate::{
    args::Cli,
    contract::golden::assert_golden,
    scope::fixtures::{fixture, id},
};
use clap::Parser;
use spaceterm_core::{
    hierarchy::{CloseInventory, ConfirmedPane, Inventory},
    worktree::ReadReply,
};
use std::{cell::RefCell, collections::VecDeque, rc::Rc};

#[derive(Default)]
struct Script {
    inventories: VecDeque<Inventory>,
    replies: VecDeque<ReadReply>,
    outcomes: VecDeque<Result<Outcome, Failure>>,
    sent: Vec<Mutation>,
    reads: Vec<WorktreeRead>,
    events: Vec<&'static str>,
    recovery_failure: Option<Failure>,
    recovered: Vec<RecoveredOperation>,
}
#[derive(Clone)]
struct Double(Rc<RefCell<Script>>);
impl Dispatch for Double {
    fn machine_id(&self) -> Id {
        id(9)
    }
    fn client_id(&self) -> Id {
        id(5)
    }
    fn resolve_leftovers(&mut self) -> Result<Vec<RecoveredOperation>, Failure> {
        let mut script = self.0.borrow_mut();
        script.events.push("recover");
        match &script.recovery_failure {
            Some(failure) => Err(failure.clone()),
            None => Ok(script.recovered.clone()),
        }
    }
    fn submit(&mut self, mutation: Mutation) -> Result<Outcome, Failure> {
        let mut script = self.0.borrow_mut();
        script.events.push("submit");
        script.sent.push(mutation);
        script.outcomes.pop_front().expect("unexpected dispatch")
    }
}
impl Read for Double {
    fn inventory(&mut self) -> Result<Inventory, Failure> {
        let mut s = self.0.borrow_mut();
        s.events.push("inventory");
        Ok(s.inventories.pop_front().expect("unexpected snapshot"))
    }
    fn home(&mut self) -> Result<std::path::PathBuf, Failure> {
        self.0.borrow_mut().events.push("home");
        Ok("/server/home".into())
    }
    fn worktree(&mut self, read: WorktreeRead) -> Result<ReadReply, Failure> {
        let mut script = self.0.borrow_mut();
        script.reads.push(read);
        script
            .replies
            .pop_front()
            .ok_or_else(|| Failure::new(Code::ProtocolError))
    }
    fn panes(
        &mut self,
        snapshot: &Snapshot,
        target: &Resolved,
    ) -> Result<Vec<list::PaneFacts>, Failure> {
        Ok(snapshot
            .inventory
            .workspaces
            .iter()
            .filter(|w| target.workspace.is_none_or(|id| w.id == id))
            .flat_map(|w| &w.tabs)
            .filter(|t| target.tab.is_none_or(|id| t.id == id))
            .flat_map(|t| &t.panes)
            .filter(|p| target.pane.is_none_or(|id| p.id == id))
            .map(|p| list::PaneFacts {
                pane: p.id,
                session: PaneSession {
                    id: None,
                    state: SessionStateLabel::NotStarted,
                },
                control: PaneControl {
                    state: ControlState::None,
                    client_name: None,
                },
            })
            .collect())
    }
}
fn env() -> Environment<'static> {
    Environment {
        identity: "test",
        local: true,
        cwd: Path::new("/client/cwd"),
        current_identity: None,
        current_machine: None,
        current_pane: None,
        agent: true,
        now: 100,
        confirmation: None,
        desktop: &crate::desktop::NoDesktop,
    }
}
fn cli(args: &[&str]) -> Cli {
    Cli::try_parse_from(std::iter::once("spaceterm").chain(args.iter().copied())).unwrap()
}
fn run_script(args: &[&str], env: &Environment<'_>, script: &Rc<RefCell<Script>>) -> Output {
    let cli = cli(args);
    run(
        &cli.command,
        &cli.global,
        env,
        &mut Double(script.clone()),
        &mut Double(script.clone()),
        "fixture",
        "local",
    )
}
fn live(mut inventory: Inventory) -> Inventory {
    inventory.close = Some(CloseInventory {
        boot: id(9),
        controls: Vec::new(),
        sessions: inventory
            .workspaces
            .iter()
            .flat_map(|w| &w.tabs)
            .flat_map(|t| &t.panes)
            .map(|p| ConfirmedPane {
                id: p.id,
                session: Some(p.id),
            })
            .collect(),
    });
    inventory
}

#[test]
fn workspace_creation_reports_the_machine_chosen_directory_after_journal_acknowledgement() {
    let initial = fixture().inventory;
    let mut updated = initial.clone();
    let mut created = updated.workspaces[1].clone();
    created.id = id(44);
    created.name = "new".into();
    created.root_tab = id(45);
    created.tabs[0].id = id(45);
    created.tabs[0].root_pane = id(46);
    created.tabs[0].panes[0].id = id(46);
    created.tabs[0].panes[0].starting_directory = "/server/chosen/new".into();
    created.pinned_directory = Some("/server/chosen/new".into());
    updated.workspaces.push(created);
    updated.revision = 8;
    let script = Rc::new(RefCell::new(Script {
        inventories: VecDeque::from([initial, updated]),
        outcomes: VecDeque::from([Ok(Outcome::Accepted { target: id(44) })]),
        ..Default::default()
    }));
    let output = run_script(
        &["workspace", "create", "new", "--directory", "~/new"],
        &env(),
        &script,
    );
    assert_eq!(output.envelope.exit(), 0);
    assert_golden("work_workspace_created", &output.envelope);
    assert_eq!(output.envelope.data.body["directory"], "/server/chosen/new");
    let script = script.borrow();
    assert_eq!(
        script.events,
        ["recover", "inventory", "home", "submit", "inventory"]
    );
    assert!(
        matches!(&script.sent[0],Mutation::CreateWorkspace {directory:Some(p),control:CreateControl::Creator,..} if p==Path::new("/server/home/new"))
    );
}

#[test]
fn remote_relative_path_usage_fails_before_recovery_or_any_dispatch() {
    let script = Rc::new(RefCell::new(Script::default()));
    let mut env = env();
    env.local = false;
    let output = run_script(
        &[
            "workspace",
            "create",
            "private-title",
            "--directory",
            "private-path",
        ],
        &env,
        &script,
    );
    assert_eq!(output.envelope.exit(), 2);
    assert!(script.borrow().events.is_empty());
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    assert_eq!(
        output.write(
            Mode {
                json: true,
                quiet: false,
                verbose: true,
            },
            &mut stdout,
            &mut stderr,
        ),
        2
    );
    let encoded = String::from_utf8(stdout).unwrap();
    assert!(!encoded.contains("private-title"));
    assert!(!encoded.contains("private-path"));
    assert!(stderr.is_empty());
}

#[test]
fn workspace_kill_previews_exact_work_then_refuses_changed_sessions() {
    let initial = live(fixture().inventory);
    let script = Rc::new(RefCell::new(Script {
        inventories: VecDeque::from([initial.clone()]),
        ..Default::default()
    }));
    let output = run_script(
        &["workspace", "kill", "--workspace", "api"],
        &env(),
        &script,
    );
    assert_eq!(output.envelope.exit(), 3);
    assert!(script.borrow().sent.is_empty());
    assert_golden("work_workspace_kill_preview", &output.envelope);
    let token = output.envelope.data.body["confirmation"]["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut changed = initial;
    changed.close.as_mut().unwrap().sessions[0].session = Some(id(99));
    script.borrow_mut().inventories.push_back(changed);
    let mut confirmed = env();
    confirmed.confirmation = Some(&token);
    let output = run_script(
        &["workspace", "kill", "--workspace", "api"],
        &confirmed,
        &script,
    );
    assert_eq!(output.envelope.error.unwrap().code, Code::Changed);
    assert!(script.borrow().sent.is_empty());
}

#[test]
fn list_output_keeps_operational_titles_and_paths_out_of_diagnostics() {
    let mut initial = fixture().inventory;
    initial.workspaces[0].tabs[0].panes[0]
        .presentation
        .as_mut()
        .unwrap()
        .title = "private-title".into();
    initial.workspaces[0].tabs[0].panes[0].current_directory = Some("/private-path".into());
    let machine_facts =
        spaceterm_core::worktree::MachineFacts::new("fixture", "test", "1").unwrap();
    let script = Rc::new(RefCell::new(Script {
        inventories: VecDeque::from([initial]),
        replies: VecDeque::from([ReadReply::MachineFacts(machine_facts)]),
        ..Default::default()
    }));
    let output = run_script(&["list"], &env(), &script);
    assert_eq!(output.envelope.exit(), 0);
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    output.write(
        Mode {
            json: false,
            quiet: false,
            verbose: true,
        },
        &mut stdout,
        &mut stderr,
    );
    let text = String::from_utf8(stdout).unwrap();
    let diagnostics = String::from_utf8(stderr).unwrap();
    assert!(text.contains("private-title"));
    assert!(text.contains("/private-path"));
    assert!(!diagnostics.contains("private-title"));
    assert!(!diagnostics.contains("/private-path"));
    assert!(script.borrow().sent.is_empty());
}

#[test]
fn list_reports_each_workspace_group_and_every_tab() {
    let mut initial = fixture().inventory;
    initial.workspaces[0].group = Some(hierarchy::Group {
        id: id(60),
        name: "repo".into(),
        named_at: 1,
    });
    let script = Rc::new(RefCell::new(Script {
        inventories: VecDeque::from([initial]),
        replies: VecDeque::from([ReadReply::MachineFacts(
            spaceterm_core::worktree::MachineFacts::new("fixture", "test", "1").unwrap(),
        )]),
        ..Default::default()
    }));
    let output = run_script(&["list"], &env(), &script);
    assert_eq!(output.envelope.exit(), 0);
    assert_golden("work_list", &output.envelope);
    let workspaces = &output.envelope.data.body["workspaces"];
    assert_eq!(
        workspaces[0]["group"],
        serde_json::json!({"id": hex(&id(60)), "name": "repo"})
    );
    assert!(workspaces[1]["group"].is_null());
    assert_eq!(workspaces[0]["tabs"].as_array().unwrap().len(), 2);
    assert!(workspaces[0].get("worktrees").is_none());
}

#[test]
fn recovery_failure_prevents_new_work() {
    let script = Rc::new(RefCell::new(Script {
        recovery_failure: Some(Failure::new(Code::OutcomeUnconfirmed)),
        ..Default::default()
    }));
    let output = run_script(&["list"], &env(), &script);
    assert_eq!(output.envelope.exit(), 7);
    assert_eq!(script.borrow().events, ["recover"]);
}

#[test]
fn a_broken_output_pipe_is_silent_and_exits_141() {
    struct Broken;
    impl std::io::Write for Broken {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::ErrorKind::BrokenPipe.into())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let output = Output::failed(
        "list",
        None,
        Failure::new(Code::NotFound),
        serde_json::json!({}),
        "operational-data".into(),
    );
    let mut errors = Vec::new();
    assert_eq!(
        output.write(
            Mode {
                json: false,
                quiet: false,
                verbose: true,
            },
            &mut Broken,
            &mut errors,
        ),
        141
    );
    assert!(errors.is_empty());
}

#[test]
fn renames_use_the_frozen_name_version_and_return_the_accepted_name() {
    let initial = fixture().inventory;
    let mut updated = initial.clone();
    updated.workspaces[0].name = "api-v2".into();
    updated.workspaces[0].name_version = 3;
    updated.revision = 8;
    let script = Rc::new(RefCell::new(Script {
        inventories: VecDeque::from([initial, updated]),
        outcomes: VecDeque::from([Ok(Outcome::Accepted { target: id(1) })]),
        ..Default::default()
    }));
    let output = run_script(
        &["workspace", "rename", "api-v2", "--workspace", "api"],
        &env(),
        &script,
    );
    assert_eq!(output.envelope.exit(), 0);
    assert_golden("work_workspace_renamed", &output.envelope);
    assert!(
        matches!(&script.borrow().sent[0],Mutation::RenameWorkspace {workspace,version:2,name} if *workspace==id(1)&&name=="api-v2")
    );
}

#[test]
fn tab_and_split_creation_report_core_directories_and_stable_root_sources() {
    for split in [false, true] {
        let initial = fixture().inventory;
        let mut updated = initial.clone();
        updated.revision = 8;
        let mut pane = updated.workspaces[1].tabs[0].panes[0].clone();
        pane.id = id(41);
        pane.starting_directory = "/server/chosen".into();
        pane.presentation = None;
        pane.creator = Some(id(5));
        let outcome = if split {
            pane.source = Some(id(23));
            pane.side = hierarchy::Side::Down;
            updated.workspaces[1].tabs[0].panes.push(pane);
            id(41)
        } else {
            let mut tab = updated.workspaces[1].tabs[0].clone();
            tab.id = id(40);
            tab.root_pane = id(41);
            tab.panes = vec![pane];
            updated.workspaces[1].tabs.push(tab);
            id(40)
        };
        let script = Rc::new(RefCell::new(Script {
            inventories: VecDeque::from([initial, updated]),
            outcomes: VecDeque::from([Ok(Outcome::Accepted { target: outcome })]),
            ..Default::default()
        }));
        let args = if split {
            vec!["pane", "split", "--tab", "id:0d0d0d", "--down"]
        } else {
            vec!["tab", "create", "--workspace", "tools"]
        };
        let output = run_script(&args, &env(), &script);
        assert_eq!(output.envelope.exit(), 0);
        assert_eq!(
            output.envelope.data.body["pane"]["directory"],
            "/server/chosen"
        );
        assert_eq!(output.envelope.data.body["directory"], "/server/chosen");
        assert_eq!(output.envelope.data.body["source_pane"], hex(&id(23)));
        assert_golden(
            if split {
                "work_pane_split"
            } else {
                "work_tab_created"
            },
            &output.envelope,
        );
    }
}

#[test]
fn confirmed_pane_and_tab_closes_submit_only_the_original_review() {
    for pane in [false, true] {
        let initial = live(fixture().inventory);
        let target = if pane {
            CloseTarget::Pane {
                workspace: id(1),
                tab: id(11),
                pane: id(21),
            }
        } else {
            CloseTarget::Tab {
                workspace: id(1),
                tab: id(11),
            }
        };
        let confirmation = initial.close_confirmation(target).unwrap();
        let (token, _) = consent::issue(
            id(9),
            id(5),
            consent::Review::Close {
                target,
                confirmation: confirmation.clone(),
            },
            100,
        )
        .unwrap();
        let mut updated = initial.clone();
        updated.workspaces[0].tabs.remove(0);
        updated.workspaces[0].root_tab = id(12);
        updated.revision = 8;
        let script = Rc::new(RefCell::new(Script {
            inventories: VecDeque::from([initial, updated]),
            outcomes: VecDeque::from([Ok(Outcome::Accepted { target: id(11) })]),
            ..Default::default()
        }));
        let args = if pane {
            vec!["pane", "close", "--pane", "id:151515"]
        } else {
            vec!["tab", "close", "--tab", "id:0b0b0b"]
        };
        let mut env = env();
        env.confirmation = Some(&token);
        let output = run_script(&args, &env, &script);
        assert_eq!(output.envelope.exit(), 0);
        assert_golden(
            if pane {
                "work_pane_closed"
            } else {
                "work_tab_closed"
            },
            &output.envelope,
        );
        assert_eq!(
            script.borrow().sent,
            [Mutation::Close {
                target,
                confirmation
            }]
        );
    }
}

#[test]
fn worktree_creation_returns_the_new_workspace_pinned_to_the_worktree() {
    use spaceterm_core::worktree::{Branch, BranchName, Branches, Operation, Settings};
    for (agent, in_session, expected_control) in [
        (true, false, "self"),
        (false, true, "origin"),
        (false, false, "unclaimed"),
    ] {
        {
            let initial = fixture().inventory;
            let mut updated = initial.clone();
            let group = hierarchy::Group {
                id: id(60),
                name: "repo".into(),
                named_at: 1,
            };
            updated.workspaces[0].group = Some(group.clone());
            let mut created = updated.workspaces[0].clone();
            created.id = id(44);
            created.name = "feature-new".into();
            created.pinned_directory = Some("/server/canonical/feature-new".into());
            created.root_tab = id(40);
            let mut tab = created.tabs[0].clone();
            tab.id = id(40);
            tab.root_pane = id(41);
            tab.panes[0].id = id(41);
            tab.panes[0].starting_directory = "/server/canonical/feature-new".into();
            tab.panes[0].presentation = None;
            tab.panes[0].creator = if agent {
                Some(id(5))
            } else if in_session {
                Some(id(7))
            } else {
                None
            };
            created.tabs = vec![tab];
            updated.workspaces.push(created);
            updated.revision = 8;
            let script = Rc::new(RefCell::new(Script {
                inventories: VecDeque::from([initial, updated]),
                replies: VecDeque::from([ReadReply::Context {
                    home: "/server/home".into(),
                    settings: Settings::default(),
                    branches: Branches {
                        local: vec!["main".into()],
                        remote: Vec::new(),
                    },
                    default_branch: None,
                }]),
                outcomes: VecDeque::from([Ok(Outcome::Accepted { target: id(44) })]),
                ..Default::default()
            }));
            let args = ["worktree", "create", "feature/new", "--workspace", "api"];
            let core = hex(&id(9));
            let pane = hex(&id(21));
            let mut environment = env();
            environment.agent = agent;
            if in_session {
                environment.current_identity = Some("test");
                environment.current_machine = Some(&core);
                environment.current_pane = Some(&pane);
            }
            let output = run_script(&args, &environment, &script);
            assert_eq!(output.envelope.exit(), 0);
            if agent {
                assert_golden("work_worktree_created", &output.envelope);
            }
            let body = &output.envelope.data.body;
            assert_eq!(body["workspace"]["id"], hex(&id(44)));
            assert_eq!(
                body["group"],
                serde_json::json!({"id": hex(&id(60)), "name": "repo"})
            );
            assert_eq!(
                body["worktree"],
                serde_json::json!({
                    "path": "/server/canonical/feature-new",
                    "branch": "feature/new",
                })
            );
            assert_eq!(body["directory"], "/server/canonical/feature-new");
            assert_eq!(body["control"], expected_control);
            assert!(body.get("tab").is_none());
            assert_eq!(script.borrow().sent.len(), 1);
            let requested = match &script.borrow().sent[0] {
                Mutation::Worktree(Operation::Create { control, .. }) => *control,
                _ => panic!("Worktree creation is one mutation"),
            };
            assert_eq!(
                requested,
                if agent {
                    CreateControl::Creator
                } else if in_session {
                    CreateControl::OriginController { pane: id(21) }
                } else {
                    CreateControl::Unclaimed
                }
            );
            assert!(
                matches!(&script.borrow().sent[0],Mutation::Worktree(Operation::Create {branch:Branch::New {name,base:BranchName::Local(base)},path,..}) if name=="feature/new"&&base=="main"&&path==Path::new("/server/home/.worktrees/repo/feature-new"))
            );
        }
    }
}

/// The fixture with Worktree `/trees/feature` as its own Workspace `feature`, pinned there
/// through the symbolic link `/links/feature`. Git on the server reports the physical root.
fn worktree_workspace() -> Inventory {
    let mut inventory = live(fixture().inventory);
    let mut feature = inventory.workspaces[0].clone();
    let tab = inventory.workspaces[0].tabs.remove(1);
    feature.id = id(3);
    feature.name = "feature".into();
    feature.pinned_directory = Some("/links/feature".into());
    feature.root_tab = tab.id;
    feature.tabs = vec![tab];
    inventory.workspaces.push(feature);
    let repositories = inventory.repositories.as_mut().unwrap();
    let mut facts = repositories.directories[0].clone();
    facts.directory = "/links/feature".into();
    facts.worktrees.as_mut().unwrap().current = Some(1);
    repositories.directories.push(facts);
    inventory
}

#[test]
fn worktree_removal_targets_the_worktree_its_workspace_is_pinned_in() {
    use spaceterm_core::worktree::{AffectedTab, Operation, Read as WorktreeRead};
    let initial = worktree_workspace();
    let removal = Removal {
        boot: id(9),
        confirmation: id(70),
        root: "/repo".into(),
        path: "/trees/feature".into(),
        changes: false,
        submodules: false,
        tabs: vec![AffectedTab {
            workspace: id(3),
            tab: id(12),
            panes: vec![ConfirmedPane {
                id: id(22),
                session: Some(id(22)),
            }],
        }],
    };
    let script = Rc::new(RefCell::new(Script {
        inventories: VecDeque::from([initial.clone()]),
        replies: VecDeque::from([ReadReply::Removal(removal.clone())]),
        ..Default::default()
    }));
    let args = ["worktree", "remove", "--workspace", "feature"];
    let output = run_script(&args, &env(), &script);
    assert_eq!(output.envelope.exit(), 3);
    assert!(matches!(
        &script.borrow().reads[..],
        [WorktreeRead::CheckRemoval { root, path }]
            if root == Path::new("/repo") && path == Path::new("/trees/feature")
    ));
    assert_eq!(
        output.envelope.data.body["confirmation"]["effects"]["kills_workspaces"][0]["id"],
        hex(&id(3))
    );
    assert_golden("work_worktree_remove_preview", &output.envelope);
    let token = output.envelope.data.body["confirmation"]["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut updated = initial.clone();
    updated.workspaces.pop();
    updated.revision = 8;
    {
        let mut script = script.borrow_mut();
        script.inventories.extend([initial, updated]);
        script
            .outcomes
            .push_back(Ok(Outcome::Accepted { target: id(3) }));
    }
    let mut env = env();
    env.confirmation = Some(&token);
    let output = run_script(&args, &env, &script);
    assert_eq!(output.envelope.exit(), 0);
    assert_golden("work_worktree_removed", &output.envelope);
    assert!(
        matches!(&script.borrow().sent[0],Mutation::Worktree(Operation::Remove {confirmation,boot,..}) if *confirmation==id(70)&&*boot==id(9))
    );
}

/// Removing a dirty Worktree with submodules that two Workspaces are pinned in, one of them
/// without a live shell, names everything the removal destroys before it is confirmed.
#[test]
fn worktree_removal_preview_names_every_workspace_and_what_git_discards() {
    use spaceterm_core::worktree::AffectedTab;
    let mut initial = worktree_workspace();
    let mut idle = initial.workspaces[2].clone();
    idle.id = id(4);
    idle.name = "feature docs".into();
    idle.pinned_directory = Some("/trees/feature/docs".into());
    idle.root_tab = id(14);
    idle.tabs[0].id = id(14);
    idle.tabs[0].root_pane = id(24);
    idle.tabs[0].panes[0].id = id(24);
    initial.workspaces.push(idle);
    initial
        .close
        .as_mut()
        .unwrap()
        .sessions
        .push(ConfirmedPane {
            id: id(24),
            session: None,
        });
    let removal = Removal {
        boot: id(9),
        confirmation: id(70),
        root: "/repo".into(),
        path: "/trees/feature".into(),
        changes: true,
        submodules: true,
        tabs: vec![
            AffectedTab {
                workspace: id(3),
                tab: id(12),
                panes: vec![ConfirmedPane {
                    id: id(22),
                    session: Some(id(22)),
                }],
            },
            AffectedTab {
                workspace: id(4),
                tab: id(14),
                panes: vec![ConfirmedPane {
                    id: id(24),
                    session: None,
                }],
            },
        ],
    };
    let script = Rc::new(RefCell::new(Script {
        inventories: VecDeque::from([initial]),
        replies: VecDeque::from([ReadReply::Removal(removal)]),
        ..Default::default()
    }));
    let output = run_script(
        &["worktree", "remove", "--workspace", "feature"],
        &env(),
        &script,
    );
    assert_eq!(output.envelope.exit(), 3);
    let effects = &output.envelope.data.body["confirmation"]["effects"];
    assert_eq!(
        effects["kills_workspaces"],
        serde_json::json!([
            {"id": hex(&id(3)), "label": "feature", "line": "feature"},
            {"id": hex(&id(4)), "label": "feature docs", "line": "feature docs"},
        ])
    );
    assert_eq!(effects["worktree"], "/trees/feature");
    assert_eq!(effects["discards_changes"], true);
    assert_eq!(effects["deletes_submodules"], true);
    assert_eq!(effects["ends_sessions"], 1);
    assert_eq!(effects["sessions"][0]["pane"], hex(&id(22)));
    for expected in [
        "uncommitted changes and untracked files",
        "submodule directories",
        "2 Workspaces",
        &format!("feature --workspace id:{}", hex(&id(3))),
        &format!("feature docs --workspace id:{}", hex(&id(4))),
        &format!("--pane id:{}", hex(&id(22))),
    ] {
        assert!(
            output.text.contains(expected),
            "{expected:?} in {}",
            output.text
        );
    }
}

#[test]
fn worktree_removal_preview_refuses_a_review_that_names_sessions_it_did_not_show() {
    use spaceterm_core::worktree::AffectedTab;
    // Another client starts a Terminal Session in the affected Tab after the CLI read the
    // inventory and before the Core reviewed the removal.
    let mut initial = worktree_workspace();
    let sessions = &mut initial.close.as_mut().unwrap().sessions;
    sessions
        .iter_mut()
        .find(|s| s.id == id(22))
        .unwrap()
        .session = None;
    let removal = Removal {
        boot: id(9),
        confirmation: id(70),
        root: "/repo".into(),
        path: "/trees/feature".into(),
        changes: false,
        submodules: false,
        tabs: vec![AffectedTab {
            workspace: id(3),
            tab: id(12),
            panes: vec![ConfirmedPane {
                id: id(22),
                session: Some(id(22)),
            }],
        }],
    };
    let script = Rc::new(RefCell::new(Script {
        inventories: VecDeque::from([initial]),
        replies: VecDeque::from([ReadReply::Removal(removal)]),
        ..Default::default()
    }));
    let output = run_script(
        &["worktree", "remove", "--workspace", "feature"],
        &env(),
        &script,
    );
    assert_eq!(output.envelope.error.unwrap().code, Code::Changed);
    assert!(output.envelope.data.body.get("confirmation").is_none());
}

#[test]
fn worktree_removal_needs_a_workspace_pinned_in_a_worktree() {
    let mut initial = worktree_workspace();
    initial.workspaces[2].pinned_directory = None;
    for args in [
        &["worktree", "remove", "--workspace", "tools"][..],
        &["worktree", "remove", "--workspace", "feature"],
    ] {
        let script = Rc::new(RefCell::new(Script {
            inventories: VecDeque::from([initial.clone()]),
            ..Default::default()
        }));
        let output = run_script(args, &env(), &script);
        let error = output.envelope.error.unwrap();
        assert_eq!(error.code, Code::NotFound, "{args:?}");
        assert_eq!(
            serde_json::to_value(&error.details).unwrap(),
            serde_json::json!({"level": "worktree"}),
            "{args:?}"
        );
        assert!(script.borrow().reads.is_empty());
    }
}

#[test]
fn every_command_reports_settled_leftovers_and_a_bounded_warning() {
    let recovered = RecoveredOperation {
        operation: "7".into(),
        identity: RecoveredIdentity::Base,
        kind: RecoveredKind::Mutation,
        outcome: RecoveredOutcome {
            state: RecoveredState::Applied,
            code: None,
            target: Some(hex(&id(1))),
        },
    };
    let script = Rc::new(RefCell::new(Script {
        inventories: VecDeque::from([fixture().inventory]),
        replies: VecDeque::from([ReadReply::MachineFacts(
            spaceterm_core::worktree::MachineFacts::new("fixture", "test", "1").unwrap(),
        )]),
        recovered: vec![recovered.clone()],
        ..Default::default()
    }));
    let output = run_script(&["list"], &env(), &script);
    assert_eq!(output.envelope.exit(), 0);
    assert_eq!(output.envelope.data.recovered_operations, [recovered]);
    assert_eq!(
        output.envelope.warnings[0].code,
        WarningCode::RecoveredOperation
    );
}

#[test]
fn unconfirmed_worktree_creation_never_retries_or_creates_another_workspace() {
    use spaceterm_core::worktree::{Branches, Settings};
    let script = Rc::new(RefCell::new(Script {
        inventories: VecDeque::from([fixture().inventory]),
        replies: VecDeque::from([ReadReply::Context {
            home: "/server/home".into(),
            settings: Settings::default(),
            branches: Branches {
                local: vec!["main".into()],
                remote: Vec::new(),
            },
            default_branch: None,
        }]),
        outcomes: VecDeque::from([Err(Failure::new(Code::OutcomeUnconfirmed))]),
        ..Default::default()
    }));
    let output = run_script(
        &["worktree", "create", "new", "--workspace", "api"],
        &env(),
        &script,
    );
    assert_eq!(output.envelope.exit(), 7);
    assert_eq!(script.borrow().sent.len(), 1);
}

#[test]
fn workspace_pin_and_unpin_report_the_committed_pin() {
    for (action, directory, expected) in [
        (
            "pin",
            Some("projects/api"),
            Some("/client/cwd/projects/api"),
        ),
        ("unpin", None, None),
    ] {
        let mut initial = fixture().inventory;
        initial.workspaces[0].pin_version = 7;
        initial.workspaces[0].pinned_directory = Some("/old".into());
        let mut updated = initial.clone();
        updated.revision = 8;
        updated.workspaces[0].pin_version = 8;
        updated.workspaces[0].pinned_directory = expected.map(Into::into);
        let script = Rc::new(RefCell::new(Script {
            inventories: VecDeque::from([initial, updated]),
            outcomes: VecDeque::from([Ok(Outcome::Accepted { target: id(1) })]),
            ..Default::default()
        }));
        let mut args = vec!["workspace", action];
        args.extend(directory);
        args.extend(["--workspace", "api"]);
        let output = run_script(&args, &env(), &script);
        assert_eq!(output.envelope.exit(), 0);
        assert_golden(&format!("work_workspace_{action}"), &output.envelope);
        let expected_text = match action {
            "pin" => include_str!("../../golden/work_workspace_pin.txt"),
            _ => include_str!("../../golden/work_workspace_unpin.txt"),
        };
        assert_pin_render(
            &output,
            &format!("work_workspace_{action}"),
            expected_text,
            "",
        );
        assert!(matches!(&script.borrow().sent[0], Mutation::PinWorkspace {
            workspace, version: 7, directory
        } if *workspace == id(1) && directory.as_deref() == expected.map(Path::new)));
    }
}

#[test]
fn workspace_pin_ambiguity_lists_choices_without_dispatch() {
    let mut initial = fixture().inventory;
    initial.workspaces[1].pinned_directory = Some("/tools".into());
    let script = Rc::new(RefCell::new(Script {
        inventories: VecDeque::from([initial]),
        ..Default::default()
    }));
    let output = run_script(&["workspace", "pin", "/repo"], &env(), &script);
    assert_eq!(output.envelope.exit(), 4);
    assert_golden("work_workspace_pin_ambiguous", &output.envelope);
    assert_pin_render(
        &output,
        "work_workspace_pin_ambiguous",
        include_str!("../../golden/work_workspace_pin_ambiguous.txt"),
        include_str!("../../golden/work_workspace_pin_ambiguous.stderr"),
    );
    assert!(script.borrow().sent.is_empty());
}

#[test]
fn workspace_pin_rejects_remote_relative_and_invalid_paths_before_recovery() {
    let mut remote = env();
    remote.local = false;
    for path in ["private/secret", "~", "~other/repo", "a\0b"] {
        let script = Rc::new(RefCell::new(Script::default()));
        let output = run_script(
            &["workspace", "pin", path, "--workspace", "api"],
            &remote,
            &script,
        );
        assert_eq!(output.envelope.exit(), 2);
        assert_pin_render(
            &output,
            "work_workspace_pin_invalid",
            "",
            include_str!("../../golden/work_workspace_pin_invalid.stderr"),
        );
        assert!(script.borrow().events.is_empty());
    }
}

#[test]
fn workspace_pin_resolves_remote_home_on_the_machine() {
    for (path, expected) in [("~/repo", "/server/home/repo"), ("/srv/repo", "/srv/repo")] {
        let mut updated = fixture().inventory;
        updated.workspaces[0].pinned_directory = Some(expected.into());
        let script = Rc::new(RefCell::new(Script {
            inventories: VecDeque::from([fixture().inventory, updated]),
            outcomes: VecDeque::from([Ok(Outcome::Accepted { target: id(1) })]),
            ..Default::default()
        }));
        let mut remote = env();
        remote.local = false;
        let output = run_script(
            &["workspace", "pin", path, "--workspace", "api"],
            &remote,
            &script,
        );
        assert_eq!(output.envelope.exit(), 0);
        assert!(
            matches!(&script.borrow().sent[0], Mutation::PinWorkspace { directory: Some(path), .. } if path == Path::new(expected))
        );
    }
}

#[test]
fn workspace_pin_reports_a_machine_refusal_without_echoing_the_directory() {
    let script = Rc::new(RefCell::new(Script {
        inventories: VecDeque::from([fixture().inventory]),
        outcomes: VecDeque::from([Ok(Outcome::Invalid)]),
        ..Default::default()
    }));
    let output = run_script(
        &["workspace", "pin", "/private/secret", "--workspace", "api"],
        &env(),
        &script,
    );
    assert_eq!(output.envelope.exit(), 4);
    assert_pin_render(
        &output,
        "work_workspace_pin_refused",
        "",
        include_str!("../../golden/work_workspace_pin_refused.stderr"),
    );
    assert_eq!(script.borrow().sent.len(), 1);
}

#[test]
fn workspace_pin_refuses_an_empty_directory_before_dispatch() {
    let mut command = cli(&["workspace", "pin", "/placeholder"]).command;
    let Command::Workspace(WorkspaceCommand::Pin { directory, .. }) = &mut command else {
        unreachable!()
    };
    *directory = std::path::PathBuf::new();
    assert_eq!(
        validate(&command, true).unwrap_err().code,
        Code::InvalidArguments
    );
}

#[test]
fn workspace_pin_keeps_conflicts_and_unconfirmed_outcomes_without_retrying() {
    for (outcome, code, exit) in [
        (Outcome::Conflict, Code::Conflict, 4),
        (Outcome::Pending, Code::OutcomeUnconfirmed, 7),
    ] {
        let script = Rc::new(RefCell::new(Script {
            inventories: VecDeque::from([fixture().inventory]),
            outcomes: VecDeque::from([Ok(outcome)]),
            ..Default::default()
        }));
        let output = run_script(
            &["workspace", "unpin", "--workspace", "api"],
            &env(),
            &script,
        );
        assert_eq!(output.envelope.exit(), exit);
        assert_eq!(output.envelope.error.as_ref().unwrap().code, code);
        assert_eq!(script.borrow().sent.len(), 1);
    }
}

fn assert_pin_render(output: &Output, name: &str, text: &str, error: &str) {
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mode = Mode {
        json: false,
        quiet: false,
        verbose: false,
    };
    assert_eq!(
        output.write(mode, &mut stdout, &mut stderr),
        output.envelope.exit()
    );
    assert_eq!(String::from_utf8(stdout).unwrap(), text);
    assert_eq!(String::from_utf8(stderr).unwrap(), error);
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mode = Mode {
        json: true,
        quiet: false,
        verbose: false,
    };
    assert_eq!(
        output.write(mode, &mut stdout, &mut stderr),
        output.envelope.exit()
    );
    assert!(stderr.is_empty());
    assert_golden(
        name,
        &serde_json::from_slice::<serde_json::Value>(&stdout).unwrap(),
    );
}

mod show {
    use super::*;
    use spaceterm::desktop_channel::{ChannelError, Refusal, Reply, Request};

    struct Recorded {
        answer: Result<Reply, ChannelError>,
        requests: RefCell<Vec<Request>>,
    }
    impl crate::desktop::Desktop for Recorded {
        fn request(&self, request: &Request) -> Result<Reply, ChannelError> {
            self.requests.borrow_mut().push(request.clone());
            self.answer
        }
    }

    fn show(
        args: &[&str],
        current: Option<u8>,
        answer: Result<Reply, ChannelError>,
    ) -> (Output, Vec<Request>) {
        let desktop = Recorded {
            answer,
            requests: RefCell::default(),
        };
        let core = "09".repeat(32);
        let pane = current.map(|byte| format!("{byte:02x}").repeat(32));
        let env = Environment {
            current_identity: Some("test"),
            current_machine: Some(&core),
            current_pane: pane.as_deref(),
            desktop: &desktop,
            ..env()
        };
        let script = Rc::new(RefCell::new(Script {
            inventories: VecDeque::from([fixture().inventory]),
            ..Default::default()
        }));
        let output = run_script(&[&["show"], args].concat(), &env, &script);
        assert!(
            script.borrow().sent.is_empty(),
            "show dispatched a mutation"
        );
        (output, desktop.requests.into_inner())
    }

    #[test]
    fn show_in_a_session_brings_the_desktop_to_the_current_pane() {
        let (output, requests) = show(&[], Some(22), Ok(Reply::Done));
        assert_eq!(output.envelope.exit(), 0);
        assert_eq!(
            requests,
            [Request::Show {
                core: id(9),
                workspace: id(1),
                tab: Some(id(12)),
                pane: Some(id(22)),
            }]
        );
        assert_golden("work_show", &output.envelope);
    }

    #[test]
    fn show_acts_on_the_deepest_explicit_level() {
        let (_, requests) = show(&["--workspace", "tools"], Some(22), Ok(Reply::Done));
        assert_eq!(
            requests,
            [Request::Show {
                core: id(9),
                workspace: id(2),
                tab: None,
                pane: None,
            }]
        );
        let (_, requests) = show(&["--tab", "id:0c0c0c"], None, Ok(Reply::Done));
        assert_eq!(
            requests,
            [Request::Show {
                core: id(9),
                workspace: id(1),
                tab: Some(id(12)),
                pane: None,
            }]
        );
    }

    #[test]
    fn ambiguous_targets_ask_no_desktop_and_refusals_keep_their_codes() {
        let (output, requests) = show(&[], None, Ok(Reply::Done));
        assert_eq!(output.envelope.exit(), 4);
        assert!(requests.is_empty());
        for (answer, code) in [
            (Ok(Reply::Refused(Refusal::NotShown)), "not_shown"),
            (Err(ChannelError::Unavailable), "desktop_unavailable"),
        ] {
            let (output, _) = show(&["--pane", "id:151515"], None, answer);
            assert_eq!(
                output
                    .envelope
                    .error
                    .as_ref()
                    .map(|error| error.code.as_str()),
                Some(code)
            );
        }
    }
}
