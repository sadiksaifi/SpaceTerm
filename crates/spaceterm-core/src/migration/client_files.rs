//! The records SpaceTerm Core's client library keeps for each client under `clients/`: the
//! files the CLI's and the desktop's state roots share with this library.
#[cfg(feature = "client")]
use super::{DataKind, FileRule, Step, Unmigratable, remove_git_and_groups as removal};
#[cfg(feature = "client")]
use serde_json::Value;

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

/// The shared migration of client records to CLI state generation 4 and desktop state generation 5.
#[cfg(feature = "client")]
pub const REMOVE_GIT_AND_GROUPS: &[Step] = &[
    Step::File {
        name: "inventory.json",
        apply: retain_inventory,
    },
    Step::File {
        name: "operations.json",
        apply: retain_operations,
    },
    Step::File {
        name: "attachments.json",
        apply: retain_attachments,
    },
    Step::File {
        name: "workspace-order.json",
        apply: retain_workspace_order,
    },
];

#[cfg(feature = "client")]
fn retain_inventory(record: &mut Value) -> Result<(), Unmigratable> {
    for workspace in record
        .pointer_mut("/inventory/workspaces")
        .and_then(Value::as_array_mut)
        .ok_or(Unmigratable)?
    {
        workspace
            .as_object_mut()
            .ok_or(Unmigratable)?
            .remove("group");
    }
    Ok(())
}

#[cfg(feature = "client")]
fn retain_operations(record: &mut Value) -> Result<(), Unmigratable> {
    let journal = record.as_object_mut().ok_or(Unmigratable)?;
    for field in ["pending", "last"] {
        let edit = journal.get_mut(field).ok_or(Unmigratable)?;
        if removal::removed_edit(edit) {
            *edit = Value::Null;
        } else {
            removal::strip_create_group(edit);
        }
    }
    let unseen = journal
        .get_mut("unseen")
        .and_then(Value::as_array_mut)
        .ok_or(Unmigratable)?;
    let before = unseen.len();
    unseen.retain(|edit| !removal::removed_edit(edit));
    unseen.iter_mut().for_each(removal::strip_create_group);
    let dropped = (before - unseen.len()) as u64;
    let forgotten = journal
        .get("forgotten")
        .and_then(Value::as_u64)
        .ok_or(Unmigratable)?;
    journal.insert("forgotten".into(), forgotten.saturating_add(dropped).into());
    Ok(())
}

#[cfg(feature = "client")]
fn retain_attachments(record: &mut Value) -> Result<(), Unmigratable> {
    let choices = record
        .get_mut("choices")
        .and_then(Value::as_object_mut)
        .ok_or(Unmigratable)?;
    choices.remove("adopt_split_parts");
    choices.remove("seen");
    Ok(())
}

#[cfg(feature = "client")]
fn retain_workspace_order(record: &mut Value) -> Result<(), Unmigratable> {
    record
        .get_mut("order")
        .and_then(Value::as_object_mut)
        .ok_or(Unmigratable)?
        .remove("collapsed_groups");
    Ok(())
}

#[cfg(all(test, feature = "client"))]
mod tests {
    use super::*;
    use crate::migration::fixtures;
    use serde_json::json;

    #[test]
    fn client_migration_preserves_workspace_choices_and_surviving_edits() {
        let root = fixtures::directory("cli-state");
        for step in REMOVE_GIT_AND_GROUPS {
            let Step::File { name, apply } = step else {
                unreachable!();
            };
            let path = |generation| root.join(format!("gen-{generation}/routes/local/base/{name}"));
            let read = |generation| {
                serde_json::from_slice::<Value>(&std::fs::read(path(generation)).unwrap()).unwrap()
            };
            let mut record = read(3);
            apply(&mut record).unwrap();
            assert_eq!(record, read(4), "{name}");
        }
    }

    #[test]
    fn a_pending_removed_edit_drops_and_the_latest_surviving_receipt_keeps_its_sequence() {
        let fields = json!({ "name": "Build", "directory": null, "control": "Creator" });
        let mut create = fields.clone();
        create["group"] = Value::Null;
        let mut journal = json!({
            "core": vec![7; 32],
            "client": vec![8; 32],
            "pending": { "sequence": 7, "mutation": { "Ungroup": { "group": vec![6; 32] } } },
            "last": { "sequence": 6, "mutation": { "CreateWorkspace": create }, "outcome": "Invalid" },
            "unseen": [{ "sequence": 6, "mutation": { "CreateWorkspace": create }, "outcome": "Invalid" }],
            "forgotten": 1,
            "forgotten_presented": 1,
        });
        retain_operations(&mut journal).unwrap();
        assert!(crate::hierarchy::readable_journal(&journal));
        assert_eq!(journal["pending"], Value::Null);
        assert_eq!(journal["last"]["sequence"], 6);
        assert_eq!(journal["last"]["mutation"]["CreateWorkspace"], fields);
        assert_eq!(journal["unseen"][0], journal["last"]);
        assert_eq!(journal["forgotten"], 1);
    }
}
