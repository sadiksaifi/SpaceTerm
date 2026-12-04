//! Real owning-host Git reads through two authenticated clients.
#[path = "support/lifecycle.rs"]
#[expect(
    dead_code,
    reason = "Git reads start no terminal programs and claim no Panes."
)]
mod lifecycle;
use spaceterm_core::{
    MachineConnection,
    hierarchy::{CloseTarget, Mutation},
    protocol::Operation,
    repository::{ChangeTotal, DirectoryFacts, RepositoryHead},
};
use std::error::Error;
#[path = "support/repository.rs"]
mod repository;
#[expect(
    dead_code,
    reason = "Git reads use only requests on the shared connection."
)]
mod support;
use repository::*;
fn main() -> Result<(), Box<dyn Error>> {
    let major = spaceterm_core::protocol::MAJOR;
    let a = MachineConnection::for_development_client("repository-smoke-a")?;
    let b = MachineConnection::for_development_client("repository-smoke-b")?;
    lifecycle::require_idle(&a)?;
    a.setup()?;
    b.setup()?;
    let mut core = lifecycle::Core::start()?;
    let repository = Repository::new()?;
    let first = connect(&a)?;
    let second = connect(&b)?;
    let workspace = mutate(
        &first,
        Mutation::CreateWorkspace {
            name: "Repository reads smoke".into(),
            directory: None,
            group: None,
            control: spaceterm_core::hierarchy::CreateControl::Creator,
        },
    )?;
    mutate(
        &first,
        Mutation::PinWorkspace {
            workspace,
            version: 0,
            directory: Some(repository.0.clone()),
        },
    )?;
    let tab = mutate(
        &first,
        Mutation::CreateTab {
            workspace,
            source: None,
            position: None,
            control: spaceterm_core::hierarchy::CreateControl::Creator,
        },
    )?;
    // The server may publish the Worktree listing after the head.
    let initial = await_facts(&second, &repository.0, |f| {
        f.repository
            .as_ref()
            .is_some_and(|r| r.head == RepositoryHead::Branch("main".into()))
            && f.worktrees.is_some()
    })?;
    assert!(
        initial
            .workspaces
            .iter()
            .find(|w| w.id == workspace)
            .ok_or("Workspace")?
            .tabs
            .iter()
            .any(|t| t.id == tab)
    );
    let query = initial
        .repositories
        .as_ref()
        .and_then(|s| s.directories.iter().find(|f| f.directory == repository.0))
        .and_then(|f| f.repository.as_ref())
        .and_then(|r| r.pull_request.as_ref())
        .ok_or("parsed Pull Request target")?;
    assert_eq!(
        (
            &*query.repository.host,
            &*query.repository.owner,
            &*query.repository.name
        ),
        ("github.com", "example", "repository")
    );
    let inactive = mutate(
        &second,
        Mutation::CreateWorkspace {
            name: "Other active work".into(),
            directory: None,
            group: None,
            control: spaceterm_core::hierarchy::CreateControl::Creator,
        },
    )?;
    let linked = repository.0.join("linked");
    repository.git(&[
        "worktree",
        "add",
        "-b",
        "external",
        linked.to_str().ok_or("fixture path")?,
    ])?;
    std::fs::write(linked.join("external-change"), "changed outside SpaceTerm")?;
    let listed = |f: &DirectoryFacts| {
        f.worktrees
            .as_ref()
            .is_some_and(|l| l.worktrees.iter().any(|r| r.root == linked && !r.missing))
    };
    await_facts(&first, &repository.0, listed)?;
    await_facts(&second, &repository.0, listed)?;
    let changes = |f: &DirectoryFacts| {
        f.repository.as_ref().is_some_and(|r| {
            r.changes
                .as_ref()
                .is_ok_and(|changes| changes.total == ChangeTotal::Exact(1))
        })
    };
    await_facts(&first, &linked, changes)?;
    await_facts(&second, &linked, changes)?;
    // Pin the Workspace in the linked Worktree and keep one Tab. After the Worktree disappears,
    // the restarted server keeps both from its retained state, not from a live snapshot.
    mutate(
        &first,
        Mutation::PinWorkspace {
            workspace,
            version: 1,
            directory: Some(linked.clone()),
        },
    )?;
    let tab = mutate(
        &first,
        Mutation::CreateTab {
            workspace,
            source: None,
            position: None,
            control: spaceterm_core::hierarchy::CreateControl::Creator,
        },
    )?;
    let current = inventory(&first)?.0;
    for other in &current
        .workspaces
        .iter()
        .find(|w| w.id == workspace)
        .ok_or("Workspace")?
        .tabs
    {
        if other.id != tab {
            close(
                &first,
                CloseTarget::Tab {
                    workspace,
                    tab: other.id,
                },
            )?;
        }
    }
    close(
        &first,
        CloseTarget::KillWorkspace {
            workspace: inactive,
        },
    )?;
    std::fs::remove_dir_all(&linked)?;
    let missing = |f: &DirectoryFacts| {
        f.worktrees
            .as_ref()
            .is_some_and(|l| l.worktrees.iter().any(|r| r.root == linked && r.missing))
    };
    await_facts(&first, &repository.0, missing)?;
    await_facts(&second, &repository.0, missing)?;
    repository.git(&["worktree", "prune"])?;
    await_facts(&second, &repository.0, |f| {
        f.worktrees.as_ref().is_some_and(|l| l.worktrees.len() == 1)
    })?;
    assert!(!linked.exists());
    // Forced restart proves the saved Pinned Directory survives without restoring a program.
    core.kill()?;
    first.close();
    second.close();
    let mut restarted = lifecycle::Core::start()?;
    let first = connect(&a)?;
    let restored = await_facts(&first, &repository.0, |f| f.repository.is_some())?;
    let retained = restored
        .workspaces
        .iter()
        .find(|w| w.id == workspace)
        .ok_or("retained Workspace")?;
    assert!(retained.tabs.iter().any(|t| t.id == tab), "retained Tab");
    assert_eq!(retained.pinned_directory.as_ref(), Some(&linked));
    assert!(!linked.exists());
    close(&first, CloseTarget::KillWorkspace { workspace })?;
    support::done(&first, Operation::Shutdown)?;
    restarted.0.wait()?;
    println!(
        "Owning-host Git facts, inactive Workspace updates, external Worktrees, missing/pruned directories, credential-free query targets and a restored Pinned Directory passed through two clients on protocol {major}."
    );
    Ok(())
}
