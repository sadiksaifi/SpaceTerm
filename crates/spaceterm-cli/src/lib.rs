//! The `spaceterm` command line: its command tree, output contract, targeting, terminal I/O and
//! state. The executable in `main.rs` runs it.
pub mod admin;
pub mod args;
pub mod contract;
pub mod copy;
#[cfg(target_os = "macos")]
pub mod desktop;
pub mod interrupt;
pub mod io;
pub mod journal;
pub mod list;
pub mod notice;
pub mod scope;
pub mod shell;
pub mod state;
pub mod work;

pub mod connection;
