//! SpaceTerm's Work, service-lane, pairing and Desktop Channel contracts.
#![forbid(unsafe_code)]

pub mod attachments;
#[cfg(target_os = "macos")]
pub mod desktop_channel;
pub mod diagnostics;
pub mod direct;
pub mod hierarchy;
pub mod pane;
pub mod permissions;
pub mod protocol;
pub mod repository;
pub mod service;
pub mod transfer;
pub mod update;
pub mod version;
pub mod worktree;
