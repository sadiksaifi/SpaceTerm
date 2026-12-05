//! The records SpaceTerm Core's client library keeps for each client under `clients/`: the
//! files the CLI's and the desktop's state roots share with this library.
#[cfg(feature = "client")]
use super::{DataKind, FileRule};

/// One [`FileRule`] for each record a client directory holds.
#[cfg(feature = "client")]
pub const RULES: &[FileRule] = &[
    FileRule {
        name: "client.json",
        kind: DataKind::ClientRecords,
        read: crate::client::readable_identity,
        stamp: None,
    },
    FileRule {
        name: "route.json",
        kind: DataKind::ClientRecords,
        read: crate::client::readable_route,
        stamp: None,
    },
    FileRule {
        name: "operations.json",
        kind: DataKind::ClientRecords,
        read: crate::hierarchy::readable_journal,
        stamp: None,
    },
    FileRule {
        name: "service-operations.json",
        kind: DataKind::ClientRecords,
        read: crate::service::lane::admin::readable,
        stamp: None,
    },
    FileRule {
        name: "service-outcomes.json",
        kind: DataKind::ClientRecords,
        read: crate::service::lane::admin::readable_outcomes,
        stamp: None,
    },
    FileRule {
        name: "attachments.json",
        kind: DataKind::View,
        read: crate::attachments::readable,
        stamp: None,
    },
    FileRule {
        name: "view.json",
        kind: DataKind::View,
        read: crate::client_view::readable,
        stamp: None,
    },
    FileRule {
        name: "inventory.json",
        kind: DataKind::View,
        read: crate::client_view::readable_inventory,
        stamp: None,
    },
    FileRule {
        name: "workspace-order.json",
        kind: DataKind::WorkspaceOrder,
        read: crate::workspace_order::readable,
        stamp: None,
    },
];

/// The steps that carry these records to the format of Core data generation 3, under
/// [ADR 0067](../../../../docs/adr/0067-give-each-worktree-its-own-workspace-and-group-workspaces.md):
/// the CLI state's generation 2 and the desktop state's generation 3.
#[cfg(feature = "client")]
pub const WORKSPACE_GROUPS: &[super::Step] = &[
    super::Step::File {
        name: "inventory.json",
        apply: retain_no_group,
    },
    super::Step::File {
        name: "operations.json",
        apply: drop_work_1_edits,
    },
    super::Step::File {
        name: "attachments.json",
        apply: owe_split_adoption,
    },
    super::Step::File {
        name: "workspace-order.json",
        apply: collapse_no_group,
    },
];

/// The step that carries these records to the format of Core data generation 4, under
/// [ADR 0068](../../../../docs/adr/0068-adopt-every-worktree-of-a-presented-repository.md):
/// the CLI state's generation 3 and the desktop state's generation 4.
#[cfg(feature = "client")]
pub const WORKTREE_ADOPTION: &[super::Step] = &[super::Step::Root(see_retained_inventory)];

/// Attachment choices now remember the Workspaces the client's last inventory held. A client
/// that chose its attachments starts from the retained copy of its last inventory beside them,
/// for the same server and client, so a Workspace adopted before its next connection is new to
/// it. Without a usable copy it remembers none, and its next inventory attaches nothing new.
#[cfg(feature = "client")]
fn see_retained_inventory(migration: &mut super::Migration<'_>) -> Result<(), super::Unmigratable> {
    let records: Vec<String> = migration
        .files
        .keys()
        .filter(|path| path.rsplit('/').next() == Some("attachments.json"))
        .cloned()
        .collect();
    for path in records {
        let sibling = match path.rsplit_once('/') {
            Some((directory, _)) => format!("{directory}/inventory.json"),
            None => "inventory.json".to_owned(),
        };
        let record = migration.files.get(&path).ok_or(super::Unmigratable)?;
        let initialized = record
            .pointer("/choices/initialized")
            .and_then(serde_json::Value::as_bool)
            .ok_or(super::Unmigratable)?;
        let seen = migration
            .files
            .get(&sibling)
            .filter(|_| initialized)
            .and_then(|inventory| retained_workspaces(record, inventory))
            .map_or(serde_json::Value::Null, |ids| serde_json::json!(ids));
        migration
            .files
            .get_mut(&path)
            .and_then(|record| record.get_mut("choices"))
            .and_then(serde_json::Value::as_object_mut)
            .ok_or(super::Unmigratable)?
            .insert("seen".into(), seen);
    }
    Ok(())
}

