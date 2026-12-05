//! Deterministic delivery around the production server mutation engine and shared desktop path.
//! The double delays transport delivery; State::apply owns validation, identities and membership.
use super::*;
use crate::domain::{PaneId, TabId};
use crate::terminal::workspace_client::WorkspaceSnapshot;
use spaceterm_core::hierarchy::{RetainedOutcome, State};
use std::cell::RefCell;

const DEVICE: Id = [21; 32];
const OTHER_DEVICE: Id = [22; 32];

struct Delivery {
    core: State,
    snapshot: WorkspaceSnapshot,
    original: Option<(u64, Mutation)>,
    dispatched: Vec<Mutation>,
    /// Answers a surface presented, which the client journal never lists again.
    presented: Vec<u64>,
}
/// Hints its readers after each change, as the real client does.
struct DelayedCore(RefCell<Delivery>, crate::terminal::changes::Changes);

impl DelayedCore {
    fn new() -> Rc<Self> {
        let mut core = State::empty();
        core.begin_boot(BOOT);
        core.ensure_first_workspace(DEVICE, std::path::Path::new("/fixture/home"))
            .unwrap();
        let inventory = live_inventory(&core);
        core.inventory.close.clone_from(&inventory.close);
        Rc::new(Self(
            RefCell::new(Delivery {
                core,
                snapshot: WorkspaceSnapshot {
                    inventory: Some(inventory),
                    connected: true,
                    shared_tab_order: false,
                    pending: false,
                    pending_operation: None,
                    edit_queued: false,
                    rejected: None,
                    outcome: None,
                    unseen: Vec::new(),
                    presenting: Vec::new(),
                    forgotten: 0,
                    forgotten_presented: 0,
                    error: None,
                    failed_attempts: 0,
                },
                original: None,
                dispatched: Vec::new(),
                presented: Vec::new(),
            }),
            crate::terminal::changes::Changes::default(),
        ))
    }
    fn inventory(&self) -> Inventory {
        self.0.borrow().snapshot.inventory.clone().unwrap()
    }
    fn dispatched(&self) -> Vec<Mutation> {
        self.0.borrow().dispatched.clone()
    }
    fn connected(&self, connected: bool) {
        self.0.borrow_mut().snapshot.connected = connected;
        self.1.publish();
    }

    fn finish(&self, acknowledge: bool, valid_directory: bool) -> RetainedOutcome {
        let mut delivery = self.0.borrow_mut();
        let (sequence, mutation) = delivery
            .original
            .clone()
            .expect("an Original Operation was dispatched");
        // Repeating this same identity resolves an admitted operation; it creates no replacement.
        delivery
            .core
            .apply(
                DEVICE,
                sequence,
                mutation,
                std::path::Path::new("/fixture/home"),
                |_| valid_directory,
            )
            .unwrap();
        let result = delivery.core.outcome(DEVICE, sequence).unwrap().clone();
        let inventory = live_inventory(&delivery.core);
        delivery.core.inventory.close.clone_from(&inventory.close);
        delivery.snapshot.inventory = Some(inventory);
        // The client journal keeps an answer it must present until a surface presents it.
        if result.outcome.needs_presentation()
            && !delivery.presented.contains(&sequence)
            && !delivery
                .snapshot
                .unseen
                .iter()
                .any(|u| u.sequence == sequence)
        {
            delivery.snapshot.unseen.push(result.clone());
        }
        delivery.snapshot.outcome = Some(result.clone());
        if acknowledge {
            delivery.core.acknowledge(DEVICE, sequence).unwrap();
            delivery.snapshot.pending = false;
            delivery.snapshot.pending_operation = None;
            delivery.original = None;
        }
        self.1.publish();
        result
    }

    /// The transport definitely refuses the dispatched Original Operation, so the server never
    /// applies it.
    fn reject(&self) {
        let mut delivery = self.0.borrow_mut();
        let (_, mutation) = delivery
            .original
            .take()
            .expect("an Original Operation was dispatched");
        delivery.snapshot.rejected = Some(mutation);
        delivery.snapshot.pending = false;
        delivery.snapshot.pending_operation = None;
        self.1.publish();
    }

    /// Another client's accepted close removes `tab`, and the server publishes the result.
    fn remove_tab_elsewhere(&self, tab: Id) {
        let mut delivery = self.0.borrow_mut();
        delivery.core.inventory.revision += 1;
        delivery.core.inventory.workspaces[0]
            .tabs
            .retain(|candidate| candidate.id != tab);
        let inventory = live_inventory(&delivery.core);
        delivery.core.inventory.close.clone_from(&inventory.close);
        delivery.snapshot.inventory = Some(inventory);
        self.1.publish();
    }

    /// SpaceTerm Core shares its Tab order with this client, as work admission establishes.
    fn share_tab_order(&self) {
        self.0.borrow_mut().snapshot.shared_tab_order = true;
        self.1.publish();
    }

    /// Another client moves `tab` to `index`, and the server publishes the result.
    fn move_tab_elsewhere(&self, tab: Id, index: u16) {
        let mut delivery = self.0.borrow_mut();
        delivery.core.inventory.revision += 1;
        delivery.core.inventory.workspaces[0]
            .reorder_tab(tab, spaceterm_core::hierarchy::TabPosition::Index(index))
            .unwrap();
        let inventory = live_inventory(&delivery.core);
        delivery.core.inventory.close.clone_from(&inventory.close);
        delivery.snapshot.inventory = Some(inventory);
        self.1.publish();
    }

    fn rename_elsewhere(&self, workspace: Id, name: &str) {
        let mut delivery = self.0.borrow_mut();
        let sequence = delivery.core.next_sequence(OTHER_DEVICE);
        let version = delivery
            .core
            .inventory
            .workspaces
            .iter()
            .find(|w| w.id == workspace)
            .unwrap()
            .name_version;
        delivery
            .core
            .apply(
                OTHER_DEVICE,
                sequence,
                Mutation::RenameWorkspace {
                    workspace,
                    version,
                    name: name.into(),
                },
                std::path::Path::new("/fixture/home"),
                |_| true,
            )
            .unwrap();
        delivery.core.acknowledge(OTHER_DEVICE, sequence).unwrap();
        let inventory = live_inventory(&delivery.core);
        delivery.core.inventory.close.clone_from(&inventory.close);
        delivery.snapshot.inventory = Some(inventory);
        self.1.publish();
    }
}

fn live_inventory(core: &State) -> Inventory {
    let mut inventory = core.inventory.clone();
    let previous = inventory.close.take();
    inventory.close = Some(CloseInventory {
        controls: previous
            .as_ref()
            .map(|live| live.controls.clone())
            .unwrap_or_default(),
        boot: BOOT,
        sessions: inventory
            .workspaces
            .iter()
            .flat_map(|w| &w.tabs)
            .flat_map(|t| &t.panes)
            .map(|pane| ConfirmedPane {
                id: pane.id,
                session: previous
                    .as_ref()
                    .and_then(|live| live.sessions.iter().find(|known| known.id == pane.id))
                    .and_then(|known| known.session),
            })
            .collect(),
    });
    inventory
}

impl WorkspaceEdits for DelayedCore {
    fn snapshot(&self) -> WorkspaceSnapshot {
        self.0.borrow().snapshot.clone()
    }
    fn availability(&self) -> (bool, bool) {
        let delivery = self.0.borrow();
        (delivery.snapshot.connected, delivery.snapshot.pending)
    }
    fn submit(&self, mutation: Mutation) -> bool {
        let mut delivery = self.0.borrow_mut();
        if !delivery.snapshot.connected || delivery.snapshot.pending {
            return false;
        }
        let sequence = delivery.core.next_sequence(DEVICE);
        delivery.original = Some((sequence, mutation.clone()));
        delivery.dispatched.push(mutation.clone());
        delivery.snapshot.pending = true;
        delivery.snapshot.pending_operation = Some(mutation);
        delivery.snapshot.outcome = None;
        delivery.snapshot.rejected = None;
        self.1.publish();
        true
    }
    fn subscribe(&self) -> async_channel::Receiver<()> {
        self.1.subscribe()
    }
    fn presented(&self, sequence: u64) {
        let mut delivery = self.0.borrow_mut();
        delivery.presented.push(sequence);
        delivery.snapshot.unseen.retain(|u| u.sequence != sequence);
        drop(delivery);
        self.1.publish();
    }
}

fn sessions() -> (
    WorkspacePaneSessions,
    Rc<ScriptedPanes>,
    WorkspaceTerminalSessionFactory,
    crate::terminal::testing::TestTerminalSessionRecords,
) {
    let records = crate::terminal::testing::TestTerminalSessionRecords::default();
    let factory: Rc<dyn TerminalSessionFactory> = Rc::new(
        crate::terminal::testing::TestTerminalSessionFactory::new(records.clone())
            .with_reading_available(true),
    );
    let factory = WorkspaceTerminalSessionFactory::new_core(factory);
    let panes = ScriptedPanes::new(factory.clone());
    let sessions = WorkspacePaneSessions::with_opener(
        Rc::clone(&panes) as Rc<dyn WorkspacePaneOpener>,
        &PaneConstruction::testing(),
    );
    (sessions, panes, factory, records)
}

fn model(core: &Rc<DelayedCore>) -> (WorkspaceEditSource, Workspaces) {
    let source = WorkspaceEditSource::new(Rc::clone(core) as Rc<dyn WorkspaceEdits>);
    let (sessions, _, _, _) = sessions();
    let mut model = Workspaces::new(source.clone(), sessions);
    let inventory = model.poll().inventory.unwrap();
    model.register(
        first_workspace_id(),
        WorkspaceFacts::from_core(&inventory.workspaces[0]),
    );
    (source, model)
}

#[test]
fn workspace_transport_replacement_keeps_the_outgoing_rejection() {
    let outgoing = DelayedCore::new();
    let (source, mut window) = model(&outgoing);
    let workspace = outgoing.inventory().workspaces[0].id;
    let approval = window
        .close_approval(spaceterm_core::hierarchy::CloseTarget::KillWorkspace { workspace })
        .unwrap();
    let owner = source.owner();
    let reply = window.close_for_batch(approval, owner.ticket()).unwrap();
    {
        let mut delivery = outgoing.0.borrow_mut();
        delivery.snapshot.connected = false;
        delivery.snapshot.pending = false;
        delivery.snapshot.rejected = delivery.snapshot.pending_operation.take();
        delivery.original = None;
    }

    source.replace_transport(Rc::new(super::super::UnavailableEdits::default()));
    assert_eq!(reply.try_recv(), Ok(Err(WorkspaceRefusalReason::Offline)));

    let incoming = DelayedCore::new();
    source.replace_transport(incoming.clone());
    let rename = Mutation::RenameWorkspace {
        workspace,
        version: 0,
        name: "Ready".to_owned(),
    };
    assert_eq!(
        source.submit(rename.clone()),
        WorkspaceSubmission::Submitted
    );
    assert_eq!(incoming.dispatched(), [rename]);
}

#[test]
fn workspace_restart_rejects_a_batch_close_queued_behind_an_ordinary_edit() {
    use super::super::pending::PendingEdits;
    use spaceterm_core::hierarchy::CloseTarget;

    let core = DelayedCore::new();
    let inventory = core.inventory();
    let workspace = inventory.workspaces[0].id;
    let ordinary = Mutation::RenameWorkspace {
        workspace,
        version: 0,
        name: "Waiting".to_owned(),
    };
    let target = CloseTarget::KillWorkspace { workspace };
    let close = Mutation::Close {
        target,
        confirmation: inventory.close_confirmation(target).unwrap(),
    };
    let (reply, result) = async_channel::bounded(1);
    let owner = Rc::new(std::cell::Cell::new(None));
    let mut pending = PendingEdits::default();
    pending.push(ordinary.clone(), None, None, None).unwrap();
    pending.dispatched(ordinary.clone());
    pending
        .push(close, Some(reply), Some(Rc::downgrade(&owner)), None)
        .unwrap();
    pending.follow_restart(true, std::time::Instant::now());
    let mut snapshot = core.snapshot();
    snapshot.connected = false;
    snapshot.rejected = Some(ordinary.clone());

    let _ = pending.observe(&snapshot);

    assert_eq!(result.try_recv(), Ok(Err(WorkspaceRefusalReason::Offline)));
    assert_eq!(pending.next_dispatch(), Some(ordinary));
}

