//! One command execution against an admitted server. Resolution uses one frozen snapshot;
//! accepted mutations refresh output facts without retargeting the command.
use super::{
    backend::Read,
    dispatch::Dispatch,
    output::{Output, value},
    *,
};
use crate::{
    args::{Command, Global, PaneCommand, TabCommand, WorkspaceCommand, WorktreeCommand},
    contract::*,
    list,
    scope::{self, ScopeArgs, TargetData},
};
use spaceterm_core::{
    hierarchy::{self, CloseTarget, Outcome},
    labels,
    worktree::{Read as WorktreeRead, ReadReply, Removal},
};
use std::path::Path;

pub struct Environment<'a> {
    pub identity: &'a str,
    pub local: bool,
    pub cwd: &'a Path,
    pub current_identity: Option<&'a str>,
    pub current_machine: Option<&'a str>,
    pub current_pane: Option<&'a str>,
    pub agent: bool,
    pub now: i64,
    pub confirmation: Option<&'a str>,
    /// The desktop on this machine, which `show` asks.
    pub desktop: &'a dyn crate::desktop::Desktop,
}

pub fn handles(command: &Command) -> bool {
    matches!(
        command,
        Command::List(_)
            | Command::Show(_)
            | Command::Workspace(_)
            | Command::Tab(_)
            | Command::Worktree(_)
            | Command::Pane(PaneCommand::Split { .. } | PaneCommand::Close { .. })
    )
}

/// Route-dependent usage errors precede admission, recovery and every effect.
pub fn validate(command: &Command, local: bool) -> Result<(), Failure> {
    fn path(path: Option<&Path>, local: bool, argument: &'static str) -> Result<(), Failure> {
        if let Some(path) = path
            && (path.as_os_str().is_empty()
                || path.as_os_str().as_encoded_bytes().contains(&0)
                || (!local
                    && !path.is_absolute()
                    && !path.as_os_str().as_encoded_bytes().starts_with(b"~/")))
        {
            return Err(Failure::with(
                Code::InvalidArguments,
                Details::Usage(UsageDetails {
                    argument: Some(argument.into()),
                    kind: UsageKind::RelativePath,
                }),
            ));
        }
        Ok(())
    }
    fn name(name: &str, argument: &'static str) -> Result<(), Failure> {
        if name.is_empty() || name.len() > 256 || name.chars().any(char::is_control) {
            return Err(Failure::with(
                Code::InvalidArguments,
                Details::Usage(UsageDetails {
                    argument: Some(argument.into()),
                    kind: UsageKind::Other,
                }),
            ));
        }
        Ok(())
    }
    match command {
        Command::Workspace(WorkspaceCommand::Create { name: n, directory }) => {
            name(n, "<NAME>")?;
            path(directory.as_deref(), local, "--directory")?;
        }
        Command::Workspace(WorkspaceCommand::Rename { new_name, .. }) => {
            name(new_name, "<NEW_NAME>")?
        }
        Command::Workspace(WorkspaceCommand::Pin { directory, .. }) => {
            path(Some(directory), local, "<DIR>")?
        }
        Command::Worktree(WorktreeCommand::Create { path: p, .. }) => {
            path(p.as_deref(), local, "--path")?
        }
        _ => {}
    }
    Ok(())
}

