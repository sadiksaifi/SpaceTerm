use super::tests::{await_text, command, create_workspace, host, size, workspace_inventory};
use super::*;
use std::time::Instant;
pub(super) struct GitFixture(pub(super) std::path::PathBuf);
impl GitFixture {
    pub(super) fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "spaceterm-git-{}-{:x}",
            std::process::id(),
            u64::from_ne_bytes(nonce().unwrap()[..8].try_into().unwrap())
        ));
        std::fs::create_dir(&root).unwrap();
        let fixture = Self(std::fs::canonicalize(root).unwrap());
        fixture.git(&["init", "-b", "main"]);
        fixture.git(&[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "--allow-empty",
            "-m",
            "initial",
        ]);
        fixture
    }
    pub(super) fn git(&self, arguments: &[&str]) {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(&self.0)
            .args(arguments)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(output.status.success(), "fixture git failed");
    }
}
impl Drop for GitFixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
pub(super) fn git_facts(
    host: &mut WorkspaceHost,
    directory: &std::path::Path,
    predicate: impl Fn(&spaceterm_core::repository::DirectoryFacts) -> bool,
) -> spaceterm_core::hierarchy::Inventory {
    let until = Instant::now() + Duration::from_secs(12);
    loop {
        let inventory = workspace_inventory(host);
        if inventory.repositories.as_ref().is_some_and(|snapshot| {
            snapshot
                .directories
                .iter()
                .any(|facts| facts.directory == directory && predicate(facts))
        }) {
            return inventory;
        }
        assert!(
            Instant::now() < until,
            "owning server did not publish Git facts"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn repository_sources_follow_owning_prompts_while_osc7_keeps_live_directory_display() {
    use spaceterm_core::hierarchy::State;
    let git = GitFixture::new();
    let tree = git.0.join("live-worktree");
    git.git(&["worktree", "add", "-b", "feature", tree.to_str().unwrap()]);
    git.git(&[
        "remote",
        "add",
        "origin",
        "https://github.com/owner/example.git",
    ]);
    let mut host = WorkspaceHost::new(host());
    host.prepare_initial_organization().unwrap();
    let before = workspace_inventory(&mut host);
    let pane = before.workspaces[0].tabs[0].root_pane;
    let Reply::Attached { lease } = host.request(
        [1; 32],
        [1; 32],
        Request::SelectPane {
            pane,
            explicit: true,
            size: size(),
            style: None,
        },
    ) else {
        panic!("Root Pane did not start")
    };
    // The fixture disables automatic shell integration. No prompt marker accompanies OSC 7.
    command(
        &mut host,
        1,
        lease,
        &format!(
            "stty -echo; cd '{}'; printf '\\033]7;file://localhost%s\\007' \"$PWD\"; printf '\\033[2J\\033[HOSC7-LIVE\\n'",
            tree.display(),
        ),
    );
    await_text(&mut host, lease, "OSC7-LIVE");
    let current = git_facts(&mut host, &tree, |facts| {
        facts.repository.is_some() && facts.worktrees.is_some()
    });
    let workspace = &current.workspaces[0];
    // An unpinned Workspace is named for its Root Pane's directory, a linked Worktree too.
    assert_eq!(workspace.name, "live-worktree");
    assert_eq!(
        super::repositories::workspace_directory(workspace),
        Some(tree.as_path())
    );
    assert_eq!(workspace.tabs[0].panes[0].confirmed_directory, None);
    assert_eq!(
        current
            .repositories
            .as_ref()
            .unwrap()
            .directories
            .iter()
            .find(|facts| facts.directory == tree)
            .unwrap()
            .repository
            .as_ref()
            .unwrap()
            .pull_request
            .as_ref()
            .unwrap()
            .head_branch
            .as_ref(),
        "feature"
    );
    let mut state = State::empty();
    state.inventory = current;
    let retained = state.envelope();
    assert!(
        retained.shared.inventory.workspaces[0].tabs[0].panes[0]
            .current_directory
            .is_none()
    );
    assert!(
        retained.shared.inventory.workspaces[0].tabs[0].panes[0]
            .presentation
            .is_none()
    );
    let retained_json = serde_json::to_value(&retained).unwrap();
    let pane = &retained_json["shared"]["inventory"]["workspaces"][0]["tabs"][0]["panes"][0];
    for live in ["current_directory", "repository_directory"] {
        assert!(
            pane.get(live).is_none_or(serde_json::Value::is_null),
            "{live}"
        );
    }
    let restored = *serde_json::from_slice::<spaceterm_core::organization::Organization>(
        &serde_json::to_vec(&retained).unwrap(),
    )
    .unwrap()
    .shared;
    assert_eq!(
        restored.inventory.workspaces[0].tabs[0].panes[0].confirmed_directory,
        None
    );
    assert_eq!(
        super::repositories::workspace_directory(&restored.inventory.workspaces[0]),
        Some(
            before.workspaces[0].tabs[0].panes[0]
                .starting_directory
                .as_path()
        )
    );
    // An owning prompt establishes the protected Repository Source Directory.
    command(
        &mut host,
        1,
        lease,
        "printf '\\033]133;A;spaceterm=%s\\007' \"$SPACETERM_PROMPT_OWNER\"; printf '\\033[2J\\033[HOWNED-DIRECTORY\\n'",
    );
    await_text(&mut host, lease, "OWNED-DIRECTORY");
    assert_eq!(
        workspace_inventory(&mut host).workspaces[0].tabs[0].panes[0]
            .confirmed_directory
            .as_ref(),
        Some(&tree)
    );
    for (marker, report) in [
        ("COMMAND-OSC7", "\\033]7;file://localhost%s\\007"),
        (
            "NESTED-SSH",
            "\\033]7;file://localhost%s\\007\\033]133;A;spaceterm=nested-ssh\\007",
        ),
        (
            "NESTED-CONTAINER",
            "\\033]133;C\\007\\033]7;file://localhost%s\\007\\033]133;D;0\\007\\033]133;A;spaceterm=container\\007",
        ),
    ] {
        command(
            &mut host,
            1,
            lease,
            &format!(
                "cd '{}'; printf '{report}' \"$PWD\"; printf '\\033[2J\\033[H{marker}\\n'",
                git.0.display()
            ),
        );
        await_text(&mut host, lease, marker);
        let current = workspace_inventory(&mut host);
        let workspace = &current.workspaces[0];
        assert_eq!(
            workspace.tabs[0].panes[0].presented_directory(),
            git.0.as_path(),
            "ordinary directory display follows {marker}"
        );
        assert_eq!(
            super::repositories::workspace_directory(workspace),
            Some(tree.as_path()),
            "{marker} must not move the Repository Source Directory"
        );
        assert_eq!(
            workspace.tabs[0].panes[0].confirmed_directory.as_ref(),
            Some(&tree)
        );
    }
    // Only the genuine owning-shell prompt moves repository discovery.
    command(
        &mut host,
        1,
        lease,
        "printf '\\033]7;file://localhost%s\\007\\033]133;A;spaceterm=%s\\007' \"$PWD\" \"$SPACETERM_PROMPT_OWNER\"; printf '\\033[2J\\033[HOWNER-MOVED\\n'",
    );
    await_text(&mut host, lease, "OWNER-MOVED");
    let moved = git_facts(&mut host, &git.0, |facts| facts.worktrees.is_some());
    let workspace = &moved.workspaces[0];
    assert_eq!(
        super::repositories::workspace_directory(workspace),
        Some(git.0.as_path())
    );
    assert_eq!(
        workspace.tabs[0].panes[0].confirmed_directory.as_ref(),
        Some(&git.0)
    );
    host.shutdown().unwrap();
}

#[test]
fn count_failure_keeps_current_branch_upstream_pull_request_and_worktree_facts() {
    assert_count_failure_keeps_facts(false);
}

#[test]
fn count_timeout_keeps_current_branch_upstream_pull_request_and_worktree_facts() {
    assert_count_failure_keeps_facts(true);
}

fn assert_count_failure_keeps_facts(timeout: bool) {
    use spaceterm_core::repository::{RepositoryHead, RepositoryReadError};
    let git = GitFixture::new();
    std::fs::write(git.0.join(".gitattributes"), "tracked.txt filter=broken\n").unwrap();
    std::fs::write(git.0.join("tracked.txt"), "before\n").unwrap();
    git.git(&["add", "."]);
    git.git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.invalid",
        "commit",
        "-m",
        "tracked",
    ]);
    git.git(&[
        "remote",
        "add",
        "origin",
        "https://github.com/owner/example.git",
    ]);
    git.git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
    git.git(&["config", "branch.main.remote", "origin"]);
    git.git(&["config", "branch.main.merge", "refs/heads/main"]);
    let mut prototype = host();
    prototype.directory = git.0.clone();
    let mut host = WorkspaceHost::new(prototype);
    create_workspace(&mut host, 1);
    git_facts(&mut host, &git.0, |facts| {
        facts
            .repository
            .as_ref()
            .is_some_and(|repository| repository.counting.is_none() && repository.changes.is_ok())
    });
    // Fail only the expensive change read after a successful earlier publication.
    let filter = if timeout {
        std::fs::write(
            git.0.join(".git/timeout-filter"),
            "sleep 30\necho finished > .git/filter-finished\ncat\n",
        )
        .unwrap();
        "/bin/sh .git/timeout-filter"
    } else {
        "false"
    };
    git.git(&["config", "filter.broken.clean", filter]);
    git.git(&["config", "filter.broken.required", "true"]);
    git.git(&["branch", "-m", "feature"]);
    std::fs::write(git.0.join("tracked.txt"), "after!\n").unwrap();
    let current = git_facts(&mut host, &git.0, |facts| {
        facts.repository.as_ref().is_some_and(|repository| {
            // A count that follows a finished one stays quiet until it ends or runs long.
            repository.head == RepositoryHead::Branch("feature".into())
                && repository.counting.is_none()
                && repository.changes.is_err()
        }) && facts.worktrees.as_ref().is_some_and(|list| {
            list.worktrees[0].head
                == spaceterm_core::repository::WorktreeHead::Branch("feature".into())
        })
    });
    let facts = current
        .repositories
        .as_ref()
        .unwrap()
        .directories
        .iter()
        .find(|facts| facts.directory == git.0)
        .unwrap();
    assert_eq!(facts.failure, None);
    let repository = facts.repository.as_ref().unwrap();
    assert_eq!(
        repository.changes,
        Err(if timeout {
            RepositoryReadError::TimedOut
        } else {
            RepositoryReadError::Unavailable
        })
    );
    assert_eq!(
        repository.upstream.as_ref().unwrap().name.as_ref(),
        "origin/main"
    );
    assert_eq!(
        repository
            .pull_request
            .as_ref()
            .unwrap()
            .head_branch
            .as_ref(),
        "feature"
    );
    assert_eq!(
        facts.worktrees.as_ref().unwrap().worktrees[0].head,
        spaceterm_core::repository::WorktreeHead::Branch("feature".into())
    );
    host.shutdown().unwrap();
    assert!(!git.0.join(".git/filter-finished").exists());
}
#[test]
fn git_reads_publish_external_changes_to_two_clients_and_keep_a_workspace_whose_worktree_is_gone() {
    use spaceterm_core::hierarchy::Mutation;
    use spaceterm_core::repository::{ChangeTotal, RepositoryHead};
    let git = GitFixture::new();
    let tree = git.0.join("linked");
    git.git(&["worktree", "add", "-b", "feature", tree.to_str().unwrap()]);
    let mut prototype = host();
    prototype.directory = tree.clone();
    let mut host = WorkspaceHost::new(prototype);
    let workspace = create_workspace(&mut host, 1);
    let first = git_facts(&mut host, &tree, |facts| {
        facts.repository.as_ref().is_some_and(|repo| {
            repo.head == RepositoryHead::Branch("feature".into()) && repo.counting.is_none()
        }) && facts.worktrees.is_some()
    });
    // Edits outside SpaceTerm change no git directory. Focusing a Pane in the repository reads
    // it again.
    let Reply::Attached { lease } = host.request(
        [1; 32],
        [1; 32],
        Request::SelectPane {
            pane: first.workspaces[0].tabs[0].root_pane,
            explicit: true,
            size: size(),
            style: None,
        },
    ) else {
        panic!("Root Pane did not start")
    };
    let focus = |host: &mut WorkspaceHost| {
        host.request(
            [1; 32],
            [1; 32],
            Request::Focus {
                lease,
                generation: 1,
                target: spaceterm_core::pane::FocusTarget::Terminal,
            },
        );
    };
    let Reply::Inventory {
        inventory: second, ..
    } = host.request([3; 32], [3; 32], Request::Inventory)
    else {
        panic!("second client inventory")
    };
    assert_eq!(
        first
            .repositories
            .as_ref()
            .unwrap()
            .directories
            .iter()
            .find(|facts| facts.directory == tree),
        second
            .repositories
            .as_ref()
            .unwrap()
            .directories
            .iter()
            .find(|facts| facts.directory == tree)
    );
    // Creating another Workspace does not move or stop the first Workspace's Git reads.
    let other = create_workspace(&mut host, 2);
    assert!(matches!(
        host.request(
            [1; 32],
            [1; 32],
            Request::Mutate {
                sequence: 3,
                mutation: Mutation::PinWorkspace {
                    workspace: other,
                    version: 0,
                    directory: Some(git.0.clone())
                }
            }
        ),
        Reply::Outcome(_)
    ));
    std::fs::write(tree.join("external"), "changed externally").unwrap();
    focus(&mut host);
    let changed = git_facts(&mut host, &tree, |facts| {
        facts.repository.as_ref().is_some_and(|repo| {
            repo.changes
                .as_ref()
                .is_ok_and(|changes| changes.total == ChangeTotal::Exact(1))
        })
    });
    assert!(changed.workspaces.iter().any(|w| w.id == workspace));
    // A missing directory is never recreated, and its Workspace stays.
    std::fs::remove_dir_all(&tree).unwrap();
    focus(&mut host);
    let missing = git_facts(&mut host, &git.0, |facts| {
        facts.worktrees.as_ref().is_some_and(|list| {
            list.worktrees
                .iter()
                .any(|record| record.root == tree && record.missing)
        })
    });
    let mut retained = spaceterm_core::hierarchy::State::empty();
    retained.inventory = missing.clone();
    let envelope = retained.envelope();
    let restored = *envelope.shared;
    assert!(restored.inventory.repositories.is_none());
    assert!(
        restored
            .inventory
            .workspaces
            .iter()
            .any(|w| w.id == workspace)
    );
    assert!(!tree.exists());
    assert!(missing.workspaces.iter().any(|w| w.id == workspace));
    host.shutdown().unwrap();
}

#[test]
fn abandoned_core_git_reads_cancel_on_disconnect_and_stop_without_losing_tabs() {
    for stop in [false, true] {
        let git = GitFixture::new();
        std::fs::write(git.0.join(".gitattributes"), "*.txt filter=slow\n").unwrap();
        std::fs::write(git.0.join("tracked.txt"), "before\n").unwrap();
        git.git(&["add", "."]);
        git.git(&[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-m",
            "filter fixture",
        ]);
        let script = git.0.join(".git/slow-filter");
        std::fs::write(
            &script,
            "echo $$ > .git/started\nsleep 30\necho finished > .git/finished\ncat\n",
        )
        .unwrap();
        git.git(&[
            "config",
            "filter.slow.clean",
            &format!("/bin/sh {}", script.display()),
        ]);
        std::fs::write(git.0.join("tracked.txt"), "after!\n").unwrap();
        let mut prototype = host();
        prototype.directory = git.0.clone();
        let mut host = WorkspaceHost::new(prototype);
        let workspace = create_workspace(&mut host, 1);
        let until = Instant::now() + Duration::from_secs(8);
        while !git.0.join(".git/started").exists() {
            workspace_inventory(&mut host);
            assert!(Instant::now() < until, "filter never started");
            std::thread::sleep(Duration::from_millis(20));
        }
        let started = Instant::now();
        if stop {
            host.shutdown().unwrap();
        } else {
            host.disconnected([2; 32]);
        }
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "abandoned read reached its deadline instead of cancelling"
        );
        let current = workspace_inventory(&mut host);
        assert_eq!(current.workspaces[0].id, workspace);
        assert_eq!(current.workspaces[0].tabs.len(), 1);
        assert!(!git.0.join(".git/finished").exists());
        host.shutdown().unwrap();
    }
}