/// The Workspaces of a retained inventory written for the same server and client as
/// `attachments`, sorted, when it is usable.
#[cfg(feature = "client")]
fn retained_workspaces(
    attachments: &serde_json::Value,
    inventory: &serde_json::Value,
) -> Option<Vec<crate::hierarchy::Id>> {
    let same = |field: &str| {
        attachments.get(field).is_some() && attachments.get(field) == inventory.get(field)
    };
    if !same("core") || !same("client") {
        return None;
    }
    let mut ids = inventory
        .pointer("/inventory/workspaces")?
        .as_array()?
        .iter()
        .map(|workspace| serde_json::from_value(workspace.get("id")?.clone()).ok())
        .collect::<Option<Vec<crate::hierarchy::Id>>>()?;
    ids.sort_unstable();
    ids.dedup();
    (ids.len() <= crate::hierarchy::MAX_WORKSPACES).then_some(ids)
}

/// The Workspace order now keeps which Groups this client collapsed. An order from before Groups
/// collapsed none.
#[cfg(feature = "client")]
fn collapse_no_group(record: &mut serde_json::Value) -> Result<(), super::Unmigratable> {
    record
        .get_mut("order")
        .and_then(serde_json::Value::as_object_mut)
        .ok_or(super::Unmigratable)?
        .entry("collapsed_groups")
        .or_insert_with(|| serde_json::Value::Array(Vec::new()));
    Ok(())
}

/// A client that chose its attachments before Workspace Groups attaches the split parts of its
/// attached Workspaces once, at its next inventory from that Machine. A client that never chose
/// owes nothing.
#[cfg(feature = "client")]
fn owe_split_adoption(record: &mut serde_json::Value) -> Result<(), super::Unmigratable> {
    let choices = record
        .get_mut("choices")
        .and_then(serde_json::Value::as_object_mut)
        .ok_or(super::Unmigratable)?;
    let initialized = choices
        .get("initialized")
        .and_then(serde_json::Value::as_bool)
        .ok_or(super::Unmigratable)?;
    choices.insert("adopt_split_parts".into(), initialized.into());
    Ok(())
}

/// A retained copy now keeps each Workspace's Group. A copy written before Groups shows none.
#[cfg(feature = "client")]
fn retain_no_group(record: &mut serde_json::Value) -> Result<(), super::Unmigratable> {
    let workspaces = record
        .pointer_mut("/inventory/workspaces")
        .and_then(serde_json::Value::as_array_mut)
        .ok_or(super::Unmigratable)?;
    for workspace in workspaces {
        workspace
            .as_object_mut()
            .ok_or(super::Unmigratable)?
            .entry("group")
            .or_insert(serde_json::Value::Null);
    }
    Ok(())
}

/// Drops the pending and retired edits that name an operation work protocol 2 no longer has:
/// Close Tabs in a Worktree and Open Tab in a Worktree. SpaceTerm Core's own generation 3
/// retires the outcomes of those operations and keeps every other, so a pending edit of any
/// other operation stays and its retry receives its outcome. Each unseen outcome dropped counts
/// as forgotten, so the client still says that some went unseen.
#[cfg(feature = "client")]
fn drop_work_1_edits(journal: &mut serde_json::Value) -> Result<(), super::Unmigratable> {
    use serde_json::Value;
    let retired = |edit: &Value| {
        edit.pointer("/mutation/Close/target/Worktree").is_some()
            || edit.pointer("/mutation/Worktree/OpenTab").is_some()
    };
    let current = |edit: &mut Value| {
        // Create Workspace now names a Group, and an edit from before Groups names none.
        if let Some(create) = edit
            .pointer_mut("/mutation/CreateWorkspace")
            .and_then(Value::as_object_mut)
        {
            create.entry("group").or_insert(Value::Null);
        }
        // Work protocol 2 removes no Worktree because a Workspace is pinned in it, and
        // SpaceTerm Core's generation 3 keeps that refusal as a Worktree changed since its
        // review, under the same sequence for this client to acknowledge.
        if let Some(failure) = edit
            .pointer_mut("/outcome/WorktreeFailed")
            .filter(|failure| *failure == "Pinned")
        {
            *failure = Value::from("Changed");
        }
    };
    let journal = journal.as_object_mut().ok_or(super::Unmigratable)?;
    for field in ["pending", "last"] {
        let edit = journal.get_mut(field).ok_or(super::Unmigratable)?;
        if retired(edit) {
            *edit = Value::Null;
        }
        current(edit);
    }
    let unseen = journal
        .get_mut("unseen")
        .and_then(Value::as_array_mut)
        .ok_or(super::Unmigratable)?;
    let before = unseen.len();
    unseen.retain(|edit| !retired(edit));
    unseen.iter_mut().for_each(current);
    let dropped = (before - unseen.len()) as u64;
    let forgotten = journal
        .get("forgotten")
        .and_then(Value::as_u64)
        .ok_or(super::Unmigratable)?;
    journal.insert("forgotten".into(), forgotten.saturating_add(dropped).into());
    Ok(())
}

