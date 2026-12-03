//! Core data generation 3: each Worktree becomes its own Workspace, under
//! [ADR 0067](../../../../../docs/adr/0067-give-each-worktree-its-own-workspace-and-group-workspaces.md).
//!
//! Generation 2 retained each Tab's Worktree. A Workspace whose Tabs name several Worktrees
//! splits into one Workspace per Worktree, each pinned to its Worktree and all in one new Group
//! named after the repository. Every Tab keeps its identity, Panes and Terminal Sessions. The
//! step reads only the JSON, so later changes to the Core's types never change it.
use crate::migration::Unmigratable;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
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
    let mut groups: BTreeMap<String, Value> = BTreeMap::new();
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
        let group = groups
            .entry(repository.to_owned())
            .or_insert_with(|| {
                json!({
                    "id": derive(b"group", &id, repository),
                    "name": automatic_name(repository, None),
                    "named_at": now,
                })
            })
            .clone();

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
    }
    inventory.insert("workspaces".into(), Value::Array(result));
    shared.insert("names".into(), Value::Array(names));
    Ok(())
}

/// Forgets every retained device outcome, whose mutations generation 3 reads differently. Each
/// device's record stays and counts its forgotten outcomes as retired, so a client that sends
/// one of them again is refused as stale instead of applying it twice. A device without a
/// record continues above every forgotten sequence.
fn retire_outcomes(shared: &mut Map<String, Value>) -> Result<(), Unmigratable> {
    let mut floor = shared
        .get("sequence_floor")
        .and_then(Value::as_u64)
        .ok_or(Unmigratable)?;
    for device in shared
        .get_mut("devices")
        .and_then(Value::as_array_mut)
        .ok_or(Unmigratable)?
    {
        let device = device.as_object_mut().ok_or(Unmigratable)?;
        let retired = device
            .get("retired")
            .and_then(Value::as_u64)
            .ok_or(Unmigratable)?;
        let mut last = retired;
        for outcome in take_array(device.get_mut("pending"))? {
            let sequence = outcome
                .get("sequence")
                .and_then(Value::as_u64)
                .ok_or(Unmigratable)?;
            last = last.max(sequence);
            floor = floor.max(sequence);
        }
        device.insert("retired".into(), json!(last));
        device.insert("pending".into(), json!([]));
    }
    shared.insert("sequence_floor".into(), json!(floor));
    Ok(())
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
/// restarts from its backup creates the same Workspaces and Group.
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
        assert!(
            crate::organization::readable(&organization),
            "generation 3 reads the migrated file strictly"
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
            })]
        );
    }

    #[test]
    fn retained_outcomes_retire_and_no_sequence_is_reused() {
        let device = json!({
            "device": id(9),
            "retired": 4,
            "pending": [
                {
                    "sequence": 5,
                    "mutation": { "Worktree": { "OpenTab": {
                        "workspace": id(1), "source": null, "root": API, "path": FEATURE,
                        "control": "Creator",
                    } } },
                    "outcome": { "Accepted": { "target": id(11) } },
                },
                {
                    "sequence": 6,
                    "mutation": { "Close": {
                        "target": { "Worktree": { "workspace": id(1), "tab": id(11) } },
                        "confirmation": {
                            "boot": id(7), "panes": [{ "id": id(21), "session": null }],
                            "removes_tab": true, "removes_workspace": false, "own_controls": null,
                        },
                    } },
                    "outcome": { "WorktreeFailed": "Pinned" },
                },
            ],
        });
        let idle = json!({ "device": id(8), "retired": 2, "pending": [] });
        let organization = migrated(organization(
            vec![workspace(
                1,
                "api",
                11,
                vec![tab(11, vec![pane(21, None)], None)],
            )],
            vec![device, idle],
            3,
        ));
        let shared = &organization["shared"];
        assert_eq!(
            shared["devices"],
            json!([
                { "device": id(9), "retired": 6, "pending": [] },
                { "device": id(8), "retired": 2, "pending": [] },
            ])
        );
        assert_eq!(shared["sequence_floor"], 6);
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

    #[test]
    fn split_workspaces_of_one_repository_share_its_group() {
        let organization = migrated(organization(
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
        ));
        let parts = workspaces(&organization);
        assert_eq!(parts.len(), 4);
        assert!(parts.iter().all(|part| part["group"] == parts[0]["group"]));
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