#[test]
fn worktree_write_retries_resolve_the_original_and_never_recreate_removed_state() {
    use spaceterm_core::{
        hierarchy::{Mutation, Outcome},
        worktree::{Branch, BranchName, Operation},
    };
    let git = GitFixture::new();
    let mut prototype = host();
    prototype.directory = git.0.clone();
    let mut host = WorkspaceHost::new(prototype);
    let workspace = create_workspace(&mut host, 1);
    let tree = git.0.join("created");
    let mutation = Mutation::Worktree(Operation::Create {
        control: spaceterm_core::hierarchy::CreateControl::Creator,
        workspace,
        root: git.0.clone(),
        path: tree.clone(),
        branch: Branch::New {
            name: "created".into(),
            base: BranchName::Local("main".into()),
        },
    });
    let until = Instant::now() + Duration::from_secs(12);
    let result = loop {
        match host.request(
            [1; 32],
            [1; 32],
            Request::Mutate {
                sequence: 2,
                mutation: mutation.clone(),
            },
        ) {
            Reply::MutationPending => {}
            Reply::Outcome(outcome) => break outcome,
            reply => panic!("unexpected reply: {reply:?}"),
        }
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(
        matches!(result.outcome, Outcome::Accepted { .. }),
        "{result:?}"
    );
    git.git(&["worktree", "remove", tree.to_str().unwrap()]);
    assert!(
        matches!(host.request([1;32], [2;32], Request::Mutate {sequence: 2, mutation}), Reply::Outcome(outcome) if outcome == result)
    );
    assert!(!tree.exists());
    host.shutdown().unwrap();
}

pub(super) fn finish_write(
    host: &mut WorkspaceHost,
    sequence: u64,
    operation: spaceterm_core::worktree::Operation,
) -> spaceterm_core::hierarchy::Outcome {
    let until = Instant::now() + Duration::from_secs(12);
    loop {
        match host.request(
            [1; 32],
            [1; 32],
            Request::Mutate {
                sequence,
                mutation: spaceterm_core::hierarchy::Mutation::Worktree(operation.clone()),
            },
        ) {
            Reply::MutationPending => {}
            Reply::Outcome(result) => return result.outcome,
            other => panic!("unexpected write reply: {other:?}"),
        }
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(20));
    }
}
pub(super) fn review_removal(
    host: &mut WorkspaceHost,
    root: &std::path::Path,
    path: &std::path::Path,
) -> spaceterm_core::worktree::Removal {
    match read_worktree(
        host,
        spaceterm_core::worktree::Read::CheckRemoval {
            root: root.to_owned(),
            path: path.to_owned(),
        },
    ) {
        Ok(spaceterm_core::worktree::ReadReply::Removal(review)) => review,
        other => panic!("unexpected removal review: {other:?}"),
    }
}
/// Runs a Worktree read for the client `[1; 32]` and waits for its reply.
pub(super) fn read_worktree(
    host: &mut WorkspaceHost,
    read: spaceterm_core::worktree::Read,
) -> Result<spaceterm_core::worktree::ReadReply, spaceterm_core::worktree::Error> {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
    let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    match super::tests::read(host, [1; 32], id, HostRead::Worktree(read)) {
        Ok(spaceterm_core::protocol::ReplyBody::Worktree(result)) => result,
        other => panic!("unexpected Worktree read reply: {other:?}"),
    }
}
#[test]
fn removal_revalidates_other_workspace_sessions_and_kills_the_workspaces_pinned_in_it() {
    use spaceterm_core::{
        hierarchy::Outcome,
        worktree::{Error, Operation},
    };
    let git = GitFixture::new();
    let tree = git.0.join("linked");
    git.git(&["worktree", "add", "-b", "linked", tree.to_str().unwrap()]);
    let mut prototype = host();
    prototype.directory = tree.clone();
    let mut host = WorkspaceHost::new(prototype);
    // Two Workspaces pinned at and inside the Worktree, and one whose shell only sits in it.
    let pinned = [
        create_workspace(&mut host, 1),
        create_workspace(&mut host, 2),
    ];
    let unpinned = create_workspace(&mut host, 3);
    std::fs::create_dir(tree.join("src")).unwrap();
    pin_workspace(&mut host, 4, pinned[0], &tree);
    pin_workspace(&mut host, 5, pinned[1], &tree.join("src"));
    git_facts(&mut host, &tree, |facts| facts.worktrees.is_some());
    let review = review_removal(&mut host, &git.0, &tree);
    assert_eq!(review.tabs.len(), 2);
    let pane = review.tabs[1].panes[0].id;
    let Reply::Attached { lease } = host.request(
        [1; 32],
        [3; 32],
        Request::SelectPane {
            pane,
            explicit: true,
            size: size(),
            style: None,
        },
    ) else {
        panic!("start other client's Pane")
    };
    command(
        &mut host,
        3,
        lease,
        "printf '\\nunattached-work\\n'; sleep 30\n",
    );
    await_text(&mut host, lease, "unattached-work");
    assert!(matches!(
        host.request(
            [3; 32],
            [4; 32],
            Request::SelectPane {
                pane,
                explicit: true,
                size: size(),
                style: None,
            }
        ),
        Reply::Attached { .. }
    ));
    let operation = Operation::Remove {
        root: git.0.clone(),
        path: tree.clone(),
        boot: review.boot,
        confirmation: review.confirmation,
    };
    assert_eq!(
        finish_write(&mut host, 6, operation),
        Outcome::WorktreeFailed(Error::Changed)
    );
    assert!(tree.exists());
    let review = review_removal(&mut host, &git.0, &tree);
    assert_eq!(
        review
            .tabs
            .iter()
            .flat_map(|t| &t.panes)
            .filter(|p| p.session.is_some())
            .count(),
        1
    );
    let operation = Operation::Remove {
        root: git.0.clone(),
        path: tree.clone(),
        boot: review.boot,
        confirmation: review.confirmation,
    };
    assert!(matches!(
        finish_write(&mut host, 7, operation),
        Outcome::Accepted { .. }
    ));
    assert!(!tree.exists());
    assert!(
        workspace_inventory(&mut host)
            .close
            .unwrap()
            .sessions
            .iter()
            .all(|p| p.session.is_none())
    );
    let inventory = workspace_inventory(&mut host);
    let survivors: Vec<_> = inventory
        .workspaces
        .iter()
        .map(|w| (w.id, w.pinned_directory.as_deref()))
        .collect();
    // The unpinned Workspace stays. A Workspace the Core adopted for the Main Worktree, if its
    // reads completed before the removal, stays too.
    assert_eq!(survivors[0], (unpinned, None), "{survivors:?}");
    assert!(
        survivors[1..]
            .iter()
            .all(|(_, pin)| *pin == Some(git.0.as_path())),
        "{survivors:?}"
    );
    host.shutdown().unwrap();
}