#[test]
fn a_queued_direct_close_keeps_its_original_control_fence_and_requires_review_after_takeover() {
    use spaceterm_core::hierarchy::{CloseTarget, ConfirmedControl};
    for close_tab in [false, true] {
        let core = DelayedCore::new();
        let (source, mut model) = model(&core);
        let inventory = core.inventory();
        let workspace = inventory.workspaces[0].id;
        let tab = inventory.workspaces[0].root_tab;
        let pane = inventory.workspaces[0].tabs[0].root_pane;
        source.submit(Mutation::CreateTab {
            workspace,
            source: None,
            position: None,
            control: spaceterm_core::hierarchy::CreateControl::Creator,
        });
        core.finish(true, true);
        model.poll();
        let control = ConfirmedControl {
            pane,
            session: Some([30; 32]),
            owner: DEVICE,
            epoch: 1,
        };
        {
            let mut delivery = core.0.borrow_mut();
            let live = delivery.core.inventory.close.as_mut().unwrap();
            live.sessions
                .iter_mut()
                .find(|known| known.id == pane)
                .unwrap()
                .session = control.session;
            live.controls = vec![control.clone()];
            delivery.snapshot.inventory = Some(live_inventory(&delivery.core));
        }
        model.poll();
        assert_eq!(
            source.submit(Mutation::RenameWorkspace {
                workspace,
                version: 0,
                name: "Later".into()
            }),
            WorkspaceSubmission::Submitted
        );
        let target = if close_tab {
            CloseTarget::Tab { workspace, tab }
        } else {
            CloseTarget::Pane {
                workspace,
                tab,
                pane,
            }
        };
        let local = if close_tab {
            crate::close_confirmation::CloseTarget::Tab {
                workspace_id: first_workspace_id(),
                tab_id: TabId::new(1),
            }
        } else {
            crate::close_confirmation::CloseTarget::Pane {
                workspace_id: first_workspace_id(),
                tab_id: TabId::new(1),
                pane_id: PaneId::new(1),
            }
        };
        let approval = model
            .close_approval(target)
            .unwrap()
            .direct_close(|_, _| true)
            .unwrap();
        assert_eq!(
            model.close(approval, local, CloseConsent::Direct),
            WorkspaceSubmission::Submitted
        );
        assert_eq!(
            core.dispatched().len(),
            2,
            "the close waits behind the rename"
        );
        model.poll();
        assert_eq!(
            source.presentation_inventory().unwrap().workspaces[0]
                .tabs
                .len(),
            2
        );
        {
            // A server publication reports Take Over without changing the Terminal Session.
            let mut delivery = core.0.borrow_mut();
            delivery.core.inventory.close.as_mut().unwrap().controls = vec![ConfirmedControl {
                owner: OTHER_DEVICE,
                epoch: 2,
                ..control.clone()
            }];
            delivery.snapshot.inventory = Some(live_inventory(&delivery.core));
        }
        model.poll();
        assert_eq!(
            core.finish(true, true).outcome,
            Outcome::Accepted { target: workspace }
        );
        model.poll();
        assert!(
            matches!(core.dispatched().last(), Some(Mutation::Close { confirmation, .. })
            if confirmation.own_controls.as_deref() == Some(&[control][..]))
        );
        assert_eq!(core.finish(true, true).outcome, Outcome::StaleConfirmation);
        model.poll();
        let restored = source.presentation_inventory().unwrap();
        assert_eq!(restored.workspaces[0].tabs.len(), 2);
        assert_eq!(restored.close.unwrap().sessions[0].session, Some([30; 32]));
        assert_eq!(model.take_stale_close(), Some((target, Some(local))));
        assert_eq!(
            core.dispatched().len(),
            3,
            "stale consent never submits a replacement"
        );
        let explicit = model.close_approval(target).unwrap();
        assert_eq!(
            model.close(explicit, local, CloseConsent::Confirmed),
            WorkspaceSubmission::Submitted
        );
        assert!(
            matches!(core.dispatched().last(), Some(Mutation::Close { confirmation, .. })
            if confirmation.own_controls.is_none())
        );
        assert!(matches!(
            core.finish(true, true).outcome,
            Outcome::Accepted { .. }
        ));
    }
}

#[test]
fn combined_pending_tab_closes_retain_the_workspace_until_the_final_close_is_reviewed() {
    use spaceterm_core::hierarchy::{CloseTarget, ConfirmedControl};
    let core = DelayedCore::new();
    let (source, mut model) = model(&core);
    let workspace = core.inventory().workspaces[0].id;
    source.submit(Mutation::CreateTab {
        workspace,
        source: None,
        position: None,
        control: spaceterm_core::hierarchy::CreateControl::Creator,
    });
    core.finish(true, true);
    model.poll();
    let tabs = core.inventory().workspaces[0].tabs.clone();
    {
        let mut delivery = core.0.borrow_mut();
        delivery.core.inventory.close.as_mut().unwrap().controls = tabs
            .iter()
            .map(|tab| ConfirmedControl {
                pane: tab.root_pane,
                session: None,
                owner: DEVICE,
                epoch: 0,
            })
            .collect();
        delivery.snapshot.inventory = Some(live_inventory(&delivery.core));
    }
    model.poll();
    for (index, tab) in tabs.iter().enumerate() {
        let approval = model
            .close_approval(CloseTarget::Tab {
                workspace,
                tab: tab.id,
            })
            .unwrap()
            .direct_close(|_, _| true)
            .unwrap();
        assert_eq!(
            model.close(
                approval,
                crate::close_confirmation::CloseTarget::Tab {
                    workspace_id: first_workspace_id(),
                    tab_id: TabId::new(index as u64 + 1),
                },
                CloseConsent::Direct,
            ),
            WorkspaceSubmission::Submitted
        );
    }
    assert!(model.poll().inventory.unwrap().workspaces.is_empty());
    assert_eq!(core.inventory().workspaces[0].tabs.len(), 2);
    assert!(
        model.optimistically_closing(first_workspace_id()),
        "the Workspace must keep its rollback owner while the two closes are pending"
    );
    assert_eq!(
        core.dispatched().len(),
        2,
        "the second close still waits for the first"
    );
    assert_eq!(
        core.finish(true, true).outcome,
        Outcome::Accepted { target: tabs[0].id }
    );
    model.poll();
    assert!(model.optimistically_closing(first_workspace_id()));
    assert!(
        source
            .presentation_inventory()
            .unwrap()
            .workspaces
            .is_empty()
    );
    assert!(
        matches!(core.dispatched().last(), Some(Mutation::Close { confirmation, .. })
        if !confirmation.removes_workspace)
    );
    assert_eq!(core.finish(true, true).outcome, Outcome::StaleConfirmation);
    let restored = model.poll().inventory.unwrap();
    assert_eq!(restored.workspaces[0].tabs[0].id, tabs[1].id);
    assert!(!model.optimistically_closing(first_workspace_id()));
    assert_eq!(
        core.dispatched().len(),
        3,
        "a final Tab is never closed with renewed consent"
    );
    let review = model
        .close_approval(CloseTarget::Tab {
            workspace,
            tab: tabs[1].id,
        })
        .unwrap();
    assert!(
        review.direct_close(|_, _| true).is_none(),
        "the surviving Tab now requires Workspace-level review"
    );
    assert!(review.title().starts_with("Kill Workspace"));
}

#[test]
fn optimistic_rapid_identical_actions_keep_distinct_core_identities_and_results() {
    let core = DelayedCore::new();
    let (source, mut model) = model(&core);
    let workspace = core.inventory().workspaces[0].id;
    let mutation = Mutation::CreateTab {
        workspace,
        source: None,
        position: None,
        control: spaceterm_core::hierarchy::CreateControl::Creator,
    };
    let first = source.submit_waiting(mutation.clone()).unwrap();
    let second = source.submit_waiting(mutation).unwrap();
    assert_eq!(core.dispatched().len(), 1);
    let projected = model.poll().inventory.unwrap();
    assert_eq!(
        projected.workspaces[0].tabs.len(),
        3,
        "both interactions have a frame before either answer"
    );
    assert!(first.try_recv().is_err());
    assert!(second.try_recv().is_err());

    let accepted_first = core.finish(true, true);
    model.poll();
    assert_eq!(first.try_recv().unwrap().unwrap(), accepted_first);
    assert!(
        second.try_recv().is_err(),
        "identical mutations still have separate receivers"
    );
    assert_eq!(core.dispatched().len(), 2);
    let accepted_second = core.finish(true, true);
    model.poll();
    assert_eq!(second.try_recv().unwrap().unwrap(), accepted_second);
    assert_ne!(accepted_first.outcome, accepted_second.outcome);
    assert_eq!(core.inventory().workspaces[0].tabs.len(), 3);
}

#[test]
fn optimistic_split_preserves_published_repository_and_close_control_facts() {
    use spaceterm_core::hierarchy::ConfirmedControl;
    let core = DelayedCore::new();
    let workspace = core.inventory().workspaces[0].id;
    let tab = core.inventory().workspaces[0].tabs[0].clone();
    let control = ConfirmedControl {
        pane: tab.root_pane,
        session: None,
        owner: DEVICE,
        epoch: 7,
    };
    {
        let mut delivery = core.0.borrow_mut();
        delivery.core.present_repository_directory(
            tab.root_pane,
            std::path::PathBuf::from("/server/protected-repository"),
        );
        delivery.core.inventory.close.as_mut().unwrap().controls = vec![control.clone()];
        delivery.snapshot.inventory = Some(live_inventory(&delivery.core));
    }
    let (source, mut model) = model(&core);
    assert_eq!(
        source.submit(Mutation::SplitPane {
            workspace,
            tab: tab.id,
            source: tab.root_pane,
            axis: Axis::Right,
            control: spaceterm_core::hierarchy::CreateControl::Creator,
        }),
        WorkspaceSubmission::Submitted
    );
    for inventory in [source.presentation_inventory().unwrap(), {
        core.finish(true, true);
        model.poll().inventory.unwrap()
    }] {
        let decoded: Inventory =
            serde_json::from_slice(&serde_json::to_vec(&inventory).unwrap()).unwrap();
        let panes = &decoded.workspaces[0].tabs[0].panes;
        assert_eq!(panes.len(), 2);
        assert_eq!(
            panes[0].repository_directory(),
            std::path::Path::new("/server/protected-repository")
        );
        assert_eq!(panes[1].repository_directory, None);
        assert_eq!(decoded.close.unwrap().controls, vec![control.clone()]);
    }
}

