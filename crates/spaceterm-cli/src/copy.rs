//! `spaceterm cp`: copies files and folders between this computer and the selected machine.
//!
//! Every usage error is found before any effect: [`operand`] validates the paths. The transfer
//! itself needs SpaceTerm Core's Transfer primitive, so until a route offers it the command
//! reports `unsupported`.
pub mod backend;
pub mod glob;
pub mod operand;
pub mod output;
pub mod plan;
pub mod progress;

use crate::args::{Cli, Command};
use crate::contract::{Code, Failure};
use crate::work::output::Output;

/// Runs `cp`, or returns `None` for every other command.
pub fn start(cli: &Cli) -> Option<Output> {
    let Command::Cp(args) = &cli.command else {
        return None;
    };
    let failed = |failure| {
        Output::failed(
            cli.command.path(),
            None,
            failure,
            serde_json::json!({}),
            String::new(),
        )
    };
    let cwd = match std::env::current_dir() {
        Ok(cwd) => cwd,
        Err(_) => return Some(failed(Failure::new(Code::DirectoryUnavailable))),
    };
    Some(match operand::parse(args, &cwd) {
        Ok(_) => failed(Failure::new(Code::Unsupported)),
        Err(failure) => failed(failure),
    })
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