/// Pins `workspace` to `directory` as client `[1; 32]`'s edit `sequence`.
fn pin_workspace(
    host: &mut WorkspaceHost,
    sequence: u64,
    workspace: [u8; 32],
    directory: &std::path::Path,
) {
    let version = workspace_inventory(host)
        .workspaces
        .iter()
        .find(|w| w.id == workspace)
        .unwrap()
        .pin_version;
    let reply = host.request(
        [1; 32],
        [1; 32],
        Request::Mutate {
            sequence,
            mutation: spaceterm_core::hierarchy::Mutation::PinWorkspace {
                workspace,
                version,
                directory: Some(directory.to_owned()),
            },
        },
    );
    assert!(
        matches!(&reply, Reply::Outcome(record) if matches!(record.outcome, spaceterm_core::hierarchy::Outcome::Accepted { .. })),
        "{reply:?}"
    );
}
#[test]
fn replaced_worktree_and_main_worktree_are_preserved_after_confirmation() {
    use spaceterm_core::{
        hierarchy::Outcome,
        worktree::{Error, Operation, Read},
    };
    let git = GitFixture::new();
    let tree = git.0.join("linked");
    git.git(&["worktree", "add", "-b", "linked", tree.to_str().unwrap()]);
    let mut prototype = host();
    prototype.directory = git.0.clone();
    let mut host = WorkspaceHost::new(prototype);
    create_workspace(&mut host, 1);
    assert!(matches!(
        read_worktree(
            &mut host,
            Read::CheckRemoval {
                root: git.0.clone(),
                path: git.0.clone()
            }
        ),
        Err(Error::Main)
    ));
    let review = review_removal(&mut host, &git.0, &tree);
    git.git(&["worktree", "remove", tree.to_str().unwrap()]);
    git.git(&["worktree", "add", tree.to_str().unwrap(), "linked"]);
    assert_eq!(
        finish_write(
            &mut host,
            2,
            Operation::Remove {
                root: git.0.clone(),
                path: tree.clone(),
                boot: review.boot,
                confirmation: review.confirmation
            }
        ),
        Outcome::WorktreeFailed(Error::Changed)
    );
    assert!(tree.exists());
    host.shutdown().unwrap();
}