/// A pending Split and a pending Tab present the Starting Directory SpaceTerm Core then chooses:
/// the Pinned Directory, otherwise the source Pane's confirmed directory, wherever the source
/// Pane's shell says it went.
#[test]
fn optimistic_creations_start_where_core_starts_them() {
    let pinned = std::path::PathBuf::from("/fixture/pinned");
    for (pin, split) in [(true, true), (true, false), (false, true), (false, false)] {
        let core = DelayedCore::new();
        let workspace = core.inventory().workspaces[0].id;
        let tab = core.inventory().workspaces[0].tabs[0].clone();
        {
            let mut delivery = core.0.borrow_mut();
            if pin {
                delivery.core.inventory.workspaces[0].pinned_directory = Some(pinned.clone());
            }
            delivery
                .core
                .present_directory(tab.root_pane, "/fixture/elsewhere".into());
            delivery.snapshot.inventory = Some(live_inventory(&delivery.core));
        }
        let (source, mut model) = model(&core);
        let control = spaceterm_core::hierarchy::CreateControl::Creator;
        let mutation = if split {
            Mutation::SplitPane {
                workspace,
                tab: tab.id,
                source: tab.root_pane,
                axis: Axis::Right,
                control,
            }
        } else {
            Mutation::CreateTab {
                workspace,
                source: Some(tab.root_pane),
                position: None,
                control,
            }
        };
        assert_eq!(source.submit(mutation), WorkspaceSubmission::Submitted);
        let created = |inventory: &Inventory| {
            inventory.workspaces[0]
                .tabs
                .iter()
                .flat_map(|tab| &tab.panes)
                .find(|pane| pane.id != tab.root_pane)
                .expect("the created Pane")
                .starting_directory
                .clone()
        };

        let projected = created(&source.presentation_inventory().unwrap());
        core.finish(true, true);
        let confirmed = created(&model.poll().inventory.unwrap());

        assert_eq!(
            projected, confirmed,
            "the pending Pane starts where Core starts it (pinned: {pin}, split: {split})"
        );
        if pin {
            assert_eq!(confirmed, pinned);
        }
    }
}

/// A Machine's account is learned from every Pane its inventory lists, also a Pane of a Workspace
/// this client does not present, so a Pane started next is named from it.
#[test]
fn a_machines_account_is_learned_from_a_workspace_nobody_presents() {
    use spaceterm_core::pane::metadata;
    let core = DelayedCore::new();
    let (_source, mut model) = model(&core);
    assert!(model.sessions().account().shell.is_none());
    {
        let mut delivery = core.0.borrow_mut();
        // Another client creates a Workspace, which this client never attaches.
        delivery
            .core
            .apply(
                OTHER_DEVICE,
                1,
                Mutation::CreateWorkspace {
                    name: "Elsewhere".into(),
                    directory: None,
                    group: None,
                    control: spaceterm_core::hierarchy::CreateControl::Creator,
                },
                std::path::Path::new("/fixture/home"),
                |_| true,
            )
            .unwrap();
        let pane = delivery.core.inventory.workspaces[1].tabs[0].root_pane;
        delivery.core.present_presentation(
            pane,
            Some(Box::new(metadata::Snapshot {
                revision: 1,
                shell_name: "fish".into(),
                title: "fish".into(),
                title_provenance: metadata::TitleProvenance::Fallback,
                directory: "/fixture/home".into(),
                directory_provenance: metadata::DirectoryProvenance::Initial,
                user: Some("alex".into()),
                host: Some("studio".into()),
                home: Some("/fixture/home".into()),
                freshness: metadata::Freshness::Live,
                finished_commands: 0,
                prompt_zone: metadata::PromptZone::Unknown,
                command: None,
                title_activity: false,
                title_glyph: metadata::TitleGlyph::Reported,
                progress: metadata::Progress::None,
            })),
        );
        delivery.snapshot.inventory = Some(live_inventory(&delivery.core));
    }

    model.poll();

    let account = model.sessions().account();
    assert_eq!(
        (
            account.user.as_deref(),
            account.host.as_deref(),
            account.home.as_deref(),
            account.shell.as_deref(),
        ),
        (
            Some("alex"),
            Some("studio"),
            Some("/fixture/home"),
            Some("fish")
        )
    );
}

/// A pending unpinned Workspace starts its first Pane in the Machine's home, which SpaceTerm Core
/// then chooses and which the Machine's published Terminal Metadata names.
#[test]
fn an_optimistic_unpinned_workspace_starts_where_core_starts_it() {
    use spaceterm_core::pane::metadata;
    let core = DelayedCore::new();
    let root_pane = core.inventory().workspaces[0].tabs[0].root_pane;
    {
        let mut delivery = core.0.borrow_mut();
        delivery.core.present_presentation(
            root_pane,
            Some(Box::new(metadata::Snapshot {
                revision: 1,
                shell_name: "zsh".into(),
                title: "zsh".into(),
                title_provenance: metadata::TitleProvenance::Fallback,
                directory: "/fixture/home".into(),
                directory_provenance: metadata::DirectoryProvenance::Initial,
                user: None,
                host: None,
                home: Some("/fixture/home".into()),
                freshness: metadata::Freshness::Live,
                finished_commands: 0,
                prompt_zone: metadata::PromptZone::Unknown,
                command: None,
                title_activity: false,
                title_glyph: metadata::TitleGlyph::Reported,
                progress: metadata::Progress::None,
            })),
        );
        delivery.snapshot.inventory = Some(live_inventory(&delivery.core));
    }
    let (source, mut model) = model(&core);
    assert_eq!(
        source.submit(Mutation::CreateWorkspace {
            name: "Second".into(),
            directory: None,
            group: None,
            control: spaceterm_core::hierarchy::CreateControl::Creator,
        }),
        WorkspaceSubmission::Submitted
    );
    let created = |inventory: &Inventory| {
        let workspace = inventory.workspaces.last().expect("the created Workspace");
        (
            workspace.pinned_directory.clone(),
            workspace.tabs[0].panes[0].starting_directory.clone(),
        )
    };

    let projected = created(&source.presentation_inventory().unwrap());
    core.finish(true, true);
    let confirmed = created(&model.poll().inventory.unwrap());

    assert_eq!(
        confirmed,
        (None, std::path::PathBuf::from("/fixture/home")),
        "Core starts an unpinned Workspace in its home"
    );
    assert_eq!(projected, confirmed);
}

/// A pending Split starts in the Pinned Directory, otherwise in the directory SpaceTerm Core
/// confirmed for the source Pane, as Core's launch rule does.
#[test]
fn an_optimistic_split_starts_in_the_pinned_directory_or_the_source_panes() {
    for (pin, confirmed, expected) in [
        (Some("/repo/feature"), Some("/elsewhere"), "/repo/feature"),
        (None, Some("/repo/feature/src"), "/repo/feature/src"),
    ] {
        let core = DelayedCore::new();
        let workspace = core.inventory().workspaces[0].id;
        let tab = core.inventory().workspaces[0].tabs[0].clone();
        {
            let mut delivery = core.0.borrow_mut();
            delivery.core.inventory.workspaces[0].pinned_directory = pin.map(Into::into);
            if let Some(confirmed) = confirmed {
                delivery
                    .core
                    .confirm_directory(tab.root_pane, confirmed.into());
            }
            delivery.snapshot.inventory = Some(live_inventory(&delivery.core));
        }
        let (source, _model) = model(&core);
        assert_eq!(
            source.submit(Mutation::SplitPane {
                workspace,
                tab: tab.id,
                source: tab.root_pane,
                axis: Axis::Right,
                control: spaceterm_core::hierarchy::CreateControl::Creator,
            }),
            WorkspaceSubmission::Submitted
        );

        let projected = source.presentation_inventory().unwrap();
        let created = projected.workspaces[0].tabs[0]
            .panes
            .iter()
            .find(|pane| pane.id != tab.root_pane)
            .expect("the created Pane");
        assert_eq!(
            created.starting_directory,
            std::path::Path::new(expected),
            "pinned at {pin:?}, source confirmed at {confirmed:?}"
        );
    }
}

/// A Workspace shows the Group it joins, and a Group the name it takes, before SpaceTerm Core
/// answers. Ungroup clears the Group at once too.
#[test]
fn optimistic_group_edits_show_before_the_core_answers() {
    use spaceterm_core::hierarchy::Group;

    let core = DelayedCore::new();
    let workspace = core.inventory().workspaces[0].id;
    let (source, _model) = model(&core);
    let group = Group {
        id: [9; 32],
        name: "app".into(),
        named_at: 5,
    };
    let carried = |source: &WorkspaceEditSource| {
        source.presentation_inventory().unwrap().workspaces[0]
            .group
            .clone()
    };

    assert_eq!(
        source.submit(Mutation::SetWorkspaceGroup {
            workspace,
            version: 0,
            group: Some(group.clone()),
        }),
        WorkspaceSubmission::Submitted
    );
    assert_eq!(carried(&source), Some(group.clone()));
    assert_eq!(
        source.submit(Mutation::RenameGroup {
            group: group.id,
            name: "older".into(),
            named_at: 4,
        }),
        WorkspaceSubmission::Submitted
    );
    assert_eq!(
        carried(&source).map(|group| group.name),
        Some("app".to_owned()),
        "an older name never replaces a newer one"
    );
    assert_eq!(
        source.submit(Mutation::RenameGroup {
            group: group.id,
            name: "renamed".into(),
            named_at: 6,
        }),
        WorkspaceSubmission::Submitted
    );
    assert_eq!(
        carried(&source).map(|group| group.name),
        Some("renamed".to_owned())
    );
    assert_eq!(
        source.submit(Mutation::Ungroup { group: group.id }),
        WorkspaceSubmission::Submitted
    );
    assert_eq!(carried(&source), None);
}

#[test]
fn optimistic_split_of_a_pending_tab_dispatches_only_after_its_real_parent_exists() {
    let core = DelayedCore::new();
    let (source, mut model) = model(&core);
    let workspace = core.inventory().workspaces[0].id;
    assert_eq!(
        source.submit(Mutation::CreateTab {
            workspace,
            source: None,
            position: None,
            control: spaceterm_core::hierarchy::CreateControl::Creator,
        }),
        WorkspaceSubmission::Submitted
    );
    let projected = source.presentation_inventory().unwrap();
    let pending = projected.workspaces[0].tabs.last().unwrap();
    let provisional_tab = pending.id;
    let provisional_pane = pending.root_pane;
    assert_eq!(
        source.submit(Mutation::SplitPane {
            workspace,
            tab: provisional_tab,
            source: provisional_pane,
            axis: Axis::Down,
            control: spaceterm_core::hierarchy::CreateControl::Creator,
        }),
        WorkspaceSubmission::Submitted
    );
    assert_eq!(
        source.presentation_inventory().unwrap().workspaces[0]
            .tabs
            .last()
            .unwrap()
            .panes
            .len(),
        2
    );
    assert_eq!(
        core.dispatched().len(),
        1,
        "no provisional identity can cross dispatch"
    );

    let created = core.finish(true, true);
    model.poll();
    let Outcome::Accepted { target } = created.outcome else {
        panic!("the server must accept the Tab");
    };
    let real = core.inventory().workspaces[0]
        .tabs
        .iter()
        .find(|t| t.id == target)
        .unwrap()
        .clone();
    assert_eq!(
        core.dispatched()[1],
        Mutation::SplitPane {
            workspace,
            tab: real.id,
            source: real.root_pane,
            axis: Axis::Down,
            control: spaceterm_core::hierarchy::CreateControl::Creator,
        }
    );
    assert_ne!(real.id, provisional_tab);
    core.finish(true, true);
    model.poll();
    assert_eq!(
        core.inventory().workspaces[0]
            .tabs
            .last()
            .unwrap()
            .panes
            .len(),
        2
    );
}

