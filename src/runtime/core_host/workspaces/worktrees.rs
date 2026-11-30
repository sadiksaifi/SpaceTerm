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

/// The old local factory's scoped launch rule, validated on the owning server.
pub(super) fn starting_directory(
    workspace: &spaceterm_core::hierarchy::Workspace,
    source: Option<Id>,
    root: &Path,
) -> Result<PathBuf, Refusal> {
    let source = source
        .map(|id| {
            workspace
                .tabs
                .iter()
                .flat_map(|t| &t.panes)
                .find(|p| p.id == id)
                .ok_or(Refusal::Missing)
        })
        .transpose()?;
    let filesystem = local_filesystem();
    if let Some(pin) = &workspace.pinned_directory {
        filesystem
            .validate_directory(pin)
            .map_err(|_| Refusal::DirectoryUnavailable)?;
    }
    let start = workspace
        .pinned_directory
        .as_deref()
        .filter(|pin| filesystem.physically_contains(root, pin))
        .or_else(|| {
            source
                .map(crate::runtime::core_host::repositories::pane_directory)
                .filter(|cwd| filesystem.physically_contains(root, cwd))
        })
        .unwrap_or(root);
    filesystem
        .validate_directory(start)
        .map(|directory| directory.path().to_owned())
        .map_err(|_| Refusal::DirectoryUnavailable)
}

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
/// Whether an `OpenTab` from `source` joins the Worktree its source Tab already belongs to, while
/// the source shell is still inside it, `inventory`'s latest Git read lists it with a work tree,
/// and Git's own files still link it to the repository. Such a Tab joins no Worktree its source
/// Tab has not, as a Split does, so it needs no Git read of its own.
fn opens_in_source_worktree(
    inventory: &spaceterm_core::hierarchy::Inventory,
    workspace: Id,
    source: Option<Id>,
    root: &Path,
    path: &Path,
) -> bool {
    let Some(source) = source else {
        return false;
    };
    let Some(tab) = inventory
        .workspaces
        .iter()
        .find(|w| w.id == workspace)
        .and_then(|w| {
            w.tabs
                .iter()
                .find(|t| t.panes.iter().any(|p| p.id == source))
        })
    else {
        return false;
    };
    // A shell that left the Worktree can move its Workspace at the next synchronization, which
    // the Git preflight runs first, so only a shell still inside it skips that.
    let member = tab.worktree.as_deref() == Some(path)
        && tab.worktree_repository.as_deref() == Some(root)
        && tab
            .panes
            .iter()
            .find(|p| p.id == source)
            .is_some_and(|pane| {
                local_filesystem().physically_contains(
                    path,
                    crate::runtime::core_host::repositories::pane_directory(pane),
                )
            });
    let listed = inventory
        .repositories
        .as_ref()
        .and_then(|snapshot| snapshot.repository_worktrees(root))
        .is_some_and(|listing| {
            listing.worktrees.iter().any(|record| {
                record.root == path
                    && !record.missing
                    && record.head != spaceterm_core::repository::WorktreeHead::Bare
            })
        });
    member
        && listed
        && local_filesystem().validate_directory(path).is_ok()
        && linked_by_git(root, path)
}

