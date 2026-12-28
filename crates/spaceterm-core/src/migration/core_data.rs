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
use serde_json::Value;
use std::path::Path;

use super::{Step, Unmigratable, remove_git_and_groups as removal};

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
    admission: crate::migration::Admission::GenerationOne {
        current_unmarked: |path| path == "identity.json",
    },
    generations: generations::CORE_DATA,
    steps: &[
        &[Step::File {
            name: crate::organization::FILE,
            apply: retain_organization,
        }],
        // Marks the first release that moves SpaceTerm and its Cores together (ADR 0064).
        &[],
    ],
    files: &[RULES],
};

fn retain_organization(record: &mut Value) -> Result<(), Unmigratable> {
    let shared = record
        .get_mut("shared")
        .and_then(Value::as_object_mut)
        .ok_or(Unmigratable)?;
    shared.remove("adoption");
    shared.remove("worktree_settings");
    let inventory = shared
        .get_mut("inventory")
        .and_then(Value::as_object_mut)
        .ok_or(Unmigratable)?;
    inventory.remove("repositories");
    for workspace in inventory
        .get_mut("workspaces")
        .and_then(Value::as_array_mut)
        .ok_or(Unmigratable)?
    {
        let workspace = workspace.as_object_mut().ok_or(Unmigratable)?;
        for field in ["group", "group_version", "split_from"] {
            workspace.remove(field);
        }
        for tab in workspace
            .get_mut("tabs")
            .and_then(Value::as_array_mut)
            .ok_or(Unmigratable)?
        {
            for pane in tab
                .get_mut("panes")
                .and_then(Value::as_array_mut)
                .ok_or(Unmigratable)?
            {
                pane.as_object_mut()
                    .ok_or(Unmigratable)?
                    .remove("repository_directory");
            }
        }
    }
    for device in shared
        .get_mut("devices")
        .and_then(Value::as_array_mut)
        .ok_or(Unmigratable)?
    {
        let device = device.as_object_mut().ok_or(Unmigratable)?;
        let mut retired = device
            .get("retired")
            .and_then(Value::as_u64)
            .ok_or(Unmigratable)?;
        let outcomes = device
            .get_mut("pending")
            .and_then(Value::as_array_mut)
            .ok_or(Unmigratable)?;
        // The device's outcomes must be contiguous above `retired`. Its client acknowledges
        // all earlier outcomes before sending another edit, so retire the prefix through the
        // last removed operation. Later outcomes still answer a retry at its original sequence.
        if let Some(last) = outcomes.iter().rposition(removal::removed_edit) {
            for outcome in outcomes.drain(..=last) {
                let sequence = outcome
                    .get("sequence")
                    .and_then(Value::as_u64)
                    .ok_or(Unmigratable)?;
                retired = retired.max(sequence);
            }
        }
        outcomes.iter_mut().for_each(removal::strip_create_group);
        device.insert("retired".into(), retired.into());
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
    use serde::Deserialize;

    #[test]
    fn every_core_data_fixture_migrates_and_reads_strictly() {
        fixtures::check(&REGISTRY, &fixtures::directory("core-data"), &[], |root| {
            Box::new(store(root))
        });
    }

    #[test]
    fn migration_preserves_workspace_layout_and_retires_removed_edits() {
        let path = fixtures::directory("core-data").join("gen-5/organization.json");
        let original: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        let mut migrated = original.clone();
        retain_organization(&mut migrated).unwrap();
        let mut organization = crate::organization::Organization::deserialize(&migrated).unwrap();
        organization.validate().unwrap();

        let workspaces = &organization.shared.inventory.workspaces;
        let previous = original
            .pointer("/shared/inventory/workspaces")
            .unwrap()
            .as_array()
            .unwrap();
        assert_eq!(workspaces.len(), 2);
        for (workspace, old) in workspaces.iter().zip(previous) {
            assert_eq!(serde_json::json!(workspace.id), old["id"]);
            assert_eq!(workspace.name, old["name"].as_str().unwrap());
            assert_eq!(
                serde_json::json!(workspace.pinned_directory),
                old["pinned_directory"]
            );
            assert_eq!(serde_json::json!(workspace.root_tab), old["root_tab"]);
            assert_eq!(
                serde_json::json!(workspace.tabs[0].root_pane),
                old["tabs"][0]["root_pane"]
            );
        }

        use crate::hierarchy::{CreateControl, Mutation, Outcome};
        let device = [8; 32];
        let edit = Mutation::CreateWorkspace {
            name: "Feature".into(),
            directory: Some("/src/feature".into()),
            control: CreateControl::Unclaimed,
        };
        assert!(organization.shared.outcome(device, 2).is_none());
        assert_eq!(organization.shared.next_sequence(device), 4);
        assert_eq!(
            organization
                .shared
                .apply(device, 2, edit.clone(), Path::new("/"), |_| true),
            Err(crate::pane::Refusal::Stale)
        );
        let target = organization.shared.inventory.workspaces[1].id;
        assert_eq!(
            organization
                .shared
                .apply(device, 3, edit, Path::new("/"), |_| true),
            Ok(Outcome::Accepted { target })
        );
        assert_eq!(organization.shared.inventory.workspaces.len(), 2);
    }

    #[test]
    fn a_migration_reader_refuses_what_the_store_would_refuse() {
        let fixture = fixtures::directory("core-data").join("gen-6/direct.json");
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
        let client = fixtures::directory("cli-state").join("gen-4/routes/local/base");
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
