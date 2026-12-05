//! Core data generation 3: each Worktree becomes its own Workspace, under
//! [ADR 0067](../../../../../docs/adr/0067-give-each-worktree-its-own-workspace-and-group-workspaces.md).
//!
//! Generation 2 retained each Tab's Worktree. A Workspace whose Tabs name several Worktrees
//! splits into one Workspace per Worktree, each pinned to its Worktree, and its parts form one
//! new Group named after the repository. Each new part records the Workspace it split from, so
//! a client that attached that Workspace attaches its parts. Every Tab keeps its identity, Panes
//! and Terminal Sessions. The step reads only the JSON, so later changes to the Core's types never change it.
use crate::migration::Unmigratable;
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;
use std::path::Path;

/// The Workspace bound generation 3 readers apply. A split that would pass it leaves its
/// Workspace whole.
const MAX_WORKSPACES: usize = 64;
/// The Tab fields generation 3 no longer has.
const RETIRED_TAB_FIELDS: [&str; 3] = ["worktree_membership", "worktree", "worktree_repository"];

/// Rewrites `organization.json` to generation 3, naming new Groups at the current time.
pub(super) fn step(organization: &mut Value) -> Result<(), Unmigratable> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| {
            u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
        });
    split(organization, now)
}

/// [`step`] with the naming time `now`, in Unix milliseconds.
fn split(organization: &mut Value, now: u64) -> Result<(), Unmigratable> {
    let shared = organization
        .get_mut("shared")
        .and_then(Value::as_object_mut)
        .ok_or(Unmigratable)?;
    retire_outcomes(shared)?;
    let home = shared
        .get("home_directory")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let mut names = take_array(shared.get_mut("names"))?;
    let inventory = shared
        .get_mut("inventory")
        .and_then(Value::as_object_mut)
        .ok_or(Unmigratable)?;
    let workspaces = take_array(inventory.get_mut("workspaces"))?;

    let mut occupied: BTreeSet<String> = workspaces
        .iter()
        .filter_map(|workspace| workspace.get("name").and_then(Value::as_str))
        .map(str::to_owned)
        .collect();
    let mut count = workspaces.len();
    let mut result = Vec::with_capacity(count);
    for mut workspace in workspaces {
        let worktrees = worktrees(&workspace)?;
        if worktrees.len() < 2 || count + worktrees.len() - 1 > MAX_WORKSPACES {
            result.push(workspace);
            continue;
        }
        count += worktrees.len() - 1;
        let id = workspace.get("id").cloned().ok_or(Unmigratable)?;
        let (first, repository) = &worktrees[0];
        let repository = repository.as_deref().unwrap_or(first);
        let group = json!({
            "id": derive(b"group", &id, repository),
            "name": automatic_name(repository, None),
            "named_at": now,
        });

        let mut kept = Vec::new();
        let mut moved: Vec<Vec<Value>> = vec![Vec::new(); worktrees.len() - 1];
        for tab in take_array(workspace.get_mut("tabs"))? {
            match worktree_of(&tab) {
                Some(path) if path != first => {
                    let index = worktrees
                        .iter()
                        .position(|(candidate, _)| candidate == path)
                        .ok_or(Unmigratable)?;
                    moved[index - 1].push(tab);
                }
                _ => kept.push(tab),
            }
        }
        let original = workspace.as_object_mut().ok_or(Unmigratable)?;
        let root = original.get("root_tab").cloned();
        if !kept.iter().any(|tab| tab.get("id") == root.as_ref()) {
            let first_tab = kept.first().and_then(|tab| tab.get("id")).cloned();
            original.insert("root_tab".into(), first_tab.ok_or(Unmigratable)?);
        }
        original.insert("tabs".into(), Value::Array(kept));
        original.insert("pinned_directory".into(), json!(first));
        original.insert("group".into(), group.clone());
        result.push(workspace);

        for ((worktree, _), tabs) in worktrees[1..].iter().zip(moved) {
            let new = derive(b"workspace", &id, worktree);
            let base = automatic_name(worktree, home.as_deref());
            let name = unique(&base, &mut occupied);
            let root_tab = tabs.first().and_then(|tab| tab.get("id")).cloned();
            names.push(json!({ "workspace": new, "custom": null, "automatic_base": base }));
            result.push(json!({
                "id": new,
                "name": name,
                "name_version": 0,
                "pin_version": 0,
                "pinned_directory": worktree,
                "root_tab": root_tab.ok_or(Unmigratable)?,
                "tabs": tabs,
                "group": group,
                "group_version": 0,
                "split_from": id,
            }));
        }
    }

    for workspace in &mut result {
        let workspace = workspace.as_object_mut().ok_or(Unmigratable)?;
        for tab in workspace
            .get_mut("tabs")
            .and_then(Value::as_array_mut)
            .ok_or(Unmigratable)?
        {
            let tab = tab.as_object_mut().ok_or(Unmigratable)?;
            for field in RETIRED_TAB_FIELDS {
                tab.remove(field);
            }
        }
        workspace.entry("group").or_insert(Value::Null);
        workspace.entry("group_version").or_insert(json!(0));
        workspace.entry("split_from").or_insert(Value::Null);
    }
    inventory.insert("workspaces".into(), Value::Array(result));
    shared.insert("names".into(), Value::Array(names));
    Ok(())
}

