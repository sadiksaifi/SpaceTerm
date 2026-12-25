//! Mutation fields shared by the Core's retained outcomes and the clients' journals.
use serde_json::Value;

pub(super) fn removed_edit(edit: &Value) -> bool {
    edit.get("mutation").is_some_and(|mutation| {
        ["Worktree", "SetWorkspaceGroup", "RenameGroup", "Ungroup"]
            .iter()
            .any(|kind| mutation.get(kind).is_some())
    })
}

pub(super) fn strip_create_group(edit: &mut Value) {
    if let Some(create) = edit
        .pointer_mut("/mutation/CreateWorkspace")
        .and_then(Value::as_object_mut)
    {
        create.remove("group");
    }
}