pub fn run(
    command: &Command,
    global: &Global,
    env: &Environment<'_>,
    journal: &mut dyn Dispatch,
    reader: &mut dyn Read,
    machine_name: &str,
    route: &str,
) -> Output {
    let path = command.path();
    if let Err(failure) = validate(command, env.local) {
        return Output::failed(path, None, failure, serde_json::json!({}), String::new());
    }
    let core = MachineRef {
        name: machine_name.into(),
        route: route.into(),
        id: hex(&journal.machine_id()),
    };
    let mut recovered = match journal.resolve_leftovers() {
        Ok(recovered) => recovered,
        Err(failure) => {
            return Output::failed(
                path,
                Some(core),
                failure,
                serde_json::json!({}),
                String::new(),
            );
        }
    };
    let result = execute(command, global, env, journal, reader, &core);
    recovered.extend_from_slice(journal.recovered());
    let mut output = match result {
        Ok(output) => output,
        Err(error) => error.output(path, core),
    };
    if !recovered.is_empty() {
        output.envelope.warnings.push(Warning::new(
            WarningCode::RecoveredOperation,
            WarningDetails::Recovered {
                count: recovered.len().try_into().unwrap_or(u32::MAX),
            },
        ));
        let mut text = String::new();
        for recovered in &recovered {
            let identity = match &recovered.identity {
                RecoveredIdentity::Base => "base",
                RecoveredIdentity::Agent(name) => name.as_str(),
            };
            let state = match recovered.outcome.state {
                RecoveredState::Applied => "applied",
                RecoveredState::Refused => "refused",
                RecoveredState::Unknown => "unknown",
            };
            text.push_str(&format!(
                "Recovered operation {} ({identity}): {state}\n",
                recovered.operation
            ));
        }
        text.push_str(&output.text);
        output.text = text;
        output.envelope.data.recovered_operations = recovered;
    }
    output.diagnostics.push_str(match output.envelope.status {
        Status::Ok => "progress: completed\n",
        Status::ConfirmationRequired => "progress: waiting for confirmation\n",
        Status::Error => "progress: stopped\n",
    });
    output
}

struct Error {
    failure: Failure,
    data: Box<serde_json::Value>,
    text: String,
}
impl Error {
    fn output(self, command: &str, core: MachineRef) -> Output {
        Output::failed(command, Some(core), self.failure, *self.data, self.text)
    }
}
impl From<Failure> for Error {
    fn from(failure: Failure) -> Self {
        Self {
            failure,
            data: Box::new(serde_json::json!({})),
            text: String::new(),
        }
    }
}
impl From<Code> for Error {
    fn from(code: Code) -> Self {
        Failure::new(code).into()
    }
}
impl From<scope::TargetError> for Error {
    fn from(error: scope::TargetError) -> Self {
        let (failure, data) = error.into_parts();
        let text = scope::data_text(&data);
        let data = match data {
            TargetData::None => serde_json::json!({}),
            TargetData::Candidates(data) => value(data),
            TargetData::Mismatch(data) => value(data),
        };
        Self {
            failure,
            data: Box::new(data),
            text,
        }
    }
}
impl From<WorkError> for Error {
    fn from(e: WorkError) -> Self {
        match e {
            WorkError::Target(e) => e.into(),
            WorkError::Code(e) => e.into(),
        }
    }
}

fn snapshot(reader: &mut dyn Read, core: Id) -> Result<Snapshot, Error> {
    let inventory = reader.inventory()?;
    Ok(Snapshot {
        core,
        repositories: inventory.repositories.clone(),
        inventory,
    })
}
fn submit(journal: &mut dyn Dispatch, mutation: Mutation) -> Result<Id, Error> {
    let outcome = journal.submit(mutation)?;
    from_outcome(&outcome)?;
    match outcome {
        Outcome::Accepted { target } => Ok(target),
        _ => Err(Code::OutcomeUnconfirmed.into()),
    }
}