#[test]
fn worktree_location_refuses_an_unwritable_folder_without_changing_settings() {
    use spaceterm_core::{
        hierarchy::Outcome,
        worktree::{
            Error, Operation, Read, ReadReply, Settings, path_template::WorktreePathTemplateError,
        },
    };
    use std::os::unix::fs::{PermissionsExt, symlink};

    let fixture = GitFixture::new();
    let folder = fixture.0.join("read-only");
    std::fs::create_dir(&folder).unwrap();
    let alias = fixture.0.join("alias");
    symlink(&folder, &alias).unwrap();
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o500)).unwrap();
    let mut host = WorkspaceHost::new(host());
    let result = finish_write(
        &mut host,
        1,
        Operation::SetLocation {
            version: 0,
            template: format!("{}/missing/{{repository}}/{{branch}}", alias.display()),
        },
    );
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(
        matches!(
            result,
            Outcome::WorktreeFailed(Error::Template(WorktreePathTemplateError::NotWritable))
        ),
        "a read-only ancestor on the owning server must reject the edit: {result:?}"
    );
    assert!(matches!(
        read_worktree(&mut host, Read::Settings),
        Ok(ReadReply::Settings(saved)) if saved == Settings::default()
    ));
    assert!(!folder.join("missing").exists());
    host.shutdown().unwrap();
}

