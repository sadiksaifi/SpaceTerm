//! The desktop's two data roots and their Data Generations.
//!
//! Desktop config holds the Settings Document, whose `schema_version` repeats the root's
//! generation so an exported file carries it into an import. Desktop state holds Saved
//! Connections, presentation context and update history in the desktop's own directories, and
//! the desktop's Client View State, Workspace order and client records under SpaceTerm Core's
//! `clients/desktop*`.
use std::path::PathBuf;
use std::sync::Arc;

use crate::platform::app_directories::AppDirectories;
use serde_json::Value;
use spaceterm_core::migration::{
    self, Admission, ArtifactRule, DataKind, DirectoryStore, FileRule, Mount, Outcome, Refusal,
    Registry, Step, Unmigratable, generations,
};
use spaceterm_core::native_client::migration::StoreCredentials;

/// The Settings Document's file.
pub(crate) const SETTINGS: &str = "settings.json";

const CONFIG_RULES: &[FileRule] = &[FileRule {
    name: SETTINGS,
    kind: DataKind::Settings,
    read: |value| {
        serde_json::to_vec(value).is_ok_and(|bytes| crate::settings::parse_settings(&bytes).is_ok())
    },
    stamp: Some("schema_version"),
}];

/// The desktop config root's generations, steps and files.
pub(crate) const CONFIG: Registry = Registry {
    admission: Admission::Marked {
        current_unmarked: |_| false,
        artifacts: &[ArtifactRule {
            matches: |path| path == "ssh_config",
            kind: DataKind::ManagedSshHosts,
            current: false,
        }],
    },
    generations: generations::DESKTOP_CONFIG,
    steps: &[
        &[Step::File {
            name: SETTINGS,
            apply: rename_workspace_creation_shortcuts,
        }],
        &[Step::File {
            name: SETTINGS,
            apply: rename_group_navigation_shortcuts,
        }],
    ],
    files: &[CONFIG_RULES],
};

/// Generation 2 renamed two Workspace creation Commands. A saved `new_workspace` override
/// belongs to New Scratch Workspace, and `open_local_directory` to New Workspace. The first
/// move frees `new_workspace` for the second, so every Shortcut stays on its Command.
fn rename_workspace_creation_shortcuts(settings: &mut Value) -> Result<(), Unmigratable> {
    let Some(keybindings) = settings
        .get_mut("keybindings")
        .and_then(Value::as_object_mut)
    else {
        return Ok(());
    };
    if let Some(scratch) = keybindings.remove("new_workspace") {
        keybindings.insert("new_scratch_workspace".to_owned(), scratch);
    }
    if let Some(local) = keybindings.remove("open_local_directory") {
        keybindings.insert("new_workspace".to_owned(), local);
    }
    Ok(())
}

/// Generation 3 renamed Next Worktree and Previous Worktree to Next Workspace in Group and
/// Previous Workspace in Group, under ADR 0067. A saved Shortcut moves to the renamed Command.
fn rename_group_navigation_shortcuts(settings: &mut Value) -> Result<(), Unmigratable> {
    let Some(keybindings) = settings
        .get_mut("keybindings")
        .and_then(Value::as_object_mut)
    else {
        return Ok(());
    };
    for (old, new) in [
        ("next_worktree", "next_workspace_in_group"),
        ("previous_worktree", "previous_workspace_in_group"),
    ] {
        if let Some(shortcut) = keybindings.remove(old) {
            keybindings.insert(new.to_owned(), shortcut);
        }
    }
    Ok(())
}

const STATE_RULES: &[FileRule] = &[
    FileRule {
        name: crate::direct_connection_storage::FILE,
        kind: DataKind::SavedConnections,
        read: spaceterm_client::records::readable,
        stamp: None,
    },
    FileRule {
        name: crate::core_context::FILE,
        kind: DataKind::View,
        read: crate::core_context::readable,
        stamp: None,
    },
    FileRule {
        name: crate::platform::update_history_file::HISTORY_NAME,
        kind: DataKind::UpdateHistory,
        read: crate::updates::policy::readable_history,
        stamp: None,
    },
];

