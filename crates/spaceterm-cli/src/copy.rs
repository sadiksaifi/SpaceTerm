//! `spaceterm cp`: copies files and folders between this computer and the selected machine.
//!
//! Every usage error is found before any effect: [`operand`] validates the paths, and
//! [`run`] resolves patterns and plans every destination before the transfer starts. A route
//! reaches the transfer through [`backend::CopyBackend`], which [`machine::Machine`] implements
//! over the selected route.
pub mod backend;
pub mod glob;
pub mod machine;
#[cfg(test)]
mod machine_tests;
pub mod operand;
pub mod output;
pub mod plan;
pub mod progress;
pub mod run;

use crate::args::{Cli, Command};
use crate::connection::{CliCredentials, route};
use crate::contract::{Code, CopyDirection, Failure, MachineRef, Mode, from_core_error};
use crate::work::output::Output;
use std::time::Instant;

/// Runs `cp`, or returns `None` for every other command.
pub fn start(cli: &Cli) -> Option<Output> {
    let Command::Cp(_) = &cli.command else {
        return None;
    };
    let credentials = CliCredentials::new(env!("SPACETERM_CLI_IDENTITY"));
    let mut output = copy(cli, &credentials);
    credentials.report(&mut output.envelope);
    Some(output)
}

fn copy(cli: &Cli, credentials: &CliCredentials<'_>) -> Output {
    let Command::Cp(args) = &cli.command else {
        unreachable!("the caller matched the command");
    };
    let started = Instant::now();
    let failed = |machine, failure| {
        Output::failed(
            cli.command.path(),
            machine,
            failure,
            serde_json::json!({}),
            String::new(),
        )
    };
    let cwd = match std::env::current_dir() {
        Ok(cwd) => cwd,
        Err(_) => return failed(None, Failure::new(Code::DirectoryUnavailable)),
    };
    let request = match operand::parse(args, &cwd) {
        Ok(request) => request,
        Err(failure) => return failed(None, failure),
    };
    let deadlines = run::deadlines(cli.global.timeout, started);
    let (machine, mut backend) = match connect(cli, credentials, deadlines.connect) {
        Ok(connected) => connected,
        Err(output) => return *output,
    };
    let direction = match request {
        operand::Request::Upload(_) => CopyDirection::Upload,
        operand::Request::Download(_) => CopyDirection::Download,
    };
    let mode = Mode::from(&cli.global);
    let mut context = run::Context {
        started,
        deadlines,
        interrupts: &run::ProcessInterrupts,
        progress: progress::Line::new(
            std::io::stderr(),
            progress::enabled(crate::admin::terminal(libc::STDERR_FILENO), mode),
            direction,
            started,
        ),
    };
    let result = run::run(request, &mut backend, &mut context);
    // A copy that settled left nothing on the machine. One that was left or cut short may
    // still have a writer there, which a rerun would find in its way.
    if matches!(&result, Ok((_, ended)) if *ended != output::Ended::Settled) {
        backend.leave();
    }
    match result {
        Ok((copied, ended)) => output::output(Some(machine), copied, ended),
        Err(failure) => failed(Some(machine), failure),
    }
}

/// Connects the selected route by `deadline` and returns its machine and transfers, or the
/// command's result when no route connected. `cp` changes no Workspace, so it opens no
/// journal and holds no writer lock while it copies.
fn connect(
    cli: &Cli,
    credentials: &CliCredentials<'_>,
    deadline: Instant,
) -> Result<(MachineRef, machine::Machine), Box<Output>> {
    let identity = env!("SPACETERM_CLI_IDENTITY");
    let unconnected = |machine, failure, data| {
        Box::new(Output::failed(
            cli.command.path(),
            machine,
            failure,
            data,
            String::new(),
        ))
    };
    let route::RoutedConnection {
        selected,
        connection,
        ..
    } = route::connect(identity, &cli.global, credentials, Some(deadline)).map_err(|error| {
        let data = error.operational_data();
        unconnected(error.machine.map(|machine| *machine), error.failure, data)
    })?;
    let plain = |failure| unconnected(None, failure, serde_json::json!({}));
    let link = connection
        .link_cancellable(&|| Instant::now() >= deadline)
        .map_err(|error| {
            plain(if Instant::now() >= deadline {
                Failure::new(Code::Timeout)
            } else {
                from_core_error(error)
            })
        })?;
    let core = connection
        .admitted_machine_id()
        .map_err(|error| plain(from_core_error(error)))?;
    if let route::Route::Paired(saved) = &selected
        && saved.paired.pin.core != core
    {
        link.close();
        return Err(plain(Code::MachineIdentityChanged.into()));
    }
    let transfers = machine::Machine::transfers(&connection);
    Ok((
        selected.reference(&core),
        machine::Machine::new(link, transfers, deadline),
    ))
}

/// A private directory for a test, removed when dropped.
#[cfg(test)]
pub(crate) struct TestDir(std::path::PathBuf);

#[cfg(test)]
impl TestDir {
    pub(crate) fn new(name: &str) -> Self {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let path = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "spaceterm-cp-{name}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    pub(crate) fn path(&self) -> &std::path::Path {
        &self.0
    }
}

#[cfg(test)]
impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