#[test]
fn worktree_location_refuses_a_file_in_the_folder_prefix() {
    use spaceterm_core::{
        hierarchy::Outcome,
        worktree::{Error, Operation, path_template::WorktreePathTemplateError},
    };
    let fixture = GitFixture::new();
    let file = fixture.0.join("file");
    std::fs::write(&file, b"keep").unwrap();
    let mut host = WorkspaceHost::new(host());
    let result = finish_write(
        &mut host,
        1,
        Operation::SetLocation {
            version: 0,
            template: format!("{}/{{branch}}", file.display()),
        },
    );
    assert!(
        matches!(
            result,
            Outcome::WorktreeFailed(Error::Template(WorktreePathTemplateError::NotWritable))
        ),
        "a file cannot contain new Worktree folders: {result:?}"
    );
    assert_eq!(std::fs::read(file).unwrap(), b"keep");
    host.shutdown().unwrap();
}

#[test]
fn worktree_location_draft_validation_returns_typed_errors_without_saving_or_creating_folders() {
    use spaceterm_core::worktree::{
        Error, Read, ReadReply, Settings, path_template::WorktreePathTemplateError::*,
    };
    let fixture = GitFixture::new();
    let mut host = WorkspaceHost::new(host());
    for (template, expected) in [
        ("", Empty),
        ("~/worktrees/{unknown}", UnknownPlaceholder),
        ("~/worktrees/{repository}", MissingBranch),
        ("relative/{branch}", NotAbsolute),
        ("~/{branch}}", UnknownPlaceholder),
        ("~/\0/{branch}", InvalidCharacter),
    ] {
        assert!(
            matches!(
                read_worktree(&mut host, Read::ValidateLocationTemplate { template: template.into() }),
                Err(Error::Template(actual)) if actual == expected
            ),
            "incorrect validation for {template:?}"
        );
    }
    let folder = fixture.0.join("not-created");
    assert!(matches!(
        read_worktree(
            &mut host,
            Read::ValidateLocationTemplate {
                template: format!("{}/{{repository}}/{{branch}}", folder.display()),
            }
        ),
        Ok(ReadReply::LocationTemplate)
    ));
    assert!(!folder.exists());
    assert!(matches!(
        read_worktree(&mut host, Read::Settings),
        Ok(ReadReply::Settings(saved)) if saved == Settings::default()
    ));
    host.shutdown().unwrap();
}

#[test]
fn worktree_location_concurrent_clients_reload_the_authoritative_value_after_a_conflict() {
    use spaceterm_core::{
        hierarchy::{Mutation, Outcome},
        worktree::{Error, Operation, Read, ReadReply},
    };
    let fixture = GitFixture::new();
    let mut host = WorkspaceHost::new(host());
    let Ok(ReadReply::Settings(original)) = read_worktree(&mut host, Read::Settings) else {
        panic!("initial settings unavailable")
    };
    let template = format!("{}/authoritative/{{branch}}", fixture.0.display());
    assert!(matches!(
        finish_write(
            &mut host,
            1,
            Operation::SetLocation {
                version: original.version,
                template: template.clone(),
            }
        ),
        Outcome::Accepted { .. }
    ));
    // The other device submits the version it originally read, even if its draft is invalid.
    let Reply::Outcome(result) = host.request(
        [3; 32],
        [3; 32],
        Request::Mutate {
            sequence: 1,
            mutation: Mutation::Worktree(Operation::SetLocation {
                version: original.version,
                template: "invalid stale draft".into(),
            }),
        },
    ) else {
        panic!("conflicting edit did not resolve")
    };
    assert_eq!(result.outcome, Outcome::WorktreeFailed(Error::Changed));
    assert!(matches!(
        read_worktree(&mut host, Read::Settings),
        Ok(ReadReply::Settings(saved)) if saved.template == template && saved.version == original.version + 1
    ));
    host.shutdown().unwrap();
}

#[test]
fn machine_facts_read_the_owning_hosts_metadata_without_a_workspace_or_git_context() {
    use spaceterm_core::worktree::{Read, ReadReply};
    let expected_machine =
        crate::platform::launch_host::terminal_machine(std::path::Path::new("/"));
    let mut host = WorkspaceHost::new(host());
    assert!(workspace_inventory(&mut host).workspaces.is_empty());
    let reply = read_worktree(&mut host, Read::MachineFacts);
    let Ok(ReadReply::MachineFacts(facts)) = reply else {
        panic!("owning-server facts unavailable without a Workspace: {reply:?}")
    };
    assert_eq!(facts.machine, expected_machine.hostname().unwrap());
    #[cfg(target_os = "macos")]
    assert_eq!(facts.operating_system, "macOS");
    #[cfg(target_os = "linux")]
    assert_eq!(facts.operating_system, "Linux");
    assert_eq!(facts.version, env!("SPACETERM_VERSION"));
    assert!(workspace_inventory(&mut host).workspaces.is_empty());
    host.shutdown().unwrap();
}