/// Keeps each retained device outcome whose mutation work protocol 2 still has, and retires
/// those of Close Tabs in a Worktree and Open Tab in a Worktree, which it no longer has.
///
/// A client retires every outcome below its pending edit before it sends that edit, and its
/// own step drops a pending edit of a retired kind. So every outcome up to the last one of a
/// retired kind retires with it: its client never sends any of them again, and the outcomes
/// that stay keep their sequences contiguous above the record's `retired`. An outcome that
/// stays answers its client's retry of the same edit, so nothing applies twice and the record,
/// which still holds an unacknowledged outcome, is never replaced before its client
/// acknowledges it.
fn retire_outcomes(shared: &mut Map<String, Value>) -> Result<(), Unmigratable> {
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
        let mut outcomes = take_array(device.get_mut("pending"))?;
        let cut = outcomes
            .iter()
            .rposition(|outcome| retired_kind(outcome.get("mutation")))
            .map_or(0, |last| last + 1);
        for outcome in outcomes.drain(..cut) {
            let sequence = outcome
                .get("sequence")
                .and_then(Value::as_u64)
                .ok_or(Unmigratable)?;
            retired = retired.max(sequence);
        }
        for outcome in &mut outcomes {
            // Work protocol 2 removes no Worktree because a Workspace is pinned in it. Its
            // client reviews the Worktree again, as after any change since the review.
            let failure = outcome.pointer_mut("/outcome/WorktreeFailed");
            if let Some(failure) = failure.filter(|failure| *failure == "Pinned") {
                *failure = json!("Changed");
            }
            // Create Workspace now names a Group, and an edit from before Groups names none.
            if let Some(create) = outcome
                .pointer_mut("/mutation/CreateWorkspace")
                .and_then(Value::as_object_mut)
            {
                create.entry("group").or_insert(Value::Null);
            }
        }
        device.insert("retired".into(), json!(retired));
        device.insert("pending".into(), Value::Array(outcomes));
    }
    Ok(())
}

/// Whether `mutation` names an operation work protocol 2 no longer has.
fn retired_kind(mutation: Option<&Value>) -> bool {
    mutation.is_some_and(|mutation| {
        mutation.pointer("/Close/target/Worktree").is_some()
            || mutation.pointer("/Worktree/OpenTab").is_some()
    })
}

/// The distinct Worktrees `workspace`'s Tabs name, each with its Main Worktree when the Tab
/// named one: the Main Worktree first, then the others in Tab order.
fn worktrees(workspace: &Value) -> Result<Vec<(String, Option<String>)>, Unmigratable> {
    let mut worktrees: Vec<(String, Option<String>)> = Vec::new();
    for tab in workspace
        .get("tabs")
        .and_then(Value::as_array)
        .ok_or(Unmigratable)?
    {
        let Some(path) = worktree_of(tab) else {
            continue;
        };
        if !worktrees.iter().any(|(listed, _)| listed == path) {
            let repository = tab.get("worktree_repository").and_then(Value::as_str);
            worktrees.push((path.to_owned(), repository.map(str::to_owned)));
        }
    }
    if let Some(main) = worktrees
        .iter()
        .position(|(path, repository)| repository.as_deref() == Some(path))
    {
        let main = worktrees.remove(main);
        worktrees.insert(0, main);
    }
    Ok(worktrees)
}