/// Whether Git's own files still tie Worktree `path` to the repository whose Main Worktree is
/// `root`. Both must be physical, as Git records them. The Main Worktree needs its `.git`
/// directory and a configuration that certainly leaves it non-bare. A linked Worktree needs its
/// `.git` file to name an entry in the repository's `worktrees` directory whose `gitdir` file
/// names `path` back, spelled exactly as Git writes it. A Worktree moved or pruned since the last
/// Git read, a link or an ordinary directory in its place, and any file that is missing,
/// unreadable, a symbolic link or unexpectedly large fail, so Git decides instead.
fn linked_by_git(root: &Path, path: &Path) -> bool {
    let canonical = |file: &Path| std::fs::canonicalize(file).ok();
    if canonical(path).as_deref() != Some(path) || canonical(root).as_deref() != Some(root) {
        return false;
    }
    let dot_git = root.join(".git");
    let main_has_work_tree = std::fs::symlink_metadata(&dot_git).is_ok_and(|m| m.is_dir());
    if path == root {
        return main_has_work_tree
            && read_git_file(&dot_git.join("config")).is_some_and(|config| {
                !std::fs::exists(dot_git.join("config.worktree")).unwrap_or(true)
                    && never_bare(&config)
            });
    }
    // A bare Main Worktree is the repository's administrative directory itself.
    let common = if main_has_work_tree {
        dot_git
    } else {
        root.to_owned()
    };
    let Some(entry) = read_git_file(&path.join(".git"))
        .as_deref()
        .and_then(|link| link.strip_prefix("gitdir: "))
        .and_then(|entry| canonical(&path.join(entry.trim_end())))
    else {
        return false;
    };
    if entry.parent() != canonical(&common.join("worktrees")).as_deref() {
        return false;
    }
    // Git writes the absolute path followed by one newline. Any other spelling, including a
    // relative path, goes to Git, which decides whether it still names this Worktree.
    read_git_file(&entry.join("gitdir")).is_some_and(|back| {
        back.strip_suffix('\n')
            .is_some_and(|back| Path::new(back) == path.join(".git") && back.ends_with("/.git"))
    })
}

