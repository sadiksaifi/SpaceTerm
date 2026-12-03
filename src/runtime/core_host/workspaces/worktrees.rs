//! Worktree writes reuse the retained mutation journal. A started write has no read cancellation.
use super::*;
use crate::cancellation::CancellationToken;
use crate::repository_status::{
    ProgramError, ProgramExit, ProgramRequest, RepositoryProgramRunner, RepositoryToolDiscovery,
};
use crate::worktrees::git::{LocalWorktreeGit, RemovalExpectation, WorktreeRemoveError};
use spaceterm_core::{
    hierarchy::{Mutation, Outcome},
    worktree::*,
};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Instant,
};

mod preparing;
mod reads;

const WRITE_TIMEOUT: Duration = Duration::from_secs(120);

enum JobResult {
    Prepared(Result<preparing::Prepared, Error>),
    Finished(Result<Option<PathBuf>, Error>),
}

struct WriteRunner {
    lock: Option<std::fs::File>,
    write_timeout: Duration,
}
impl RepositoryProgramRunner for WriteRunner {
    fn run(
        &self,
        request: &ProgramRequest,
        stdout: &mut dyn FnMut(&[u8]),
        token: &CancellationToken,
    ) -> Result<ProgramExit, ProgramError> {
        let mut request = request.clone();
        let write = request
            .arguments
            .windows(2)
            .any(|args| args[0] == "worktree" && (args[1] == "add" || args[1] == "remove"));
        if write {
            request.deadline = Some(Instant::now() + self.write_timeout);
            // Drain all output without allowing a noisy filter to cancel a started write.
            request.stdout_limit = None;
            crate::platform::unix_repository_program::UnixRepositoryProgramRunner::new().run_locked(
                &request,
                &mut |_| {},
                &CancellationToken::default(),
                self.lock.as_ref(),
            )
        } else {
            request.deadline = Some(Instant::now() + Duration::from_secs(5));
            crate::platform::unix_repository_program::UnixRepositoryProgramRunner::new().run_locked(
                &request,
                stdout,
                token,
                self.lock.as_ref(),
            )
        }
    }
}
fn git(
    lock: Option<std::fs::File>,
    token: &CancellationToken,
    write_timeout: Duration,
) -> Result<(LocalWorktreeGit, PathBuf), Error> {
    #[cfg(target_os = "macos")]
    let discovery = crate::platform::macos_repository_tools::MacosRepositoryToolDiscovery::new();
    #[cfg(target_os = "linux")]
    let discovery = crate::platform::linux_repository_tools::LinuxRepositoryToolDiscovery::new(
        std::env::var_os("PATH").as_deref(),
    );
    let tools = discovery.discover();
    let home = crate::platform::app_directories::AppDirectoryEnvironment::capture()
        .home
        .map(PathBuf::from)
        .ok_or(Error::Unavailable)?;
    let home = std::fs::canonicalize(home).map_err(|_| Error::Unavailable)?;
    let runner: Arc<dyn RepositoryProgramRunner> = Arc::new(WriteRunner {
        lock,
        write_timeout,
    });
    let status = crate::repository_status::tool_check::check_git(
        runner.as_ref(),
        tools.git.as_deref(),
        &home,
        Instant::now() + Duration::from_secs(5),
        token,
    );
    let (Some(path), crate::repository_status::GitToolStatus::Ready(version)) = (tools.git, status)
    else {
        return Err(Error::Unavailable);
    };
    Ok((
        LocalWorktreeGit::new(runner, path, home.clone(), version),
        home,
    ))
}
#[derive(Clone)]
struct Approval {
    device: Id,
    review: Removal,
    expected: RemovalExpectation,
    record: crate::worktrees::listing::WorktreeRecord,
    expires: Instant,
}
pub(super) struct Writes {
    approvals: Vec<Approval>,
    reads: reads::Reads,
    worker: Option<std::thread::JoinHandle<JobResult>>,
    operation: Option<(Id, u64)>,
    timeout: Duration,
}
impl Writes {
    pub(super) fn new() -> Self {
        Self {
            approvals: Vec::new(),
            reads: reads::Reads::default(),
            worker: None,
            operation: None,
            timeout: WRITE_TIMEOUT,
        }
    }
    /// Whether a Worktree write is being prepared or run.
    pub(super) fn busy(&self) -> bool {
        self.worker.is_some()
    }
}
impl Drop for Writes {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
fn list(
    git: &LocalWorktreeGit,
    root: &Path,
    token: &CancellationToken,
) -> Result<crate::worktrees::WorktreeSnapshot, Error> {
    let directory = local_filesystem()
        .validate_directory(root)
        .map_err(|_| Error::Unavailable)?;
    let list = git
        .list_repository(directory.path(), token)
        .map_err(|_| Error::Unavailable)?
        .ok_or(Error::Missing)?;
    if list.repository.main_root() != root {
        return Err(Error::Changed);
    }
    Ok(list)
}
fn affected_worktree_tabs(inventory: &Inventory, path: &Path) -> Vec<AffectedTab> {
    inventory.affected_worktree_tabs_in(path, |pin| {
        local_filesystem().physically_contains(path, pin)
    })
}
pub(in crate::runtime::core_host) fn pinned_in_worktree<'a>(
    pins: impl IntoIterator<Item = &'a Path>,
    path: &Path,
) -> Result<bool, Error> {
    for pin in pins {
        if pin.starts_with(path) {
            return Ok(true);
        }
        let pin = match local_filesystem().validate_directory(pin) {
            Ok(pin) => pin,
            Err(LocalFilesystemError::Missing | LocalFilesystemError::NotDirectory) => continue,
            Err(_) => return Err(Error::Unavailable),
        };
        if local_filesystem().physically_contains(path, pin.path()) {
            return Ok(true);
        }
    }
    Ok(false)
}
impl WorkspaceHost {
    fn worktree_lock(&self) -> Result<Option<spaceterm_core::organization::WorktreeLock>, Refusal> {
        self.journal
            .as_ref()
            .map(|journal| journal.worktree_lock())
            .transpose()
            .map(Option::flatten)
            .map_err(|_| Refusal::StorageUnavailable)
    }
    /// Commits a Worktree step and waits until it is retained. Git starts only after its record
    /// is durable, so recovery after a crash finds every write that may have begun.
    fn commit_retained(&mut self, next: State) -> Result<(), Refusal> {
        let revision = self.commit(next)?;
        self.retained(revision)
    }
    pub(super) fn cancel_worktree_reads(&mut self, connection: Id) {
        self.writes.reads.cancel_connection(connection);
    }
    pub(super) fn cancel_worktree_read(&mut self, connection: Id, id: RequestId) {
        self.writes.reads.cancel((connection, id));
    }
    /// When the earliest running Worktree read outlasts its deadline.
    pub(super) fn worktree_reads_due(&self) -> Option<Instant> {
        self.writes.reads.due()
    }
    /// Every Worktree read started from now on wakes `wake` when it settles.
    pub(super) fn wake_worktree_reads(&mut self, wake: Arc<dyn spaceterm_core::connection::Wake>) {
        self.writes.reads.set_wake(wake);
    }
    pub(super) fn stop_worktree_reads(&mut self) {
        self.writes.reads.stop();
    }
    /// Answers `read` at once, or starts it as read `id` of `connection` and returns `None`.
    pub(super) fn worktree_read(
        &mut self,
        device: Id,
        connection: Id,
        id: RequestId,
        read: Read,
    ) -> Result<Option<ReadReply>, Error> {
        if let Read::Settings = read {
            return Ok(Some(ReadReply::Settings(
                self.state.worktree_settings.clone(),
            )));
        }
        if matches!(read, Read::CheckRemoval { .. }) && !self.state.pending_worktrees().is_empty() {
            return Err(Error::Unavailable);
        }
        let mut inventory = self.inventory();
        inventory.repositories = None;
        let settings = self.state.worktree_settings.clone();
        self.writes
            .reads
            .begin((connection, id), device, read, inventory, settings)?;
        Ok(None)
    }
    /// The replies of Worktree reads that settled. A removal check that settled records its
    /// approval first, so the removal it reviewed can follow its reply.
    pub(super) fn settled_worktree_reads(&mut self) -> Vec<crate::runtime::core_host::SettledRead> {
        self.writes.approvals.retain(|a| a.expires > Instant::now());
        let settled = self.writes.reads.settled();
        settled
            .into_iter()
            .map(|((connection, id), prepared)| {
                let reply = prepared.and_then(|prepared| {
                    if let Some(approval) = prepared.approval {
                        let device = approval.device;
                        self.writes.approvals.retain(|a| a.device != device);
                        if self.writes.approvals.len() >= 32 {
                            return Err(Error::Unavailable);
                        }
                        self.writes.approvals.push(approval);
                    }
                    Ok(prepared.reply)
                });
                crate::runtime::core_host::SettledRead {
                    connection,
                    id,
                    reply: ReplyBody::Worktree(reply),
                }
            })
            .collect()
    }
    pub(super) fn begin_worktree(
        &mut self,
        device: Id,
        sequence: u64,
        operation: Operation,
    ) -> Result<Answer, Refusal> {
        if !self.state.pending_worktrees().is_empty() {
            return Ok(Answer::Pending);
        }
        let lock = self.worktree_lock()?;
        let mut next = self.state.clone();
        next.apply(
            device,
            sequence,
            Mutation::Worktree(operation.clone()),
            &self.prototype.directory,
            |_| false,
        )?;
        let record = next.outcome(device, sequence).ok_or(Refusal::Failed)?;
        if record.outcome != Outcome::Pending {
            let outcome = Box::new(record.clone());
            let revision = self.commit(next)?;
            return Ok(Answer::Outcome { outcome, revision });
        }
        if let Operation::SetLocation { version, template } = operation {
            let checked = (|| {
                let current = next.worktree_settings.clone();
                if version != current.version {
                    return Err(Error::Changed);
                }
                crate::machine_settings::validate_location_template(&template)?;
                next.worktree_settings = Settings {
                    template,
                    version: current.version.checked_add(1).ok_or(Error::Unavailable)?,
                };
                Ok(())
            })();
            next.finish_worktree(
                device,
                sequence,
                match checked {
                    Ok(()) => Outcome::Accepted { target: device },
                    Err(error) => Outcome::WorktreeFailed(error),
                },
            )?;
            let revision = self.commit(next)?;
            return Ok(Answer::Outcome {
                outcome: Box::new(
                    self.state
                        .outcome(device, sequence)
                        .ok_or(Refusal::Missing)?
                        .clone(),
                ),
                revision,
            });
        }
        let approval = match &operation {
            Operation::Remove { confirmation, .. } => self
                .writes
                .approvals
                .iter()
                .find(|a| a.device == device && a.review.confirmation == *confirmation)
                .cloned(),
            _ => None,
        };
        let mut inventory = self.inventory();
        inventory.repositories = None;
        self.commit_retained(next)?;
        self.writes.operation = Some((device, sequence));
        let write_timeout = self.writes.timeout;
        self.writes.worker = Some(
            std::thread::Builder::new()
                .name("spaceterm-worktree-preflight".into())
                .spawn(move || {
                    // From here Git children inherit the lock, so it fences recovery until they exit.
                    let lock =
                        lock.map(spaceterm_core::organization::WorktreeLock::into_inheritable);
                    JobResult::Prepared(preparing::prepare(
                        operation,
                        approval,
                        inventory,
                        lock,
                        write_timeout,
                    ))
                })
                .map_err(|_| Refusal::Capacity)?,
        );
        Ok(Answer::Pending)
    }
    fn start_prepared(
        &mut self,
        device: Id,
        sequence: u64,
        prepared: preparing::Prepared,
    ) -> Result<(), Refusal> {
        self.synchronize()?;
        let mut next = self.state.clone();
        match prepared {
            preparing::Prepared::Write(write) => {
                let checked = (|| {
                    if let Some(removal) = &write.removal {
                        removal
                            .apply(&self.inventory(), &mut next)
                            .map_err(Outcome::WorktreeFailed)?;
                    }
                    if let Some(Mutation::Worktree(Operation::Create {
                        workspace,
                        root,
                        path,
                        ..
                    })) = self
                        .state
                        .outcome(device, sequence)
                        .map(|record| &record.mutation)
                    {
                        // Reserve capacity before Git starts, without publishing a speculative
                        // Workspace.
                        next.clone()
                            .add_worktree_workspace(Some(device), *workspace, root, path.clone(), 0)
                            .map_err(created_outcome)?;
                    }
                    Ok(())
                })();
                if let Err(outcome) = checked {
                    let unchanged = self.state.clone();
                    return self.conclude_worktree(device, sequence, unchanged, outcome);
                }
                // Durable closure precedes ending reviewed Sessions and starting the Git write.
                self.commit_retained(next)?;
                self.synchronize()?;
                self.writes.worker = Some(
                    std::thread::Builder::new()
                        .name("spaceterm-worktree-write".into())
                        .spawn(move || JobResult::Finished((write.run)(write.git)))
                        .map_err(|_| Refusal::Capacity)?,
                );
            }
        }
        Ok(())
    }
    pub(super) fn finish_worktrees(&mut self, wait: bool) -> Result<(), Refusal> {
        self.recover()?;
        while self
            .writes
            .worker
            .as_ref()
            .is_some_and(|worker| wait || worker.is_finished())
        {
            let result = self
                .writes
                .worker
                .take()
                .ok_or(Refusal::Failed)?
                .join()
                .unwrap_or(JobResult::Finished(Err(Error::Interrupted)));
            let (device, sequence) = self.writes.operation.ok_or(Refusal::Failed)?;
            match result {
                JobResult::Prepared(Ok(prepared)) => {
                    self.start_prepared(device, sequence, prepared)?
                }
                JobResult::Prepared(Err(error)) => {
                    self.settle_worktree(device, sequence, Err(error))?
                }
                JobResult::Finished(result) => self.settle_worktree(device, sequence, result)?,
            }
            if !wait {
                break;
            }
        }
        if self.writes.worker.is_none() {
            for (device, record) in self.state.pending_worktrees() {
                // Only the inherited lock fences recovery; unavailable Git cannot strand IPC.
                let _lock = self.worktree_lock()?;
                self.settle_worktree(device, record.sequence, Err(Error::Interrupted))?;
            }
        }
        // A revoked device's record waits for its Worktree outcome, however that settled.
        for device in std::mem::take(&mut self.forgetting) {
            self.forget(device);
        }
        Ok(())
    }
    fn settle_worktree(
        &mut self,
        device: Id,
        sequence: u64,
        result: Result<Option<PathBuf>, Error>,
    ) -> Result<(), Refusal> {
        let operation = self
            .state
            .outcome(device, sequence)
            .ok_or(Refusal::Missing)?
            .mutation
            .clone();
        let mut next = self.state.clone();
        let outcome = match result {
            Err(error) => Outcome::WorktreeFailed(error),
            Ok(path) => {
                if let Mutation::Worktree(Operation::Create {
                    workspace,
                    root,
                    control,
                    ..
                }) = operation
                {
                    let creator = control.creator(device, &self.inventory());
                    match path {
                        Some(path) => next
                            .add_worktree_workspace(creator, workspace, &root, path, unix_millis())
                            .map_or_else(created_outcome, |target| Outcome::Accepted { target }),
                        None => Outcome::WorktreeFailed(Error::Interrupted),
                    }
                } else {
                    Outcome::Accepted { target: device }
                }
            }
        };
        self.conclude_worktree(device, sequence, next, outcome)
    }
    /// Records `outcome` for the Worktree operation in `next`, retains it, and reveals what it
    /// created.
    fn conclude_worktree(
        &mut self,
        device: Id,
        sequence: u64,
        mut next: State,
        outcome: Outcome,
    ) -> Result<(), Refusal> {
        next.finish_worktree(device, sequence, outcome)?;
        self.commit_retained(next)?;
        self.writes.operation = None;
        if let Some(record) = self.state.outcome(device, sequence).cloned() {
            self.reveal(&record);
        }
        self.repositories.refresh();
        Ok(())
    }
}