#[test]
fn optimistic_pane_move_presents_its_tab_at_once_and_keeps_the_pane_identity() {
    let core = DelayedCore::new();
    let (source, mut model) = model(&core);
    let workspace = core.inventory().workspaces[0].id;
    let tab = core.inventory().workspaces[0].tabs[0].clone();
    source.submit(Mutation::SplitPane {
        workspace,
        tab: tab.id,
        source: tab.root_pane,
        axis: Axis::Right,
        control: spaceterm_core::hierarchy::CreateControl::Creator,
    });
    core.finish(true, true);
    model.poll();
    let moved = core.inventory().workspaces[0].tabs[0].panes[1].id;
    let mutation = Mutation::MovePane {
        workspace,
        tab: tab.id,
        pane: moved,
        destination: spaceterm_core::hierarchy::PaneDestination::NewTab,
    };

    assert_eq!(
        source.submit(mutation.clone()),
        WorkspaceSubmission::Submitted
    );
    let projected = source.presentation_inventory().unwrap();
    let pending = projected.workspaces[0].tabs.last().unwrap().clone();
    source.submit(Mutation::SplitPane {
        workspace,
        tab: pending.id,
        source: moved,
        axis: Axis::Down,
        control: spaceterm_core::hierarchy::CreateControl::Creator,
    });
    assert_eq!(
        (
            projected.workspaces[0].tabs[0]
                .panes
                .iter()
                .map(|p| p.id)
                .collect::<Vec<_>>(),
            pending.panes.iter().map(|p| p.id).collect::<Vec<_>>(),
            source.provisional(moved),
            core.dispatched().last(),
        ),
        (vec![tab.root_pane], vec![moved], false, Some(&mutation)),
        "the moved Pane keeps its identity, so the move dispatches at once"
    );

    let accepted = core.finish(true, true);
    model.poll();
    let Outcome::Accepted { target } = accepted.outcome else {
        panic!("the server must accept the move");
    };
    assert_ne!(target, pending.id);
    assert_eq!(
        core.dispatched().last(),
        Some(&Mutation::SplitPane {
            workspace,
            tab: target,
            source: moved,
            axis: Axis::Down,
            control: spaceterm_core::hierarchy::CreateControl::Creator,
        }),
        "the split in the pending Tab waits for the Tab the server created"
    );
}

#[test]
fn an_accepted_move_or_merge_never_reopens_what_its_interaction_already_opened() {
    use spaceterm_core::hierarchy::{PaneDestination, Side};

    let core = DelayedCore::new();
    let (source, mut model) = model(&core);
    let workspace = core.inventory().workspaces[0].id;
    let first = core.inventory().workspaces[0].tabs[0].clone();
    source.submit(Mutation::SplitPane {
        workspace,
        tab: first.id,
        source: first.root_pane,
        axis: Axis::Right,
        control: spaceterm_core::hierarchy::CreateControl::Creator,
    });
    core.finish(true, true);
    model.poll();
    source.submit(Mutation::CreateTab {
        workspace,
        source: None,
        position: None,
        control: spaceterm_core::hierarchy::CreateControl::Creator,
    });
    core.finish(true, true);
    model.poll();
    let inventory = core.inventory();
    let moved = inventory.workspaces[0].tabs[0].panes[1].id;
    let second = inventory.workspaces[0].tabs[1].clone();

    let mut accepted = Vec::new();
    for mutation in [
        Mutation::MovePane {
            workspace,
            tab: first.id,
            pane: moved,
            destination: PaneDestination::Beside {
                tab: second.id,
                pane: second.root_pane,
                side: Side::Right,
            },
        },
        Mutation::MergeTab {
            workspace,
            tab: first.id,
            into: second.id,
            beside: moved,
            side: Side::Up,
        },
    ] {
        assert_eq!(source.submit(mutation), WorkspaceSubmission::Submitted);
        core.finish(true, true);
        accepted.push(model.poll().accepted.is_some());
    }

    assert_eq!(
        (accepted, core.inventory().workspaces[0].tabs.len()),
        (vec![false, false], 1),
        "the drop opened the destination already, so a later answer must not take the person \
         back there"
    );
}

#[test]
fn optimistic_refusal_removes_dependents_and_preserves_unrelated_later_work() {
    let core = DelayedCore::new();
    let (source, mut model) = model(&core);
    let workspace = core.inventory().workspaces[0].id;
    source.submit(Mutation::CreateTab {
        workspace,
        source: None,
        position: None,
        control: spaceterm_core::hierarchy::CreateControl::Creator,
    });
    let projected = source.presentation_inventory().unwrap();
    let tab = projected.workspaces[0].tabs.last().unwrap();
    let dependent = source
        .submit_waiting(Mutation::SplitPane {
            workspace,
            tab: tab.id,
            source: tab.root_pane,
            axis: Axis::Right,
            control: spaceterm_core::hierarchy::CreateControl::Creator,
        })
        .unwrap();
    source.submit(Mutation::RenameWorkspace {
        workspace,
        version: 0,
        name: "Later work".into(),
    });
    assert_eq!(core.finish(true, false).outcome, Outcome::Invalid);
    let rollback = model.poll().inventory.unwrap();
    assert_eq!(rollback.workspaces[0].tabs.len(), 1);
    assert_eq!(rollback.workspaces[0].name, "Later work");
    assert!(
        dependent.try_recv().unwrap().is_err(),
        "the refused parent cannot silently drop its split"
    );
    assert_eq!(core.dispatched().len(), 2);
    assert!(
        matches!(&core.dispatched()[1], Mutation::RenameWorkspace { name, .. } if name == "Later work")
    );
    core.finish(true, true);
    model.poll();
    assert_eq!(core.inventory().workspaces[0].name, "Later work");
}

#[test]
fn batched_independent_conflicts_keep_both_drafts_and_their_reviewed_values() {
    let core = DelayedCore::new();
    let (source, mut model) = model(&core);
    source.submit(Mutation::CreateWorkspace {
        name: "Second".into(),
        directory: None,
        group: None,
        control: spaceterm_core::hierarchy::CreateControl::Creator,
    });
    core.finish(true, true);
    model.poll();
    let workspaces = core.inventory().workspaces;
    let second = crate::domain::WorkspaceId::new(2);
    model.register(second, WorkspaceFacts::from_core(&workspaces[1]));
    for (workspace, draft) in [
        (&workspaces[0], "First draft"),
        (&workspaces[1], "Second draft"),
    ] {
        assert_eq!(
            source.submit(Mutation::RenameWorkspace {
                workspace: workspace.id,
                version: 0,
                name: draft.into(),
            }),
            WorkspaceSubmission::Submitted
        );
    }
    core.rename_elsewhere(workspaces[0].id, "First server value");
    core.rename_elsewhere(workspaces[1].id, "Second server value");
    assert_eq!(core.finish(true, true).outcome, Outcome::Conflict);
    source.snapshot();
    assert_eq!(core.finish(true, true).outcome, Outcome::Conflict);
    source.snapshot();
    // Tab and split presentation can advance delivery without a Workspace Window poll.
    model.poll();
    for (workspace, draft, authoritative) in [
        (first_workspace_id(), "First draft", "First server value"),
        (second, "Second draft", "Second server value"),
    ] {
        let review = model
            .take_conflict()
            .expect("each independent draft survives the batch");
        assert_eq!(review.workspace, workspace);
        assert_eq!(review.draft, WorkspaceDraft::Name(draft.into()));
        assert_eq!(review.authoritative.as_ref(), authoritative);
    }
    assert!(model.take_conflict().is_none());
}

#[test]
fn unread_conflict_reviews_keep_the_connected_queue_bounded() {
    let core = DelayedCore::new();
    let (source, mut model) = model(&core);
    let workspace = core.inventory().workspaces[0].id;
    core.rename_elsewhere(workspace, "Server value");
    let mut retained = 0;
    for index in 0..128 {
        let submission = source.submit(Mutation::RenameWorkspace {
            workspace,
            version: 0,
            name: format!("Draft {index}"),
        });
        if submission == WorkspaceSubmission::Refused(WorkspaceRefusalReason::Pending) {
            break;
        }
        assert_eq!(submission, WorkspaceSubmission::Submitted);
        assert_eq!(core.finish(true, true).outcome, Outcome::Conflict);
        model.poll();
        retained += 1;
    }
    assert!(
        retained > 0 && retained < 128,
        "unread drafts must consume bounded connected admission capacity"
    );
    for index in 0..retained {
        assert_eq!(
            model.take_conflict().unwrap().draft,
            WorkspaceDraft::Name(format!("Draft {index}"))
        );
    }
    assert_eq!(
        source.submit(Mutation::CreateTab {
            workspace,
            source: None,
            position: None,
            control: spaceterm_core::hierarchy::CreateControl::Creator,
        }),
        WorkspaceSubmission::Submitted,
        "reviewing the retained drafts releases admission capacity"
    );
}

#[test]
fn optimistic_conflict_preserves_its_snapshot_and_draft_beside_a_later_pin() {
    let core = DelayedCore::new();
    let (source, mut model) = model(&core);
    let workspace = core.inventory().workspaces[0].id;
    source.submit(Mutation::RenameWorkspace {
        workspace,
        version: 0,
        name: "My draft".into(),
    });
    source.submit(Mutation::PinWorkspace {
        workspace,
        version: 0,
        directory: Some("/fixture/later".into()),
    });
    let pending = model.poll().inventory.unwrap();
    assert_eq!(pending.workspaces[0].name, "My draft");
    assert_eq!(
        pending.workspaces[0].pinned_directory,
        Some("/fixture/later".into())
    );
    core.rename_elsewhere(workspace, "Their name");
    assert_eq!(core.finish(true, true).outcome, Outcome::Conflict);
    let restored = model.poll().inventory.unwrap();
    assert_eq!(restored.workspaces[0].name, "Their name");
    assert_eq!(
        restored.workspaces[0].pinned_directory,
        Some("/fixture/later".into())
    );
    let conflict = model.take_conflict().unwrap();
    assert_eq!(conflict.authoritative.as_ref(), "Their name");
    assert_eq!(conflict.draft, WorkspaceDraft::Name("My draft".into()));
}

#[test]
fn optimistic_lost_ack_binds_committed_membership_and_keeps_the_original() {
    let core = DelayedCore::new();
    let (source, mut model) = model(&core);
    let workspace = core.inventory().workspaces[0].id;
    source.submit(Mutation::CreateTab {
        workspace,
        source: None,
        position: None,
        control: spaceterm_core::hierarchy::CreateControl::Creator,
    });
    model.poll();
    let committed = core.finish(false, true);
    let binding = model.poll();
    assert!(
        binding.accepted.is_none(),
        "an acknowledgement cannot reopen an earlier creation"
    );
    assert_eq!(
        binding.inventory.unwrap().workspaces[0].tabs.len(),
        2,
        "never render the real and provisional Tab together"
    );
    assert!(
        core.0.borrow().original.is_some(),
        "the validated outcome has not retired its Original Operation"
    );
    source.submit(Mutation::CreateTab {
        workspace,
        source: None,
        position: None,
        control: spaceterm_core::hierarchy::CreateControl::Creator,
    });
    assert_eq!(
        core.dispatched().len(),
        1,
        "the transport still owns the unacknowledged original"
    );
    core.connected(false);
    model.poll();
    assert!(!source.has_pending(), "unsent work is not an offline queue");
    core.connected(true);
    assert_eq!(
        core.finish(true, true),
        committed,
        "resolution uses the same operation identity"
    );
    model.poll();
    assert_eq!(core.dispatched().len(), 1);
    assert_eq!(core.inventory().workspaces[0].tabs.len(), 2);
}

#[test]
fn optimistic_queue_is_bounded_and_offline_submissions_never_enter_it() {
    let core = DelayedCore::new();
    let (source, _) = model(&core);
    let workspace = core.inventory().workspaces[0].id;
    for _ in 0..32 {
        assert_eq!(
            source.submit(Mutation::CreateTab {
                workspace,
                source: None,
                position: None,
                control: spaceterm_core::hierarchy::CreateControl::Creator,
            }),
            WorkspaceSubmission::Submitted
        );
    }
    assert_eq!(
        source.submit(Mutation::CreateTab {
            workspace,
            source: None,
            position: None,
            control: spaceterm_core::hierarchy::CreateControl::Creator,
        }),
        WorkspaceSubmission::Refused(WorkspaceRefusalReason::Pending)
    );
    assert_eq!(core.dispatched().len(), 1);
    core.connected(false);
    assert_eq!(
        source.submit(Mutation::CreateTab {
            workspace,
            source: None,
            position: None,
            control: spaceterm_core::hierarchy::CreateControl::Creator,
        }),
        WorkspaceSubmission::Refused(WorkspaceRefusalReason::Offline)
    );
    assert_eq!(
        source.presentation_inventory().unwrap().workspaces[0]
            .tabs
            .len(),
        2,
        "only the dispatched Original Operation survives loss"
    );
}