fn execute(
    command: &Command,
    _global: &Global,
    env: &Environment<'_>,
    journal: &mut dyn Dispatch,
    reader: &mut dyn Read,
    core: &MachineRef,
) -> Result<Output, Error> {
    let initial = snapshot(reader, journal.machine_id())?;
    let current = scope::current_from_context(
        &initial,
        env.identity,
        env.current_identity,
        env.current_machine,
        env.current_pane,
    );
    let home = reader.home()?;
    let paths = paths::Paths {
        local: env.local,
        cwd: env.cwd,
        home: &home,
    };
    let args = command_scope(command);
    let control = create_control(env.agent, current.as_ref(), &initial);
    let path = command.path();
    match command {
        Command::List(_) => {
            let target = scope::resolve(
                &initial,
                &args,
                current.as_ref(),
                scope::Want::Core,
                scope::Effect::Passive,
            )?;
            let facts = reader.panes(&initial, &target)?;
            let ReadReply::MachineFacts(facts_machine) =
                reader.worktree(WorktreeRead::MachineFacts)?
            else {
                return Err(Code::ProtocolError.into());
            };
            let sessions = initial.inventory.close.as_ref().map_or(0, |c| {
                c.sessions
                    .iter()
                    .filter(|s| s.session.is_some())
                    .count()
                    .try_into()
                    .unwrap_or(u32::MAX)
            });
            let data = list::build(
                &initial,
                &target,
                ListMachine {
                    name: facts_machine.machine,
                    os: facts_machine.operating_system,
                    version: facts_machine.version,
                    sessions,
                },
                &facts,
            )?;
            let text = list::text(&data);
            Ok(Output::ok(
                path,
                core.clone(),
                data,
                text,
                &scope::target_steps(&initial, &target),
            ))
        }
        Command::Show(_) => {
            // The deepest explicit level is shown. Without one, the current Pane is.
            let want = if args.pane.is_some() || (args.workspace.is_none() && args.tab.is_none()) {
                scope::Want::Pane
            } else if args.tab.is_some() {
                scope::Want::Tab
            } else {
                scope::Want::Workspace
            };
            let target = scope::resolve(
                &initial,
                &args,
                current.as_ref(),
                want,
                scope::Effect::Passive,
            )?;
            let request = spaceterm::desktop_channel::Request::Show {
                core: initial.core,
                workspace: target.workspace.ok_or(Code::ProtocolError)?,
                tab: if want == scope::Want::Workspace {
                    None
                } else {
                    Some(target.tab.ok_or(Code::ProtocolError)?)
                },
                pane: if want == scope::Want::Pane {
                    Some(target.pane.ok_or(Code::ProtocolError)?)
                } else {
                    None
                },
            };
            crate::desktop::ask(env.desktop, &request)?;
            let steps = scope::target_steps(&initial, &target);
            Ok(Output::ok(
                path,
                core.clone(),
                Shown {
                    target: steps.clone(),
                },
                "Showed in the desktop.\n".into(),
                &steps,
            ))
        }
        Command::Workspace(WorkspaceCommand::Create { name, directory }) => {
            let directory = directory.as_deref().map(|p| paths.resolve(p)).transpose()?;
            let id = submit(
                journal,
                workspace::create(name.clone(), directory, control)?,
            )?;
            let updated = snapshot(reader, initial.core)?;
            let workspace = updated
                .inventory
                .workspaces
                .iter()
                .find(|w| w.id == id)
                .ok_or(Code::ProtocolError)?;
            let steps = vec![TargetStep {
                level: Level::Workspace,
                id: Some(hex(&id)),
                label: Some(workspace.name.clone()),
                source: Source::Created,
            }];
            let data = WorkspaceChange {
                target: steps.clone(),
                workspace: workspace_ref(workspace),
                directory: Some(
                    workspace
                        .tabs
                        .iter()
                        .find(|t| t.id == workspace.root_tab)
                        .and_then(|t| t.panes.iter().find(|p| p.id == t.root_pane))
                        .ok_or(Code::ProtocolError)?
                        .starting_directory
                        .to_string_lossy()
                        .into_owned(),
                ),
                revision: updated.inventory.revision,
            };
            let text = format!(
                "Created Workspace id:{}\nDirectory: {}\n",
                hex(&id),
                data.directory.as_deref().ok_or(Code::ProtocolError)?
            );
            Ok(Output::ok(path, core.clone(), data, text, &steps))
        }
        Command::Workspace(WorkspaceCommand::Rename { new_name, .. }) => {
            let plan = workspace::rename(&initial, &args, current.as_ref(), new_name.clone())?;
            let steps = scope::target_steps(&initial, &plan.target);
            let id = submit(journal, plan.mutation)?;
            let updated = snapshot(reader, initial.core)?;
            let workspace = updated
                .inventory
                .workspaces
                .iter()
                .find(|w| w.id == id)
                .ok_or(Code::ProtocolError)?;
            Ok(Output::ok(
                path,
                core.clone(),
                WorkspaceChange {
                    target: steps.clone(),
                    workspace: workspace_ref(workspace),
                    directory: None,
                    revision: updated.inventory.revision,
                },
                format!("Renamed Workspace id:{}\n", hex(&id)),
                &steps,
            ))
        }
        Command::Workspace(WorkspaceCommand::Pin { .. } | WorkspaceCommand::Unpin { .. }) => {
            let directory = match command {
                Command::Workspace(WorkspaceCommand::Pin { directory, .. }) => {
                    Some(paths.resolve(directory)?)
                }
                _ => None,
            };
            let plan = workspace::pin(&initial, &args, current.as_ref(), directory)?;
            let steps = scope::target_steps(&initial, &plan.target);
            let id = submit(journal, plan.mutation)?;
            let updated = snapshot(reader, initial.core)?;
            let workspace = updated
                .inventory
                .workspaces
                .iter()
                .find(|w| w.id == id)
                .ok_or(Code::ProtocolError)?;
            let pinned_directory = workspace
                .pinned_directory
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned());
            let text = match &pinned_directory {
                Some(directory) => {
                    format!("Pinned Workspace id:{}\nDirectory: {directory}\n", hex(&id))
                }
                None => format!("Unpinned Workspace id:{}\n", hex(&id)),
            };
            Ok(Output::ok(
                path,
                core.clone(),
                WorkspacePin {
                    target: steps.clone(),
                    workspace: workspace_ref(workspace),
                    pinned_directory,
                    revision: updated.inventory.revision,
                },
                text,
                &steps,
            ))
        }
        Command::Tab(TabCommand::Create { .. }) | Command::Pane(PaneCommand::Split { .. }) => {
            let plan = match command {
                Command::Tab(TabCommand::Create { after, before, .. }) => {
                    let anchor = after
                        .clone()
                        .map(tab::Anchor::After)
                        .or_else(|| before.clone().map(tab::Anchor::Before));
                    tab::create(&initial, &args, anchor.as_ref(), current.as_ref(), control)?
                }
                Command::Pane(PaneCommand::Split { down, .. }) => pane::split(
                    &initial,
                    &args,
                    current.as_ref(),
                    if *down {
                        hierarchy::Axis::Down
                    } else {
                        hierarchy::Axis::Right
                    },
                    control,
                )?,
                _ => unreachable!(),
            };
            let source = match &plan.mutation {
                Mutation::CreateTab { source, .. } => *source,
                Mutation::SplitPane { source, .. } => Some(*source),
                _ => None,
            };
            let steps = scope::target_steps(&initial, &plan.target);
            let id = submit(journal, plan.mutation)?;
            let updated = snapshot(reader, initial.core)?;
            let (tab, pane) = if matches!(command, Command::Tab(_)) {
                let tab = updated
                    .inventory
                    .workspaces
                    .iter()
                    .flat_map(|w| &w.tabs)
                    .find(|t| t.id == id)
                    .ok_or(Code::ProtocolError)?;
                (
                    tab,
                    tab.panes
                        .iter()
                        .find(|p| p.id == tab.root_pane)
                        .ok_or(Code::ProtocolError)?,
                )
            } else {
                updated
                    .inventory
                    .workspaces
                    .iter()
                    .flat_map(|w| &w.tabs)
                    .find_map(|t| t.panes.iter().find(|p| p.id == id).map(|p| (t, p)))
                    .ok_or(Code::ProtocolError)?
            };
            let data = Created {
                target: steps.clone(),
                directory: pane.starting_directory.to_string_lossy().into_owned(),
                tab: tab_ref(tab),
                pane: CreatedPane {
                    id: hex(&pane.id),
                    directory: pane.starting_directory.to_string_lossy().into_owned(),
                    control: created_control(control, pane),
                },
                source_pane: source.as_ref().map(hex),
                revision: updated.inventory.revision,
            };
            Ok(Output::ok(
                path,
                core.clone(),
                data,
                format!(
                    "Created Pane id:{}\nDirectory: {}\n",
                    hex(&pane.id),
                    pane.starting_directory.to_string_lossy()
                ),
                &steps,
            ))
        }
        Command::Workspace(WorkspaceCommand::Kill { confirm, .. }) => {
            let (target, close) = workspace::kill(&initial, &args, current.as_ref())?;
            close_work(
                path,
                &initial,
                CloseRequest {
                    target,
                    close,
                    token: confirm.as_deref().or(env.confirmation),
                },
                env,
                journal,
                reader,
                core,
            )
        }
        Command::Pane(PaneCommand::Close { confirm, .. }) => {
            let (target, close) = pane::close(&initial, &args, current.as_ref())?;
            close_work(
                path,
                &initial,
                CloseRequest {
                    target,
                    close,
                    token: confirm.as_deref().or(env.confirmation),
                },
                env,
                journal,
                reader,
                core,
            )
        }
        Command::Tab(TabCommand::Close { confirm, .. }) => {
            let (target, close) = tab::close(&initial, &args, current.as_ref())?;
            close_work(
                path,
                &initial,
                CloseRequest {
                    target,
                    close,
                    token: confirm.as_deref().or(env.confirmation),
                },
                env,
                journal,
                reader,
                core,
            )
        }
        Command::Worktree(WorktreeCommand::Create {
            branch,
            base,
            path: p,
            ..
        }) => {
            let target = scope::resolve(
                &initial,
                &args,
                current.as_ref(),
                scope::Want::Workspace,
                scope::Effect::Mutating,
            )?;
            let workspace = target.workspace.ok_or(Code::NotFound)?;
            let repos = initial.repositories.as_ref().ok_or(Code::NotFound)?;
            let root =
                spaceterm_core::organize::workspace_worktrees(&initial.inventory, repos, workspace)
                    .ok_or(Code::NotFound)?
                    .main_root
                    .clone();
            let ReadReply::Context {
                settings,
                home: core_home,
                branches,
                ..
            } = reader.worktree(WorktreeRead::Context { root })?
            else {
                return Err(Code::ProtocolError.into());
            };
            let paths = paths::Paths {
                local: env.local,
                cwd: env.cwd,
                home: &core_home,
            };
            let context = worktree::Context {
                branches: &branches,
                settings: &settings,
                paths: &paths,
            };
            let plan = worktree::create(
                &initial,
                &args,
                current.as_ref(),
                &worktree::CreateArgs {
                    name: branch,
                    base: base.as_deref(),
                    path: p.as_deref(),
                    control,
                },
                &context,
            )?;
            let Mutation::Worktree(spaceterm_core::worktree::Operation::Create { branch, .. }) =
                &plan.mutation
            else {
                unreachable!()
            };
            let branch = branch.name().to_owned();
            let id = submit(journal, plan.mutation)?;
            let updated = snapshot(reader, initial.core)?;
            let created = updated
                .inventory
                .workspaces
                .iter()
                .find(|w| w.id == id)
                .ok_or(Code::ProtocolError)?;
            let actual_path = created
                .pinned_directory
                .as_ref()
                .ok_or(Code::ProtocolError)?;
            let pane = created
                .tabs
                .iter()
                .find(|t| t.id == created.root_tab)
                .and_then(|t| t.panes.iter().find(|p| p.id == t.root_pane))
                .ok_or(Code::ProtocolError)?;
            let mut steps = scope::target_steps(&initial, &plan.target);
            steps.push(TargetStep {
                level: Level::Workspace,
                id: Some(hex(&id)),
                label: Some(created.name.clone()),
                source: Source::Created,
            });
            let data = WorktreeCreate {
                target: steps.clone(),
                workspace: workspace_ref(created),
                group: created.group.as_ref().map(WorkspaceGroup::from),
                worktree: WorktreeRef {
                    path: actual_path.to_string_lossy().into_owned(),
                    branch,
                },
                directory: pane.starting_directory.to_string_lossy().into_owned(),
                control: created_control(control, pane),
                revision: updated.inventory.revision,
            };
            let text = format!(
                "Created Worktree.\nDirectory: {}\nCreated Workspace id:{}\nControl: {}\n",
                data.directory,
                hex(&id),
                match data.control {
                    CreatedControl::Own => "self",
                    CreatedControl::Unclaimed => "unclaimed",
                    CreatedControl::Origin => "origin",
                }
            );
            Ok(Output::ok(path, core.clone(), data, text, &steps))
        }
        Command::Worktree(WorktreeCommand::Remove { confirm, .. }) => {
            let (target, root, tree) = worktree::remove(&initial, &args, current.as_ref())?;
            let token = confirm.as_deref().or(env.confirmation);
            let removal = if let Some(token) = token {
                let consent::Review::Removal(removal) =
                    consent::verify(token, initial.core, journal.client_id(), env.now)?
                else {
                    return Err(Code::Changed.into());
                };
                if removal.root != root
                    || removal.path != tree
                    || !removal.matches_inventory(&initial.inventory)
                {
                    return Err(Code::Changed.into());
                }
                removal
            } else {
                let ReadReply::Removal(removal) =
                    reader.worktree(WorktreeRead::CheckRemoval { root, path: tree })?
                else {
                    return Err(Code::ProtocolError.into());
                };
                // The preview shows the inventory, so it may sign only a review naming exactly
                // the Tabs, Panes and Terminal Sessions that inventory shows.
                if !removal.matches_inventory(&initial.inventory) {
                    return Err(Code::Changed.into());
                }
                let effects = removal_effects(&initial, &removal, journal.client_id())?;
                let (token, expires_at) = consent::issue(
                    initial.core,
                    journal.client_id(),
                    consent::Review::Removal(removal),
                    env.now,
                )?;
                let text = format!(
                    "{}Confirm with --confirm {}\n",
                    output::worktree_preview(&effects),
                    token
                );
                return Ok(Output::confirmation(
                    path,
                    core.clone(),
                    Confirmation {
                        token,
                        expires_at,
                        effects,
                    },
                    text,
                ));
            };
            let closed = removal
                .tabs
                .iter()
                .flat_map(|t| t.panes.iter().map(|p| hex(&p.id)))
                .collect();
            submit(journal, worktree::confirmed_removal(&removal))?;
            let updated = snapshot(reader, initial.core)?;
            let steps = scope::target_steps(&initial, &target);
            Ok(Output::ok(
                path,
                core.clone(),
                Closed {
                    target: steps.clone(),
                    closed,
                    revision: updated.inventory.revision,
                },
                "Removed Worktree.\n".into(),
                &steps,
            ))
        }
        _ => Err(Code::Unsupported.into()),
    }
}