fn worktree_of(tab: &Value) -> Option<&str> {
    tab.get("worktree").and_then(Value::as_str)
}

fn take_array(value: Option<&mut Value>) -> Result<Vec<Value>, Unmigratable> {
    match value.map(Value::take) {
        Some(Value::Array(values)) => Ok(values),
        _ => Err(Unmigratable),
    }
}

/// A stable identity for what the step creates from Workspace `workspace`, so a migration that
/// restarts from its backup creates the same Workspaces and Groups.
fn derive(kind: &[u8], workspace: &Value, path: &str) -> Value {
    let mut context = ring::digest::Context::new(&ring::digest::SHA256);
    context.update(b"spaceterm core data generation 3\0");
    context.update(kind);
    context.update(b"\0");
    context.update(workspace.to_string().as_bytes());
    context.update(b"\0");
    context.update(path.as_bytes());
    json!(context.finish().as_ref())
}

/// The automatic name generation 3 gives `directory`: its name, or its parent's when it is a
/// Main Worktree kept in `.bare` or `.git`, and "Default" for the home directory `home`.
fn automatic_name(directory: &str, home: Option<&str>) -> String {
    let path = Path::new(directory);
    let kept_inside = path
        .file_name()
        .is_some_and(|name| name == ".bare" || name == ".git");
    let path = path
        .parent()
        .filter(|parent| kept_inside && parent.file_name().is_some())
        .unwrap_or(path);
    if home.is_some_and(|home| Path::new(home) == path) {
        return "Default".into();
    }
    let mut name = path
        .file_name()
        .map_or_else(|| "/".into(), |name| name.to_string_lossy().into_owned());
    name.retain(|character| !character.is_control());
    while name.len() > 251 {
        name.pop();
    }
    if name.trim().is_empty() {
        name = "/".into();
    }
    name
}