struct WindowHarness {
    manager: Entity<TabManager>,
    core: Rc<DelayedCore>,
    source: WorkspaceEditSource,
    panes: Rc<ScriptedPanes>,
    model: RefCell<Workspaces>,
    records: crate::terminal::testing::TestTerminalSessionRecords,
}
fn window_harness(cx: &mut TestAppContext) -> (WindowHarness, &mut VisualTestContext) {
    cx.update(crate::ui::init).unwrap();
    let core = DelayedCore::new();
    let inventory = core.inventory();
    let workspace = &inventory.workspaces[0];
    let root = &workspace.tabs[0];
    let source = WorkspaceEditSource::new(Rc::clone(&core) as Rc<dyn WorkspaceEdits>);
    let (sessions, panes, factory, records) = sessions();
    let (_, state) = panes.open(root.root_pane).unwrap();
    let mut model = Workspaces::new(source.clone(), sessions.clone());
    model.poll();
    model.register(first_workspace_id(), WorkspaceFacts::from_core(workspace));
    let (manager, cx) = cx.add_window_view(|window, cx| {
        TabManager::new(
            WorkspaceTabs::new(source.clone(), sessions, workspace.id),
            crate::ui::tab_manager::WorkspaceRoot {
                tab: root.id,
                pane: root.root_pane,
                state,
            },
            factory,
            Rc::new(
                crate::platform::window_movement::RecordingOperatingSystemWindowDragPlatform::default(),
            ),
            window,
            cx,
        )
    });
    cx.update(|window, cx| {
        window.activate_window();
        manager.update(cx, |manager, cx| manager.focus(window, cx));
    });
    cx.run_until_parked();
    (
        WindowHarness {
            manager,
            core,
            source,
            panes,
            model: RefCell::new(model),
            records,
        },
        cx,
    )
}
fn project_window(harness: &WindowHarness, cx: &mut VisualTestContext) {
    harness.model.borrow_mut().poll();
    let projected = harness.source.presentation_inventory().unwrap();
    cx.update(|window, cx| {
        harness.manager.update(cx, |manager, cx| {
            manager.reconcile(
                &projected.workspaces[0],
                super::super::core_workspaces::WorkspaceRemoval::Published,
                window,
                cx,
            );
        });
        window.refresh();
    });
    cx.run_until_parked();
}

/// Submits this client's close of the local Tab `tab_id`, then records, as the Workspace Window
/// does, that the keyboard rested in the strip when the person asked for it.
fn close_own_tab(harness: &WindowHarness, tab_id: TabId, cx: &mut VisualTestContext) {
    let tab = harness
        .manager
        .read_with(cx, |manager, _| manager.core_tab(tab_id))
        .unwrap();
    let workspace = harness.core.inventory().workspaces[0].id;
    let target = spaceterm_core::hierarchy::CloseTarget::Tab { workspace, tab };
    let approval = harness.model.borrow().close_approval(target).unwrap();
    assert_eq!(
        harness.model.borrow_mut().close(
            approval,
            crate::close_confirmation::CloseTarget::Tab {
                workspace_id: first_workspace_id(),
                tab_id,
            },
            CloseConsent::Confirmed,
        ),
        WorkspaceSubmission::Submitted
    );
    cx.update(|_, cx| {
        harness.manager.update(cx, |manager, cx| {
            manager.prepare_close_keyboard(true, cx);
        });
    });
}

fn local_view(
    harness: &WindowHarness,
    cx: &mut VisualTestContext,
) -> (crate::domain::TabId, crate::domain::PaneId) {
    harness
        .manager
        .read_with(cx, |manager, cx| manager.active_terminal_identity(cx))
}

#[gpui::test]
fn optimistic_pending_tab_split_and_later_navigation_keep_the_frame_and_keyboard(
    cx: &mut TestAppContext,
) {
    let (harness, cx) = window_harness(cx);
    let original = local_view(&harness, cx);
    click("create-tab-button", cx);
    let provisional = local_view(&harness, cx);
    assert_ne!(provisional.0, original.0);
    click("pane-split-down-1", cx);
    assert_eq!(
        harness.manager.read_with(cx, |manager, cx| manager
            .active_tab_view()
            .read(cx)
            .pane_count()),
        2
    );
    assert_eq!(harness.core.dispatched().len(), 1);
    assert_eq!(
        harness.panes.opened().len(),
        1,
        "provisional Panes subscribe to no server identity or input authority"
    );
    cx.dispatch_action(crate::ui::PreviousTab);
    cx.run_until_parked();
    // A later Tab command owns the selection before either server completion arrives.
    let navigated = local_view(&harness, cx);
    assert_eq!(navigated.0, original.0);
    let focus = cx.update(|window, cx| window.focused(cx));
    harness.core.finish(true, true);
    project_window(&harness, cx);
    assert_eq!(local_view(&harness, cx), navigated);
    assert_eq!(cx.update(|window, cx| window.focused(cx)), focus);
    harness.core.finish(true, true);
    project_window(&harness, cx);
    assert_eq!(local_view(&harness, cx), navigated);
    assert_eq!(cx.update(|window, cx| window.focused(cx)), focus);
    assert!(cx.debug_bounds("workspace-tab-unavailable-ok").is_none());
    let inventory = harness.core.inventory();
    let created = inventory.workspaces[0].tabs.last().unwrap();
    for pane in &created.panes {
        assert_eq!(
            harness.panes.pane(pane.id).created_starts(),
            1,
            "both the new Tab and its split retain startup after navigation"
        );
    }
}

#[gpui::test]
fn optimistic_tab_created_after_commit_before_ack_keeps_its_bound_source(cx: &mut TestAppContext) {
    let (harness, cx) = window_harness(cx);
    cx.dispatch_action(crate::ui::NewTab);
    let committed = harness.core.finish(false, true);
    assert!(matches!(committed.outcome, Outcome::Accepted { .. }));
    let bound_source = harness.core.inventory().workspaces[0].tabs[1].root_pane;
    // The worker published accepted membership, but its original is still awaiting ack. The
    // next key event observes that outcome before the regular window membership poll binds it.
    cx.dispatch_action(crate::ui::NewTab);
    assert_eq!(
        harness.core.dispatched().len(),
        1,
        "a queued dependent waits for the original acknowledgement"
    );
    assert_eq!(
        harness.core.finish(true, true),
        committed,
        "settlement must acknowledge the original creation identity"
    );
    project_window(&harness, cx);
    let dependent = harness.core.finish(true, true);
    assert!(
        matches!(dependent.outcome, Outcome::Accepted { .. }),
        "a committed source Pane still on the server must not produce refusal: {:?}",
        dependent.outcome
    );
    assert_eq!(
        dependent.mutation,
        Mutation::CreateTab {
            workspace: harness.core.inventory().workspaces[0].id,
            source: Some(bound_source),
            position: None,
            control: spaceterm_core::hierarchy::CreateControl::Creator,
        },
        "binding may retire the view alias only after queued intent owns its canonical source"
    );
    project_window(&harness, cx);
    cx.dispatch_action(crate::ui::NewTab);
    assert!(matches!(
        harness.core.finish(true, true).outcome,
        Outcome::Accepted { .. }
    ));
    project_window(&harness, cx);
    assert_eq!(harness.core.inventory().workspaces[0].tabs.len(), 4);
    assert!(harness.model.borrow_mut().take_refusal().is_none());
}

#[gpui::test]
fn optimistic_rapid_tabs_keep_each_start_intent_after_later_navigation(cx: &mut TestAppContext) {
    let (harness, cx) = window_harness(cx);
    for _ in 0..15 {
        cx.dispatch_action(crate::ui::NewTab);
    }
    cx.dispatch_action(crate::ui::PreviousTab);
    let selected = local_view(&harness, cx);
    let focus = cx.update(|window, cx| window.focused(cx));
    for _ in 0..15 {
        harness.core.finish(true, true);
        project_window(&harness, cx);
        for pane in harness.panes.opened() {
            pane.admitted();
            assert_eq!(
                crate::ui::core_pane::MachinePaneConnection::status(pane.as_ref()),
                crate::terminal::core_session::CorePaneStatus::Connecting,
                "hidden admission must release capacity without fabricating a first screen"
            );
        }
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(16));
        cx.run_until_parked();
    }
    let inventory = harness.core.inventory();
    assert_eq!(inventory.workspaces[0].tabs.len(), 16);
    assert_eq!(
        harness.records.starts().len(),
        16,
        "all hidden accepted Tabs start their presentation worker without revisiting"
    );
    for tab in &inventory.workspaces[0].tabs[1..] {
        assert_eq!(
            harness.panes.pane(tab.root_pane).created_starts(),
            1,
            "each accepted creation retains one startup request even after focus moves"
        );
    }
    assert_eq!(local_view(&harness, cx), selected);
    assert_eq!(cx.update(|window, cx| window.focused(cx)), focus);
}

/// After SpaceTerm Core restarts, every restored Pane of the layout waits for a background start
/// turn. The window gives at most three at once, the visible Pane first, and the rest as turns
/// finish, whatever the person selects meanwhile.
#[gpui::test]
fn background_starts_after_a_restart_take_bounded_turns_visible_first(cx: &mut TestAppContext) {
    let (harness, cx) = window_harness(cx);
    for _ in 0..7 {
        cx.dispatch_action(crate::ui::NewTab);
    }
    for _ in 0..7 {
        harness.core.finish(true, true);
        project_window(&harness, cx);
    }
    cx.dispatch_action(crate::ui::ActivateTab1);
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(16));
    cx.run_until_parked();
    let panes = harness.panes.opened();
    assert_eq!(panes.len(), 8);
    for pane in &panes {
        pane.admitted();
        pane.await_turn();
    }
    let visible = harness
        .panes
        .pane(harness.core.inventory().workspaces[0].tabs[0].root_pane);
    let turns = |cx: &mut VisualTestContext| {
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(16));
        cx.run_until_parked();
        panes.iter().filter(|pane| pane.holds_turn()).count()
    };
    assert_eq!(turns(cx), 3, "three background starts run at once");
    assert!(visible.holds_turn(), "the visible Pane goes first");

    // The person moves on while the turns run. Selection starts its own Pane outside the turns.
    cx.dispatch_action(crate::ui::ActivateTab5);
    assert_eq!(turns(cx), 3, "a selection never widens the bound");
    for pane in panes.iter().filter(|pane| pane.holds_turn()) {
        pane.finish_turn();
    }
    assert_eq!(turns(cx), 3, "finished turns pass to the waiting Panes");
}