struct CloseRequest<'a> {
    target: Resolved,
    close: CloseTarget,
    token: Option<&'a str>,
}

fn close_work(
    command: &str,
    snapshot: &Snapshot,
    request: CloseRequest<'_>,
    env: &Environment<'_>,
    journal: &mut dyn Dispatch,
    reader: &mut dyn Read,
    core: &MachineRef,
) -> Result<Output, Error> {
    let CloseRequest {
        target,
        close,
        token,
    } = request;
    let mutation = if let Some(token) = token {
        let consent::Review::Close {
            target: reviewed,
            confirmation,
        } = consent::verify(token, snapshot.core, journal.client_id(), env.now)?
        else {
            return Err(Code::Changed.into());
        };
        if reviewed != close {
            return Err(Code::Changed.into());
        }
        close::confirmed(snapshot, close, confirmation)?
    } else {
        match close::review(
            snapshot,
            close,
            journal.client_id(),
            &close_facts(snapshot, journal.client_id()),
        )? {
            close::Review::Direct { mutation, .. } => mutation,
            close::Review::Confirm {
                confirmation,
                effects,
            } => {
                let (token, expires_at) = consent::issue(
                    snapshot.core,
                    journal.client_id(),
                    consent::Review::Close {
                        target: close,
                        confirmation,
                    },
                    env.now,
                )?;
                let text = format!(
                    "{}Confirm with --confirm {}\n",
                    output::preview(&effects),
                    token
                );
                return Ok(Output::confirmation(
                    command,
                    core.clone(),
                    Confirmation {
                        token,
                        expires_at,
                        effects,
                    },
                    text,
                ));
            }
        }
    };
    let Mutation::Close { confirmation, .. } = &mutation else {
        unreachable!()
    };
    let closed = confirmation.panes.iter().map(|p| hex(&p.id)).collect();
    submit(journal, mutation)?;
    let updated = self::snapshot(reader, snapshot.core)?;
    let steps = scope::target_steps(snapshot, &target);
    Ok(Output::ok(
        command,
        core.clone(),
        Closed {
            target: steps.clone(),
            closed,
            revision: updated.inventory.revision,
        },
        "Closed terminal work.\n".into(),
        &steps,
    ))
}

