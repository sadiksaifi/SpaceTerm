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
            apply: remove_git_settings,
        }],
        // Marks the first desktop that moves with its Cores (ADR 0064).
        &[],
    ],
    files: &[CONFIG_RULES],
};

fn remove_git_settings(settings: &mut Value) -> Result<(), Unmigratable> {
    let settings = settings.as_object_mut().ok_or(Unmigratable)?;
    settings.remove("git");
    if let Some(keybindings) = settings
        .get_mut("keybindings")
        .and_then(Value::as_object_mut)
    {
        for command in [
            "new_worktree",
            "new_workspace_in_group",
            "new_scratch_workspace_in_group",
            "show_repository_status",
        ] {
            keybindings.remove(command);
        }
        for (from, to) in [
            ("next_workspace_in_group", "next_workspace"),
            ("previous_workspace_in_group", "previous_workspace"),
        ] {
            if let Some(shortcut) = keybindings.remove(from) {
                keybindings.insert(to.into(), shortcut);
            }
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
    steps: &[STATE_STEPS],
    files: &[STATE_RULES, migration::client_files::RULES],
};

/// Shared client file steps and the desktop's retained Machine facts, in one generation.
const STATE_STEPS: &[Step] = &{
    let [inventory, operations, attachments, order] =
        *migration::client_files::REMOVE_GIT_AND_GROUPS;
    [
        inventory,
        operations,
        attachments,
        order,
        Step::File {
            name: crate::core_context::FILE,
            apply: remove_machine_git_facts,
        },
    ]
};

fn remove_machine_git_facts(context: &mut Value) -> Result<(), Unmigratable> {
    let records = context
        .get_mut("facts")
        .and_then(Value::as_array_mut)
        .ok_or(Unmigratable)?;
    for record in records {
        let facts = record
            .get_mut("facts")
            .and_then(Value::as_object_mut)
            .ok_or(Unmigratable)?;
        facts.remove("git");
        facts.remove("worktree_location");
    }
    Ok(())
}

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