#[cfg(all(test, feature = "client"))]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn id(byte: u8) -> Value {
        json!(vec![byte; 32])
    }

    fn workspace() -> Value {
        json!({
            "id": id(1),
            "name": "api",
            "root_tab": id(2),
            "tabs": [{
                "id": id(2),
                "root_pane": id(3),
                "panes": [{ "id": id(3), "source": null, "side": "Right", "shell": "zsh" }],
            }],
        })
    }

    fn apply(name: &str, mut value: Value) -> Value {
        for step in WORKSPACE_GROUPS {
            if let super::super::Step::File { name: file, apply } = step
                && *file == name
            {
                apply(&mut value).unwrap();
            }
        }
        value
    }

    #[test]
    fn a_retained_copy_from_before_groups_presents_its_workspaces_in_none() {
        let record = json!({
            "version": 1,
            "core": id(7),
            "client": id(8),
            "inventory": { "revision": 4, "workspaces": [workspace()] },
        });
        let migrated = apply("inventory.json", record);
        let mut expected = workspace();
        expected["group"] = Value::Null;
        assert_eq!(migrated["inventory"]["workspaces"], json!([expected]));
        assert!(crate::client_view::readable_inventory(&migrated));
    }

    #[test]
    fn edits_that_name_a_work_1_operation_leave_the_journal() {
        let confirmation = json!({
            "boot": id(4),
            "panes": [{ "id": id(3), "session": null }],
            "removes_tab": true,
            "removes_workspace": false,
            "own_controls": null,
        });
        let close_worktree = json!({
            "sequence": 5,
            "mutation": { "Close": {
                "target": { "Worktree": { "workspace": id(1), "tab": id(2) } },
                "confirmation": confirmation,
            } },
            "outcome": "Invalid",
        });
        let open_tab = json!({
            "sequence": 3,
            "mutation": { "Worktree": { "OpenTab": {
                "workspace": id(1), "source": null, "root": "/src/api",
                "path": "/worktrees/api/feature", "control": "Creator",
            } } },
            "outcome": { "Accepted": { "target": id(2) } },
        });
        let rename = json!({
            "sequence": 4,
            "mutation": { "RenameWorkspace": { "workspace": id(1), "version": 0, "name": "web" } },
            "outcome": { "Accepted": { "target": id(1) } },
        });
        let journal = json!({
            "core": id(7),
            "client": id(8),
            "pending": {
                "sequence": 6,
                "mutation": { "Worktree": { "OpenTab": {
                    "workspace": id(1), "source": null, "root": "/src/api",
                    "path": "/src/api", "control": "Unclaimed",
                } } },
            },
            "last": close_worktree,
            "unseen": [open_tab, rename.clone()],
            "forgotten": 3,
            "forgotten_presented": 3,
        });
        let migrated = apply("operations.json", journal);
        assert_eq!(
            migrated,
            json!({
                "core": id(7),
                "client": id(8),
                "pending": null,
                "last": null,
                "unseen": [rename],
                "forgotten": 4,
                "forgotten_presented": 3,
            })
        );
        assert!(crate::hierarchy::readable_journal(&migrated));
    }

    /// SpaceTerm Core's generation 3 keeps an unacknowledged Pinned refusal as Changed, so the
    /// client keeps it under its sequence to acknowledge and present.
    #[test]
    fn a_pinned_refusal_stays_as_a_changed_worktree_under_its_sequence() {
        let remove = |failure: &str| {
            json!({
                "sequence": 2,
                "mutation": { "Worktree": { "Remove": {
                    "root": "/src/api", "path": "/worktrees/api/feature",
                    "boot": id(4), "confirmation": id(5),
                } } },
                "outcome": { "WorktreeFailed": failure },
            })
        };
        let journal = |failure: &str| {
            json!({
                "core": id(7),
                "client": id(8),
                "pending": null,
                "last": remove(failure),
                "unseen": [remove(failure)],
                "forgotten": 1,
                "forgotten_presented": 1,
            })
        };
        let migrated = apply("operations.json", journal("Pinned"));
        assert_eq!(migrated, journal("Changed"));
        assert!(crate::hierarchy::readable_journal(&migrated));
    }

    #[test]
    fn a_client_that_chose_its_attachments_owes_one_split_adoption() {
        for (initialized, attached, generation) in [
            (true, json!([{ "workspace": id(1), "generation": 1 }]), 1),
            (false, json!([]), 0),
        ] {
            let record = json!({
                "version": 1,
                "core": id(7),
                "client": id(8),
                "choices": {
                    "initialized": initialized,
                    "next_generation": generation,
                    "attached": attached,
                    "pending": [],
                },
            });
            let migrated = apply("attachments.json", record);
            assert_eq!(migrated["choices"]["adopt_split_parts"], initialized);
            let mut migration = super::super::Migration {
                files: [("attachments.json".to_owned(), migrated)].into(),
                credentials: &mut super::super::NoCredentials,
                created: Vec::new(),
                retired: Vec::new(),
            };
            see_retained_inventory(&mut migration).unwrap();
            let mut migrated = migration.files.remove("attachments.json").unwrap();
            assert!(crate::attachments::readable(&migrated));
            assert_eq!(
                migrated["choices"]["seen"],
                Value::Null,
                "no retained inventory"
            );
            migrated["choices"].as_object_mut().unwrap().remove("seen");
            assert!(
                !crate::attachments::readable(&migrated),
                "a record without the field is from before it"
            );
        }
    }

    #[test]
    fn a_client_that_chose_starts_from_its_retained_inventory() {
        let attachments = |initialized: bool| {
            json!({
                "version": 1,
                "core": id(7),
                "client": id(8),
                "choices": {
                    "initialized": initialized,
                    "next_generation": 0,
                    "attached": [],
                    "pending": [],
                    "adopt_split_parts": false,
                },
            })
        };
        let inventory = |core: u8| {
            json!({
                "version": 1,
                "core": id(core),
                "client": id(8),
                "inventory": { "revision": 4, "workspaces": [{ "id": id(3) }, { "id": id(2) }] },
            })
        };
        let seen = |initialized: bool, core: u8| {
            let mut migration = super::super::Migration {
                files: [
                    (
                        "routes/a/attachments.json".to_owned(),
                        attachments(initialized),
                    ),
                    ("routes/a/inventory.json".to_owned(), inventory(core)),
                ]
                .into(),
                credentials: &mut super::super::NoCredentials,
                created: Vec::new(),
                retired: Vec::new(),
            };
            see_retained_inventory(&mut migration).unwrap();
            let record = migration.files.remove("routes/a/attachments.json").unwrap();
            assert!(crate::attachments::readable(&record));
            record["choices"]["seen"].clone()
        };
        assert_eq!(seen(true, 7), json!([id(2), id(3)]));
        assert_eq!(seen(true, 9), Value::Null, "another server's copy");
        assert_eq!(seen(false, 7), Value::Null, "a client that never chose");
    }

    #[test]
    fn a_workspace_order_from_before_groups_collapses_none() {
        let reference = json!({ "owner": id(1), "workspace": id(2) });
        let record = json!({
            "version": 1,
            "client": id(8),
            "order": { "workspaces": [reference] },
        });
        let migrated = apply("workspace-order.json", record);
        assert_eq!(
            migrated["order"],
            json!({ "workspaces": [reference], "collapsed_groups": [] })
        );
        assert!(crate::workspace_order::readable(&migrated));
    }

    /// SpaceTerm Core keeps the outcome of a Create Workspace it applied before the upgrade, so
    /// the pending edit stays for its retry, with the Group it names: none.
    #[test]
    fn a_pending_create_workspace_stays_for_its_retry_in_no_group() {
        let create = |group: Option<Value>| {
            let mut fields = json!({ "name": "web", "directory": null, "control": "Creator" });
            if let Some(group) = group {
                fields["group"] = group;
            }
            json!({ "sequence": 5, "mutation": { "CreateWorkspace": fields } })
        };
        let journal = json!({
            "core": id(7),
            "client": id(8),
            "pending": create(None),
            "last": null,
            "unseen": [],
            "forgotten": 0,
            "forgotten_presented": 0,
        });
        let migrated = apply("operations.json", journal);
        assert_eq!(migrated["pending"], create(Some(Value::Null)));
        assert!(crate::hierarchy::readable_journal(&migrated));
    }

    #[test]
    fn a_journal_of_current_edits_stays_as_it_was() {
        let journal = json!({
            "core": id(7),
            "client": id(8),
            "pending": {
                "sequence": 2,
                "mutation": { "RenameWorkspace": { "workspace": id(1), "version": 0, "name": "web" } },
            },
            "last": null,
            "unseen": [],
            "forgotten": 0,
            "forgotten_presented": 0,
        });
        assert_eq!(apply("operations.json", journal.clone()), journal);
    }
}
