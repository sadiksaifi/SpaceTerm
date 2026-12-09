//! SpaceTerm Core's data root: the records one Core version owns, directly in its data
//! directory.
//!
//! `service.json`, `updates.json` and `service-operations.json` stay outside it. The runtime an
//! activation replaces and the Pending Version it starts both read them, so their formats only
//! grow and never migrate. The clients' directories under `clients/` are the CLI's and the
//! desktop's own roots.
use super::{
    DataKind, DirectoryStore, FileRule, Mount, NoCredentials, Outcome, PendingReset, Refusal,
    Registry, StoreError, generations,
};
use crate::{CoreError, host::Paths, storage::Directory};
use std::path::Path;

mod worktree_workspaces;

const RULES: &[FileRule] = &[
    FileRule {
        name: "identity.json",
        kind: DataKind::MachineId,
        read: crate::storage::readable,
        stamp: None,
    },
    FileRule {
        name: crate::organization::FILE,
        kind: DataKind::WorkspaceOrganization,
        read: crate::organization::readable,
        stamp: None,
    },
    FileRule {
        name: "direct.json",
        kind: DataKind::Pairings,
        read: crate::direct::storage::readable,
        stamp: None,
    },
    FileRule {
        name: "paired-majors.json",
        kind: DataKind::Pairings,
        read: crate::direct::storage::readable_offered,
        stamp: None,
    },
    FileRule {
        name: crate::update::proxy::FILE,
        kind: DataKind::CoreRecords,
        read: crate::update::proxy::readable,
        stamp: None,
    },
];

/// The Core data root's generations, steps and records.
pub const REGISTRY: Registry = Registry {
    admission: crate::migration::Admission::GenerationOne,
    generations: generations::CORE_DATA,
    steps: &[
        // Generation 2 admits ReorderTab outcomes. Prior organization needs no rewrite.
        &[],
        // Generation 3 gives each Worktree its own Workspace (ADR 0067).
        &[super::Step::File {
            name: crate::organization::FILE,
            apply: worktree_workspaces::step,
        }],
        // Generation 4 remembers the Worktrees the Core presented (ADR 0068).
        &[super::Step::File {
            name: crate::organization::FILE,
            apply: remember_no_worktrees,
        }],
        // Generation 5 drops each Pane's observer presence, which no client shows (ADR 0069).
        &[super::Step::File {
            name: crate::organization::FILE,
            apply: forget_observers,
        }],
    ],
    files: &[RULES],
};

/// Organization now remembers the Worktrees the Core presented and the repositories it grouped.
/// Organization written before adoption remembers none, so the Core adopts every Worktree its
/// pinned repositories list.
fn remember_no_worktrees(record: &mut serde_json::Value) -> Result<(), super::Unmigratable> {
    record
        .get_mut("shared")
        .and_then(serde_json::Value::as_object_mut)
        .ok_or(super::Unmigratable)?
        .insert(
            "adoption".into(),
            serde_json::json!({ "worktrees": [], "grouped": [] }),
        );
    Ok(())
}

/// Organization no longer records which clients observe each Pane.
fn forget_observers(record: &mut serde_json::Value) -> Result<(), super::Unmigratable> {
    let workspaces = record
        .pointer_mut("/shared/inventory/workspaces")
        .and_then(serde_json::Value::as_array_mut)
        .ok_or(super::Unmigratable)?;
    for workspace in workspaces {
        let tabs = workspace
            .get_mut("tabs")
            .and_then(serde_json::Value::as_array_mut)
            .ok_or(super::Unmigratable)?;
        for tab in tabs {
            let panes = tab
                .get_mut("panes")
                .and_then(serde_json::Value::as_array_mut)
                .ok_or(super::Unmigratable)?;
            for pane in panes {
                pane.as_object_mut()
                    .ok_or(super::Unmigratable)?
                    .remove("observers");
            }
        }
    }
    Ok(())
}

/// The Core data root whose directory is `data`.
pub fn store(data: &Path) -> DirectoryStore {
    DirectoryStore::new(data.to_path_buf(), vec![Mount::files(data.to_path_buf())])
}

/// Brings the Core data root in `data` to this build's generation. `returned` says that an
/// activation returned to this runtime. The caller holds `service-intent.lock` and
/// `setup.lock`, which every other writer of the root's records takes.
pub(crate) fn run_locked(data: &Path, returned: bool) -> Result<Outcome, CoreError> {
    // The runtime refuses in its own process, so the client that started it reads the record.
    super::run_recorded(&REGISTRY, &store(data), &mut NoCredentials, returned).map_err(refusal)
}

/// Brings this Core's data to this build's generation before its runtime reads any of it.
pub(crate) fn prepare(paths: &Paths) -> Result<Outcome, CoreError> {
    let data = match Directory::open(&paths.data, false) {
        Ok(data) => data,
        Err(CoreError::NotSetUp) => return Ok(Outcome::Current),
        Err(error) => return Err(error),
    };
    let _intent = data.lock("service-intent.lock", false)?;
    let _setup = data.lock("setup.lock", false)?;
    run_locked(&paths.data, false)
}

/// The reset this Core's data waits for, as the last runtime that refused to read it recorded.
pub fn pending_reset(identity: &str) -> Result<Option<PendingReset>, CoreError> {
    let paths = Paths::for_identity(identity)?;
    super::pending(&store(&paths.data)).map_err(storage)
}

/// Whether a newer SpaceTerm Core wrote the Core data root in `data`, so this build's runtime
/// refuses to read it.
pub(crate) fn newer_at(data: &Path) -> bool {
    super::newer(&REGISTRY, &store(data))
}