#[test]
fn git_settings_read_the_owning_machines_tools_without_a_workspace() {
    use spaceterm_core::{
        repository::GitToolStatus,
        worktree::{Read, ReadReply},
    };
    let mut host = WorkspaceHost::new(host());
    assert!(workspace_inventory(&mut host).workspaces.is_empty());
    let reply = read_worktree(&mut host, Read::Git);
    assert!(
        matches!(reply, Ok(ReadReply::Git(GitToolStatus::Ready(_)))),
        "the fixture host's Git must be readable without a repository: {reply:?}"
    );
    assert!(workspace_inventory(&mut host).workspaces.is_empty());
    host.shutdown().unwrap();
}

#[test]
fn worktree_location_uses_machine_defaults_and_validates_explicit_edits() {
    use spaceterm_core::{
        hierarchy::Outcome,
        worktree::{Error, Operation, Read, ReadReply},
    };
    let mut host = WorkspaceHost::new(host());
    assert!(matches!(
        read_worktree(&mut host, Read::Settings),
        Ok(ReadReply::Settings(settings))
            if settings == spaceterm_core::worktree::Settings::default()
    ));
    assert_eq!(
        finish_write(
            &mut host,
            1,
            Operation::SetLocation {
                version: 0,
                template: "~/missing-placeholder".into()
            }
        ),
        Outcome::WorktreeFailed(Error::Template(
            spaceterm_core::worktree::path_template::WorktreePathTemplateError::MissingBranch
        ))
    );
    assert!(matches!(
        finish_write(
            &mut host,
            2,
            Operation::SetLocation {
                version: 0,
                template: "~/second/{branch}".into()
            }
        ),
        Outcome::Accepted { .. }
    ));
    assert_eq!(
        finish_write(
            &mut host,
            3,
            Operation::SetLocation {
                version: 0,
                template: "~/stale/{branch}".into()
            }
        ),
        Outcome::WorktreeFailed(Error::Changed)
    );
    assert!(
        matches!(read_worktree(&mut host, Read::Settings),Ok(ReadReply::Settings(s)) if s.template=="~/second/{branch}" && s.version==1)
    );
    host.shutdown().unwrap();
}

#[test]
fn machine_removal_reviews_linked_pins_in_unattached_workspaces_and_rechecks_missing_locations() {
    use spaceterm_core::{
        hierarchy::{Mutation, Outcome},
        worktree::{Error, Operation},
    };
    let git = GitFixture::new();
    let tree = git.0.join("linked");
    git.git(&["worktree", "add", "-b", "linked", tree.to_str().unwrap()]);
    let mut prototype = host();
    prototype.directory = git.0.clone();
    let mut host = WorkspaceHost::new(prototype);
    let workspace = create_workspace(&mut host, 1);
    let other = create_workspace(&mut host, 2);
    let alias = git.0.join("pin-alias");
    std::os::unix::fs::symlink(&tree, &alias).unwrap();
    host.request(
        [1; 32],
        [1; 32],
        Request::Mutate {
            sequence: 3,
            mutation: Mutation::PinWorkspace {
                workspace: other,
                version: 0,
                directory: Some(alias),
            },
        },
    );
    git_facts(&mut host, &git.0, |facts| facts.worktrees.is_some());
    // The Workspace pinned inside the Worktree through a link is reviewed for closing.
    let review = review_removal(&mut host, &git.0, &tree);
    assert!(!review.tabs.is_empty());
    assert!(review.tabs.iter().all(|tab| tab.workspace == other));
    host.request(
        [1; 32],
        [1; 32],
        Request::Mutate {
            sequence: 4,
            mutation: Mutation::PinWorkspace {
                workspace: other,
                version: 1,
                directory: None,
            },
        },
    );
    let review = review_removal(&mut host, &git.0, &tree);
    assert!(review.tabs.is_empty(), "an unpinned Workspace stays open");
    std::fs::remove_dir_all(&tree).unwrap();
    assert!(matches!(
        finish_write(
            &mut host,
            5,
            Operation::Remove {
                root: git.0.clone(),
                path: tree.clone(),
                boot: review.boot,
                confirmation: review.confirmation
            }
        ),
        Outcome::WorktreeFailed(_)
    ));
    let review = review_removal(&mut host, &git.0, &tree);
    assert!(!review.changes);
    // A directory appearing after a missing-target confirmation receives no destructive authority.
    std::fs::create_dir(&tree).unwrap();
    std::fs::write(tree.join("keep"), "replacement").unwrap();
    assert_eq!(
        finish_write(
            &mut host,
            6,
            Operation::Remove {
                root: git.0.clone(),
                path: tree.clone(),
                boot: review.boot,
                confirmation: review.confirmation
            }
        ),
        Outcome::WorktreeFailed(Error::Changed)
    );
    assert_eq!(std::fs::read(tree.join("keep")).unwrap(), b"replacement");
    std::fs::remove_dir_all(&tree).unwrap();
    let review = review_removal(&mut host, &git.0, &tree);
    std::os::unix::fs::symlink(git.0.join("absent-target"), &tree).unwrap();
    assert_eq!(
        finish_write(
            &mut host,
            7,
            Operation::Remove {
                root: git.0.clone(),
                path: tree.clone(),
                boot: review.boot,
                confirmation: review.confirmation
            }
        ),
        Outcome::WorktreeFailed(Error::Changed)
    );
    assert_eq!(
        std::fs::read_link(&tree).unwrap(),
        git.0.join("absent-target")
    );

    assert!(
        workspace_inventory(&mut host)
            .workspaces
            .iter()
            .any(|w| w.id == workspace)
    );
    host.shutdown().unwrap();
}

