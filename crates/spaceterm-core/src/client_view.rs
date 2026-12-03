//! Client-owned arrangements. These records never enter the protocol or server organization.
use crate::CoreError;
use crate::hierarchy::{
    Axis, Id, Inventory, MAX_PANES, MAX_TABS, MAX_WORKSPACES, Side, Tab, Workspace,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClientView {
    pub workspaces: Vec<WorkspaceView>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceView {
    pub workspace: Id,
    /// Display order, independent of the server's Root Tab.
    pub tabs: Vec<TabView>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TabView {
    pub tab: Id,
    pub layout: Layout,
}

/// A Pane's last confirmed Core boot and the update that ended its Terminal Session.
/// These facts explain presentation only and grant no authority.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PaneRestart {
    pub pane: Id,
    pub boot: Id,
    pub running: crate::update::facts::Version,
    pub updated: Option<crate::update::facts::Version>,
}

/// A flat tree avoids a serialization depth limit for deeply nested personal layouts.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Layout {
    pub nodes: Vec<LayoutNode>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum LayoutNode {
    Pane(Id),
    Split {
        axis: Axis,
        ratio: f32,
        first: usize,
        second: usize,
    },
}

impl WorkspaceView {
    /// Keep surviving Tabs in personal order and append creations in server creation order.
    pub fn reconcile(&self, workspace: &Workspace) -> Self {
        let mut tabs = Vec::new();
        for saved in &self.tabs {
            if let Some(tab) = workspace.tabs.iter().find(|tab| tab.id == saved.tab) {
                tabs.push(TabView {
                    tab: tab.id,
                    layout: saved.layout.reconcile(tab),
                });
            }
        }
        for tab in &workspace.tabs {
            if !tabs.iter().any(|saved| saved.tab == tab.id) {
                tabs.push(TabView {
                    tab: tab.id,
                    layout: Layout { nodes: Vec::new() }.reconcile(tab),
                });
            }
        }
        Self {
            workspace: workspace.id,
            tabs,
        }
    }
}

// Only validated trees are traversed. Persisted child indexes must point forward and every node
// has exactly one parent, bounding both traversal and recursion by the Pane count.
impl Layout {
    fn tree(&self, index: usize, keep: &impl Fn(Id) -> bool) -> Option<Tree> {
        match self.nodes.get(index)? {
            LayoutNode::Pane(id) => keep(*id).then_some(Tree::Pane(*id)),
            LayoutNode::Split {
                axis,
                ratio,
                first,
                second,
            } => match (self.tree(*first, keep), self.tree(*second, keep)) {
                (Some(a), Some(b)) => Some(Tree::Split(*axis, *ratio, Box::new(a), Box::new(b))),
                (Some(tree), None) | (None, Some(tree)) => Some(tree),
                (None, None) => None,
            },
        }
    }
    pub fn validate(&self) -> Result<(), CoreError> {
        if self.nodes.is_empty() || self.nodes.len() > 2 * MAX_PANES - 1 {
            return Err(CoreError::UnsafeStorage);
        }
        let mut parents = vec![0; self.nodes.len()];
        let mut panes = BTreeSet::new();
        for (index, node) in self.nodes.iter().enumerate() {
            match node {
                LayoutNode::Pane(id) if !panes.insert(*id) => {
                    return Err(CoreError::UnsafeStorage);
                }
                LayoutNode::Pane(_) => {}
                LayoutNode::Split {
                    ratio,
                    first,
                    second,
                    ..
                } => {
                    if !ratio.is_finite()
                        || *ratio <= 0.0
                        || *ratio >= 1.0
                        || *first <= index
                        || *second <= index
                    {
                        return Err(CoreError::UnsafeStorage);
                    }
                    for child in [first, second] {
                        let count = parents.get_mut(*child).ok_or(CoreError::UnsafeStorage)?;
                        *count += 1;
                    }
                }
            }
        }
        if parents[0] != 0 || parents[1..].iter().any(|count| *count != 1) {
            return Err(CoreError::UnsafeStorage);
        }
        Ok(())
    }
    /// Remove deleted leaves, collapse their Splits, and insert new Panes beside surviving sources.
    pub fn reconcile(&self, tab: &Tab) -> Self {
        let mut tree = if self.validate().is_ok() {
            self.tree(0, &|id| tab.panes.iter().any(|pane| pane.id == id))
        } else {
            None
        };
        for pane in &tab.panes {
            match tree.as_mut() {
                Some(tree) if !tree.contains(pane.id) => {
                    let source = pane
                        .source
                        .filter(|id| tree.contains(*id))
                        .unwrap_or_else(|| {
                            if tree.contains(tab.root_pane) {
                                tab.root_pane
                            } else {
                                tree.first()
                            }
                        });
                    tree.insert(source, pane.id, pane.side);
                }
                None => tree = Some(Tree::Pane(pane.id)),
                _ => {}
            }
        }
        let mut nodes = Vec::new();
        if let Some(tree) = tree {
            tree.flatten(&mut nodes);
        }
        Self { nodes }
    }
}

enum Tree {
    Pane(Id),
    Split(Axis, f32, Box<Tree>, Box<Tree>),
}
impl Tree {
    fn contains(&self, id: Id) -> bool {
        match self {
            Self::Pane(pane) => *pane == id,
            Self::Split(_, _, a, b) => a.contains(id) || b.contains(id),
        }
    }
    fn first(&self) -> Id {
        match self {
            Self::Pane(id) => *id,
            Self::Split(_, _, a, _) => a.first(),
        }
    }
    fn insert(&mut self, source: Id, id: Id, side: Side) {
        match self {
            Self::Pane(pane) if *pane == source => {
                let (first, second) = if side.leads() {
                    (id, source)
                } else {
                    (source, id)
                };
                *self = Self::Split(
                    side.axis(),
                    0.5,
                    Box::new(Self::Pane(first)),
                    Box::new(Self::Pane(second)),
                )
            }
            Self::Split(_, _, a, b) => {
                a.insert(source, id, side);
                b.insert(source, id, side);
            }
            _ => {}
        }
    }
    fn flatten(&self, nodes: &mut Vec<LayoutNode>) -> usize {
        let index = nodes.len();
        nodes.push(LayoutNode::Pane(self.first()));
        nodes[index] = match self {
            Self::Pane(id) => LayoutNode::Pane(*id),
            Self::Split(axis, ratio, a, b) => LayoutNode::Split {
                axis: *axis,
                ratio: *ratio,
                first: a.flatten(nodes),
                second: b.flatten(nodes),
            },
        };
        index
    }
}
impl ClientView {
    pub fn validate(&self) -> Result<(), CoreError> {
        let mut workspaces = BTreeSet::new();
        let mut tabs = BTreeSet::new();
        let mut panes = BTreeSet::new();
        for workspace in &self.workspaces {
            if !workspaces.insert(workspace.workspace) {
                return Err(CoreError::UnsafeStorage);
            }
            for tab in &workspace.tabs {
                if !tabs.insert(tab.tab) {
                    return Err(CoreError::UnsafeStorage);
                }
                tab.layout.validate()?;
                for node in &tab.layout.nodes {
                    if let LayoutNode::Pane(id) = node
                        && !panes.insert(*id)
                    {
                        return Err(CoreError::UnsafeStorage);
                    }
                }
            }
        }
        if workspaces.len() > MAX_WORKSPACES || tabs.len() > MAX_TABS || panes.len() > MAX_PANES {
            return Err(CoreError::UnsafeStorage);
        }
        Ok(())
    }
}

/// The bound on one retained Workspace or Group name, which the server applies to every name it
/// accepts.
const MAX_NAME_BYTES: usize = 256;

/// The Workspaces and Tabs a client last presented from one server, kept so it can present them
/// while that server is not connected.
///
/// It holds identities, Workspace names, each Workspace's Workspace Group, Split structure and
/// each Pane's shell name only. Program-set titles, directories, Worktrees, terminal contents,
/// commands and live Session facts never enter it, and it never supplies authority: the server's
/// next inventory replaces it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetainedInventory {
    pub revision: u64,
    pub workspaces: Vec<RetainedWorkspace>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetainedWorkspace {
    pub id: Id,
    pub name: String,
    pub root_tab: Id,
    pub tabs: Vec<RetainedTab>,
    /// So the copy presents its Workspaces in their Groups before the server connects.
    pub group: Option<RetainedGroup>,
}

/// A Workspace's Workspace Group as the copy keeps it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetainedGroup {
    pub id: Id,
    pub name: String,
    /// When a person set `name`, in Unix milliseconds of the naming client's clock.
    pub named_at: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetainedTab {
    pub id: Id,
    pub root_pane: Id,
    pub panes: Vec<RetainedPane>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetainedPane {
    pub id: Id,
    pub source: Option<Id>,
    pub side: Side,
    /// The name of the Pane's shell, such as `zsh`. A title a program sets can name hosts,
    /// paths and commands, so it is never kept.
    pub shell: Option<String>,
}

impl RetainedInventory {
    /// The structure, Workspace names and shell names of `inventory`'s Workspaces.
    pub fn retain(inventory: &Inventory) -> Self {
        let shell = |pane: &crate::hierarchy::Pane| {
            let shell: String = pane
                .presentation
                .as_deref()?
                .shell_name
                .chars()
                .filter(|c| !c.is_control())
                .take(crate::pane::metadata::MAX_TITLE_CHARS)
                .collect();
            let shell = shell.trim();
            (!shell.is_empty()).then(|| shell.to_owned())
        };
        Self {
            revision: inventory.revision,
            workspaces: inventory
                .workspaces
                .iter()
                .map(|workspace| RetainedWorkspace {
                    id: workspace.id,
                    name: workspace.name.clone(),
                    root_tab: workspace.root_tab,
                    tabs: workspace
                        .tabs
                        .iter()
                        .map(|tab| RetainedTab {
                            id: tab.id,
                            root_pane: tab.root_pane,
                            panes: tab
                                .panes
                                .iter()
                                .map(|pane| RetainedPane {
                                    id: pane.id,
                                    source: pane.source,
                                    side: pane.side,
                                    shell: shell(pane),
                                })
                                .collect(),
                        })
                        .collect(),
                    group: workspace.group.as_ref().map(|group| RetainedGroup {
                        id: group.id,
                        name: group.name.clone(),
                        named_at: group.named_at,
                    }),
                })
                .collect(),
        }
    }

    /// Holds the copy to the server's own bounds on Workspaces, Tabs, Panes and names, and the
    /// Terminal Metadata bound on shell names.
    pub fn validate(&self) -> Result<(), CoreError> {
        let invalid = || CoreError::UnsafeStorage;
        let text = |value: &str, bound: usize| {
            !value.trim().is_empty() && value.len() <= bound && !value.chars().any(char::is_control)
        };
        let mut ids = BTreeSet::new();
        let (mut tabs, mut panes) = (0_usize, 0_usize);
        if self.workspaces.len() > MAX_WORKSPACES {
            return Err(invalid());
        }
        for workspace in &self.workspaces {
            if !ids.insert(workspace.id)
                || !text(&workspace.name, MAX_NAME_BYTES)
                || workspace
                    .group
                    .as_ref()
                    .is_some_and(|group| group.id == [0; 32] || !text(&group.name, MAX_NAME_BYTES))
                || !workspace
                    .tabs
                    .iter()
                    .any(|tab| tab.id == workspace.root_tab)
            {
                return Err(invalid());
            }
            tabs += workspace.tabs.len();
            for tab in &workspace.tabs {
                if !ids.insert(tab.id) || !tab.panes.iter().any(|pane| pane.id == tab.root_pane) {
                    return Err(invalid());
                }
                panes += tab.panes.len();
                for pane in &tab.panes {
                    if !ids.insert(pane.id)
                        || pane.shell.as_deref().is_some_and(|shell| {
                            !text(shell, 4 * crate::pane::metadata::MAX_TITLE_CHARS)
                                || shell.chars().count() > crate::pane::metadata::MAX_TITLE_CHARS
                        })
                    {
                        return Err(invalid());
                    }
                }
            }
        }
        if tabs > MAX_TABS || panes > MAX_PANES || ids.contains(&[0; 32]) {
            return Err(invalid());
        }
        Ok(())
    }

    /// The copy as an inventory a client can present. It names no directory and carries no live
    /// facts, so nothing it presents can open a Terminal Session or grant local authority.
    pub fn inventory(&self) -> Inventory {
        use crate::hierarchy::Pane;
        Inventory {
            repositories: None,
            revision: self.revision,
            workspaces: self
                .workspaces
                .iter()
                .map(|workspace| Workspace {
                    id: workspace.id,
                    name: workspace.name.clone(),
                    name_version: 0,
                    group: workspace
                        .group
                        .as_ref()
                        .map(|group| crate::hierarchy::Group {
                            id: group.id,
                            name: group.name.clone(),
                            named_at: group.named_at,
                        }),
                    group_version: 0,
                    split_from: None,
                    pin_version: 0,
                    pinned_directory: None,
                    root_tab: workspace.root_tab,
                    tabs: workspace
                        .tabs
                        .iter()
                        .map(|tab| Tab {
                            id: tab.id,
                            root_pane: tab.root_pane,
                            panes: tab
                                .panes
                                .iter()
                                .map(|pane| Pane {
                                    id: pane.id,
                                    source: pane.source,
                                    side: pane.side,
                                    starting_directory: std::path::PathBuf::new(),
                                    current_directory: None,
                                    repository_directory: None,
                                    presentation: None,
                                    observers: Default::default(),
                                    activity: None,
                                    confirmed_directory: None,
                                    creator: None,
                                })
                                .collect(),
                        })
                        .collect(),
                })
                .collect(),
            close: None,
        }
    }

    /// The shell name retained for one Pane.
    pub fn shell(&self, pane: Id) -> Option<&str> {
        self.workspaces
            .iter()
            .flat_map(|workspace| &workspace.tabs)
            .flat_map(|tab| &tab.panes)
            .find(|retained| retained.id == pane)?
            .shell
            .as_deref()
    }

    /// Whether `other` has the same Workspaces, Tabs, Panes, Splits and names. Shell names and
    /// the revision are not structure.
    pub fn same_structure(&self, other: &Self) -> bool {
        let structure = |copy: &Self| {
            let mut copy = copy.clone();
            copy.revision = 0;
            for pane in copy
                .workspaces
                .iter_mut()
                .flat_map(|workspace| &mut workspace.tabs)
                .flat_map(|tab| &mut tab.panes)
            {
                pane.shell = None;
            }
            copy
        };
        structure(self) == structure(other)
    }
}

/// Whether `value` is a `view.json` this build reads.
#[cfg(feature = "client")]
pub(crate) fn readable(value: &serde_json::Value) -> bool {
    Record::deserialize(value)
        .is_ok_and(|record| record.version == 1 && record.view.validate().is_ok())
}
/// Whether `value` is a `inventory.json` this build reads.
#[cfg(feature = "client")]
pub(crate) fn readable_inventory(value: &serde_json::Value) -> bool {
    InventoryRecord::deserialize(value)
        .is_ok_and(|record| record.version == 1 && record.inventory.validate().is_ok())
}
#[cfg(feature = "client")]
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    version: u32,
    core: Id,
    client: Id,
    view: ClientView,
}

/// `pane-restarts.json`: the Pane restart facts of one client. They stay out of `view.json`,
/// whose shape every released client reads strictly; no released client opens this file.
#[cfg(feature = "client")]
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RestartsRecord {
    version: u32,
    core: Id,
    client: Id,
    panes: Vec<PaneRestart>,
}

#[cfg(feature = "client")]
const RESTARTS: &std::ffi::CStr = c"pane-restarts.json";

/// The most Pane restart facts one client keeps: one per Pane it can show.
#[cfg(feature = "client")]
const MAX_PANE_RESTARTS: usize = MAX_WORKSPACES * MAX_TABS * MAX_PANES;

#[cfg(feature = "client")]
impl RestartsRecord {
    /// Whether the facts stay within their bound, one per Pane.
    fn valid(&self) -> bool {
        self.version == 1
            && self.panes.len() <= MAX_PANE_RESTARTS
            && self
                .panes
                .iter()
                .map(|pane| pane.pane)
                .collect::<BTreeSet<_>>()
                .len()
                == self.panes.len()
    }
}

/// The name of the Pane restart facts file in a client directory. It holds no retained state
/// a root's admission reads: its store treats a copy it can't read as empty.
pub const PANE_RESTARTS: &str = "pane-restarts.json";

/// The name of the selection file in a client directory: the Workspace, Tab and Focused Pane
/// this client last presented. Like [`PANE_RESTARTS`], it only guides presentation, and its
/// store treats a copy it can't read as none.
pub const SELECTION: &str = "selection.json";

#[cfg(feature = "client")]
const SELECTION_FILE: &std::ffi::CStr = c"selection.json";

/// What this client last presented from one Machine: its Active Workspace, that Workspace's
/// Active Tab and the Tab's Focused Pane, as SpaceTerm Core identifies them. The client uses
/// each only while the Core's inventory and the client's own attachments still present it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Selection {
    pub workspace: Id,
    pub tab: Id,
    pub pane: Id,
}

/// `selection.json`: no released client opens it.
#[cfg(feature = "client")]
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SelectionRecord {
    version: u32,
    core: Id,
    client: Id,
    selection: Selection,
}

#[cfg(feature = "client")]
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct InventoryRecord {
    version: u32,
    core: Id,
    client: Id,
    inventory: RetainedInventory,
}

#[cfg(feature = "client")]
const INVENTORY: &std::ffi::CStr = c"inventory.json";

/// The revision of the inventory retained in one client directory for `server` and `client`,
/// read without the client views' lock. A copy that can't be read has none.
#[cfg(feature = "client")]
pub(crate) fn retained_revision(
    directory: &crate::storage::Directory,
    core: Id,
    client: Id,
) -> Option<u64> {
    directory
        .read_json::<InventoryRecord>("inventory.json")
        .ok()
        .flatten()
        .filter(|retained| {
            retained.version == 1
                && retained.core == core
                && retained.client == client
                && retained.inventory.validate().is_ok()
        })
        .map(|retained| retained.inventory.revision)
}

/// Removes the retained inventory in one client directory.
#[cfg(feature = "client")]
pub(crate) fn discard_inventory(directory: &crate::storage::Directory) -> Result<(), CoreError> {
    directory.remove(INVENTORY)
}

/// Separate from Settings and shared organization; its lock admits one Workspace Window per client.
#[cfg(feature = "client")]
pub struct ClientViewStore {
    directory: crate::storage::Directory,
    _lock: crate::storage::Lock,
    record: Record,
    blocked: bool,
    /// The retained inventory as last read or written. A copy that can't be read is absent: it
    /// only ever stands in for the server, whose next inventory replaces it.
    inventory: Option<RetainedInventory>,
    /// The Pane restart facts as last read or written. A copy that can't be read is empty: the
    /// facts only explain presentation.
    pane_restarts: Vec<PaneRestart>,
    /// The selection as last read or written. A copy that can't be read is none.
    selection: Option<Selection>,
}

#[cfg(feature = "client")]
impl ClientViewStore {
    pub(crate) fn open_cancellable(
        directory: crate::storage::Directory,
        core: Id,
        client: Id,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Option<Self>, CoreError> {
        let mut retry = crate::retry::Backoff::new(crate::retry::WaitingFor::ClientViewLock);
        let lock = loop {
            if cancelled() {
                return Ok(None);
            }
            if let Some(lock) = directory.try_lock("view.lock")? {
                break lock;
            }
            if !retry.pause(cancelled) {
                return Ok(None);
            }
        };
        Self::read_locked(directory, lock, core, client).map(Some)
    }

    pub(crate) fn open(
        directory: crate::storage::Directory,
        core: Id,
        client: Id,
    ) -> Result<Self, CoreError> {
        let lock = directory.lock("view.lock", true)?;
        Self::read_locked(directory, lock, core, client)
    }

    fn read_locked(
        directory: crate::storage::Directory,
        lock: crate::storage::Lock,
        core: Id,
        client: Id,
    ) -> Result<Self, CoreError> {
        let record = directory
            .read_json::<Record>("view.json")?
            .unwrap_or(Record {
                version: 1,
                core,
                client,
                view: ClientView::default(),
            });
        if record.version != 1 || record.core != core || record.client != client {
            return Err(CoreError::AuthenticationRefused);
        }
        record.view.validate()?;
        let inventory = directory
            .read_json::<InventoryRecord>("inventory.json")
            .ok()
            .flatten()
            .filter(|retained| {
                retained.version == 1
                    && retained.core == core
                    && retained.client == client
                    && retained.inventory.validate().is_ok()
            })
            .map(|retained| retained.inventory);
        let pane_restarts = directory
            .read_json::<RestartsRecord>(PANE_RESTARTS)
            .ok()
            .flatten()
            .filter(|retained| {
                retained.valid() && retained.core == core && retained.client == client
            })
            .map(|retained| retained.panes)
            .unwrap_or_default();
        let selection = directory
            .read_json::<SelectionRecord>(SELECTION)
            .ok()
            .flatten()
            .filter(|retained| {
                retained.version == 1 && retained.core == core && retained.client == client
            })
            .map(|retained| retained.selection);
        Ok(Self {
            directory,
            _lock: lock,
            record,
            blocked: false,
            inventory,
            pane_restarts,
            selection,
        })
    }
    /// The Workspace, Tab and Focused Pane this client last presented, if it retains them.
    pub fn selection(&self) -> Option<Selection> {
        self.selection
    }
    /// Saves what this client presents now. It only guides presentation, so a failed write keeps
    /// the selection it had and blocks no later write of the arrangements.
    pub fn save_selection(&mut self, selection: Selection) -> Result<(), CoreError> {
        if self.selection == Some(selection) {
            return Ok(());
        }
        self.directory.write_json(
            SELECTION_FILE,
            &SelectionRecord {
                version: 1,
                core: self.record.core,
                client: self.record.client,
                selection,
            },
        )?;
        self.selection = Some(selection);
        Ok(())
    }
    /// The Workspaces and Tabs this client last presented from the server, if it retains them.
    pub fn retained_inventory(&self) -> Option<&RetainedInventory> {
        self.inventory.as_ref()
    }
    /// Replaces the retained inventory. A copy outside its bounds is refused and the previous
    /// one stays.
    pub fn save_inventory(&mut self, inventory: RetainedInventory) -> Result<(), CoreError> {
        inventory.validate()?;
        if self.inventory.as_ref() == Some(&inventory) {
            return Ok(());
        }
        self.directory.write_json(
            INVENTORY,
            &InventoryRecord {
                version: 1,
                core: self.record.core,
                client: self.record.client,
                inventory: inventory.clone(),
            },
        )?;
        self.inventory = Some(inventory);
        Ok(())
    }
    /// Removes the retained inventory, as when the route that kept it is removed.
    pub fn discard_inventory(&mut self) -> Result<(), CoreError> {
        self.inventory = None;
        discard_inventory(&self.directory)
    }
    pub fn pane_restarts(&self) -> &[PaneRestart] {
        &self.pane_restarts
    }
    /// Saves bounded, unique Pane restart facts beside this client's arrangements. They only
    /// explain presentation, so a failed write keeps the facts it had and blocks no later write
    /// of the arrangements.
    pub fn save_pane_restarts(&mut self, panes: Vec<PaneRestart>) -> Result<(), CoreError> {
        if self.pane_restarts == panes {
            return Ok(());
        }
        let record = RestartsRecord {
            version: 1,
            core: self.record.core,
            client: self.record.client,
            panes,
        };
        if !record.valid() {
            return Err(CoreError::UnsafeStorage);
        }
        self.directory.write_json(RESTARTS, &record)?;
        self.pane_restarts = record.panes;
        Ok(())
    }
    pub fn view(&self) -> &ClientView {
        &self.record.view
    }
    pub fn save(&mut self, view: ClientView) -> Result<(), CoreError> {
        if self.blocked {
            return Err(CoreError::StorageUnavailable);
        }
        view.validate()?;
        if self.record.view == view {
            return Ok(());
        }
        self.record.view = view;
        if let Err(error) = self.directory.write_json(c"view.json", &self.record) {
            // An uncertain publication must be revalidated on reopen before another write.
            self.blocked = true;
            return Err(error);
        }
        Ok(())
    }
}

#[cfg(all(test, feature = "client"))]
mod opening_tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    };
    use std::time::Duration;

    fn root() -> std::path::PathBuf {
        std::env::temp_dir().canonicalize().unwrap().join(format!(
            "st-view-open-{:x}",
            u64::from_be_bytes(crate::protocol::random().unwrap()[..8].try_into().unwrap())
        ))
    }

    #[test]
    fn a_contended_view_open_waits_then_reads_the_saved_arrangement_without_writing_it() {
        let root = root();
        let directory = || crate::storage::Directory::open(&root, true).unwrap();
        let mut held = ClientViewStore::open(directory(), [3; 32], [4; 32]).unwrap();
        let saved = ClientView {
            workspaces: vec![WorkspaceView {
                workspace: [7; 32],
                tabs: vec![],
            }],
        };
        held.save(saved.clone()).unwrap();
        let bytes = std::fs::read(root.join("view.json")).unwrap();
        let next = directory();
        let (answer, result) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            answer
                .send(ClientViewStore::open_cancellable(
                    next,
                    [3; 32],
                    [4; 32],
                    &|| false,
                ))
                .unwrap();
        });
        assert!(
            matches!(
                result.recv_timeout(Duration::from_millis(100)),
                Err(mpsc::RecvTimeoutError::Timeout)
            ),
            "lock contention must not become an unreadable-view error"
        );
        drop(held);
        let reopened = result
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(reopened.view(), &saved);
        assert_eq!(std::fs::read(root.join("view.json")).unwrap(), bytes);
        drop(reopened);
        worker.join().unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cancelling_a_contended_view_open_leaves_no_reader_or_writer_behind() {
        let root = root();
        let directory = || crate::storage::Directory::open(&root, true).unwrap();
        let held = directory().lock("view.lock", true).unwrap();
        let next = directory();
        let cancelled = Arc::new(AtomicBool::new(false));
        let cancel = Arc::clone(&cancelled);
        let (answer, result) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            answer
                .send(ClientViewStore::open_cancellable(
                    next,
                    [3; 32],
                    [4; 32],
                    &|| cancel.load(Ordering::Acquire),
                ))
                .unwrap();
        });
        assert!(matches!(
            result.recv_timeout(Duration::from_millis(100)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));
        cancelled.store(true, Ordering::Release);
        assert!(
            result
                .recv_timeout(Duration::from_secs(1))
                .unwrap()
                .unwrap()
                .is_none()
        );
        worker.join().unwrap();
        assert!(!root.join("view.json").exists());
        drop(held);
        assert!(directory().try_lock("view.lock").unwrap().is_some());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn unreadable_view_data_fails_without_retry_or_replacement() {
        let root = root();
        let directory = crate::storage::Directory::open(&root, true).unwrap();
        directory
            .write_json(c"view.json", &"not a saved view")
            .unwrap();
        let bytes = std::fs::read(root.join("view.json")).unwrap();
        let result = ClientViewStore::open_cancellable(directory, [3; 32], [4; 32], &|| false);
        assert!(matches!(result, Err(CoreError::UnsafeStorage)));
        assert_eq!(std::fs::read(root.join("view.json")).unwrap(), bytes);
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hierarchy::Pane;
    fn pane(id: u8, source: Option<u8>, side: Side) -> Pane {
        Pane {
            id: [id; 32],
            source: source.map(|v| [v; 32]),
            side,
            starting_directory: "/tmp".into(),
            current_directory: None,
            repository_directory: None,
            presentation: None,
            observers: Default::default(),
            activity: None,
            confirmed_directory: None,
            creator: None,
        }
    }
    fn tab(id: u8, panes: Vec<Pane>) -> Tab {
        Tab {
            id: [id; 32],
            root_pane: panes[0].id,
            panes,
        }
    }
    fn workspace(tabs: Vec<Tab>) -> Workspace {
        Workspace {
            id: [1; 32],
            name: "work".into(),
            name_version: 1,
            group: None,
            group_version: 0,
            split_from: None,
            pin_version: 1,
            pinned_directory: None,
            root_tab: tabs[0].id,
            tabs,
        }
    }
    #[test]
    fn returning_client_preserves_order_and_layout_while_reconciling_membership() {
        let saved = WorkspaceView {
            workspace: [1; 32],
            tabs: vec![
                TabView {
                    tab: [3; 32],
                    layout: Layout {
                        nodes: vec![
                            LayoutNode::Split {
                                axis: Axis::Down,
                                ratio: 0.7,
                                first: 1,
                                second: 2,
                            },
                            LayoutNode::Pane([6; 32]),
                            LayoutNode::Pane([5; 32]),
                        ],
                    },
                },
                TabView {
                    tab: [2; 32],
                    layout: Layout {
                        nodes: vec![LayoutNode::Pane([4; 32])],
                    },
                },
            ],
        };
        let current = workspace(vec![
            tab(2, vec![pane(4, None, Side::Right)]),
            tab(
                3,
                vec![
                    pane(5, None, Side::Right),
                    pane(6, Some(5), Side::Right),
                    // A Pane on the leading side of its source comes first in their Split.
                    pane(7, Some(5), Side::Up),
                ],
            ),
            tab(8, vec![pane(9, None, Side::Right)]),
        ]);
        let actual = saved.reconcile(&current);
        assert_eq!(
            actual.tabs.iter().map(|t| t.tab).collect::<Vec<_>>(),
            vec![[3; 32], [2; 32], [8; 32]]
        );
        assert_eq!(
            actual.tabs[0].layout.nodes,
            vec![
                LayoutNode::Split {
                    axis: Axis::Down,
                    ratio: 0.7,
                    first: 1,
                    second: 2
                },
                LayoutNode::Pane([6; 32]),
                LayoutNode::Split {
                    axis: Axis::Down,
                    ratio: 0.5,
                    first: 3,
                    second: 4
                },
                LayoutNode::Pane([7; 32]),
                LayoutNode::Pane([5; 32])
            ]
        );
    }
}

#[cfg(test)]
mod reconciliation_tests {
    use super::*;
    use crate::hierarchy::Pane;
    #[test]
    fn deleted_split_sources_leave_a_valid_default_and_never_return_from_saved_layout() {
        let saved = Layout {
            nodes: vec![
                LayoutNode::Split {
                    axis: Axis::Right,
                    ratio: 0.8,
                    first: 1,
                    second: 2,
                },
                LayoutNode::Pane([1; 32]),
                LayoutNode::Pane([2; 32]),
            ],
        };
        let tab = Tab {
            id: [3; 32],
            root_pane: [2; 32],
            panes: vec![
                Pane {
                    id: [2; 32],
                    source: None,
                    side: Side::Right,
                    starting_directory: "/tmp".into(),
                    current_directory: None,
                    repository_directory: None,
                    presentation: None,
                    observers: Default::default(),
                    activity: None,
                    confirmed_directory: None,
                    creator: None,
                },
                Pane {
                    id: [4; 32],
                    source: None,
                    side: Side::Down,
                    starting_directory: "/tmp".into(),
                    current_directory: None,
                    repository_directory: None,
                    presentation: None,
                    observers: Default::default(),
                    activity: None,
                    confirmed_directory: None,
                    creator: None,
                },
            ],
        };
        let returning = saved.reconcile(&tab);
        let fresh = Layout { nodes: Vec::new() }.reconcile(&tab);
        let expected = vec![
            LayoutNode::Split {
                axis: Axis::Down,
                ratio: 0.5,
                first: 1,
                second: 2,
            },
            LayoutNode::Pane([2; 32]),
            LayoutNode::Pane([4; 32]),
        ];
        assert_eq!((returning.nodes, fresh.nodes), (expected.clone(), expected));
    }
    #[test]
    fn retained_layout_rejects_cycles_shared_children_duplicate_panes_and_invalid_ratios() {
        for nodes in [
            vec![
                LayoutNode::Split {
                    axis: Axis::Right,
                    ratio: 0.5,
                    first: 0,
                    second: 1,
                },
                LayoutNode::Pane([1; 32]),
            ],
            vec![
                LayoutNode::Split {
                    axis: Axis::Right,
                    ratio: 0.5,
                    first: 1,
                    second: 1,
                },
                LayoutNode::Pane([1; 32]),
            ],
            vec![
                LayoutNode::Split {
                    axis: Axis::Right,
                    ratio: 0.5,
                    first: 1,
                    second: 2,
                },
                LayoutNode::Pane([1; 32]),
                LayoutNode::Pane([1; 32]),
            ],
            vec![
                LayoutNode::Split {
                    axis: Axis::Right,
                    ratio: f32::NAN,
                    first: 1,
                    second: 2,
                },
                LayoutNode::Pane([1; 32]),
                LayoutNode::Pane([2; 32]),
            ],
        ] {
            assert_eq!(Layout { nodes }.validate(), Err(CoreError::UnsafeStorage));
        }
    }
}

#[cfg(test)]
mod retained_inventory_tests {
    use super::*;
    use crate::hierarchy::Pane;
    use crate::pane::metadata::{
        Command, CommandState, DirectoryProvenance, Freshness, MAX_TITLE_CHARS, Progress,
        PromptZone, Snapshot, TitleGlyph, TitleProvenance,
    };

    fn presentation(title: &str, provenance: TitleProvenance) -> Box<Snapshot> {
        Box::new(Snapshot {
            revision: 1,
            shell_name: "zsh".into(),
            title: title.into(),
            title_provenance: provenance,
            directory: "/home/tester/secret".into(),
            directory_provenance: DirectoryProvenance::Osc7,
            user: Some("tester".into()),
            host: Some("server".into()),
            home: Some("/home/tester".into()),
            freshness: Freshness::Live,
            finished_commands: 3,
            prompt_zone: PromptZone::CommandOutput,
            command: Some(Command {
                line: "export TOKEN=secret".into(),
                state: CommandState::Running,
            }),
            title_activity: false,
            title_glyph: TitleGlyph::Reported,
            progress: Progress::None,
        })
    }

    fn pane(id: u8, presentation: Option<Box<Snapshot>>) -> Pane {
        Pane {
            id: [id; 32],
            source: None,
            side: Side::Down,
            starting_directory: "/home/tester/project".into(),
            current_directory: Some("/home/tester/project/src".into()),
            repository_directory: Some("/home/tester/project".into()),
            presentation,
            observers: Default::default(),
            activity: None,
            confirmed_directory: Some("/home/tester/project".into()),
            creator: Some([9; 32]),
        }
    }

    fn inventory(panes: Vec<Pane>) -> Inventory {
        Inventory {
            repositories: None,
            revision: 7,
            workspaces: vec![Workspace {
                id: [1; 32],
                name: "Work".into(),
                name_version: 3,
                group: None,
                group_version: 0,
                split_from: None,
                pin_version: 2,
                pinned_directory: Some("/home/tester/project".into()),
                root_tab: [2; 32],
                tabs: vec![Tab {
                    id: [2; 32],
                    root_pane: panes[0].id,
                    panes,
                }],
            }],
            close: None,
        }
    }

    #[test]
    fn a_retained_copy_keeps_structure_and_shell_names_and_drops_titles_paths_and_commands() {
        let mut published = inventory(vec![
            pane(
                3,
                Some(presentation("vim notes", TitleProvenance::TerminalControl)),
            ),
            pane(
                4,
                Some(presentation("~/project", TitleProvenance::WorkingDirectory)),
            ),
            pane(5, None),
        ]);

        published.workspaces[0].tabs[0].panes[0].observers = crate::hierarchy::PaneObservers {
            names: vec!["Observer CLI".into()],
            others: 4,
        };
        let retained = RetainedInventory::retain(&published);
        let presented = retained.inventory();
        let stored = serde_json::to_string(&retained).unwrap();

        assert_eq!(retained.validate(), Ok(()));
        assert_eq!(
            (
                retained.shell([3; 32]),
                retained.shell([4; 32]),
                retained.shell([5; 32])
            ),
            (Some("zsh"), Some("zsh"), None)
        );
        for secret in [
            "vim notes",
            "/home/tester",
            "TOKEN",
            "tester",
            "server",
            "Observer CLI",
        ] {
            assert!(!stored.contains(secret), "the copy holds {secret:?}");
        }
        let workspace = &presented.workspaces[0];
        assert_eq!(
            (
                workspace.name.as_str(),
                workspace.pinned_directory.as_ref(),
                presented.revision,
            ),
            ("Work", None, 7)
        );
        assert!(workspace.tabs[0].panes.iter().all(|pane| {
            pane.starting_directory.as_os_str().is_empty()
                && pane.presentation.is_none()
                && pane.observers == crate::hierarchy::PaneObservers::default()
                && pane.creator.is_none()
        }));
    }

    #[test]
    fn a_retained_copy_stays_within_the_core_bounds() {
        let long = "z".repeat(MAX_TITLE_CHARS * 2);
        let mut published = presentation("vim", TitleProvenance::TerminalControl);
        published.shell_name.clone_from(&long);
        let retained = RetainedInventory::retain(&inventory(vec![pane(3, Some(published))]));
        assert_eq!(
            retained.shell([3; 32]).map(|shell| shell.chars().count()),
            Some(MAX_TITLE_CHARS),
            "a long shell name is cut to the Terminal Metadata bound"
        );
        assert_eq!(retained.validate(), Ok(()));

        let mut oversized = retained.clone();
        oversized.workspaces[0].tabs[0].panes[0].shell = Some(long);
        let mut unnamed = retained.clone();
        unnamed.workspaces[0].name = " ".into();
        let mut too_many_panes = retained.clone();
        too_many_panes.workspaces[0].tabs[0].panes = (0..=MAX_PANES)
            .map(|index| RetainedPane {
                id: [u8::try_from(index % 250).unwrap() + 3, 1, 2, 3]
                    .into_iter()
                    .chain(std::iter::repeat_n(u8::try_from(index / 250).unwrap(), 28))
                    .collect::<Vec<_>>()
                    .try_into()
                    .unwrap(),
                source: None,
                side: Side::Right,
                shell: None,
            })
            .collect();
        too_many_panes.workspaces[0].tabs[0].root_pane =
            too_many_panes.workspaces[0].tabs[0].panes[0].id;
        let mut duplicate = retained.clone();
        let copy = duplicate.workspaces[0].clone();
        duplicate.workspaces.push(copy);
        for invalid in [oversized, unnamed, too_many_panes, duplicate] {
            assert_eq!(invalid.validate(), Err(CoreError::UnsafeStorage));
        }
    }

    /// The copy keeps each Workspace's Group, so a Machine not yet connected presents its
    /// Workspaces in their Groups, and a Group change rewrites the copy.
    #[test]
    fn a_retained_copy_keeps_each_workspaces_group() {
        let group = crate::hierarchy::Group {
            id: [6; 32],
            name: "project".into(),
            named_at: 1_765_000_000_000,
        };
        let mut published = inventory(vec![pane(3, None)]);
        published.workspaces[0].group = Some(group.clone());
        published.workspaces[0].group_version = 4;
        let retained = RetainedInventory::retain(&published);
        assert_eq!(retained.validate(), Ok(()));
        assert_eq!(retained.inventory().workspaces[0].group, Some(group));

        let ungrouped = RetainedInventory::retain(&inventory(vec![pane(3, None)]));
        assert!(!retained.same_structure(&ungrouped));
        assert_eq!(ungrouped.inventory().workspaces[0].group, None);

        let mut unnamed = retained.clone();
        unnamed.workspaces[0].group.as_mut().unwrap().name = "\n".into();
        let mut unidentified = retained.clone();
        unidentified.workspaces[0].group.as_mut().unwrap().id = [0; 32];
        for invalid in [unnamed, unidentified] {
            assert_eq!(invalid.validate(), Err(CoreError::UnsafeStorage));
        }
    }

    #[test]
    fn a_shell_name_or_revision_alone_is_no_structural_change() {
        let published = inventory(vec![pane(3, None), pane(4, None)]);
        let retained = RetainedInventory::retain(&published);
        let mut named = retained.clone();
        named.revision += 1;
        named.workspaces[0].tabs[0].panes[0].shell = Some("zsh".into());
        let mut renamed = retained.clone();
        renamed.workspaces[0].name = "Play".into();
        let mut split = retained.clone();
        split.workspaces[0].tabs[0].panes[1].side = Side::Right;

        assert!(retained.same_structure(&named));
        assert!(!retained.same_structure(&renamed));
        assert!(!retained.same_structure(&split));
    }
}

#[cfg(all(test, feature = "client"))]
mod pane_restart_tests {
    use super::*;

    #[test]
    fn pane_restart_cause_is_retained_when_the_view_store_reopens() {
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "st-pane-restart-{:x}",
            u64::from_be_bytes(crate::protocol::random().unwrap()[..8].try_into().unwrap())
        ));
        let directory = || crate::storage::Directory::open(&root, true).unwrap();
        let cause = PaneRestart {
            pane: [1; 32],
            boot: [2; 32],
            running: crate::update::facts::Version::parse("0.11.2").unwrap(),
            updated: Some(crate::update::facts::Version::parse("0.11.2").unwrap()),
        };
        let mut store = ClientViewStore::open(directory(), [3; 32], [4; 32]).unwrap();
        store.save_pane_restarts(vec![cause.clone()]).unwrap();
        drop(store);
        let reopened = ClientViewStore::open(directory(), [3; 32], [4; 32]).unwrap();
        assert_eq!(reopened.pane_restarts(), &[cause]);
        drop(reopened);
        std::fs::remove_dir_all(root).unwrap();
    }

    /// SpaceTerm 0.11.2's `view.json`, which its desktop and CLI read strictly.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    #[allow(dead_code)]
    struct Released {
        version: u32,
        core: Id,
        client: Id,
        view: ClientView,
    }

    #[test]
    fn the_view_record_keeps_the_shape_0_11_2_reads_with_pane_restart_facts_saved() {
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "st-pane-restart-{:x}",
            u64::from_be_bytes(crate::protocol::random().unwrap()[..8].try_into().unwrap())
        ));
        let directory = crate::storage::Directory::open(&root, true).unwrap();
        let mut store = ClientViewStore::open(directory, [3; 32], [4; 32]).unwrap();
        let view = |tabs| ClientView {
            workspaces: vec![WorkspaceView {
                workspace: [5; 32],
                tabs,
            }],
        };
        store.save(view(Vec::new())).unwrap();
        store
            .save_pane_restarts(vec![PaneRestart {
                pane: [1; 32],
                boot: [2; 32],
                running: crate::update::facts::Version::parse("0.11.3").unwrap(),
                updated: None,
            }])
            .unwrap();
        let saved = std::fs::read(root.join("view.json")).unwrap();
        assert!(serde_json::from_slice::<Released>(&saved).is_ok());
        drop(store);
        let reopened = ClientViewStore::open(
            crate::storage::Directory::open(&root, true).unwrap(),
            [3; 32],
            [4; 32],
        )
        .unwrap();
        assert_eq!(reopened.pane_restarts().len(), 1);
        drop(reopened);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_failed_pane_restart_write_blocks_no_later_view_write() {
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "st-pane-restart-{:x}",
            u64::from_be_bytes(crate::protocol::random().unwrap()[..8].try_into().unwrap())
        ));
        let directory = || crate::storage::Directory::open(&root, true).unwrap();
        let mut store = ClientViewStore::open(directory(), [3; 32], [4; 32]).unwrap();
        // Something the store can't replace stands where the facts go.
        std::fs::create_dir(root.join("pane-restarts.json")).unwrap();
        let cause = PaneRestart {
            pane: [1; 32],
            boot: [2; 32],
            running: crate::update::facts::Version::parse("0.11.3").unwrap(),
            updated: None,
        };
        assert!(store.save_pane_restarts(vec![cause]).is_err());
        assert!(store.pane_restarts().is_empty());
        let view = ClientView {
            workspaces: vec![WorkspaceView {
                workspace: [5; 32],
                tabs: Vec::new(),
            }],
        };
        store.save(view.clone()).unwrap();
        drop(store);
        let reopened = ClientViewStore::open(directory(), [3; 32], [4; 32]).unwrap();
        assert_eq!(reopened.view(), &view);
        drop(reopened);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_selection_survives_reopen_and_any_copy_it_cannot_trust_reads_as_none() {
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "st-selection-{:x}",
            u64::from_be_bytes(crate::protocol::random().unwrap()[..8].try_into().unwrap())
        ));
        let directory = || crate::storage::Directory::open(&root, true).unwrap();
        let view = ClientView {
            workspaces: vec![WorkspaceView {
                workspace: [5; 32],
                tabs: Vec::new(),
            }],
        };
        let selection = Selection {
            workspace: [5; 32],
            tab: [6; 32],
            pane: [7; 32],
        };
        let mut store = ClientViewStore::open(directory(), [3; 32], [4; 32]).unwrap();
        assert_eq!(store.selection(), None);
        store.save(view.clone()).unwrap();
        store.save_selection(selection).unwrap();
        drop(store);
        let reopened = ClientViewStore::open(directory(), [3; 32], [4; 32]).unwrap();
        assert_eq!(reopened.selection(), Some(selection));
        drop(reopened);

        let (core, client, other) = ([3_u8; 32], [4_u8; 32], [9_u8; 32]);
        let unusable = [
            serde_json::json!({ "version": 1, "selection": "?" }),
            serde_json::json!({
                "version": 2, "core": core, "client": client, "selection": selection,
            }),
            serde_json::json!({
                "version": 1, "core": core, "client": other, "selection": selection,
            }),
            serde_json::json!({
                "version": 1, "core": core, "client": client,
                "selection": { "workspace": selection.workspace, "tab": selection.tab },
            }),
        ];
        for record in unusable {
            directory().write_json(SELECTION_FILE, &record).unwrap();
            let reopened = ClientViewStore::open(directory(), [3; 32], [4; 32]).unwrap();
            assert_eq!(reopened.selection(), None, "{record}");
            assert_eq!(reopened.view(), &view);
        }
        std::fs::write(root.join(SELECTION), b"{\"version\":").unwrap();
        let reopened = ClientViewStore::open(directory(), [3; 32], [4; 32]).unwrap();
        assert_eq!(reopened.selection(), None);
        assert_eq!(reopened.view(), &view);
        drop(reopened);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_failed_selection_write_keeps_the_last_one_and_blocks_no_view_write() {
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "st-selection-{:x}",
            u64::from_be_bytes(crate::protocol::random().unwrap()[..8].try_into().unwrap())
        ));
        let directory = || crate::storage::Directory::open(&root, true).unwrap();
        let mut store = ClientViewStore::open(directory(), [3; 32], [4; 32]).unwrap();
        // Something the store can't replace stands where the selection goes.
        std::fs::create_dir(root.join(SELECTION)).unwrap();
        let selection = Selection {
            workspace: [5; 32],
            tab: [6; 32],
            pane: [7; 32],
        };
        assert!(store.save_selection(selection).is_err());
        assert_eq!(store.selection(), None);
        let view = ClientView {
            workspaces: vec![WorkspaceView {
                workspace: [5; 32],
                tabs: Vec::new(),
            }],
        };
        store.save(view.clone()).unwrap();
        drop(store);
        let reopened = ClientViewStore::open(directory(), [3; 32], [4; 32]).unwrap();
        assert_eq!(reopened.view(), &view);
        assert_eq!(reopened.selection(), None);
        drop(reopened);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn an_unreadable_pane_restart_file_reads_as_empty_and_keeps_the_view() {
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "st-pane-restart-{:x}",
            u64::from_be_bytes(crate::protocol::random().unwrap()[..8].try_into().unwrap())
        ));
        let directory = || crate::storage::Directory::open(&root, true).unwrap();
        let view = ClientView {
            workspaces: vec![WorkspaceView {
                workspace: [5; 32],
                tabs: Vec::new(),
            }],
        };
        let mut store = ClientViewStore::open(directory(), [3; 32], [4; 32]).unwrap();
        store.save(view.clone()).unwrap();
        drop(store);
        directory()
            .write_json(RESTARTS, &serde_json::json!({ "version": 1, "panes": "?" }))
            .unwrap();
        let mut reopened = ClientViewStore::open(directory(), [3; 32], [4; 32]).unwrap();
        assert!(reopened.pane_restarts().is_empty());
        assert_eq!(reopened.view(), &view);
        // The next facts replace the unreadable copy.
        let cause = PaneRestart {
            pane: [1; 32],
            boot: [2; 32],
            running: crate::update::facts::Version::parse("0.11.3").unwrap(),
            updated: None,
        };
        reopened.save_pane_restarts(vec![cause.clone()]).unwrap();
        drop(reopened);
        let again = ClientViewStore::open(directory(), [3; 32], [4; 32]).unwrap();
        assert_eq!(again.pane_restarts(), &[cause]);
        drop(again);
        std::fs::remove_dir_all(root).unwrap();
    }
}