fn close_facts(snapshot: &Snapshot, actor: Id) -> Vec<list::PaneFacts> {
    snapshot
        .inventory
        .close
        .iter()
        .flat_map(|c| &c.sessions)
        .map(|p| list::PaneFacts {
            pane: p.id,
            session: PaneSession {
                id: p.session.as_ref().map(hex),
                state: if p.session.is_some() {
                    SessionStateLabel::Running
                } else {
                    SessionStateLabel::NotStarted
                },
            },
            control: match snapshot
                .inventory
                .close
                .as_ref()
                .and_then(|c| c.controls.iter().find(|c| c.pane == p.id))
            {
                Some(c) => PaneControl {
                    state: if c.owner == actor {
                        ControlState::Own
                    } else {
                        ControlState::Other
                    },
                    client_name: None,
                },
                None => PaneControl {
                    state: ControlState::None,
                    client_name: None,
                },
            },
        })
        .collect()
}
/// Everything removing the Worktree destroys, from the Core's review of it: the Worktree, what
/// Git discards, every Workspace pinned in it and the Terminal Sessions they end.
fn removal_effects(
    snapshot: &Snapshot,
    removal: &Removal,
    actor: Id,
) -> Result<WorktreeRemoveEffects, Error> {
    let mut effects = WorktreeRemoveEffects {
        worktree: removal.path.to_string_lossy().into_owned(),
        discards_changes: removal.changes,
        deletes_submodules: removal.submodules,
        kills_workspaces: Vec::new(),
        ends_sessions: 0,
        sessions: Vec::new(),
        controlled_by_other_clients: Vec::new(),
    };
    for tab in &removal.tabs {
        if !effects
            .kills_workspaces
            .iter()
            .any(|killed| killed.id == hex(&tab.workspace))
        {
            let workspace = snapshot
                .inventory
                .workspaces
                .iter()
                .find(|w| w.id == tab.workspace)
                .ok_or(Code::Changed)?;
            effects.kills_workspaces.push(workspace_ref(workspace));
        }
        let target = CloseTarget::Tab {
            workspace: tab.workspace,
            tab: tab.tab,
        };
        let review = close::review(snapshot, target, actor, &close_facts(snapshot, actor))?;
        let additional = match review {
            close::Review::Confirm { effects, .. } | close::Review::Direct { effects, .. } => {
                effects
            }
        };
        effects.sessions.extend(additional.sessions);
        effects
            .controlled_by_other_clients
            .extend(additional.controlled_by_other_clients);
        effects.ends_sessions += additional.ends_sessions;
    }
    Ok(effects)
}
fn workspace_ref(workspace: &hierarchy::Workspace) -> Ref {
    Ref {
        id: hex(&workspace.id),
        label: workspace.name.clone(),
        line: workspace.name.clone(),
    }
}
fn created_control(control: CreateControl, pane: &hierarchy::Pane) -> CreatedControl {
    match control {
        CreateControl::Creator => CreatedControl::Own,
        CreateControl::Unclaimed => CreatedControl::Unclaimed,
        CreateControl::OriginController { .. } if pane.creator.is_some() => CreatedControl::Origin,
        CreateControl::OriginController { .. } => CreatedControl::Unclaimed,
    }
}