#[test]
fn a_created_worktree_gets_a_workspace_pinned_to_gits_physical_directory_in_a_group() {
    use spaceterm_core::{
        hierarchy::Outcome,
        worktree::{Branch, BranchName, Operation},
    };
    let git = GitFixture::new();
    let alias = git.0.join("alias");
    let actual = git.0.join("actual");
    std::fs::create_dir(&actual).unwrap();
    std::os::unix::fs::symlink(&actual, &alias).unwrap();
    let mut prototype = host();
    prototype.directory = git.0.clone();
    let mut host = WorkspaceHost::new(prototype);
    let workspace = create_workspace(&mut host, 1);
    let result = finish_write(
        &mut host,
        2,
        Operation::Create {
            control: spaceterm_core::hierarchy::CreateControl::Creator,
            workspace,
            root: git.0.clone(),
            path: alias.join("created"),
            branch: Branch::New {
                name: "physical".into(),
                base: BranchName::Local("main".into()),
            },
        },
    );
    let Outcome::Accepted { target } = result else {
        panic!("creation through alias: {result:?}")
    };
    let inventory = workspace_inventory(&mut host);
    let [source, created] = inventory.workspaces.as_slice() else {
        panic!("the Worktree has its own Workspace")
    };
    assert_eq!(created.id, target);
    let physical = actual.join("created");
    assert_eq!(created.pinned_directory.as_ref(), Some(&physical));
    assert_eq!(created.tabs[0].panes[0].starting_directory, physical);
    assert_eq!(created.name, "created");
    let group = source.group.as_ref().expect("the source forms a Group");
    assert_eq!(created.group.as_ref(), Some(group));
    assert_eq!(
        Some(group.name.as_str()),
        git.0.file_name().and_then(|n| n.to_str())
    );
    host.shutdown().unwrap();
}