/// The desktop state root's generations, steps and files.
pub(crate) const STATE: Registry = Registry {
    admission: Admission::Marked {
        // Core's account-wide client records can predate a fresh desktop data directory.
        // Their strict format readers, rather than this desktop's marker, admit them.
        current_unmarked: |path| path.starts_with("core/"),
        artifacts: &[
            ArtifactRule {
                matches: |path| {
                    path.strip_prefix("data/background-image-")
                        .is_some_and(|digest| {
                            digest.len() == 64
                                && digest.bytes().all(|byte| {
                                    byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)
                                })
                        })
                },
                kind: DataKind::BackgroundImages,
                current: true,
            },
            // A client's Pane restart facts only explain presentation. Their store reads an
            // unreadable copy as empty, so admission never reads them, and a reset of the
            // client's view takes them along.
            ArtifactRule {
                matches: |path| {
                    path.starts_with("core/")
                        && path.rsplit('/').next()
                            == Some(spaceterm_core::client_view::PANE_RESTARTS)
                },
                kind: DataKind::View,
                current: true,
            },
            // The Workspace, Tab and Pane a client last presented only guide its next
            // presentation, which validates them first. Its store reads an unreadable copy as
            // none, and a reset of the client's view takes it along.
            ArtifactRule {
                matches: |path| {
                    path.starts_with("core/")
                        && path.rsplit('/').next() == Some(spaceterm_core::client_view::SELECTION)
                },
                kind: DataKind::View,
                current: true,
            },
        ],
    },
    generations: generations::DESKTOP_STATE,
    steps: &[
        // Generation 2 admits ReorderTab in the client journal. Prior records need no rewrite.
        &[],
        // Generation 3 keeps each Workspace's Group in retained copies (ADR 0067).
        migration::client_files::WORKSPACE_GROUPS,
        // Generation 4 remembers the Workspaces each attachment record saw (ADR 0068).
        migration::client_files::WORKTREE_ADOPTION,
    ],
    files: &[STATE_RULES, migration::client_files::RULES],
};

/// The desktop config root: the Settings Document in the config directory `config`, through
/// the desktop's own filesystem authority.
pub(crate) fn config_store(
    filesystem: Arc<dyn crate::platform::secure_filesystem::SecureFilesystem>,
    config: PathBuf,
) -> secure_store::SecureStore {
    secure_store::SecureStore::new(filesystem, config, &[SETTINGS, "ssh_config"])
}

/// The desktop state root over the desktop's `data` and `state` directories. Its marker, backup
/// and reset areas live in `data`. `clients` is SpaceTerm Core's `clients` directory of the same
/// identity.
pub(crate) fn state_store(data: PathBuf, state: PathBuf, clients: PathBuf) -> DirectoryStore {
    DirectoryStore::new(
        data.clone(),
        vec![
            Mount::files(data).at("data"),
            Mount::files(state).at("state"),
            Mount::tree(clients)
                .at("core")
                .only(|name| name == "desktop" || name.starts_with("desktop-")),
        ],
    )
    .with_maximum_file_bytes(crate::background_image::MAXIMUM_BYTES)
}

/// The credential stores the desktop's Saved Connections use.
pub(crate) fn credentials(identity: &'static str) -> StoreCredentials {
    StoreCredentials::new(move |kind| {
        spaceterm_core::native_client::credentials::for_desktop_record(identity, kind)
    })
}

/// How the desktop state root stands when the desktop launches.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum StateCheck {
    /// Readable. `reset` names the rebuildable data a reset replaced that the person hasn't
    /// acknowledged yet.
    Ready {
        reset: Vec<DataKind>,
    },
    /// A newer SpaceTerm wrote it. Nothing in it changed.
    Newer,
    /// The data of `kinds` resets only after the person confirms.
    ResetRequired {
        reason: migration::ResetReason,
        kinds: Vec<DataKind>,
    },
    Unavailable,
}

/// Brings the desktop state root to this build's generation before anything reads it.
pub(crate) fn check_state(store: &DirectoryStore, identity: &'static str) -> StateCheck {
    match migration::run(&STATE, store, &mut credentials(identity), false) {
        Ok(Outcome::Current | Outcome::Migrated { .. } | Outcome::Restored | Outcome::Reset) => {
            StateCheck::Ready {
                reset: migration::pending_notice(store).unwrap_or_default(),
            }
        }
        Err(Refusal::Newer) => StateCheck::Newer,
        Err(Refusal::Reset { reason, kinds }) => StateCheck::ResetRequired { reason, kinds },
        Err(Refusal::Storage(_)) => StateCheck::Unavailable,
    }
}

/// Resets the desktop state that waits for a reset, after the person confirmed it.
pub(crate) fn reset_state(store: &DirectoryStore, identity: &'static str) -> bool {
    migration::reset_confirmed(&STATE, store, &mut credentials(identity)).is_ok()
}

/// This build's desktop Update Floor: the Stepping Stone release that still migrates data too
/// old for this one. None for a build that names a commit.
pub(crate) fn stepping_stone() -> Option<&'static str> {
    Some(env!("SPACETERM_DESKTOP_FLOOR")).filter(|floor| !floor.is_empty())
}

/// The desktop state root of this build's identity, or `None` when its directories are unknown.
pub(crate) fn current_state_store(directories: &AppDirectories) -> Option<Arc<DirectoryStore>> {
    let identity = crate::application_identity::ApplicationIdentity::current().directory_name();
    let clients = spaceterm_core::core_data_root(identity)
        .ok()?
        .join("clients");
    Some(Arc::new(state_store(
        directories.data.clone(),
        directories.state.clone(),
        clients,
    )))
}

mod secure_store;
#[cfg(test)]
mod tests;