/// The reset the Core data root in `data` waits for, when it can be read.
pub(crate) fn pending_reset_at(data: &Path) -> Option<PendingReset> {
    super::pending(&store(data)).ok().flatten()
}

/// Resets the records of this Core's data that wait for a reset, after the person confirmed
/// it, and names the kinds of data it replaced. A root that no longer needs a reset is left
/// alone. The caller is this Core's approved runtime, and the Core is not running.
pub fn reset_confirmed(identity: &str) -> Result<Vec<DataKind>, CoreError> {
    let paths = Paths::for_identity(identity)?;
    let data = Directory::open(&paths.data, false)?;
    let _operation = data.lock("service.lock", false)?;
    let _intent = data.lock("service-intent.lock", false)?;
    let _setup = data.lock("setup.lock", false)?;
    // A running Core read its data, so a reset never races its runtime. Holding the instance
    // lock also keeps one from starting meanwhile.
    let runtime = Directory::open(&paths.runtime, true)?;
    let _instance = runtime
        .try_lock("server.lock")?
        .ok_or(CoreError::ServiceBusy)?;
    super::reset_confirmed(&REGISTRY, &store(&paths.data), &mut NoCredentials).map_err(refusal)
}

fn refusal(refusal: Refusal) -> CoreError {
    match refusal {
        Refusal::Newer => CoreError::IncompatibleState,
        Refusal::Reset { .. } => CoreError::DataResetRequired,
        Refusal::Storage(error) => storage(error),
    }
}

fn storage(error: StoreError) -> CoreError {
    match error {
        StoreError::Unavailable | StoreError::Conflict => CoreError::StorageUnavailable,
        StoreError::Unsafe => CoreError::UnsafeStorage,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::migration::fixtures;

    #[test]
    fn every_core_data_fixture_migrates_and_reads_strictly() {
        fixtures::check(&REGISTRY, &fixtures::directory("core-data"), &[], |root| {
            Box::new(store(root))
        });
    }

    /// The generation 2 fixture holds a Workspace whose Tabs name two Worktrees.
    #[test]
    fn the_generation_2_fixture_splits_its_workspace_of_two_worktrees() {
        let fixture = fixtures::directory("core-data").join("gen-2/organization.json");
        let mut organization: serde_json::Value =
            serde_json::from_slice(&std::fs::read(fixture).unwrap()).unwrap();
        worktree_workspaces::step(&mut organization).unwrap();
        let mut current = organization.clone();
        remember_no_worktrees(&mut current).unwrap();
        assert!(crate::organization::readable(&current));
        let workspaces = organization["shared"]["inventory"]["workspaces"]
            .as_array()
            .unwrap();
        let pinned: Vec<_> = workspaces
            .iter()
            .map(|workspace| workspace["pinned_directory"].as_str())
            .collect();
        assert_eq!(
            pinned,
            [None, Some("/src/api"), Some("/worktrees/api/feature")]
        );
        assert_eq!(workspaces[1]["group"], workspaces[2]["group"]);
        assert_eq!(workspaces[1]["group"]["name"], "api");
    }

    #[test]
    fn a_migration_reader_refuses_what_the_store_would_refuse() {
        let fixture = fixtures::directory("core-data").join("gen-1/direct.json");
        let bytes = std::fs::read(fixture).unwrap();
        assert!(REGISTRY.readable("direct.json", &bytes));
        let mut record: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        record["key"] = serde_json::json!([]);
        assert!(!REGISTRY.readable("direct.json", &serde_json::to_vec(&record).unwrap()));
    }

    /// The client records under `clients/` exist only with the client library.
    #[cfg(feature = "client")]
    #[test]
    fn a_migration_reader_refuses_client_records_the_store_would_refuse() {
        let client = fixtures::directory("cli-state").join("gen-2/routes/local/base");
        let order = std::fs::read(client.join("workspace-order.json")).unwrap();
        let rules = Registry {
            files: &[super::super::client_files::RULES],
            ..REGISTRY
        };
        assert!(rules.readable("workspace-order.json", &order));
        let mut record: serde_json::Value = serde_json::from_slice(&order).unwrap();
        record["version"] = 2.into();
        assert!(!rules.readable(
            "workspace-order.json",
            &serde_json::to_vec(&record).unwrap()
        ));
    }

    /// `mise run migration:fixture core-data` writes this build's generation's fixture.
    #[test]
    #[ignore = "writes the fixture of the current generation"]
    fn capture_core_data_fixture() {
        let root = fixtures::scratch("core-data");
        let paths = Paths {
            identity: "spaceterm-development".into(),
            data: root.join("data"),
            state: root.join("state"),
            runtime: root.join("runtime"),
        };
        let data = Directory::open(&paths.data, true).unwrap();
        prepare(&paths).unwrap();
        {
            let _setup = data.lock("setup.lock", false).unwrap();
            data.read_or_create().unwrap();
        }
        crate::organization::OrganizationStore(Directory::open(&paths.data, false).unwrap())
            .write(Some(
                &crate::hierarchy::State::first("/".as_ref())
                    .unwrap()
                    .envelope(),
            ))
            .unwrap();
        drop(crate::direct::host::State::open(&paths).unwrap());
        data.write_json(c"paired-majors.json", &serde_json::json!([]))
            .unwrap();
        crate::update::proxy::write(
            &paths.data,
            Some(&crate::update::proxy::Proxy::parse("http://127.0.0.1:3128").unwrap()),
        )
        .unwrap();
        fixtures::capture(
            &REGISTRY,
            &paths.data,
            &store(&paths.data),
            &fixtures::directory("core-data"),
        );
        std::fs::remove_dir_all(&root).unwrap();
    }
}