/// The outcome of a Worktree's Workspace that could not be created.
fn created_outcome(refusal: Refusal) -> Outcome {
    match refusal {
        Refusal::Capacity => Outcome::Limit,
        _ => Outcome::WorktreeFailed(Error::Interrupted),
    }
}

/// Now, in Unix milliseconds, as a Group's naming time.
fn unix_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| {
            u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
        })
}

fn removal_error(error: WorktreeRemoveError) -> Error {
    match error {
        WorktreeRemoveError::Replaced | WorktreeRemoveError::Changed => Error::Changed,
        _ => Error::Unavailable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::core_host::{
        repository_tests::{GitFixture, finish_write, read_worktree, review_removal},
        tests::{create_workspace, host, screen, size, workspace_inventory},
    };

    #[test]
    fn created_worktree_workspaces_apply_creation_control_and_reveal_to_the_origin() {
        use crate::runtime::core_host::tests::{effects, focus};
        for (name, policy, expected) in [
            ("origin", 0, Some([1; 32])),
            ("unclaimed", 1, None),
            ("creator", 2, Some([3; 32])),
        ] {
            let git = GitFixture::new();
            let mut prototype = host();
            prototype.directory = git.0.clone();
            let mut host = WorkspaceHost::new(prototype);
            let workspace = create_workspace(&mut host, 1);
            let initial = workspace_inventory(&mut host);
            let origin = initial.workspaces[0].tabs[0].root_pane;
            let Reply::Attached { lease } = host.request(
                [1; 32],
                [1; 32],
                Request::SelectPane {
                    pane: origin,
                    explicit: true,
                    size: size(),
                    style: None,
                },
            ) else {
                panic!("the desktop starts the origin Pane")
            };
            focus(&mut host, lease, 1, FocusTarget::Terminal);
            let control = match policy {
                0 => CreateControl::OriginController { pane: origin },
                1 => CreateControl::Unclaimed,
                _ => CreateControl::Creator,
            };
            assert!(matches!(
                host.request(
                    [3; 32],
                    [3; 32],
                    Request::Mutate {
                        sequence: 1,
                        mutation: Mutation::Worktree(Operation::Create {
                            workspace,
                            root: git.0.clone(),
                            path: git.0.join(name),
                            branch: Branch::New {
                                name: name.into(),
                                base: BranchName::Local("main".into())
                            },
                            control,
                        }),
                    }
                ),
                Reply::MutationPending
            ));
            host.finish_worktrees(true).unwrap();
            let record = host.state.outcome([3; 32], 1).unwrap();
            let Outcome::Accepted { target } = record.outcome else {
                panic!("Worktree creation succeeds")
            };
            let updated = workspace_inventory(&mut host);
            assert_eq!(updated.workspaces.len(), initial.workspaces.len() + 1);
            let tabs = |inventory: &Inventory| -> Vec<Id> {
                inventory.workspaces[0].tabs.iter().map(|t| t.id).collect()
            };
            assert_eq!(tabs(&updated), tabs(&initial));
            let created = updated.workspaces.iter().find(|w| w.id == target).unwrap();
            let tab = &created.tabs[0];
            let pane = tab.panes.iter().find(|p| p.id == tab.root_pane).unwrap();
            assert_eq!(pane.creator, expected);
            let reveals: Vec<_> = effects(&mut host, lease, usize::from(policy == 0))
                .into_iter()
                .filter_map(|request| match request.effect {
                    pane::effects::Effect::Reveal(reveal) => Some(reveal),
                    _ => None,
                })
                .collect();
            if policy == 0 {
                assert_eq!(reveals.len(), 1);
                assert_eq!(
                    (reveals[0].workspace, reveals[0].tab, reveals[0].pane),
                    (target, tab.id, pane.id)
                );
            } else {
                assert!(reveals.is_empty());
            }
            let selected = host.request(
                [1; 32],
                [1; 32],
                Request::SelectPane {
                    pane: pane.id,
                    explicit: true,
                    size: size(),
                    style: None,
                },
            );
            if policy == 2 {
                assert!(matches!(selected, Reply::Takeover { .. }));
            } else {
                assert!(matches!(selected, Reply::Attached { .. }));
            }
            host.shutdown().unwrap();
        }
    }

    /// Revokes the device while `operation` is in progress, and checks that its record is
    /// forgotten once the operation settles.
    fn revoke_during(git: &GitFixture, operation: impl FnOnce(Id) -> Operation) {
        let mut prototype = host();
        prototype.directory = git.0.clone();
        let mut host = WorkspaceHost::new(prototype);
        let workspace = create_workspace(&mut host, 1);
        assert!(matches!(
            host.request(
                [1; 32],
                [1; 32],
                Request::Mutate {
                    sequence: 2,
                    mutation: Mutation::Worktree(operation(workspace)),
                }
            ),
            Reply::MutationPending
        ));
        host.revoked([1; 32]);
        assert!(
            host.state.outcome([1; 32], 2).is_some(),
            "the running operation keeps its record"
        );
        host.finish_worktrees(true).unwrap();
        assert!(host.state.outcome([1; 32], 1).is_none());
        assert!(host.state.outcome([1; 32], 2).is_none());
        assert_eq!(host.state.next_sequence([1; 32]), 1);
        assert!(host.forgetting.is_empty());
        host.shutdown().unwrap();
    }

    /// A Tab belongs to its Workspace only, so a Tab never opens in a Worktree, and no Git runs.
    #[test]
    fn opening_a_tab_in_a_worktree_is_invalid_at_once() {
        let git = GitFixture::new();
        let mut prototype = host();
        prototype.directory = git.0.clone();
        let mut host = WorkspaceHost::new(prototype);
        let workspace = create_workspace(&mut host, 1);
        let reply = host.request(
            [1; 32],
            [1; 32],
            Request::Mutate {
                sequence: 2,
                mutation: Mutation::Worktree(Operation::OpenTab {
                    workspace,
                    source: None,
                    root: git.0.clone(),
                    path: git.0.clone(),
                    control: CreateControl::Creator,
                }),
            },
        );
        assert!(
            matches!(&reply, Reply::Outcome(record) if record.outcome == Outcome::Invalid),
            "{reply:?}"
        );
        assert!(!host.writes.busy());
        assert_eq!(workspace_inventory(&mut host).workspaces[0].tabs.len(), 1);
        host.shutdown().unwrap();
    }

    #[test]
    fn a_device_revoked_during_its_worktree_write_is_forgotten_once_the_write_settles() {
        use spaceterm_core::worktree::{Branch, BranchName};
        let git = GitFixture::new();
        revoke_during(&git, |workspace| Operation::Create {
            control: spaceterm_core::hierarchy::CreateControl::Creator,
            workspace,
            root: git.0.clone(),
            path: git.0.join("created"),
            branch: Branch::New {
                name: "created".into(),
                base: BranchName::Local("main".into()),
            },
        });
    }

    struct FilterGate(PathBuf);
    impl Drop for FilterGate {
        fn drop(&mut self) {
            let _ = std::fs::write(self.0.join("release"), "");
        }
    }

    #[test]
    fn a_hung_worktree_checkout_settles_before_queued_workspace_edits_run() {
        use spaceterm_core::{
            connection::service::Dispatch, hierarchy::CloseTarget, protocol::RequestId,
        };

        let git = GitFixture::new();
        let mut prototype = host();
        prototype.directory = git.0.clone();
        let mut host = WorkspaceHost::new(prototype);
        host.writes.timeout = Duration::from_secs(2);
        let workspace = create_workspace(&mut host, 1);
        let other = create_workspace(&mut host, 2);
        let inventory = workspace_inventory(&mut host);
        let rename = Mutation::RenameWorkspace {
            workspace,
            version: inventory
                .workspaces
                .iter()
                .find(|item| item.id == workspace)
                .unwrap()
                .name_version,
            name: "Renamed".into(),
        };
        let target = CloseTarget::KillWorkspace { workspace: other };
        let kill = Mutation::Close {
            target,
            confirmation: inventory.close_confirmation(target).unwrap(),
        };

        std::fs::write(git.0.join("payload"), "original\n").unwrap();
        std::fs::write(git.0.join(".gitattributes"), "payload filter=stuck\n").unwrap();
        git.git(&["add", "payload", ".gitattributes"]);
        git.git(&[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-m",
            "payload",
        ]);
        let gate = FilterGate(git.0.join("filter-gate"));
        std::fs::create_dir(&gate.0).unwrap();
        std::fs::write(gate.0.join("smudge.sh"), "#!/bin/sh\n: > \"$1/started\"\nwhile [ ! -e \"$1/release\" ]; do sleep 0.02; done\ncat\n").unwrap();
        let quote = |p: &Path| format!("'{}'", p.display().to_string().replace('\'', "'\\''"));
        git.git(&[
            "config",
            "filter.stuck.smudge",
            &format!("sh {} {}", quote(&gate.0.join("smudge.sh")), quote(&gate.0)),
        ]);
        let path = git.0.join("partial");
        let create = Mutation::Worktree(Operation::Create {
            workspace,
            root: git.0.clone(),
            path: path.clone(),
            branch: Branch::New {
                name: "partial".into(),
                base: BranchName::Local("main".into()),
            },
            control: CreateControl::Creator,
        });
        assert!(matches!(
            host.edit([1; 32], [1; 32], RequestId(3), 3, Some(create)),
            Dispatch::Deferred
        ));
        let until = Instant::now() + Duration::from_secs(8);
        while !gate.0.join("started").exists() {
            host.tick_until(Instant::now());
            assert!(Instant::now() < until, "Git did not enter the filter");
            std::thread::sleep(Duration::from_millis(10));
        }
        for (peer, mutation) in [([2; 32], rename), ([3; 32], kill)] {
            assert!(matches!(
                host.edit(peer, peer, RequestId(1), 1, Some(mutation)),
                Dispatch::Deferred
            ));
        }
        while host.state.outcome([3; 32], 1).is_none() {
            host.tick_until(Instant::now());
            assert!(
                Instant::now() < until,
                "Git held the edits past its write deadline"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            host.state.outcome([1; 32], 3).unwrap().outcome,
            Outcome::WorktreeFailed(Error::Interrupted)
        );
        assert!(matches!(
            host.state.outcome([2; 32], 1).unwrap().outcome,
            Outcome::Accepted { .. }
        ));
        assert!(matches!(
            host.state.outcome([3; 32], 1).unwrap().outcome,
            Outcome::Accepted { .. }
        ));
        assert!(path.join(".git").is_file());
        let inventory = workspace_inventory(&mut host);
        assert_eq!(inventory.workspaces.len(), 1);
        assert_eq!(inventory.workspaces[0].name, "Renamed");
        assert!(
            inventory.workspaces[0]
                .tabs
                .iter()
                .all(|tab| tab.worktree.as_deref() != Some(path.as_path()))
        );
    }

    fn blocked_removal_fixture() -> (GitFixture, PathBuf, FilterGate) {
        let git = GitFixture::new();
        std::fs::write(git.0.join("payload"), "original\n").unwrap();
        std::fs::write(git.0.join(".gitattributes"), "payload filter=wait552\n").unwrap();
        git.git(&["add", "payload", ".gitattributes"]);
        git.git(&[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "-m",
            "payload",
        ]);
        let tree = git.0.join("linked");
        git.git(&["worktree", "add", "-b", "linked", tree.to_str().unwrap()]);
        let gate = git.0.join("filter-gate");
        std::fs::create_dir(&gate).unwrap();
        let script = gate.join("clean.sh");
        std::fs::write(&script, "#!/bin/sh\n: > \"$1/started\"\ni=0\nwhile [ ! -e \"$1/release\" ]; do\n i=$((i + 1))\n [ \"$i\" -lt 1000 ] || exit 1\n sleep 0.02\ndone\ncat >/dev/null\nprintf 'original\\n'\n").unwrap();
        let quote = |p: &Path| format!("'{}'", p.display().to_string().replace('\'', "'\\''"));
        git.git(&[
            "config",
            "filter.wait552.clean",
            &format!("sh {} {}", quote(&script), quote(&gate)),
        ]);
        std::fs::write(tree.join("payload"), "modified\n").unwrap();
        (git, tree, FilterGate(gate))
    }

    #[test]
    fn removal_preflight_keeps_requests_live_and_revalidates_a_session_started_during_git() {
        let (git, tree, gate) = blocked_removal_fixture();
        std::fs::write(gate.0.join("release"), "").unwrap();
        let mut prototype = host();
        prototype.directory = tree.clone();
        let mut host = WorkspaceHost::new(prototype);
        create_pinned(&mut host, 1, &tree);
        let review = review_removal(&mut host, &git.0, &tree);
        assert!(!review.changes);
        std::fs::write(tree.join("payload"), "changed!\n").unwrap();
        let clean = std::process::Command::new("git")
            .arg("-C")
            .arg(&tree)
            .args(["status", "--porcelain"])
            .output()
            .unwrap();
        assert!(
            clean.status.success() && clean.stdout.is_empty(),
            "fixture is not clean: {:?}",
            clean.stdout
        );
        std::fs::write(tree.join("payload"), "second!!\n").unwrap();
        std::fs::remove_file(gate.0.join("release")).unwrap();
        std::fs::remove_file(gate.0.join("started")).unwrap();
        let operation = Operation::Remove {
            root: git.0.clone(),
            path: tree.clone(),
            boot: review.boot,
            confirmation: review.confirmation,
        };
        let started = Instant::now();
        let reply = host.request(
            [1; 32],
            [1; 32],
            Request::Mutate {
                sequence: 2,
                mutation: Mutation::Worktree(operation.clone()),
            },
        );
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "write preflight held the terminal request lock"
        );
        assert!(
            matches!(reply, Reply::MutationPending),
            "unexpected preflight reply: {reply:?}"
        );
        // The filter holds Git for at least 20 seconds, so this waits only for Git to start.
        let until = Instant::now() + Duration::from_secs(12);
        while !gate.0.join("started").exists() {
            assert!(
                matches!(
                    host.request([1; 32], [1; 32], Request::Resolve { sequence: 2 }),
                    Reply::MutationPending
                ),
                "preflight finished before the filter"
            );
            assert!(
                Instant::now() < until,
                "preflight did not reach the blocking filter"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        let pane = host.state.inventory.workspaces[0].tabs[0].root_pane;
        let Reply::Attached { lease } = host.request(
            [1; 32],
            [2; 32],
            Request::SelectPane {
                pane,
                explicit: true,
                size: size(),
                style: None,
            },
        ) else {
            panic!("start reviewed Session during preflight");
        };
        let other = Mutation::CreateWorkspace {
            name: "Other client".into(),
            directory: None,
            control: spaceterm_core::hierarchy::CreateControl::Creator,
        };
        assert!(matches!(
            host.request(
                [3; 32],
                [3; 32],
                Request::Mutate {
                    sequence: 1,
                    mutation: other.clone()
                }
            ),
            Reply::MutationPending
        ));
        drop(gate);
        assert_eq!(
            finish_write(&mut host, 2, operation),
            Outcome::WorktreeFailed(Error::Changed)
        );
        assert!(tree.exists());
        assert!(screen(&mut host, [1; 32], lease).is_ok());
        assert!(
            matches!(host.request([3; 32], [3; 32], Request::Mutate { sequence: 1, mutation: other }), Reply::Outcome(record) if matches!(record.outcome, Outcome::Accepted { .. }))
        );
        host.shutdown().unwrap();
    }

    #[test]
    fn a_blocked_worktree_review_does_not_block_other_terminal_work() {
        use crate::runtime::core_host::tests::{await_text, command};
        let (git, tree, gate) = blocked_removal_fixture();
        let mut prototype = host();
        prototype.directory = git.0.parent().unwrap().to_owned();
        let mut host = WorkspaceHost::new(prototype);
        create_workspace(&mut host, 1);
        let pane = host.state.inventory.workspaces[0].tabs[0].root_pane;
        let Reply::Attached { lease } = host.request(
            [1; 32],
            [2; 32],
            Request::SelectPane {
                pane,
                explicit: true,
                size: size(),
                style: None,
            },
        ) else {
            panic!("start unrelated Terminal Session");
        };
        let started = Instant::now();
        let id = RequestId(1);
        let reply = host.read(
            [1; 32],
            [1; 32],
            id,
            crate::runtime::core_host::HostRead::Worktree(Read::CheckRemoval {
                root: git.0.clone(),
                path: tree,
            }),
        );
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "a Git read held the terminal request lock"
        );
        assert!(reply.is_none(), "read must be asynchronous");
        // Another connection's cancellation never reaches this read.
        host.cancel_read([3; 32], id);
        // The filter holds Git for at least 20 seconds, so this waits only for Git to start.
        let until = Instant::now() + Duration::from_secs(12);
        while !gate.0.join("started").exists() {
            assert!(
                Instant::now() < until,
                "Git did not reach the blocking filter"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(matches!(
            host.request([1; 32], [2; 32], Request::Inventory),
            Reply::Inventory { .. }
        ));
        command(
            &mut host,
            2,
            lease,
            "printf '\\nother-terminal-responsive\\n'\n",
        );
        await_text(&mut host, lease, "other-terminal-responsive");
        drop(gate);
        assert!(matches!(
            crate::runtime::core_host::tests::await_read(&mut host, [1; 32], id),
            ReplyBody::Worktree(Ok(ReadReply::Removal(_)))
        ));
        assert!(host.settled_reads().is_empty());
        host.shutdown().unwrap();
    }

    #[test]
    fn interrupted_worktree_recovery_keeps_the_core_usable_when_the_repository_is_gone() {
        let git = GitFixture::new();
        let mut prototype = host();
        prototype.directory = git.0.clone();
        let mut original = WorkspaceHost::new(prototype);
        let workspace = create_workspace(&mut original, 1);
        let operation = Operation::Create {
            control: spaceterm_core::hierarchy::CreateControl::Creator,
            workspace,
            root: git.0.clone(),
            path: git.0.join("interrupted"),
            branch: Branch::New {
                name: "interrupted".into(),
                base: BranchName::Local("main".into()),
            },
        };
        let mut pending = original.state.clone();
        pending
            .apply(
                [1; 32],
                2,
                Mutation::Worktree(operation.clone()),
                &git.0,
                |_| false,
            )
            .unwrap();
        let bytes = serde_json::to_vec(&pending.envelope()).unwrap();
        original.shutdown().unwrap();
        std::fs::remove_dir_all(&git.0).unwrap();

        let mut prototype = host();
        prototype.directory = git.0.clone();
        let mut restored = WorkspaceHost::new(prototype);
        restored.state =
            *serde_json::from_slice::<spaceterm_core::organization::Organization>(&bytes)
                .unwrap()
                .shared;
        restored.state.begin_boot(restored.prototype.boot);
        assert!(matches!(
            restored.request([1; 32], [1; 32], Request::Inventory),
            Reply::Inventory { .. }
        ));
        assert!(
            matches!(restored.request([1; 32], [1; 32], Request::Mutate {
            sequence: 2, mutation: Mutation::Worktree(operation),
        }), Reply::Outcome(record) if record.outcome == Outcome::WorktreeFailed(Error::Interrupted))
        );
        assert_eq!(workspace_inventory(&mut restored).workspaces.len(), 1);
        restored.shutdown().unwrap();
        assert!(!git.0.exists());
    }

    #[test]
    fn removal_ignores_a_missing_pinned_directory_in_an_unrelated_workspace() {
        let git = GitFixture::new();
        let tree = git.0.join("linked");
        git.git(&["worktree", "add", "-b", "linked", tree.to_str().unwrap()]);
        let unrelated = git.0.join("unrelated");
        std::fs::create_dir(&unrelated).unwrap();
        let mut prototype = host();
        prototype.directory = git.0.clone();
        let mut host = WorkspaceHost::new(prototype);
        create_workspace(&mut host, 1);
        let workspace = create_workspace(&mut host, 2);
        assert!(matches!(
            host.request(
                [1; 32],
                [1; 32],
                Request::Mutate {
                    sequence: 3,
                    mutation: Mutation::PinWorkspace {
                        workspace,
                        version: 0,
                        directory: Some(unrelated.clone())
                    },
                }
            ),
            Reply::Outcome(_)
        ));
        std::fs::remove_dir(&unrelated).unwrap();

        let review = review_removal(&mut host, &git.0, &tree);
        assert!(matches!(
            finish_write(
                &mut host,
                4,
                Operation::Remove {
                    root: git.0.clone(),
                    path: tree.clone(),
                    boot: review.boot,
                    confirmation: review.confirmation,
                }
            ),
            Outcome::Accepted { .. }
        ));
        assert!(!tree.exists());
        host.shutdown().unwrap();
    }

    #[test]
    fn removal_captures_a_workspace_pinned_through_a_link_in_another_unattached_workspace() {
        let git = GitFixture::new();
        let tree = git.0.join("linked");
        git.git(&["worktree", "add", "-b", "linked", tree.to_str().unwrap()]);
        let alias = git.0.join("alias");
        std::os::unix::fs::symlink(&tree, &alias).unwrap();
        let mut prototype = host();
        prototype.directory = git.0.clone();
        let mut host = WorkspaceHost::new(prototype);
        let outside = create_workspace(&mut host, 1);
        create_pinned(&mut host, 2, &alias);
        let pane = host.state.inventory.workspaces[1].tabs[0].root_pane;
        let review = review_removal(&mut host, &git.0, &tree);
        assert_eq!(
            review.tabs.len(),
            1,
            "review includes the Workspace pinned inside the Worktree through a link"
        );
        assert_eq!(
            review.tabs[0].tab,
            host.state.inventory.workspaces[1].tabs[0].id
        );
        assert!(review.matches_inventory(&host.inventory()));
        let Reply::Attached { .. } = host.request(
            [1; 32],
            [3; 32],
            Request::SelectPane {
                pane,
                explicit: true,
                size: size(),
                style: None,
            },
        ) else {
            panic!("start affected session")
        };
        assert!(!review.matches_inventory(&host.inventory()));
        assert_eq!(
            finish_write(
                &mut host,
                3,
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
        let review = review_removal(&mut host, &git.0, &tree);
        assert!(review.tabs[0].panes[0].session.is_some());
        assert!(matches!(
            finish_write(
                &mut host,
                4,
                Operation::Remove {
                    root: git.0.clone(),
                    path: tree.clone(),
                    boot: review.boot,
                    confirmation: review.confirmation
                }
            ),
            Outcome::Accepted { .. }
        ));
        assert!(!tree.exists());
        let inventory = workspace_inventory(&mut host);
        assert!(
            inventory
                .close
                .unwrap()
                .sessions
                .iter()
                .all(|p| p.session.is_none())
        );
        let survivors: Vec<_> = inventory.workspaces.iter().map(|w| w.id).collect();
        assert_eq!(survivors, [outside]);
        host.shutdown().unwrap();
    }

    /// Creates a Workspace pinned to `directory` as client `[1; 32]`'s edit `sequence`.
    fn create_pinned(host: &mut WorkspaceHost, sequence: u64, directory: &Path) -> Id {
        let reply = host.request(
            [1; 32],
            [1; 32],
            Request::Mutate {
                sequence,
                mutation: Mutation::CreateWorkspace {
                    name: String::new(),
                    directory: Some(directory.to_owned()),
                    control: CreateControl::Creator,
                },
            },
        );
        let Reply::Outcome(record) = reply else {
            panic!("create a pinned Workspace: {reply:?}")
        };
        let Outcome::Accepted { target } = record.outcome else {
            panic!("create a pinned Workspace: {record:?}")
        };
        target
    }

    /// `git clone --bare` then `git worktree add`: the Main Worktree is the bare repository's
    /// directory, where git finds no work tree.
    #[test]
    fn a_bare_main_worktree_reads_its_branches_and_removes_a_linked_worktree() {
        let git = GitFixture::new();
        let bare = git.0.join("app.git");
        git.git(&["clone", "--quiet", "--bare", ".", bare.to_str().unwrap()]);
        let add = |name: &str| {
            let tree = git.0.join(name);
            git.git(&[
                "--git-dir",
                bare.to_str().unwrap(),
                "worktree",
                "add",
                "-b",
                name,
                tree.to_str().unwrap(),
            ]);
            tree
        };
        let open = add("open");
        let tree = add("linked");
        let mut prototype = host();
        prototype.directory = open;
        let mut host = WorkspaceHost::new(prototype);
        create_workspace(&mut host, 1);

        let context = read_worktree(&mut host, Read::Context { root: bare.clone() });
        let review = review_removal(&mut host, &bare, &tree);
        let removed = finish_write(
            &mut host,
            2,
            Operation::Remove {
                root: bare.clone(),
                path: tree.clone(),
                boot: review.boot,
                confirmation: review.confirmation,
            },
        );

        assert!(
            matches!(context, Ok(ReadReply::Context { branches, .. }) if branches.local.contains(&"linked".to_owned())),
        );
        assert!(matches!(removed, Outcome::Accepted { .. }));
        assert!(!tree.exists());
        host.shutdown().unwrap();
    }

    #[test]
    fn worktree_context_reports_no_default_when_the_local_branch_was_deleted() {
        let git = GitFixture::new();
        git.git(&["branch", "trunk"]);
        git.git(&["update-ref", "refs/remotes/origin/trunk", "HEAD"]);
        git.git(&[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/trunk",
        ]);
        git.git(&["config", "init.defaultBranch", "main"]);
        let mut prototype = host();
        prototype.directory = git.0.clone();
        let mut host = WorkspaceHost::new(prototype);
        create_workspace(&mut host, 1);
        let context = Read::ContextWithDefault {
            root: git.0.clone(),
        };

        assert!(matches!(
            read_worktree(&mut host, context.clone()),
            Ok(ReadReply::ContextWithDefault { default_branch: Some(branch), .. })
                if branch == "trunk"
        ));

        git.git(&["branch", "-D", "trunk"]);
        assert!(matches!(
            read_worktree(&mut host, context.clone()),
            Ok(ReadReply::ContextWithDefault {
                default_branch: None,
                ..
            })
        ));

        git.git(&["symbolic-ref", "--delete", "refs/remotes/origin/HEAD"]);
        assert!(matches!(
            read_worktree(&mut host, context),
            Ok(ReadReply::ContextWithDefault { default_branch: Some(branch), .. })
                if branch == "main"
        ));
        host.shutdown().unwrap();
    }

    /// New Worktree reads a repository with more branches than it offers, and offers as many as
    /// it can.
    #[test]
    fn a_repository_with_more_branches_than_the_bound_still_reads_its_context() {
        let git = GitFixture::new();
        let head = std::process::Command::new("git")
            .args(["-C", git.0.to_str().unwrap(), "rev-parse", "HEAD"])
            .output()
            .unwrap();
        let head = String::from_utf8(head.stdout).unwrap();
        let refs: String = (0..=crate::worktrees::git::MAXIMUM_BRANCHES)
            .map(|index| format!("{} refs/heads/branch-{index:05}\n", head.trim()))
            .collect();
        std::fs::write(git.0.join(".git/packed-refs"), refs).unwrap();
        let mut prototype = host();
        prototype.directory = git.0.clone();
        let mut host = WorkspaceHost::new(prototype);
        create_workspace(&mut host, 1);

        let context = read_worktree(
            &mut host,
            Read::Context {
                root: git.0.clone(),
            },
        );

        let Ok(ReadReply::Context { branches, .. }) = context else {
            panic!("the Context read failed: {context:?}");
        };
        assert_eq!(
            (branches.local.len(), branches.remote.len()),
            (crate::worktrees::git::MAXIMUM_BRANCHES, 0)
        );
        host.shutdown().unwrap();
    }

    /// The shell in the reviewed Tab writes a file as its Session ends, so Git finds the
    /// Worktree changed only after the removal closed its Tab. The shell runs a foreground loop,
    /// because one that waits at its prompt runs a hangup trap on macOS and not on Linux. It
    /// writes the file itself, because a program it started for that is hung up with it.
    #[test]
    fn a_change_after_the_reviewed_tabs_close_fails_as_changed_after_closing() {
        use crate::runtime::core_host::tests::{await_text, command};
        let git = GitFixture::new();
        let tree = git.0.join("linked");
        git.git(&["worktree", "add", "-b", "feature", tree.to_str().unwrap()]);
        let mut prototype = host();
        prototype.directory = git.0.clone();
        let mut host = WorkspaceHost::new(prototype);
        create_pinned(&mut host, 1, &tree);
        let pane = host.state.inventory.workspaces[0].tabs[0].root_pane;
        let Reply::Attached { lease } = host.request(
            [1; 32],
            [2; 32],
            Request::SelectPane {
                pane,
                explicit: true,
                size: size(),
                style: None,
            },
        ) else {
            panic!("explicit shell");
        };
        command(
            &mut host,
            2,
            lease,
            "trap ': > \"$PWD/late\"; exit' HUP TERM; printf '\\nTRAP-%s\\n' SET; \
             while :; do sleep 0.05; done\n",
        );
        await_text(&mut host, lease, "TRAP-SET");
        let review = review_removal(&mut host, &git.0, &tree);
        assert!(!review.changes && !review.tabs.is_empty());

        let outcome = finish_write(
            &mut host,
            2,
            Operation::Remove {
                root: git.0.clone(),
                path: tree.clone(),
                boot: review.boot,
                confirmation: review.confirmation,
            },
        );

        assert_eq!(outcome, Outcome::WorktreeFailed(Error::ChangedAfterClosing));
        assert!(tree.join("late").exists(), "the shell wrote as it ended");
        host.shutdown().unwrap();
    }
}
