//! `spaceterm cp`: copies files and folders between this computer and the selected machine.
//!
//! Every usage error is found before any effect: [`operand`] validates the paths, and
//! [`run`] resolves patterns and plans every destination before the transfer starts. A route
//! reaches the transfer through [`backend::CopyBackend`].
pub mod backend;
pub mod glob;
pub mod operand;
pub mod output;
pub mod plan;
pub mod progress;
pub mod run;

use crate::args::{Cli, Command};
use crate::contract::{Code, CopyDirection, Failure, MachineRef, Mode};
use crate::work::output::Output;
use std::time::Instant;

/// Runs `cp`, or returns `None` for every other command.
pub fn start(cli: &Cli) -> Option<Output> {
    let Command::Cp(args) = &cli.command else {
        return None;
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
        Err(_) => return Some(failed(None, Failure::new(Code::DirectoryUnavailable))),
    };
    let request = match operand::parse(args, &cwd) {
        Ok(request) => request,
        Err(failure) => return Some(failed(None, failure)),
    };
    let deadlines = run::deadlines(cli.global.timeout, started);
    let (machine, mut backend) = match connect(cli, deadlines.connect) {
        Ok(connected) => connected,
        Err(failure) => return Some(failed(None, failure)),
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
    Some(match run::run(request, &mut *backend, &mut context) {
        Ok((copied, ended)) => output::output(machine, copied, ended),
        Err(failure) => failed(machine, failure),
    })
}

/// Connects the selected route by `deadline` and returns its machine and transfers. No route
/// offers transfers to `cp` yet.
fn connect(
    _cli: &Cli,
    _deadline: Instant,
) -> Result<(Option<MachineRef>, Box<dyn backend::CopyBackend>), Failure> {
    Err(Failure::new(Code::Unsupported))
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