/// `base`, or `base (2)` and so on when another Workspace has it, as the Core allocates names.
fn unique(base: &str, occupied: &mut BTreeSet<String>) -> String {
    let mut name = base.to_owned();
    let mut ordinal = 2;
    while !occupied.insert(name.clone()) {
        name = format!("{base} ({ordinal})");
        ordinal += 1;
    }
    name
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: u64 = 1_765_000_000_000;

    fn id(byte: u8) -> Value {
        json!(vec![byte; 32])
    }

    fn pane(byte: u8, source: Option<u8>) -> Value {
        json!({
            "id": id(byte),
            "source": source.map(id),
            "side": "Right",
            "starting_directory": "/home/a",
            "current_directory": null,
            "repository_directory": null,
            "presentation": null,
            "observers": { "names": [], "others": 0 },
            "confirmed_directory": "/home/a",
            "creator": null,
        })
    }

    /// A generation 2 Tab, whose Worktree is `worktree` in the repository whose Main Worktree is
    /// `repository`.
    fn tab(byte: u8, panes: Vec<Value>, worktree: Option<(&str, &str)>) -> Value {
        json!({
            "worktree_membership": if worktree.is_some() { "Opened" } else { "Following" },
            "worktree": worktree.map(|(path, _)| path),
            "worktree_repository": worktree.map(|(_, repository)| repository),
            "id": id(byte),
            "root_pane": panes[0]["id"],
            "panes": panes,
        })
    }

    /// A generation 2 Workspace.
    fn workspace(byte: u8, name: &str, root_tab: u8, tabs: Vec<Value>) -> Value {
        json!({
            "id": id(byte),
            "name": name,
            "name_version": 3,
            "pin_version": 2,
            "pinned_directory": null,
            "root_tab": id(root_tab),
            "tabs": tabs,
        })
    }

    /// A generation 2 `organization.json` with `workspaces` and `devices`.
    fn organization(workspaces: Vec<Value>, devices: Vec<Value>, floor: u64) -> Value {
        let names: Vec<Value> = workspaces
            .iter()
            .map(|workspace| {
                json!({
                    "workspace": workspace["id"],
                    "custom": null,
                    "automatic_base": workspace["name"],
                })
            })
            .collect();
        json!({
            "version": 1,
            "shared": {
                "home_directory": "/home/a",
                "names": names,
                "worktree_settings": { "template": "~/.worktrees/{repository}/{branch}", "version": 0 },
                "inventory": {
                    "repositories": null,
                    "revision": 5,
                    "workspaces": workspaces,
                    "close": null,
                },
                "devices": devices,
                "sequence_floor": floor,
                "creator_boot": null,
                "session_ends": null,
            }
        })
    }

    fn migrated(mut organization: Value) -> Value {
        split(&mut organization, NOW).unwrap();
        // Later generations carry the split file on to the format this build reads.
        super::super::remember_no_worktrees(&mut organization).unwrap();
        assert!(
            crate::organization::readable(&organization),
            "the current generation reads the migrated file strictly"
        );
        organization
    }

    fn workspaces(organization: &Value) -> &Vec<Value> {
        organization["shared"]["inventory"]["workspaces"]
            .as_array()
            .unwrap()
    }

    /// `tab` as generation 3 holds it.
    fn kept(mut tab: Value) -> Value {
        for field in RETIRED_TAB_FIELDS {
            tab.as_object_mut().unwrap().remove(field);
        }
        tab
    }

    fn name_entry<'a>(organization: &'a Value, workspace: &Value) -> &'a Value {
        organization["shared"]["names"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["workspace"] == *workspace)
            .unwrap()
    }

    const API: &str = "/src/api";
    const FEATURE: &str = "/worktrees/api/feature";
    const FIX: &str = "/worktrees/api/fix";

    #[test]
    fn a_workspace_with_several_worktrees_splits_into_one_pinned_workspace_per_worktree() {
        let main = tab(11, vec![pane(21, None)], Some((API, API)));
        let plain = tab(12, vec![pane(22, None)], None);
        let feature = tab(
            13,
            vec![pane(23, None), pane(24, Some(23))],
            Some((FEATURE, API)),
        );
        let fix = tab(14, vec![pane(25, None)], Some((FIX, API)));
        let feature_again = tab(15, vec![pane(26, None)], Some((FEATURE, API)));
        let organization = migrated(organization(
            vec![workspace(
                1,
                "api",
                13,
                vec![
                    main.clone(),
                    plain.clone(),
                    feature.clone(),
                    fix.clone(),
                    feature_again.clone(),
                ],
            )],
            vec![],
            0,
        ));

        let parts = workspaces(&organization);
        assert_eq!(parts.len(), 3);
        let group = json!({ "id": parts[0]["group"]["id"], "name": "api", "named_at": NOW });
        assert_ne!(group["id"], json!(vec![0_u8; 32]));

        // The Main Worktree's part keeps the Workspace's identity, name and versions, with the
        // Tabs that name no Worktree. Its Root Tab moved, so its first Tab leads it.
        assert_eq!(
            parts[0],
            json!({
                "id": id(1),
                "name": "api",
                "name_version": 3,
                "pin_version": 2,
                "pinned_directory": API,
                "root_tab": id(11),
                "tabs": [kept(main), kept(plain)],
                "group": group,
                "group_version": 0,
                "split_from": null,
            })
        );

        for (part, (name, worktree, tabs)) in parts[1..].iter().zip([
            ("feature", FEATURE, vec![kept(feature), kept(feature_again)]),
            ("fix", FIX, vec![kept(fix)]),
        ]) {
            assert!(part["id"] != id(1) && part["id"] != json!(vec![0_u8; 32]));
            assert_eq!(
                *part,
                json!({
                    "id": part["id"],
                    "name": name,
                    "name_version": 0,
                    "pin_version": 0,
                    "pinned_directory": worktree,
                    "root_tab": tabs[0]["id"],
                    "tabs": tabs,
                    "group": group,
                    "group_version": 0,
                    "split_from": id(1),
                })
            );
            assert_eq!(
                *name_entry(&organization, &part["id"]),
                json!({ "workspace": part["id"], "custom": null, "automatic_base": name })
            );
        }
    }

    #[test]
    fn a_workspace_with_one_worktree_stays_whole_in_no_group() {
        let first = tab(11, vec![pane(21, None)], Some((FEATURE, API)));
        let second = tab(12, vec![pane(22, None)], Some((FEATURE, API)));
        let plain = tab(13, vec![pane(23, None)], None);
        let organization = migrated(organization(
            vec![workspace(
                1,
                "feature",
                12,
                vec![first.clone(), second.clone(), plain.clone()],
            )],
            vec![],
            0,
        ));
        assert_eq!(
            *workspaces(&organization),
            vec![json!({
                "id": id(1),
                "name": "feature",
                "name_version": 3,
                "pin_version": 2,
                "pinned_directory": null,
                "root_tab": id(12),
                "tabs": [kept(first), kept(second), kept(plain)],
                "group": null,
                "group_version": 0,
                "split_from": null,
            })]
        );
    }

    fn open_tab(sequence: u64) -> Value {
        json!({
            "sequence": sequence,
            "mutation": { "Worktree": { "OpenTab": {
                "workspace": id(1), "source": null, "root": API, "path": FEATURE,
                "control": "Creator",
            } } },
            "outcome": { "Accepted": { "target": id(11) } },
        })
    }

    fn rename(sequence: u64) -> Value {
        json!({
            "sequence": sequence,
            "mutation": { "RenameWorkspace": { "workspace": id(1), "version": 3, "name": "web" } },
            "outcome": { "Accepted": { "target": id(1) } },
        })
    }

    /// A generation 2 retained outcome of Create Workspace, which made Workspace `id(40)`.
    fn create_workspace(sequence: u64) -> Value {
        json!({
            "sequence": sequence,
            "mutation": { "CreateWorkspace": {
                "name": "web", "directory": null, "control": "Creator",
            } },
            "outcome": { "Accepted": { "target": id(40) } },
        })
    }

    /// The single-Workspace organization whose device `id(9)` retains `pending` above
    /// `retired`.
    fn retaining(retired: u64, pending: Vec<Value>) -> Value {
        organization(
            vec![workspace(
                1,
                "api",
                11,
                vec![tab(11, vec![pane(21, None)], None)],
            )],
            vec![json!({ "device": id(9), "retired": retired, "pending": pending })],
            3,
        )
    }

    fn state(organization: Value) -> crate::hierarchy::State {
        use serde::Deserialize;
        *crate::organization::Organization::deserialize(&organization)
            .unwrap()
            .shared
    }

    #[test]
    fn outcomes_of_kept_operations_stay_and_those_up_to_a_retired_operation_retire() {
        let close_worktree = json!({
            "sequence": 2,
            "mutation": { "Close": {
                "target": { "Worktree": { "workspace": id(1), "tab": id(11) } },
                "confirmation": {
                    "boot": id(7), "panes": [{ "id": id(21), "session": null }],
                    "removes_tab": true, "removes_workspace": false, "own_controls": null,
                },
            } },
            "outcome": "StaleConfirmation",
        });
        let remove = |failure: &str| {
            json!({
                "sequence": 3,
                "mutation": { "Worktree": { "Remove": {
                    "root": API, "path": FEATURE, "boot": id(7), "confirmation": id(6),
                } } },
                "outcome": { "WorktreeFailed": failure },
            })
        };
        let mut organization = retaining(
            4,
            vec![
                create_workspace(5),
                open_tab(6),
                rename(7),
                create_workspace(8),
            ],
        );
        organization["shared"]["devices"]
            .as_array_mut()
            .unwrap()
            .extend([
                json!({ "device": id(8), "retired": 1, "pending": [close_worktree] }),
                json!({ "device": id(7), "retired": 2, "pending": [remove("Pinned")] }),
            ]);
        let mut in_no_group = create_workspace(8);
        in_no_group["mutation"]["CreateWorkspace"]["group"] = Value::Null;
        let shared = &migrated(organization)["shared"];
        assert_eq!(
            shared["devices"],
            json!([
                { "device": id(9), "retired": 6, "pending": [rename(7), in_no_group] },
                { "device": id(8), "retired": 2, "pending": [] },
                { "device": id(7), "retired": 2, "pending": [remove("Changed")] },
            ])
        );
        assert_eq!(shared["sequence_floor"], 3);
    }

    /// The Desktop sent Create Workspace before the upgrade and lost the reply. Its journal keeps
    /// the edit, which it sends again under the same sequence.
    #[test]
    fn a_retry_of_an_edit_applied_before_the_upgrade_answers_its_outcome() {
        let mut state = state(migrated(retaining(4, vec![create_workspace(5)])));
        let retry = crate::hierarchy::Mutation::CreateWorkspace {
            name: "web".into(),
            directory: None,
            group: None,
            control: crate::hierarchy::CreateControl::Creator,
        };
        assert_eq!(
            state.apply([9; 32], 5, retry, "/home/a".as_ref(), |_| true),
            Ok(crate::hierarchy::Outcome::Accepted { target: [40; 32] })
        );
        assert_eq!(state.inventory.workspaces.len(), 1);
    }

    /// Every other record of a full device table goes idle, so the next new device replaces the
    /// least recently editing idle one before the Desktop retries.
    #[test]
    fn an_edit_applied_before_the_upgrade_never_applies_again_after_records_are_replaced() {
        let mut state = state(migrated(retaining(4, vec![create_workspace(5)])));
        for byte in 100..164 {
            let device = [byte; 32];
            let sequence = state.next_sequence(device);
            let edit = crate::hierarchy::Mutation::Ungroup { group: [1; 32] };
            state
                .apply(device, sequence, edit, "/home/a".as_ref(), |_| true)
                .unwrap();
            state.acknowledge(device, sequence).unwrap();
        }
        let retry = crate::hierarchy::Mutation::CreateWorkspace {
            name: "web".into(),
            directory: None,
            group: None,
            control: crate::hierarchy::CreateControl::Creator,
        };
        assert_eq!(
            state.apply([9; 32], 5, retry, "/home/a".as_ref(), |_| true),
            Ok(crate::hierarchy::Outcome::Accepted { target: [40; 32] })
        );
        assert_eq!(state.inventory.workspaces.len(), 1);
    }

    #[test]
    fn a_new_workspace_takes_a_free_name_and_a_bare_repository_names_the_group_by_its_parent() {
        let repository = "/src/api/.bare";
        let taken = workspace(2, "feature", 12, vec![tab(12, vec![pane(22, None)], None)]);
        let organization = migrated(organization(
            vec![
                taken,
                workspace(
                    1,
                    "api",
                    11,
                    vec![
                        tab(11, vec![pane(21, None)], Some((repository, repository))),
                        tab(13, vec![pane(23, None)], Some((FEATURE, repository))),
                    ],
                ),
            ],
            vec![],
            0,
        ));
        let parts = workspaces(&organization);
        assert_eq!(parts[2]["name"], "feature (2)");
        assert_eq!(
            name_entry(&organization, &parts[2]["id"])["automatic_base"],
            "feature"
        );
        assert_eq!(parts[1]["group"]["name"], "api");
        assert_eq!(parts[1]["pinned_directory"], repository);
    }

    /// Two Workspaces of one repository, each with the Main Worktree and one other.
    fn two_originals_of_one_repository() -> Value {
        organization(
            vec![
                workspace(
                    1,
                    "api",
                    11,
                    vec![
                        tab(11, vec![pane(21, None)], Some((API, API))),
                        tab(12, vec![pane(22, None)], Some((FEATURE, API))),
                    ],
                ),
                workspace(
                    2,
                    "api (2)",
                    13,
                    vec![
                        tab(13, vec![pane(23, None)], Some((API, API))),
                        tab(14, vec![pane(24, None)], Some((FIX, API))),
                    ],
                ),
            ],
            vec![],
            0,
        )
    }

    /// Each split Workspace forms its own Group, and each part names the Workspace it came from.
    #[test]
    fn each_split_workspace_forms_its_own_group_named_after_the_repository() {
        let organization = migrated(two_originals_of_one_repository());
        let parts = workspaces(&organization);
        assert_eq!(parts.len(), 4);
        let group_of = |id: &Value| {
            parts
                .iter()
                .find(|part| part["id"] == *id)
                .map(|part| part["group"].clone())
                .unwrap()
        };
        let first = group_of(&id(1));
        let second = group_of(&id(2));
        assert_ne!(first["id"], second["id"]);
        assert_eq!(first["name"], "api");
        assert_eq!(second["name"], "api");
        assert_eq!(group_of(&derive(b"workspace", &id(1), FEATURE)), first);
        assert_eq!(group_of(&derive(b"workspace", &id(2), FIX)), second);
        let origin = |id: &Value| {
            parts
                .iter()
                .find(|part| part["id"] == *id)
                .map(|part| part["split_from"].clone())
                .unwrap()
        };
        assert_eq!(origin(&id(1)), Value::Null);
        assert_eq!(origin(&id(2)), Value::Null);
        assert_eq!(origin(&derive(b"workspace", &id(1), FEATURE)), id(1));
        assert_eq!(origin(&derive(b"workspace", &id(2), FIX)), id(2));
    }

    /// A client that attached one Workspace and detached another of the same repository before
    /// the upgrade presents only the attached one's parts after it.
    #[cfg(feature = "client")]
    #[test]
    fn adoption_attaches_only_the_parts_of_the_attached_original() {
        let inventory = state(migrated(two_originals_of_one_repository())).inventory;
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "st-adopt-split-{}",
            u128::from_be_bytes(crate::protocol::random().unwrap()[..16].try_into().unwrap())
        ));
        let directory = crate::storage::Directory::open(&root, true).unwrap();
        directory
            .write_json(
                c"attachments.json",
                &json!({
                    "version": 1,
                    "core": id(7),
                    "client": id(8),
                    "choices": {
                        "initialized": true,
                        "next_generation": 1,
                        "attached": [{ "workspace": id(1), "generation": 1 }],
                        "pending": [],
                        "adopt_split_parts": true,
                        "seen": null,
                    },
                }),
            )
            .unwrap();
        let attachments =
            crate::attachments::Attachments::open(directory, [7; 32], [8; 32]).unwrap();
        attachments.initialize(&inventory, None).unwrap();
        let attached: Vec<_> = inventory
            .workspaces
            .iter()
            .filter(|workspace| attachments.is_attached(workspace.id))
            .map(|workspace| json!(workspace.id))
            .collect();
        drop(attachments);
        std::fs::remove_dir_all(root).unwrap();
        assert_eq!(attached, [id(1), derive(b"workspace", &id(1), FEATURE)]);
    }

    /// Without the Main Worktree, the Worktree of the first Tab that names one keeps the
    /// Workspace.
    #[test]
    fn without_the_main_worktree_the_first_listed_worktree_keeps_the_workspace() {
        let organization = migrated(organization(
            vec![workspace(
                1,
                "api",
                12,
                vec![
                    tab(11, vec![pane(21, None)], Some((FIX, API))),
                    tab(12, vec![pane(22, None)], Some((FEATURE, API))),
                ],
            )],
            vec![],
            0,
        ));
        let parts = workspaces(&organization);
        assert_eq!(parts[0]["id"], id(1));
        assert_eq!(parts[0]["pinned_directory"], FIX);
        assert_eq!(parts[0]["root_tab"], id(11));
        assert_eq!(parts[1]["pinned_directory"], FEATURE);
        assert_eq!(parts[0]["group"]["name"], "api");
    }

    #[test]
    fn a_split_past_the_workspace_bound_leaves_its_workspace_whole() {
        let marked = |byte: u8, mark: u8| {
            let mut id = [mark; 32];
            id[0] = byte;
            json!(id)
        };
        let mut all: Vec<Value> = (100..163)
            .map(|byte| {
                let mut single = pane(byte, None);
                single["id"] = marked(byte, 2);
                let mut only = tab(byte, vec![single], None);
                only["id"] = marked(byte, 1);
                let mut workspace = workspace(byte, &format!("w{byte}"), byte, vec![only]);
                workspace["root_tab"] = marked(byte, 1);
                workspace
            })
            .collect();
        all.push(workspace(
            1,
            "api",
            11,
            vec![
                tab(11, vec![pane(21, None)], Some((API, API))),
                tab(12, vec![pane(22, None)], Some((FEATURE, API))),
            ],
        ));
        let organization = migrated(organization(all, vec![], 0));
        let parts = workspaces(&organization);
        assert_eq!(parts.len(), MAX_WORKSPACES);
        assert_eq!(parts[63]["tabs"].as_array().unwrap().len(), 2);
        assert_eq!(parts[63]["group"], Value::Null);
    }

    #[test]
    fn a_restarted_migration_creates_the_same_workspaces_and_group() {
        let original = organization(
            vec![workspace(
                1,
                "api",
                11,
                vec![
                    tab(11, vec![pane(21, None)], Some((API, API))),
                    tab(12, vec![pane(22, None)], Some((FEATURE, API))),
                ],
            )],
            vec![],
            0,
        );
        assert_eq!(migrated(original.clone()), migrated(original));
    }
}