/// Reads one small Git administrative file without following a symbolic link or waiting on a
/// special file. The size limit applies to the open handle, so a replaced file cannot evade it.
fn read_git_file(file: &Path) -> Option<String> {
    use std::io::Read as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    const LIMIT: u64 = 64 * 1024;
    let handle = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(file)
        .ok()?;
    if !handle.metadata().ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    handle.take(LIMIT + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > LIMIT {
        return None;
    }
    String::from_utf8(bytes).ok()
}

/// Whether a repository configuration certainly leaves `core.bare` false. Only plain lines are
/// understood: blank lines and comments, a section header alone on its line, and `key = value`
/// entries. Any other line, an include, or a `bare` entry whose value is not false counts as
/// possibly bare, so Git decides.
fn never_bare(config: &str) -> bool {
    let plain_key =
        |key: &str| !key.is_empty() && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    config.lines().all(|line| {
        let line = line.trim();
        if line.is_empty() || line.starts_with(['#', ';']) {
            return true;
        }
        if let Some(header) = line.strip_prefix('[') {
            // `[section]` or `[section "subsection"]` with nothing after it.
            return header.find(']') == Some(header.len() - 1)
                && !header.to_ascii_lowercase().starts_with("include");
        }
        let Some((key, value)) = line.split_once('=') else {
            // A key alone is true.
            return plain_key(line) && !line.eq_ignore_ascii_case("bare");
        };
        let key = key.trim();
        // A trailing backslash continues the value on the next line, which is not read alone.
        if !plain_key(key) || value.ends_with('\\') {
            return false;
        }
        !key.eq_ignore_ascii_case("bare")
            || matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "false" | "no" | "off" | "0"
            )
    })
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
fn affected_worktree_tabs(inventory: &Inventory, root: &Path, path: &Path) -> Vec<AffectedTab> {
    inventory.affected_worktree_tabs_in(root, path, |directory| {
        directory.starts_with(path) || local_filesystem().physically_contains(path, directory)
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
        if let Operation::OpenTab {
            workspace,
            source,
            root,
            path,
            control,
        } = operation.clone()
        {
            // As a Split does, read the source Pane from the runtime inventory, with the
            // directory its shell reported most recently, which the next tick would synchronize.
            let mut next = self.state.clone();
            next.inventory = self.inventory();
            if let Some(source) = source
                && let Some(metadata) = self
                    .panes
                    .get(&source)
                    .and_then(|host| host.pane.as_ref())
                    .and_then(|pane| pane.runtime.metadata_snapshot())
            {
                next.present_repository_directory(
                    source,
                    metadata.repository_directory.as_ref().into(),
                );
            }
            if opens_in_source_worktree(&next.inventory, workspace, source, &root, &path) {
                next.apply(
                    device,
                    sequence,
                    Mutation::Worktree(operation),
                    &self.prototype.directory,
                    |_| false,
                )?;
                self.open_worktree_tab(
                    &mut next, device, sequence, workspace, source, root, path, control,
                )?;
                let revision = self.commit(next)?;
                let record = self
                    .state
                    .outcome(device, sequence)
                    .ok_or(Refusal::Missing)?
                    .clone();
                // Reveal follows the commit, as it does for a created Tab or Split.
                self.reveal(&record);
                return Ok(Answer::Outcome {
                    outcome: Box::new(record),
                    revision,
                });
            }
        }
        let mut next = self.state.clone();
        next.apply(
            device,
            sequence,
            Mutation::Worktree(operation.clone()),
            &self.prototype.directory,
            |_| false,
        )?;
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
    /// Adds the Tab of a confirmed `OpenTab` to `next` and settles its outcome there.
    #[expect(
        clippy::too_many_arguments,
        reason = "the fields of one OpenTab operation"
    )]
    fn open_worktree_tab(
        &self,
        next: &mut State,
        device: Id,
        sequence: u64,
        workspace: Id,
        source: Option<Id>,
        root: PathBuf,
        path: PathBuf,
        control: spaceterm_core::hierarchy::CreateControl,
    ) -> Result<(), Refusal> {
        let creator = control.creator(device, &self.inventory());
        let selected = next
            .inventory
            .workspaces
            .iter()
            .find(|w| w.id == workspace)
            .ok_or(Refusal::Missing)
            .and_then(|w| starting_directory(w, source, &path))
            .and_then(|start| next.add_worktree_tab(creator, workspace, root, path, start));
        let outcome = match selected {
            Ok(target) => Outcome::Accepted { target },
            Err(_) => Outcome::WorktreeFailed(Error::Unavailable),
        };
        next.finish_worktree(device, sequence, outcome)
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
            preparing::Prepared::Open {
                workspace,
                source,
                root,
                path,
                control,
            } => {
                self.open_worktree_tab(
                    &mut next, device, sequence, workspace, source, root, path, control,
                )?;
                self.commit_retained(next)?;
                self.writes.operation = None;
                if let Some(record) = self.state.outcome(device, sequence).cloned() {
                    self.reveal(&record);
                }
            }
            preparing::Prepared::Write(write) => {
                let checked = (|| {
                    if let Some(removal) = &write.removal {
                        removal.apply(device, &self.inventory(), &mut next)?;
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
                        // Reserve capacity before Git starts, without publishing a speculative Tab.
                        next.clone()
                            .add_worktree_tab(
                                Some(device),
                                *workspace,
                                root.clone(),
                                path.clone(),
                                path.clone(),
                            )
                            .map_err(|_| Error::Unavailable)?;
                    }
                    Ok(())
                })();
                if let Err(error) = checked {
                    return self.settle_worktree(device, sequence, Err(error));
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
                    match path.and_then(|path| {
                        next.add_worktree_tab(creator, workspace, root, path.clone(), path)
                            .ok()
                    }) {
                        Some(target) => Outcome::Accepted { target },
                        None => Outcome::WorktreeFailed(Error::Interrupted),
                    }
                } else {
                    Outcome::Accepted { target: device }
                }
            }
        };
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
        repository_tests::{GitFixture, finish_write, git_facts, read_worktree, review_removal},
        tests::{create_workspace, host, screen, size, workspace_inventory},
    };

    mod close_fallback {
        include!("worktrees/close_fallback_tests.rs");
    }

    /// A new Tab from a shell that left its Tab's Worktree goes through the Git preflight, which
    /// synchronizes first, because that shell can move its Workspace to another repository.
    #[test]
    fn a_new_tab_from_a_shell_outside_its_worktree_waits_for_git() {
        use spaceterm_core::hierarchy::CreateControl;
        let git = GitFixture::new();
        let elsewhere = GitFixture::new();
        let tree = git.0.join("linked");
        git.git(&["worktree", "add", "-b", "feature", tree.to_str().unwrap()]);
        let mut prototype = host();
        prototype.directory = git.0.clone();
        let mut host = WorkspaceHost::new(prototype);
        let workspace = create_workspace(&mut host, 1);
        git_facts(&mut host, &git.0, |facts| {
            facts
                .worktrees
                .as_ref()
                .is_some_and(|listing| listing.worktrees.iter().any(|w| w.root == tree))
        });
        let open = |source| Operation::OpenTab {
            workspace,
            source,
            root: git.0.clone(),
            path: tree.clone(),
            control: CreateControl::Creator,
        };
        let Outcome::Accepted { target: first } = finish_write(&mut host, 2, open(None)) else {
            panic!("open a Tab in the linked Worktree")
        };
        let source = workspace_inventory(&mut host).workspaces[0]
            .tabs
            .iter()
            .find(|tab| tab.id == first)
            .unwrap()
            .root_pane;
        host.state
            .present_repository_directory(source, elsewhere.0.clone());
        let reply = host.request(
            [1; 32],
            [1; 32],
            Request::Mutate {
                sequence: 3,
                mutation: Mutation::Worktree(open(Some(source))),
            },
        );
        assert!(
            matches!(reply, Reply::MutationPending),
            "a shell outside the Worktree waits for synchronization: {reply:?}"
        );
        host.finish_worktrees(true).unwrap();
        host.shutdown().unwrap();
    }

    #[test]
    fn created_worktree_tabs_apply_creation_control_and_reveal_to_the_origin() {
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
            let tabs = &updated.workspaces[0].tabs;
            assert_eq!(tabs.len(), initial.workspaces[0].tabs.len() + 1);
            let tab = tabs.iter().find(|t| t.id == target).unwrap();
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
                assert_eq!((reveals[0].tab, reveals[0].pane), (tab.id, pane.id));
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

    #[test]
    fn a_device_revoked_while_opening_a_worktree_tab_is_forgotten_once_it_opens() {
        let git = GitFixture::new();
        let tree = git.0.join("linked");
        git.git(&["worktree", "add", "-b", "feature", tree.to_str().unwrap()]);
        revoke_during(&git, |workspace| Operation::OpenTab {
            workspace,
            source: None,
            root: git.0.clone(),
            path: tree.clone(),
            control: spaceterm_core::hierarchy::CreateControl::Creator,
        });
    }

    #[test]
    fn splitting_a_worktree_pane_keeps_its_scope_when_the_pin_or_cwd_is_outside() {
        use spaceterm_core::hierarchy::Axis;
        let git = GitFixture::new();
        let tree = git.0.join("linked");
        git.git(&["worktree", "add", "-b", "feature", tree.to_str().unwrap()]);
        let mut prototype = host();
        prototype.directory = git.0.clone();
        let mut host = WorkspaceHost::new(prototype);
        let workspace = create_workspace(&mut host, 1);
        assert!(
            matches!(host.request([1; 32], [1; 32], Request::Mutate { sequence: 2, mutation: Mutation::PinWorkspace { workspace, version: 0, directory: Some(git.0.clone()) } }), Reply::Outcome(record) if matches!(record.outcome, Outcome::Accepted { .. }))
        );
        let Outcome::Accepted { target: tab } = finish_write(
            &mut host,
            3,
            Operation::OpenTab {
                workspace,
                root: git.0.clone(),
                path: tree.clone(),
                source: None,
                control: spaceterm_core::hierarchy::CreateControl::Creator,
            },
        ) else {
            panic!("Worktree Tab");
        };
        let source = host.state.inventory.workspaces[0]
            .tabs
            .iter()
            .find(|t| t.id == tab)
            .unwrap()
            .root_pane;
        host.state.confirm_directory(source, git.0.clone());
        let Reply::Outcome(record) = host.request(
            [1; 32],
            [1; 32],
            Request::Mutate {
                sequence: 4,
                mutation: Mutation::SplitPane {
                    workspace,
                    tab,
                    source,
                    axis: Axis::Right,
                    control: spaceterm_core::hierarchy::CreateControl::Creator,
                },
            },
        ) else {
            panic!("split");
        };
        let Outcome::Accepted { target: pane } = record.outcome else {
            panic!("accepted split");
        };
        assert_eq!(host.state.pane(pane).unwrap().2.starting_directory, tree);
        assert!(
            host.panes.is_empty(),
            "membership creates no implicit shell"
        );
        let Reply::Attached { lease } = host.request(
            [1; 32],
            [2; 32],
            Request::SelectPane {
                pane,
                explicit: true,
                size: PaneSize {
                    columns: 240,
                    ..size()
                },
                style: None,
            },
        ) else {
            panic!("explicit split shell");
        };
        crate::runtime::core_host::tests::command(
            &mut host,
            2,
            lease,
            "printf '\\nSPLIT-CWD:%s\\n' \"$PWD\"\n",
        );
        crate::runtime::core_host::tests::await_text(
            &mut host,
            lease,
            &format!("SPLIT-CWD:{}", tree.display()),
        );
        let pin = git.0.join("lost-pin");
        std::fs::create_dir(&pin).unwrap();
        assert!(matches!(host.request([1; 32], [1; 32], Request::Mutate {
            sequence: 5, mutation: Mutation::PinWorkspace { workspace, version: 1, directory: Some(pin.clone()) },
        }), Reply::Outcome(record) if matches!(record.outcome, Outcome::Accepted { .. })));
        std::fs::remove_dir(&pin).unwrap();
        let mutation = Mutation::SplitPane {
            workspace,
            tab,
            source,
            axis: Axis::Down,
            control: spaceterm_core::hierarchy::CreateControl::Creator,
        };
        assert!(
            matches!(host.request([1; 32], [1; 32], Request::Mutate { sequence: 6, mutation: mutation.clone() }), Reply::Outcome(record) if record.outcome == Outcome::Invalid)
        );
        std::fs::create_dir(&pin).unwrap();
        assert!(
            matches!(host.request([1; 32], [1; 32], Request::Mutate { sequence: 6, mutation: mutation.clone() }), Reply::Outcome(record) if record.outcome == Outcome::Invalid),
            "repair cannot change the original outcome"
        );
        assert!(
            matches!(host.request([1; 32], [1; 32], Request::Mutate { sequence: 7, mutation }), Reply::Outcome(record) if matches!(record.outcome, Outcome::Accepted { .. })),
            "a fresh edit can proceed"
        );
        host.shutdown().unwrap();
    }

    #[test]
    fn confirmed_worktree_close_ends_its_shell_and_preserves_git_and_the_outside_tab() {
        use crate::runtime::core_host::tests::{await_text, command};
        use spaceterm_core::hierarchy::CloseTarget;
        let git = GitFixture::new();
        let tree = git.0.join("linked");
        git.git(&["worktree", "add", "-b", "feature", tree.to_str().unwrap()]);
        std::fs::write(tree.join("kept"), b"kept").unwrap();
        let mut prototype = host();
        prototype.directory = git.0.clone();
        let mut host = WorkspaceHost::new(prototype);
        let workspace = create_workspace(&mut host, 1);
        let outside = host.state.inventory.workspaces[0].root_tab;
        let Outcome::Accepted { target: tab } = finish_write(
            &mut host,
            2,
            Operation::OpenTab {
                workspace,
                root: git.0.clone(),
                path: tree.clone(),
                source: None,
                control: spaceterm_core::hierarchy::CreateControl::Creator,
            },
        ) else {
            panic!("open Worktree");
        };
        assert!(host.panes.is_empty(), "creating membership starts no shell");
        let pane = host.state.inventory.workspaces[0]
            .tabs
            .iter()
            .find(|t| t.id == tab)
            .unwrap()
            .root_pane;
        let Reply::Attached { lease } = host.request(
            [1; 32],
            [2; 32],
            Request::SelectPane {
                pane,
                explicit: true,
                size: PaneSize {
                    columns: 240,
                    ..size()
                },
                style: None,
            },
        ) else {
            panic!("explicit shell");
        };
        command(
            &mut host,
            2,
            lease,
            "printf '\\nSOURCE-CWD:%s\\n' \"$PWD\"\n",
        );
        await_text(&mut host, lease, &format!("SOURCE-CWD:{}", tree.display()));
        let target = CloseTarget::Worktree { workspace, tab };
        let confirmation = workspace_inventory(&mut host)
            .close_confirmation(target)
            .unwrap();
        assert!(confirmation.panes.iter().any(|pane| pane.session.is_some()));
        assert!(
            matches!(host.request([3; 32], [3; 32], Request::Mutate { sequence: 1, mutation: Mutation::Close { target, confirmation } }), Reply::Outcome(record) if record.outcome == Outcome::Accepted { target: workspace })
        );
        host.tick(Instant::now());
        assert_eq!(
            host.state.inventory.workspaces[0]
                .tabs
                .iter()
                .map(|tab| tab.id)
                .collect::<Vec<_>>(),
            [outside]
        );
        assert_eq!(std::fs::read(tree.join("kept")).unwrap(), b"kept");
        git.git(&["show-ref", "--verify", "refs/heads/feature"]);
        git.git(&["worktree", "list", "--porcelain"]);
        assert!(
            host.panes
                .get(&pane)
                .is_none_or(|host| host.pane.as_ref().is_none_or(|pane| pane.ended))
        );
        host.shutdown().unwrap();
    }

    #[test]
    fn worktree_tabs_use_the_source_directory_and_contained_pin_before_the_root() {
        let git = GitFixture::new();
        let tree = git.0.join("linked");
        git.git(&["worktree", "add", "-b", "feature", tree.to_str().unwrap()]);
        let cwd = tree.join("src");
        let pin = tree.join("pinned");
        std::fs::create_dir(&cwd).unwrap();
        std::fs::create_dir(&pin).unwrap();
        let mut prototype = host();
        prototype.directory = git.0.clone();
        let mut host = WorkspaceHost::new(prototype);
        let workspace = create_workspace(&mut host, 1);
        let source = host.state.inventory.workspaces[0].tabs[0].root_pane;
        host.state.confirm_directory(source, cwd.clone());
        for (index, (pinned, expected)) in [
            (None, cwd.clone()),
            (Some(pin.clone()), pin),
            (Some(git.0.clone()), cwd),
        ]
        .into_iter()
        .enumerate()
        {
            let pin_sequence = 2 + index as u64 * 2;
            assert!(matches!(host.request([1; 32], [1; 32], Request::Mutate {
                sequence: pin_sequence,
                mutation: Mutation::PinWorkspace { workspace, version: index as u64, directory: pinned },
            }), Reply::Outcome(record) if matches!(record.outcome, Outcome::Accepted { .. })));
            let Outcome::Accepted { target } = finish_write(
                &mut host,
                pin_sequence + 1,
                Operation::OpenTab {
                    workspace,
                    root: git.0.clone(),
                    path: tree.clone(),
                    source: Some(source),
                    control: spaceterm_core::hierarchy::CreateControl::Creator,
                },
            ) else {
                panic!("open Worktree Tab");
            };
            let workspace = &host.state.inventory.workspaces[0];
            let tab = workspace.tabs.iter().find(|tab| tab.id == target).unwrap();
            assert_eq!(
                (tab.worktree.as_ref(), &tab.panes[0].starting_directory),
                (Some(&tree), &expected)
            );
            if index == 0 {
                let pane = tab.root_pane;
                assert!(host.panes.is_empty(), "New Tab starts no implicit shell");
                let Reply::Attached { lease } = host.request(
                    [1; 32],
                    [2; 32],
                    Request::SelectPane {
                        pane,
                        explicit: true,
                        size: PaneSize {
                            columns: 240,
                            ..size()
                        },
                        style: None,
                    },
                ) else {
                    panic!("explicit new Tab shell");
                };
                crate::runtime::core_host::tests::command(
                    &mut host,
                    2,
                    lease,
                    "printf '\\nTAB-CWD:%s\\n' \"$PWD\"\n",
                );
                crate::runtime::core_host::tests::await_text(
                    &mut host,
                    lease,
                    &format!("TAB-CWD:{}", expected.display()),
                );
            }
        }
        host.shutdown().unwrap();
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
        create_workspace(&mut host, 1);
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
    fn a_worktree_write_never_publishes_main_membership_for_a_nested_worktree() {
        use spaceterm_core::worktree::{Branch, BranchName, Operation};
        let git = GitFixture::new();
        let nested = git.0.join("nested");
        git.git(&["worktree", "add", "-b", "nested", nested.to_str().unwrap()]);
        let mut prototype = host();
        prototype.directory = nested.clone();
        let mut host = WorkspaceHost::new(prototype);
        let workspace = create_workspace(&mut host, 1);
        let initial = git_facts(&mut host, &nested, |facts| facts.worktrees.is_some());
        let root_tab = initial.workspaces[0].root_tab;
        assert!(matches!(
            finish_write(
                &mut host,
                2,
                Operation::Create {
                    control: spaceterm_core::hierarchy::CreateControl::Creator,
                    workspace,
                    root: git.0.clone(),
                    path: git.0.join("other"),
                    branch: Branch::New {
                        name: "other".into(),
                        base: BranchName::Local("main".into())
                    },
                }
            ),
            spaceterm_core::hierarchy::Outcome::Accepted { .. }
        ));
        let tab = host.state.inventory.workspaces[0]
            .tabs
            .iter()
            .find(|t| t.id == root_tab)
            .unwrap();
        assert_eq!(tab.worktree.as_ref(), Some(&nested));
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
    fn removal_captures_symlinked_pane_directories_in_other_unattached_workspaces() {
        let git = GitFixture::new();
        let tree = git.0.join("linked");
        git.git(&["worktree", "add", "-b", "linked", tree.to_str().unwrap()]);
        let alias = git.0.join("alias");
        std::os::unix::fs::symlink(&tree, &alias).unwrap();
        let mut prototype = host();
        prototype.directory = git.0.clone();
        let mut host = WorkspaceHost::new(prototype);
        create_workspace(&mut host, 1);
        create_workspace(&mut host, 2);
        let pane = host.state.inventory.workspaces[1].tabs[0].root_pane;
        // Shell integration retains logical $PWD while the Tab keeps its original membership.
        host.state.inventory.workspaces[1].tabs[0].worktree = Some(git.0.clone());
        host.state.inventory.workspaces[1].tabs[0].panes[0].confirmed_directory = Some(alias);
        let review = review_removal(&mut host, &git.0, &tree);
        assert_eq!(
            review.tabs.len(),
            1,
            "review includes the physically contained Pane"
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
        assert!(
            workspace_inventory(&mut host)
                .close
                .unwrap()
                .sessions
                .iter()
                .all(|p| p.session.is_none())
        );
        host.shutdown().unwrap();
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
        let workspace = create_workspace(&mut host, 1);
        let Outcome::Accepted { target: tab } = finish_write(
            &mut host,
            2,
            Operation::OpenTab {
                workspace,
                root: git.0.clone(),
                path: tree.clone(),
                source: None,
                control: spaceterm_core::hierarchy::CreateControl::Creator,
            },
        ) else {
            panic!("open Worktree");
        };
        let pane = host.state.inventory.workspaces[0]
            .tabs
            .iter()
            .find(|t| t.id == tab)
            .unwrap()
            .root_pane;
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
            3,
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