/// Retained Panes whose workers stopped reconnecting while SpaceTerm Core was replaced, as
/// Panes another client created just before the replacement can, still get their background
/// turns: the window asks each such worker to connect again and gives it a turn within the same
/// bound of three.
#[gpui::test]
fn retained_panes_whose_workers_stopped_still_take_bounded_background_turns(
    cx: &mut TestAppContext,
) {
    let (harness, cx) = window_harness(cx);
    for _ in 0..4 {
        cx.dispatch_action(crate::ui::NewTab);
    }
    for _ in 0..4 {
        harness.core.finish(true, true);
        project_window(&harness, cx);
    }
    cx.dispatch_action(crate::ui::ActivateTab1);
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(16));
    cx.run_until_parked();
    let panes = harness.panes.opened();
    assert_eq!(panes.len(), 5);
    for pane in &panes {
        pane.admitted();
    }
    let (parked, waiting) = panes.split_at(2);
    for pane in parked {
        pane.park();
    }
    for pane in waiting {
        pane.await_turn();
    }
    let turns = |cx: &mut VisualTestContext| {
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(16));
        cx.run_until_parked();
        panes.iter().filter(|pane| pane.holds_turn()).count()
    };
    assert_eq!(turns(cx), 3, "the bound holds");
    for pane in parked {
        assert_eq!(pane.rearms(), 1, "each stopped worker connects again once");
    }
    let mut started = 0;
    for _ in 0..3 {
        for pane in panes.iter().filter(|pane| pane.holds_turn()) {
            pane.finish_turn();
            started += 1;
        }
        assert!(turns(cx) <= 3);
    }
    assert_eq!(started, panes.len(), "every retained Pane got its turn");
}

#[gpui::test]
fn readiness_reserves_foreground_start_capacity_during_a_hidden_creation_burst(
    cx: &mut TestAppContext,
) {
    let (harness, cx) = window_harness(cx);
    // The Root Pane's connection is admitted, so it holds no start slot.
    for pane in harness.panes.opened() {
        pane.admitted();
    }
    for _ in 0..15 {
        cx.dispatch_action(crate::ui::NewTab);
    }
    cx.dispatch_action(crate::ui::ActivateTab1);
    for _ in 0..15 {
        harness.core.finish(true, true);
        project_window(&harness, cx);
    }
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(16));
    cx.run_until_parked();
    assert_eq!(
        harness.records.starts().len(),
        4,
        "only three hidden startups may occupy the pipeline beside the existing Root Pane"
    );
    cx.dispatch_action(crate::ui::ActivateTab9);
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(16));
    cx.run_until_parked();
    assert_eq!(
        harness.records.starts().len(),
        5,
        "the newly selected Pane uses the reserved foreground slot"
    );
    cx.dispatch_action(crate::ui::PreviousTab);
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(16));
    cx.run_until_parked();
    assert_eq!(
        harness.records.starts().len(),
        5,
        "navigation never bypasses four already admitted startups"
    );
}

#[gpui::test]
fn readiness_hidden_split_uses_current_window_geometry_without_resize_on_first_visit(
    cx: &mut TestAppContext,
) {
    use crate::terminal::testing::RecordedCommand;
    let (harness, cx) = window_harness(cx);
    click("create-tab-button", cx);
    click("pane-split-down-1", cx);
    cx.dispatch_action(crate::ui::PreviousTab);
    cx.simulate_resize(gpui::size(gpui::px(1001.0), gpui::px(701.0)));
    cx.run_until_parked();
    for _ in 0..2 {
        harness.core.finish(true, true);
        project_window(&harness, cx);
        for pane in harness.panes.opened() {
            pane.reconnect();
        }
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(16));
        cx.run_until_parked();
    }
    assert_eq!(
        harness.records.starts().len(),
        3,
        "the new Tab and split must start while their Tab is hidden"
    );
    let starts = harness.records.starts();
    assert_eq!(
        starts[1].geometry.grid().cols,
        starts[2].geometry.grid().cols
    );
    assert!(
        starts[1]
            .geometry
            .grid()
            .rows
            .abs_diff(starts[2].geometry.grid().rows)
            <= 1
    );
    let new_sessions = [starts[1].session_id, starts[2].session_id];
    let resizes_before = harness
        .records
        .commands()
        .iter()
        .filter(|call| {
            new_sessions.contains(&call.session_id)
                && matches!(call.command, RecordedCommand::Resize(_))
        })
        .count();
    cx.dispatch_action(crate::ui::NextTab);
    cx.run_until_parked();
    let resizes_after = harness
        .records
        .commands()
        .iter()
        .filter(|call| {
            new_sessions.contains(&call.session_id)
                && matches!(call.command, RecordedCommand::Resize(_))
        })
        .count();
    assert_eq!(
        resizes_after, resizes_before,
        "first visible prepaint must reuse the hidden startup grid, without SIGWINCH"
    );
}

/// Accepts a new hidden Tab with three side-by-side Panes whose restored layout is wider than
/// the stage once the window narrows, optionally zooming its Focused Pane first.
fn accept_hidden_layout_wider_than_the_stage(
    harness: &WindowHarness,
    zoomed: bool,
    cx: &mut VisualTestContext,
) {
    cx.simulate_resize(gpui::size(gpui::px(1600.0), gpui::px(900.0)));
    cx.run_until_parked();
    click("create-tab-button", cx);
    for _ in 0..2 {
        cx.dispatch_action(crate::ui::SplitRight);
        cx.run_until_parked();
    }
    if zoomed {
        cx.dispatch_action(crate::ui::TogglePaneZoom);
        cx.run_until_parked();
    }
    cx.dispatch_action(crate::ui::PreviousTab);
    cx.simulate_resize(gpui::size(gpui::px(460.0), gpui::px(600.0)));
    cx.run_until_parked();
    for _ in 0..3 {
        harness.core.finish(true, true);
        project_window(harness, cx);
        for pane in harness.panes.opened() {
            pane.reconnect();
        }
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(16));
        cx.run_until_parked();
    }
    assert_eq!(
        harness.core.inventory().workspaces[0].tabs[1].panes.len(),
        3
    );
}

fn resizes(harness: &WindowHarness) -> usize {
    use crate::terminal::testing::RecordedCommand;
    harness
        .records
        .commands()
        .iter()
        .filter(|call| matches!(call.command, RecordedCommand::Resize(_)))
        .count()
}

#[gpui::test]
fn readiness_starts_visible_panes_of_a_restored_layout_wider_than_the_stage(
    cx: &mut TestAppContext,
) {
    let (harness, cx) = window_harness(cx);
    accept_hidden_layout_wider_than_the_stage(&harness, false, cx);
    assert_eq!(
        harness.records.starts().len(),
        1,
        "a hidden layout the stage cannot hold has no validated geometry to start from"
    );
    cx.dispatch_action(crate::ui::NextTab);
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(16));
    cx.run_until_parked();
    assert_eq!(
        harness.records.starts().len(),
        4,
        "every Pane the first visit draws starts from its rendered allocation"
    );
    let resizes_before = resizes(&harness);
    cx.update(|window, _| window.refresh());
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(16));
    cx.run_until_parked();
    assert_eq!(
        resizes(&harness),
        resizes_before,
        "the started grid already matches the drawn allocation"
    );
}

#[gpui::test]
fn readiness_starts_a_zoomed_pane_that_fits_although_its_restored_layout_does_not(
    cx: &mut TestAppContext,
) {
    let (harness, cx) = window_harness(cx);
    accept_hidden_layout_wider_than_the_stage(&harness, true, cx);
    assert_eq!(
        harness.records.starts().len(),
        2,
        "the hidden Zoomed Pane fills the stage, so the stage validates its geometry"
    );
    let resizes_before = resizes(&harness);
    cx.dispatch_action(crate::ui::NextTab);
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(16));
    cx.run_until_parked();
    assert_eq!(
        harness.records.starts().len(),
        2,
        "Panes beneath the Zoomed Pane are not drawn and their restored layout does not fit"
    );
    assert_eq!(
        resizes(&harness),
        resizes_before,
        "the first visit draws the Zoomed Pane at the grid it started with"
    );
    cx.dispatch_action(crate::ui::TogglePaneZoom);
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(16));
    cx.run_until_parked();
    assert_eq!(
        harness.records.starts().len(),
        4,
        "restoring the layout starts every drawn Pane from its rendered allocation"
    );
}

#[gpui::test]
fn optimistic_close_hides_before_a_doomed_pane_status_and_restores_the_same_view_on_refusal(
    cx: &mut TestAppContext,
) {
    let (harness, cx) = window_harness(cx);
    click("pane-split-down-1", cx);
    harness.core.finish(true, true);
    project_window(&harness, cx);
    let closed_view = local_view(&harness, cx);
    let inventory = harness.core.inventory();
    let workspace = &inventory.workspaces[0];
    let tab = &workspace.tabs[0];
    let closing = tab.panes.last().unwrap().id;
    let target = spaceterm_core::hierarchy::CloseTarget::Pane {
        workspace: workspace.id,
        tab: tab.id,
        pane: closing,
    };
    let approval = harness.model.borrow().close_approval(target).unwrap();
    assert_eq!(
        harness.model.borrow_mut().close(
            approval,
            crate::close_confirmation::CloseTarget::Pane {
                workspace_id: first_workspace_id(),
                tab_id: closed_view.0,
                pane_id: closed_view.1,
            },
            CloseConsent::Confirmed,
        ),
        WorkspaceSubmission::Submitted
    );
    project_window(&harness, cx);
    assert_eq!(
        harness.manager.read_with(cx, |manager, cx| manager
            .active_tab_view()
            .read(cx)
            .pane_count()),
        1,
        "the first post-consent frame has already removed the Pane"
    );
    harness
        .panes
        .pane(closing)
        .set(CorePaneStatus::TakeoverReconnecting);
    cx.run_until_parked();
    assert!(cx.debug_bounds("pane-takeover-2").is_none());
    assert!(cx.debug_bounds("pane-notice-2").is_none());
    // A changed server confirmation definitely refuses the original close.
    harness.core.0.borrow_mut().core.inventory.close = Some(CloseInventory {
        controls: Vec::new(),
        boot: [99; 32],
        sessions: vec![],
    });
    assert_eq!(
        harness.core.finish(true, true).outcome,
        Outcome::StaleConfirmation
    );
    let survivor = cx.update(|window, cx| window.focused(cx));
    project_window(&harness, cx);
    assert_eq!(
        harness.manager.read_with(cx, |manager, cx| manager
            .active_tab_view()
            .read(cx)
            .pane_count()),
        2
    );
    // The close moved the keyboard to the survivor, and nobody moved it since, so the refusal
    // returns it to the Pane the person asked to close, whose takeover screen takes it.
    assert_eq!(local_view(&harness, cx), closed_view);
    assert_ne!(cx.update(|window, cx| window.focused(cx)), survivor);
    assert!(cx.update(|window, cx| {
        harness
            .manager
            .read(cx)
            .active_tab_view()
            .read(cx)
            .holds_keyboard(window, cx)
    }));
    // The restored Pane retains its original local identity and layout, not a replacement Pane.
    assert!(
        cx.debug_bounds(format!("pane-surface-{}", closed_view.1.get()).leak())
            .is_some()
    );
}