/// Waits until the owning server publishes an inventory that satisfies `predicate`.
fn await_inventory(
    host: &mut WorkspaceHost,
    predicate: impl Fn(&spaceterm_core::hierarchy::Inventory) -> bool,
) -> spaceterm_core::hierarchy::Inventory {
    let until = Instant::now() + Duration::from_secs(12);
    loop {
        let inventory = workspace_inventory(host);
        if predicate(&inventory) {
            return inventory;
        }
        assert!(Instant::now() < until, "the inventory never settled");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_worktree_git_made_outside_spaceterm_gets_its_own_workspace_in_the_repositorys_group() {
    let git = GitFixture::new();
    let mut prototype = host();
    prototype.directory = git.0.clone();
    let mut host = WorkspaceHost::new(prototype);
    let main = create_workspace(&mut host, 1);
    pin_workspace(&mut host, 2, main, &git.0);
    git_facts(&mut host, &git.0, |facts| {
        facts.failure.is_none() && facts.worktrees.is_some()
    });
    // Outside the default Worktree location, as any tool may put it.
    let elsewhere = git.0.join("elsewhere").join("feature");
    git.git(&[
        "worktree",
        "add",
        "-b",
        "feature",
        elsewhere.to_str().unwrap(),
    ]);
    let inventory = await_inventory(&mut host, |inventory| inventory.workspaces.len() == 2);
    let [source, adopted] = inventory.workspaces.as_slice() else {
        panic!("the Worktree has its own Workspace")
    };
    assert_eq!(source.id, main);
    assert_eq!(adopted.pinned_directory.as_ref(), Some(&elsewhere));
    assert_eq!(adopted.tabs.len(), 1);
    assert_eq!(adopted.tabs[0].panes.len(), 1);
    assert_eq!(adopted.tabs[0].panes[0].starting_directory, elsewhere);
    assert_eq!(adopted.name, "feature");
    let group = source.group.as_ref().expect("the source forms a Group");
    assert_eq!(adopted.group.as_ref(), Some(group));

    // git removing the Worktree keeps its Workspace, and making it again adopts nothing more.
    git.git(&["worktree", "remove", elsewhere.to_str().unwrap()]);
    git_facts(&mut host, &git.0, |facts| {
        facts
            .worktrees
            .as_ref()
            .is_some_and(|list| list.worktrees.len() == 1)
    });
    git.git(&["worktree", "add", elsewhere.to_str().unwrap(), "feature"]);
    git_facts(&mut host, &git.0, |facts| {
        facts
            .worktrees
            .as_ref()
            .is_some_and(|list| list.worktrees.len() == 2)
    });
    let after = await_inventory(&mut host, |inventory| inventory.workspaces.len() >= 2);
    assert_eq!(
        after.workspaces.iter().map(|w| w.id).collect::<Vec<_>>(),
        [main, adopted.id]
    );
    host.shutdown().unwrap();
}

#[test]
fn deleting_a_linked_checkout_outside_git_is_read_without_another_trigger() {
    let git = GitFixture::new();
    // Outside the Main Worktree, whose own reads would otherwise notice it.
    let outside = GitFixture(git.0.with_extension("outside"));
    std::fs::create_dir(&outside.0).unwrap();
    let tree = outside.0.join("linked");
    git.git(&["worktree", "add", "-b", "linked", tree.to_str().unwrap()]);
    let mut prototype = host();
    prototype.directory = git.0.clone();
    let mut host = WorkspaceHost::new(prototype);
    let main = create_workspace(&mut host, 1);
    pin_workspace(&mut host, 2, main, &git.0);
    // Adoption gives the linked Worktree its Workspace, whose pin git then reads.
    git_facts(&mut host, &tree, |facts| {
        facts.failure.is_none() && facts.worktrees.is_some()
    });
    // Reads settle, then no Pane is focused and no git directory changes.
    std::thread::sleep(Duration::from_secs(3));
    let _ = workspace_inventory(&mut host);
    std::thread::sleep(Duration::from_secs(3));
    let missing = |host: &mut WorkspaceHost| {
        git_facts(host, &git.0, |facts| {
            facts.worktrees.as_ref().is_some_and(|list| {
                list.worktrees
                    .iter()
                    .any(|record| record.root == tree && record.missing)
            })
        })
    };
    std::fs::remove_dir_all(&tree).unwrap();
    missing(&mut host);
    git_facts(&mut host, &tree, |facts| {
        facts.failure == Some(spaceterm_core::repository::RepositoryReadError::DirectoryMissing)
    });
    // Made again at the same path, then deleted again: the new checkout is watched afresh.
    git.git(&["worktree", "add", "-f", tree.to_str().unwrap(), "linked"]);
    git_facts(&mut host, &tree, |facts| {
        facts.failure.is_none() && facts.worktrees.is_some()
    });
    std::thread::sleep(Duration::from_secs(3));
    let _ = workspace_inventory(&mut host);
    std::thread::sleep(Duration::from_secs(3));
    std::fs::remove_dir_all(&tree).unwrap();
    missing(&mut host);
    host.shutdown().unwrap();
}

#[test]
fn deleting_a_pinned_directory_outside_git_is_read_without_another_trigger() {
    let git = GitFixture::new();
    let pinned = git.0.join("docs");
    std::fs::create_dir(&pinned).unwrap();
    let mut prototype = host();
    prototype.directory = git.0.clone();
    let mut host = WorkspaceHost::new(prototype);
    let workspace = create_workspace(&mut host, 1);
    pin_workspace(&mut host, 2, workspace, &pinned);
    git_facts(&mut host, &pinned, |facts| facts.failure.is_none());
    // Reads settle, then no Pane is focused and no git directory changes.
    std::thread::sleep(Duration::from_secs(3));
    let _ = workspace_inventory(&mut host);
    std::thread::sleep(Duration::from_secs(3));
    std::fs::remove_dir(&pinned).unwrap();
    git_facts(&mut host, &pinned, |facts| {
        facts.failure == Some(spaceterm_core::repository::RepositoryReadError::DirectoryMissing)
    });
    host.shutdown().unwrap();
}

#[test]
fn creations_git_refuses_should_answer_why_without_creating_anything() {
    use spaceterm_core::{
        hierarchy::Outcome,
        worktree::{Branch, BranchName, Error, Operation},
    };
    let git = GitFixture::new();
    let mut prototype = host();
    prototype.directory = git.0.clone();
    let mut host = WorkspaceHost::new(prototype);
    let workspace = create_workspace(&mut host, 1);
    let refusals = [
        (
            Branch::New {
                name: "main".into(),
                base: BranchName::Local("main".into()),
            },
            Error::BranchExists,
        ),
        (
            Branch::Existing {
                name: "main".into(),
            },
            Error::BranchCheckedOut,
        ),
        (
            Branch::New {
                name: "topic".into(),
                base: BranchName::Local("gone".into()),
            },
            Error::BranchMissing,
        ),
        (
            Branch::New {
                name: "a..b".into(),
                base: BranchName::Local("main".into()),
            },
            Error::InvalidName,
        ),
    ];

    let answers: Vec<_> = refusals
        .iter()
        .zip(2..)
        .map(|((branch, _), sequence)| {
            finish_write(
                &mut host,
                sequence,
                Operation::Create {
                    control: spaceterm_core::hierarchy::CreateControl::Creator,
                    workspace,
                    root: git.0.clone(),
                    path: git.0.join("refused"),
                    branch: branch.clone(),
                },
            )
        })
        .collect();

    assert_eq!(
        answers,
        refusals
            .iter()
            .map(|(_, error)| Outcome::WorktreeFailed(*error))
            .collect::<Vec<_>>()
    );
    assert!(!git.0.join("refused").exists());
    host.shutdown().unwrap();
}

#[test]
fn an_idle_core_with_a_visible_pane_and_a_repository_subscriber_wakes_and_sends_nothing() {
    use spaceterm_core::connection::outbox::Outbox;
    use spaceterm_core::protocol::{RawFrame, frame::Assembler};
    use std::sync::atomic::{AtomicUsize, Ordering};
    let counter = |count: &Arc<AtomicUsize>| -> super::dispatch::SessionNotifiers {
        let count = Arc::clone(count);
        Arc::new(move |_| {
            let count = Arc::clone(&count);
            Arc::new(move || {
                count.fetch_add(1, Ordering::SeqCst);
            })
        })
    };
    let sent = |outbox: &Outbox| {
        let mut assembler = Assembler::default();
        let mut messages = 0;
        while let Some((frame, _)) = outbox.next_frame() {
            if assembler
                .core(RawFrame::parse(&frame).unwrap())
                .unwrap()
                .is_some()
            {
                messages += 1;
            }
        }
        messages
    };
    let git = GitFixture::new();
    let mut prototype = host();
    prototype.directory = git.0.clone();
    let mut host = WorkspaceHost::new(prototype);
    // The host's wake, and the bell its Terminal Sessions ring when they have news.
    let wakes = Arc::new(AtomicUsize::new(0));
    let rings = Arc::new(AtomicUsize::new(0));
    let wake = {
        let wakes = Arc::clone(&wakes);
        move || {
            wakes.fetch_add(1, Ordering::SeqCst);
        }
    };
    HostCommands::ticker(&mut host, Arc::new(wake));
    HostCommands::set_notifier(&mut host, counter(&rings));
    host.prepare_initial_organization().unwrap();
    let outbox = Outbox::new(Arc::new(|| {}), spaceterm_core::protocol::version::WORK);
    HostCommands::connected(&mut host, [1; 32], [1; 32], &outbox);
    let pane = workspace_inventory(&mut host).workspaces[0].tabs[0].root_pane;
    let Reply::Attached { lease } = host.request(
        [1; 32],
        [1; 32],
        Request::SelectPane {
            pane,
            explicit: true,
            size: size(),
            style: None,
        },
    ) else {
        panic!("Root Pane did not start")
    };
    HostCommands::view(&mut host, &lease, true, 60);
    git_facts(&mut host, &git.0, |facts| {
        facts.worktrees.is_some()
            && facts.repository.as_ref().is_some_and(|repository| {
                repository.counting.is_none() && repository.changes.is_ok()
            })
    });
    // Let the shell print its prompt and the read that follows a new watch by 2 s finish,
    // ticking whenever the host is woken, as the host's loop does.
    let until = Instant::now() + Duration::from_secs(30);
    loop {
        let before = wakes.load(Ordering::SeqCst) + rings.load(Ordering::SeqCst);
        HostCommands::tick(&mut host, Instant::now());
        std::thread::sleep(Duration::from_secs(5));
        if wakes.load(Ordering::SeqCst) + rings.load(Ordering::SeqCst) == before {
            break;
        }
        assert!(Instant::now() < until, "the server never became idle");
    }
    sent(&outbox);
    assert_eq!(
        HostCommands::tick(&mut host, Instant::now()),
        None,
        "an idle server has no timed work"
    );
    sent(&outbox);
    let (wakes_before, rings_before) = (wakes.load(Ordering::SeqCst), rings.load(Ordering::SeqCst));
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(
        wakes.load(Ordering::SeqCst),
        wakes_before,
        "nothing woke the host"
    );
    assert_eq!(
        rings.load(Ordering::SeqCst),
        rings_before,
        "no Terminal Session rang"
    );
    assert_eq!(sent(&outbox), 0, "nothing was pushed");
    // Even a tick nobody asked for finds nothing to read, publish or schedule.
    assert_eq!(HostCommands::tick(&mut host, Instant::now()), None);
    assert_eq!(
        sent(&outbox),
        0,
        "an unchanged repository publishes nothing"
    );
    host.shutdown().unwrap();
}