fn tab_ref(tab: &hierarchy::Tab) -> Ref {
    let label = labels::tab(tab);
    Ref {
        id: hex(&tab.id),
        label: label.activity,
        line: label.line,
    }
}
fn command_scope(command: &Command) -> ScopeArgs {
    match command {
        Command::List(args) => args.scope.args(),
        Command::Show(args) => args.scope.args(),
        Command::Workspace(
            WorkspaceCommand::Rename { workspace, .. }
            | WorkspaceCommand::Pin { workspace, .. }
            | WorkspaceCommand::Unpin { workspace, .. }
            | WorkspaceCommand::Kill { workspace, .. },
        ) => ScopeArgs {
            workspace: workspace.clone(),
            ..Default::default()
        },
        Command::Tab(TabCommand::Create {
            workspace, pane, ..
        }) => ScopeArgs {
            workspace: workspace.clone(),
            pane: pane.clone(),
            ..Default::default()
        },
        Command::Tab(TabCommand::Close { workspace, tab, .. }) => ScopeArgs {
            workspace: workspace.clone(),
            tab: tab.clone(),
            ..Default::default()
        },
        Command::Pane(PaneCommand::Split { scope, .. } | PaneCommand::Close { scope, .. }) => {
            scope.args()
        }
        Command::Worktree(
            WorktreeCommand::Create { workspace, .. } | WorktreeCommand::Remove { workspace, .. },
        ) => ScopeArgs {
            workspace: workspace.clone(),
            ..Default::default()
        },
        _ => ScopeArgs::default(),
    }
}

#[cfg(test)]
#[path = "execute_tests.rs"]
mod tests;