#[gpui::test]
fn a_refused_pane_move_restores_the_pane_where_it_was_and_opens_it_again(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, point, px};

    let (harness, cx) = window_harness(cx);
    click("pane-split-down-1", cx);
    harness.core.finish(true, true);
    project_window(&harness, cx);
    let handle = cx.debug_bounds("split-resize-1-hitbox").unwrap().center();
    cx.simulate_mouse_move(handle, None, Modifiers::none());
    cx.simulate_mouse_down(handle, MouseButton::Left, Modifiers::none());
    let resized = handle + point(px(0.0), px(80.0));
    cx.simulate_mouse_move(resized, Some(MouseButton::Left), Modifiers::none());
    cx.simulate_mouse_up(resized, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    let signature = |cx: &mut VisualTestContext| {
        harness.manager.read_with(cx, |manager, cx| {
            manager.active_tab_view().read(cx).layout_signature()
        })
    };
    let before = signature(cx);
    assert!(
        !before.contains(":0.5("),
        "the Split left its default ratio: {before}"
    );
    let moved = harness.core.inventory().workspaces[0].tabs[0].panes[1].id;
    let opens = harness.panes.opens(moved);

    let caption = cx.debug_bounds("pane-caption-2-focused").unwrap();
    let bar = cx.debug_bounds("tab-bar").unwrap().center();
    let press = point(caption.left() + px(24.0), caption.center().y);
    cx.simulate_mouse_move(press, None, Modifiers::none());
    cx.simulate_mouse_down(press, MouseButton::Left, Modifiers::none());
    for position in [bar, bar + point(px(1.0), px(0.0))] {
        cx.simulate_mouse_move(position, Some(MouseButton::Left), Modifiers::none());
        cx.run_until_parked();
    }
    cx.simulate_mouse_up(bar, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    let pending = harness.manager.read_with(cx, |manager, cx| {
        (
            manager.tab_ids().len(),
            manager.active_tab_view().read(cx).pane_count(),
        )
    });
    harness.core.reject();
    project_window(&harness, cx);

    assert_eq!(
        (
            pending,
            harness
                .manager
                .read_with(cx, |manager, _| manager.tab_ids().len()),
            signature(cx),
            cx.debug_bounds("pane-surface-2").is_some(),
            harness.panes.opens(moved) > opens + 1,
        ),
        ((2, 1), 1, before, true, true),
        "the refused move restores the same Pane in its place and opens it again, because the \
         new Tab's presentation fenced the old one"
    );
}

#[gpui::test]
fn a_refused_move_of_a_split_accepted_meanwhile_restores_the_same_pane(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, point, px};

    let (harness, cx) = window_harness(cx);
    click("pane-split-down-1", cx);
    let signature = |cx: &mut VisualTestContext| {
        harness.manager.read_with(cx, |manager, cx| {
            manager.active_tab_view().read(cx).layout_signature()
        })
    };
    let before = signature(cx);
    let caption = cx.debug_bounds("pane-caption-2-focused").unwrap();
    let empty = cx.debug_bounds("create-tab-area").unwrap().center() + point(px(60.0), px(0.0));
    let press = point(caption.left() + px(24.0), caption.center().y);
    cx.simulate_mouse_move(press, None, Modifiers::none());
    cx.simulate_mouse_down(press, MouseButton::Left, Modifiers::none());
    for position in [empty, empty + point(px(1.0), px(0.0))] {
        cx.simulate_mouse_move(position, Some(MouseButton::Left), Modifiers::none());
        cx.run_until_parked();
    }
    cx.simulate_mouse_up(empty, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();

    // The split settles first, so the pending move now names the Pane's server identity.
    harness.core.finish(true, true);
    project_window(&harness, cx);
    harness.core.reject();
    project_window(&harness, cx);

    assert_eq!(
        (
            harness
                .manager
                .read_with(cx, |manager, _| manager.tab_ids().len()),
            signature(cx),
        ),
        (1, before),
        "the refused move returns the same local Pane to its place"
    );
}

#[gpui::test]
fn a_refused_tab_merge_restores_the_tab_and_opens_its_pane_again(cx: &mut TestAppContext) {
    use gpui::{Modifiers, MouseButton, point, px};

    let (harness, cx) = window_harness(cx);
    click("create-tab-button", cx);
    harness.core.finish(true, true);
    project_window(&harness, cx);
    let merged = harness.core.inventory().workspaces[0].tabs[0].root_pane;
    let opens = harness.panes.opens(merged);
    let tab = cx.debug_bounds("tab-item-1-inactive").unwrap();
    let pane = cx.debug_bounds("pane-surface-1").unwrap();
    let left_edge = point(pane.left() + pane.size.width * 0.1, pane.center().y);

    cx.simulate_mouse_move(tab.center(), None, Modifiers::none());
    cx.simulate_mouse_down(tab.center(), MouseButton::Left, Modifiers::none());
    for position in [
        tab.center() + point(px(8.0), px(0.0)),
        left_edge,
        left_edge + point(px(1.0), px(0.0)),
    ] {
        cx.simulate_mouse_move(position, Some(MouseButton::Left), Modifiers::none());
        cx.run_until_parked();
    }
    cx.simulate_mouse_up(left_edge, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    let counts = |cx: &mut VisualTestContext| {
        harness.manager.read_with(cx, |manager, cx| {
            (
                manager.tab_ids().len(),
                manager.active_tab_view().read(cx).pane_count(),
            )
        })
    };
    let pending = counts(cx);
    harness.core.reject();
    project_window(&harness, cx);

    assert_eq!(
        (pending, counts(cx), harness.panes.opens(merged) > opens + 1),
        ((1, 2), (2, 1), true),
        "the refused merge returns Tab 1, whose Pane opens again because Tab 2 fenced it"
    );
}

#[test]
fn optimistic_workspace_close_keeps_its_host_through_a_lost_ack() {
    let core = DelayedCore::new();
    let (_, mut model) = model(&core);
    let workspace = core.inventory().workspaces[0].id;
    let target = spaceterm_core::hierarchy::CloseTarget::KillWorkspace { workspace };
    let approval = model.close_approval(target).unwrap();
    assert_eq!(
        model.close(
            approval,
            crate::close_confirmation::CloseTarget::KillWorkspace(first_workspace_id()),
            CloseConsent::Confirmed,
        ),
        WorkspaceSubmission::Submitted
    );
    assert!(model.optimistically_closing(first_workspace_id()));
    assert!(model.poll().inventory.unwrap().workspaces.is_empty());
    core.finish(false, true);
    model.poll();
    assert!(model.latest_inventory().unwrap().workspaces.is_empty());
    assert!(
        model.optimistically_closing(first_workspace_id()),
        "published deletion does not retire an unacknowledged Original Operation"
    );
    core.connected(false);
    model.poll();
    assert!(model.optimistically_closing(first_workspace_id()));
    core.connected(true);
    core.finish(true, true);
    model.poll();
    assert!(!model.optimistically_closing(first_workspace_id()));
}

#[gpui::test]
fn a_committed_original_keeps_resolving_without_a_workspace_window(cx: &mut TestAppContext) {
    let core = DelayedCore::new();
    let (source, mut model) = model(&core);
    let workspace = core.inventory().workspaces[0].id;
    let approval = model
        .close_approval(spaceterm_core::hierarchy::CloseTarget::KillWorkspace { workspace })
        .unwrap();
    model.close(
        approval,
        crate::close_confirmation::CloseTarget::KillWorkspace(first_workspace_id()),
        CloseConsent::Confirmed,
    );
    core.finish(false, true);
    model.poll();
    cx.update(|cx| source.retain_until_settled(cx));
    let retained = Rc::downgrade(&core);
    drop(model);
    drop(source);
    drop(core);
    cx.run_until_parked();
    let original = retained
        .upgrade()
        .expect("the unacknowledged Original Operation stays owned");
    assert_eq!(original.dispatched().len(), 1);
    original.finish(true, true);
    drop(original);
    cx.run_until_parked();
    assert!(
        retained.upgrade().is_none(),
        "settlement releases the background owner"
    );
}

#[gpui::test]
fn successive_refused_tab_closes_restore_the_original_order(cx: &mut TestAppContext) {
    let (harness, cx) = window_harness(cx);
    for _ in 0..3 {
        click("create-tab-button", cx);
        harness.core.finish(true, true);
        project_window(&harness, cx);
    }
    let original = harness
        .manager
        .read_with(cx, |manager, _| manager.tab_ids());
    let inventory = harness.core.inventory();
    let workspace = &inventory.workspaces[0];
    for index in [1, 2] {
        let approval = harness
            .model
            .borrow()
            .close_approval(spaceterm_core::hierarchy::CloseTarget::Tab {
                workspace: workspace.id,
                tab: workspace.tabs[index].id,
            })
            .unwrap();
        assert_eq!(
            harness.model.borrow_mut().close(
                approval,
                crate::close_confirmation::CloseTarget::Tab {
                    workspace_id: first_workspace_id(),
                    tab_id: original[index],
                },
                CloseConsent::Confirmed,
            ),
            WorkspaceSubmission::Submitted
        );
        project_window(&harness, cx);
    }
    for _ in 0..2 {
        harness.core.0.borrow_mut().core.inventory.close = Some(CloseInventory {
            controls: Vec::new(),
            boot: [99; 32],
            sessions: vec![],
        });
        assert_eq!(
            harness.core.finish(true, true).outcome,
            Outcome::StaleConfirmation
        );
        project_window(&harness, cx);
    }
    assert_eq!(
        harness
            .manager
            .read_with(cx, |manager, _| manager.tab_ids()),
        original
    );
}

/// A close waiting for SpaceTerm Core's answer that returns to an opener scrolled out of view at
/// the other end of a full strip brings the opener into view.
#[gpui::test]
fn an_awaited_close_returning_to_an_offscreen_opener_scrolls_it_into_view(cx: &mut TestAppContext) {
    let (harness, cx) = window_harness(cx);
    for _ in 0..20 {
        click("create-tab-button", cx);
        harness.core.finish(true, true);
        project_window(&harness, cx);
    }
    cx.dispatch_action(crate::ui::ActivateTab1);
    cx.run_until_parked();
    click("create-tab-button", cx);
    harness.core.finish(true, true);
    project_window(&harness, cx);
    let opened = local_view(&harness, cx).0;
    assert!(
        cx.debug_bounds("tab-item-1-inactive").unwrap().right()
            <= cx.debug_bounds("tab-items").unwrap().left(),
        "the new Tab at the end scrolls the opener out of view"
    );

    close_own_tab(&harness, opened, cx);
    project_window(&harness, cx);

    let strip = cx.debug_bounds("tab-items").unwrap();
    let opener = cx.debug_bounds("tab-item-1-active").unwrap();
    assert!(
        opener.left() >= strip.left() && opener.right() <= strip.right(),
        "the opener {opener:?} must be in view in {strip:?}"
    );
}

/// When the same reconciliation carries an awaited close that returns to an opener and another
/// client's move of that opener, the opener comes into view where the move puts it.
#[gpui::test]
fn an_awaited_close_returning_to_an_opener_moved_in_the_same_change_scrolls_to_its_new_place(
    cx: &mut TestAppContext,
) {
    let (harness, cx) = window_harness(cx);
    harness.core.share_tab_order();
    project_window(&harness, cx);
    for _ in 0..20 {
        click("create-tab-button", cx);
        harness.core.finish(true, true);
        project_window(&harness, cx);
    }
    cx.dispatch_action(crate::ui::ActivateTab1);
    cx.run_until_parked();
    let opener = harness.core.inventory().workspaces[0].tabs[0].id;
    click("create-tab-button", cx);
    harness.core.finish(true, true);
    project_window(&harness, cx);
    let opened = local_view(&harness, cx).0;

    close_own_tab(&harness, opened, cx);
    harness.core.move_tab_elsewhere(opener, 18);
    project_window(&harness, cx);

    let order = harness
        .manager
        .read_with(cx, |manager, _| manager.tab_ids());
    assert_eq!(order.iter().position(|id| *id == TabId::new(1)), Some(18));
    let strip = cx.debug_bounds("tab-items").unwrap();
    let returned = cx.debug_bounds("tab-item-1-active").unwrap();
    assert!(
        returned.left() >= strip.left() && returned.right() <= strip.right(),
        "the opener {returned:?} must be in view in {strip:?}"
    );
}

#[gpui::test]
fn optimistic_tab_close_ack_keeps_later_find_focus(cx: &mut TestAppContext) {
    let (harness, cx) = window_harness(cx);
    click("create-tab-button", cx);
    harness.core.finish(true, true);
    project_window(&harness, cx);
    let closed = local_view(&harness, cx);
    let inventory = harness.core.inventory();
    let workspace = &inventory.workspaces[0];
    let tab = workspace.tabs.last().unwrap();
    let doomed_pane = tab.root_pane;
    let target = spaceterm_core::hierarchy::CloseTarget::Tab {
        workspace: workspace.id,
        tab: tab.id,
    };
    let approval = harness.model.borrow().close_approval(target).unwrap();
    assert_eq!(
        harness.model.borrow_mut().close(
            approval,
            crate::close_confirmation::CloseTarget::Tab {
                workspace_id: first_workspace_id(),
                tab_id: closed.0,
            },
            CloseConsent::Confirmed,
        ),
        WorkspaceSubmission::Submitted
    );
    project_window(&harness, cx);
    assert_eq!(
        harness
            .manager
            .read_with(cx, |manager, _| manager.tab_ids().len()),
        1
    );
    assert!(
        cx.debug_bounds(format!("tab-identity-{}", closed.0.get()).leak())
            .is_none()
    );

    cx.dispatch_action(crate::ui::OpenTerminalFind);
    cx.run_until_parked();
    assert!(cx.debug_bounds("terminal-find-input").is_some());
    let find_focus = cx.update(|window, cx| window.focused(cx));
    harness
        .panes
        .pane(doomed_pane)
        .set(CorePaneStatus::TakeoverReconnecting);
    cx.run_until_parked();
    assert!(cx.debug_bounds("pane-takeover-1").is_none());
    assert!(cx.debug_bounds("pane-notice-1").is_none());
    assert!(matches!(
        harness.core.finish(true, true).outcome,
        Outcome::Accepted { .. }
    ));
    project_window(&harness, cx);
    assert_eq!(cx.update(|window, cx| window.focused(cx)), find_focus);
    assert!(cx.debug_bounds("terminal-find-input").is_some());
    assert_eq!(
        harness
            .manager
            .read_with(cx, |manager, _| manager.tab_ids().len()),
        1
    );
}

/// Closing the Active Tab onto a Pane whose shell already runs opens that Pane as a local close
/// does. Its Terminal Session stays the one it had, and the keyboard reaches its terminal.
#[gpui::test]
fn closing_the_active_tab_onto_a_running_pane_keeps_its_session_and_keyboard(
    cx: &mut TestAppContext,
) {
    let (harness, cx) = window_harness(cx);
    let survivor_id = harness.core.inventory().workspaces[0].tabs[0].root_pane;
    let survivor = harness.panes.pane(survivor_id);
    survivor.reconnect();
    let survivor_view = local_view(&harness, cx);
    click("create-tab-button", cx);
    harness.core.finish(true, true);
    project_window(&harness, cx);
    cx.run_until_parked();
    let opened = harness.panes.opened().len();
    close_own_tab(&harness, local_view(&harness, cx).0, cx);
    project_window(&harness, cx);

    assert_eq!(
        local_view(&harness, cx),
        survivor_view,
        "the survivor becomes the Active Tab"
    );
    assert!(
        cx.update(|window, cx| harness
            .manager
            .read(cx)
            .focused_terminal_has_input_focus(window, cx)),
        "the keyboard reaches the survivor's terminal"
    );
    assert_eq!(
        harness.panes.opened().len(),
        opened,
        "no Pane subscribes again"
    );
    assert!(
        std::sync::Arc::ptr_eq(&harness.panes.pane(survivor_id), &survivor),
        "the survivor keeps the connection to its running Terminal Session"
    );
    assert_eq!(
        survivor.restored_starts(),
        0,
        "nothing starts a fresh shell"
    );
    assert_eq!(survivor.take_overs(), 0, "nothing takes the Pane over");
}

/// The server can publish its answer to this client's close before the window reconciles the
/// close. The dormant Tab that takes the closed Tab's place still opens, once.
#[gpui::test]
fn an_answer_published_before_the_close_reconciles_still_opens_the_successor_once(
    cx: &mut TestAppContext,
) {
    let (harness, cx) = window_harness(cx);
    let successor_view = local_view(&harness, cx);
    let successor = harness
        .panes
        .pane(harness.core.inventory().workspaces[0].tabs[0].root_pane);
    successor.set(CorePaneStatus::Restored);
    click("create-tab-button", cx);
    harness.core.finish(true, true);
    project_window(&harness, cx);
    let before = successor.selections();

    close_own_tab(&harness, local_view(&harness, cx).0, cx);
    assert!(matches!(
        harness.core.finish(true, true).outcome,
        Outcome::Accepted { .. }
    ));
    project_window(&harness, cx);

    assert_eq!(local_view(&harness, cx), successor_view);
    assert_eq!(
        successor.selections(),
        before + 1,
        "the person's close opens the Tab that takes its place"
    );
    project_window(&harness, cx);
    assert_eq!(
        successor.selections(),
        before + 1,
        "a later reconciliation selects nothing more"
    );
}

/// This client closes an inactive Tab while another client removes the Active Tab. The Tab that
/// takes the Active Tab's place follows another client's change, so nothing selects its Pane.
#[gpui::test]
fn another_clients_removal_of_the_active_tab_beside_an_own_close_selects_nothing(
    cx: &mut TestAppContext,
) {
    let (harness, cx) = window_harness(cx);
    let own_target = local_view(&harness, cx).0;
    for _ in 0..2 {
        click("create-tab-button", cx);
        harness.core.finish(true, true);
        project_window(&harness, cx);
    }
    cx.dispatch_action(crate::ui::PreviousTab);
    cx.run_until_parked();
    let removed = local_view(&harness, cx).0;
    let removed_machine = harness
        .manager
        .read_with(cx, |manager, _| manager.core_tab(removed))
        .unwrap();
    let successor = harness
        .panes
        .pane(harness.core.inventory().workspaces[0].tabs[2].root_pane);
    let before = successor.selections();

    close_own_tab(&harness, own_target, cx);
    harness.core.remove_tab_elsewhere(removed_machine);
    project_window(&harness, cx);

    assert_ne!(local_view(&harness, cx).0, removed);
    assert_eq!(
        successor.selections(),
        before,
        "another client's removal asks the server for no Pane here"
    );
}

#[test]
fn optimistic_field_presentation_never_renews_an_unseen_conflicting_version() {
    let core = DelayedCore::new();
    let (_, mut model) = model(&core);
    let local = first_workspace_id();
    let workspace = core.inventory().workspaces[0].id;
    model.rename(local, "First draft".into(), Some(0));
    core.rename_elsewhere(workspace, "Their name");
    let projection = model.poll().inventory.unwrap();
    assert_eq!(projection.workspaces[0].name, "First draft");
    assert_eq!(
        projection.workspaces[0].name_version, 0,
        "an optimistic value still carries the version its editor actually observed"
    );
    model.register(local, WorkspaceFacts::from_core(&projection.workspaces[0]));
    let observed = model.facts(local).unwrap().name_version;
    model.rename(local, "Later draft".into(), Some(observed));
    assert_eq!(core.finish(true, true).outcome, Outcome::Conflict);
    model.poll();
    assert_eq!(core.finish(true, true).outcome, Outcome::Conflict);
    model.poll();
    assert_eq!(core.inventory().workspaces[0].name, "Their name");
    for draft in ["First draft", "Later draft"] {
        let conflict = model.take_conflict().unwrap();
        assert_eq!(conflict.draft, WorkspaceDraft::Name(draft.into()));
        assert_eq!(conflict.authoritative.as_ref(), "Their name");
    }
    assert!(model.take_conflict().is_none());
}

/// The person opens a Tab and splits it, and asks for another Tab after the server answered the
/// first but before this window polled that answer. The second request presents the first Tab's
/// confirmed Pane at once, while the account-local opener's attachment catalog does not list it
/// yet and opens no subscription. That Pane still binds to its server identity once it can, and
/// starts its shell, so a rapid burst never leaves a Pane without a shell.
#[gpui::test]
fn a_confirmed_tab_whose_subscription_could_not_open_yet_still_binds_and_starts(
    cx: &mut TestAppContext,
) {
    confirmed_panes_bind_once_their_subscriptions_open(false, cx);
}

/// [`a_confirmed_tab_whose_subscription_could_not_open_yet_still_binds_and_starts`], for New Tab
/// then Split Right.
#[gpui::test]
fn a_confirmed_split_whose_subscription_could_not_open_yet_still_binds_and_starts(
    cx: &mut TestAppContext,
) {
    confirmed_panes_bind_once_their_subscriptions_open(true, cx);
}

fn confirmed_panes_bind_once_their_subscriptions_open(split: bool, cx: &mut TestAppContext) {
    {
        let (harness, cx) = window_harness(cx);
        cx.dispatch_action(crate::ui::NewTab);
        if split {
            cx.dispatch_action(crate::ui::SplitRight);
        }
        harness.core.finish(true, true);
        let created = harness.core.inventory().workspaces[0]
            .tabs
            .last()
            .unwrap()
            .root_pane;
        harness.panes.refuse(created);
        // The next request presents what the server answered before any poll.
        cx.dispatch_action(crate::ui::NewTab);
        if split {
            cx.dispatch_action(crate::ui::SplitRight);
        }
        cx.run_until_parked();
        harness.panes.allow(created);
        for _ in 0..8 {
            project_window(&harness, cx);
            if harness.core.0.borrow().original.is_some() {
                harness.core.finish(true, true);
            }
        }
        let inventory = harness.core.inventory();
        let panes: Vec<Id> = inventory.workspaces[0].tabs[1..]
            .iter()
            .flat_map(|tab| tab.panes.iter().map(|pane| pane.id))
            .collect();
        assert_eq!(panes.len(), if split { 4 } else { 2 });
        for pane in panes {
            assert!(
                harness.panes.was_opened(pane),
                "split={split}: every confirmed Pane gets its subscription"
            );
            assert_eq!(
                harness.panes.pane(pane).created_starts(),
                1,
                "split={split}: every created Pane starts its shell once"
            );
        }
    }
}

#[test]
fn a_tab_created_beside_a_provisional_tab_waits_for_it_and_follows_its_answer() {
    use spaceterm_core::hierarchy::{CreateControl, TabPosition};
    for accepted in [true, false] {
        let core = DelayedCore::new();
        let (source, mut model) = model(&core);
        let inventory = core.inventory();
        let workspace = inventory.workspaces[0].id;
        let root_pane = inventory.workspaces[0].tabs[0].root_pane;
        // A source Pane SpaceTerm Core does not have refuses the first creation.
        let first_source = if accepted { root_pane } else { [99; 32] };
        source.submit(Mutation::CreateTab {
            workspace,
            source: Some(first_source),
            position: None,
            control: CreateControl::Creator,
        });
        let provisional = source.presentation_inventory().unwrap().workspaces[0].tabs[1].id;
        source.submit(Mutation::CreateTab {
            workspace,
            source: Some(root_pane),
            position: Some(TabPosition::After(provisional)),
            control: CreateControl::Creator,
        });
        let rename = Mutation::RenameWorkspace {
            workspace,
            version: 0,
            name: "Later".into(),
        };
        source.submit(rename.clone());
        assert_eq!(
            core.dispatched().len(),
            1,
            "the creation beside a provisional Tab waits for that Tab's answer"
        );

        let first = core.finish(true, true);
        model.poll();
        if accepted {
            let Outcome::Accepted { target } = first.outcome else {
                panic!("the first Tab is created");
            };
            assert!(
                matches!(
                    core.dispatched().last(),
                    Some(Mutation::CreateTab { position: Some(TabPosition::After(anchor)), .. })
                        if *anchor == target
                ),
                "the dependent creation names the Tab SpaceTerm Core created"
            );
            let Outcome::Accepted { target: second } = core.finish(true, true).outcome else {
                panic!("the second Tab is created beside the first");
            };
            model.poll();
            let order = core.inventory().workspaces[0]
                .tabs
                .iter()
                .map(|tab| tab.id)
                .collect::<Vec<_>>();
            assert_eq!(order[1..], [target, second]);
        } else {
            assert_eq!(first.outcome, Outcome::Missing);
            assert_eq!(
                core.dispatched().last(),
                Some(&rename),
                "the refused anchor drops its dependent creation and later work proceeds"
            );
            assert_eq!(core.dispatched().len(), 2);
        }
    }
}
