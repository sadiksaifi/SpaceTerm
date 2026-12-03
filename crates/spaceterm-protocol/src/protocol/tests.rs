//! Golden vectors pin the wire bytes. Round trips cover every operation and every reused payload
//! type, including optional fields in both states, because postcard has no field names.
use super::frame::{
    Assembler, DecodeError, FrameReader, Kind, encode_client, encode_core, encode_inventory,
};
use super::screen::{
    Cells, Cursor, CursorPosition, Geometry, History, Row, Run, ScrollShift, Style,
    StyleDefinition, StyleRef,
};
use super::*;
use crate::hierarchy;
use crate::pane::{self, AttachmentClaim, FocusTarget, PaneSize, PaneTarget, directories};
use std::path::PathBuf;

fn client_bytes(message: &ClientMessage) -> Vec<u8> {
    let wire = encode_client(message).unwrap();
    assert_eq!(wire.frames.len(), 1);
    wire.frames.into_iter().next().unwrap()
}

fn core_bytes(message: &CoreMessage) -> Vec<u8> {
    let wire = encode_core(message).unwrap();
    assert_eq!(wire.frames.len(), 1);
    wire.frames.into_iter().next().unwrap()
}

fn client_round_trip(message: ClientMessage) {
    let wire = encode_client(&message).unwrap();
    let mut assembler = Assembler::default();
    let mut decoded = None;
    for frame in &wire.frames {
        assert!(decoded.is_none());
        decoded = assembler.client(RawFrame::parse(frame).unwrap()).unwrap();
    }
    assert_eq!(encode_client(&decoded.unwrap()).unwrap(), wire);
}

fn core_round_trip(message: CoreMessage) {
    let wire = encode_core(&message).unwrap();
    let mut assembler = Assembler::default();
    let mut decoded = None;
    for frame in &wire.frames {
        assert!(decoded.is_none());
        decoded = assembler.core(RawFrame::parse(frame).unwrap()).unwrap();
    }
    assert_eq!(encode_core(&decoded.unwrap()).unwrap(), wire);
}

fn request(operation: Operation) -> ClientMessage {
    ClientMessage::Request(Box::new(Request {
        id: RequestId(7),
        operation,
    }))
}

fn reply(body: ReplyBody) -> CoreMessage {
    CoreMessage::Reply(Box::new(Reply {
        id: RequestId(7),
        result: Ok(body),
    }))
}

fn size() -> PaneSize {
    PaneSize {
        columns: 80,
        rows: 24,
        cell_width: 8,
        cell_height: 16,
    }
}

fn update() -> ScreenUpdate {
    ScreenUpdate {
        cursor: Cursor {
            position: Some(CursorPosition {
                column: 3,
                row: 0,
                width: 1,
            }),
            visible: true,
            blinking: false,
            shape: 0,
        },
        history: History {
            epoch: 1,
            oldest: 0,
            total: 0,
        },
        shift: Some(ScrollShift {
            top: 0,
            bottom: 24,
            lines: 1,
        }),
        styles: vec![StyleDefinition {
            id: 1,
            style: Style {
                foreground: pane::Color::Palette(1),
                background: pane::Color::Default,
                underline_color: pane::Color::Default,
                flags: 1,
                underline: 0,
            },
        }],
        rows: vec![Row {
            index: 23,
            wrapped: false,
            runs: vec![Run {
                style: StyleRef::Id(1),
                link: None,
                text: "$ ".into(),
                cells: Cells::Narrow,
            }],
        }],
        ..ScreenUpdate::default()
    }
}

#[test]
fn golden_client_vectors() {
    assert_eq!(
        client_bytes(&ClientMessage::Ping(Ping { nonce: 1 })),
        [0, 0, 0, 2, 0x08, 1]
    );
    assert_eq!(
        client_bytes(&ClientMessage::FrameAck(FrameAck {
            channel: Channel(3),
            frame: 300,
        })),
        [0, 0, 0, 4, 0x03, 3, 0xac, 0x02]
    );
    assert_eq!(
        client_bytes(&ClientMessage::AccessibilityAck(AccessibilityAck {
            channel: Channel(3),
            demand_generation: 2,
            revision: 300,
        })),
        [0, 0, 0, 5, 0x0a, 3, 2, 0xac, 0x02]
    );
    assert_eq!(
        client_bytes(&request(Operation::AccessibilityDemand {
            channel: Channel(2),
            demand: pane::accessibility::Demand::Start { generation: 300 },
        })),
        [0, 0, 0, 7, 0x01, 7, 11, 2, 0, 0xac, 0x02]
    );
    assert_eq!(
        client_bytes(&request(Operation::AccessibilityDemand {
            channel: Channel(2),
            demand: pane::accessibility::Demand::End,
        })),
        [0, 0, 0, 5, 0x01, 7, 11, 2, 1]
    );
    assert_eq!(
        client_bytes(&request(Operation::Release {
            channel: Channel(2)
        })),
        [0, 0, 0, 4, 0x01, 7, 2, 2]
    );
    assert_eq!(
        client_bytes(&ClientMessage::Input(Input {
            channel: Channel(1),
            serial: 1,
            generation: 2,
            events: vec![
                InputEvent::Focus(FocusTarget::Terminal),
                InputEvent::CopyOrForward { modifiers: 1 },
            ],
        })),
        [0, 0, 0, 9, 0x02, 1, 1, 2, 2, 0, 2, 6, 1]
    );
    assert_eq!(
        client_bytes(&ClientMessage::View(View {
            channel: Channel(1),
            visible: true,
            max_hz: 120,
        })),
        [0, 0, 0, 4, 0x04, 1, 1, 120]
    );
}

#[test]
fn golden_core_vectors() {
    assert_eq!(
        core_bytes(&reply(ReplyBody::Done)),
        [0, 0, 0, 4, 0x41, 7, 0, 0]
    );
    assert_eq!(
        core_bytes(&CoreMessage::Reply(Box::new(Reply {
            id: RequestId(7),
            result: Err(Refusal::Stale),
        }))),
        [0, 0, 0, 4, 0x41, 7, 1, 2]
    );
    assert_eq!(
        core_bytes(&CoreMessage::Goodbye(Fatal::Stopping)),
        [0, 0, 0, 2, 0x48, 4]
    );
    assert_eq!(
        core_bytes(&CoreMessage::Frame(Box::new(Frame {
            channel: Channel(1),
            frame: 2,
            base: Some(1),
            input: 5,
            update: update(),
        }))),
        [
            0, 0, 0, 46, 0x43, // header
            1, 2, 1, 1, 5, // channel, frame, base, input
            1, 3, 0, 1, 1, 0, 0, // cursor
            1, 0, 0, // history
            0, 0, 0, // geometry, modes, colors
            1, 0, 24, 2, // shift
            1, 1, 1, 1, 0, 0, 1, 0, // one style definition
            0, // links
            1, 23, 0, 1, 1, 1, 0, 2, b'$', b' ', 0, // one row with one run in style id 1
            0, 0, 0, // graphics, accessibility, generation
        ]
    );
    assert_eq!(
        core_bytes(&CoreMessage::Accessibility(Box::new(
            AccessibilityMessage {
                channel: Channel(1),
                update: accessibility_tail(),
            }
        ))),
        [
            0, 0, 0, 18, 0x49, // header
            1,    // channel
            1, 5, 1, 4, 0, 2, // demand generation, revision, base, screen, screen generation
            0, 0, // splices, rows
            1, 0, 24, 1, 23, 3, 0, // tail: visible lines, cursor, no Selection
            0, // no origin
        ]
    );
    let mut update = accessibility_tail();
    update.tail.as_mut().unwrap().origin = Some(pane::accessibility::Origin {
        epoch: 300,
        first: 16_384,
    });
    assert_eq!(
        core_bytes(&CoreMessage::Accessibility(Box::new(
            AccessibilityMessage {
                channel: Channel(1),
                update,
            }
        ))),
        [
            0, 0, 0, 23, 0x49, // header
            1,    // channel
            1, 5, 1, 4, 0, 2, // demand generation, revision, base, screen, screen generation
            0, 0, // splices, rows
            1, 0, 24, 1, 23, 3, 0, // tail: visible lines, cursor, no Selection
            1, 0xac, 0x02, 0x80, 0x80, 0x01, // origin: Some, epoch 300, first 16,384
        ]
    );
}

/// A cursor-only revision: no splices and no rows.
fn accessibility_tail() -> pane::accessibility::Update {
    pane::accessibility::Update {
        header: pane::accessibility::Header {
            demand_generation: 1,
            revision: 5,
            base: Some(4),
            screen: pane::accessibility::Screen::Primary,
            screen_generation: 2,
        },
        splices: Vec::new(),
        rows: Vec::new(),
        tail: Some(pane::accessibility::Tail {
            visible_lines: 0..24,
            cursor: Some(pane::accessibility::Point {
                line: 23,
                column: 3,
            }),
            selection: None,
            origin: None,
        }),
    }
}

#[test]
fn every_operation_round_trips() {
    let attachment = crate::attachments::Attachment {
        workspace: [1; 32],
        generation: 2,
    };
    let target = directories::Target {
        boot: [3; 32],
        pane: [4; 32],
        original: PathBuf::from("/home/a"),
    };
    let claims = [
        AttachmentClaim::Select { explicit: true },
        AttachmentClaim::Start { core: [5; 32] },
        AttachmentClaim::Prepare { core: [5; 32] },
        AttachmentClaim::Repair {
            target: target.clone(),
            replacement: Some(PathBuf::from("/tmp")),
        },
        AttachmentClaim::Repair {
            target,
            replacement: None,
        },
        AttachmentClaim::TakeOver {
            target: PaneTarget {
                core: [6; 32],
                session: [7; 32],
            },
        },
    ];
    let style = pane::PresentationStyle {
        light: false,
        foreground: [1, 2, 3],
        background: [4, 5, 6],
        palette: [[7, 8, 9]; 16],
        cursor: [1, 1, 1],
        cursor_text: None,
        bold_as_bright: true,
    };
    let channel = Channel(9);
    let mut operations: Vec<Operation> = claims
        .into_iter()
        .map(|claim| {
            Operation::Claim(Claim {
                channel,
                attachment,
                pane: [8; 32],
                claim,
                size: Some(size()),
                style: Some(style.clone()),
            })
        })
        .collect();
    operations.extend([
        Operation::ReleaseAttachment { attachment },
        Operation::Release { channel },
        Operation::Close { channel },
        Operation::ClearScrollback { channel },
        Operation::Style {
            channel,
            style: style.clone(),
        },
        Operation::Mutate {
            sequence: 3,
            mutation: hierarchy::Mutation::Close {
                target: hierarchy::CloseTarget::Pane {
                    workspace: [1; 32],
                    tab: [2; 32],
                    pane: [3; 32],
                },
                confirmation: hierarchy::CloseConfirmation {
                    boot: [4; 32],
                    panes: vec![hierarchy::ConfirmedPane {
                        id: [3; 32],
                        session: None,
                    }],
                    removes_tab: true,
                    removes_workspace: false,
                    own_controls: None,
                },
            },
        },
        Operation::Mutate {
            sequence: 4,
            mutation: hierarchy::Mutation::EndAllSessions {
                confirmation: inventory().close.unwrap(),
            },
        },
        Operation::Mutate {
            sequence: 5,
            mutation: hierarchy::Mutation::PinWorkspace {
                workspace: [1; 32],
                version: 2,
                directory: Some(PathBuf::from("/srv")),
            },
        },
        Operation::Resolve { sequence: 3 },
        Operation::ScrollbackPage {
            channel,
            epoch: 1,
            start: 1000,
            rows: limits::FIRST_PAGE_ROWS,
        },
        Operation::Graphics {
            channel,
            image: pane::graphics::ImageKey {
                image_id: 1,
                generation: 2,
            },
            offset: 4096,
        },
        Operation::AccessibilitySelection {
            channel,
            focus_generation: 2,
            selection: None,
        },
        Operation::AccessibilityDemand {
            channel,
            demand: pane::accessibility::Demand::Start {
                generation: u64::MAX,
            },
        },
        Operation::AccessibilityDemand {
            channel,
            demand: pane::accessibility::Demand::End,
        },
        Operation::DirectoryRead(directories::Operation::Match {
            path: PathBuf::from("/a"),
            candidates: vec![PathBuf::from("/a/b")],
        }),
        Operation::DirectoryCreate(directories::Creation {
            path: PathBuf::from("/a/new"),
        }),
        Operation::WorktreeRead(crate::worktree::Read::Location {
            root: PathBuf::from("/repo"),
            location: "../wt".into(),
        }),
        Operation::Direct(crate::direct::Management::Status),
        Operation::Direct(crate::direct::Management::Invite { advertise: None }),
        Operation::Shutdown,
    ]);
    for operation in operations {
        client_round_trip(request(operation));
    }
}

#[test]
fn every_client_message_round_trips() {
    let key = pane::Key {
        physical: 36,
        action: 1,
        logical: "Enter".into(),
        text: Some("\r".into()),
        unshifted: Some('\r'),
        modifiers: 0,
        consumed: 0,
        option_as_alt: false,
    };
    let pointer = pane::Pointer {
        screen_generation: 1,
        phase: pane::PointerPhase::Press,
        button: Some(pane::PointerButton::Left),
        x: 1.5,
        y: 2.5,
        modifiers: 0,
        shift_selection: false,
    };
    let wheel = pane::Wheel {
        screen_generation: 1,
        horizontal_steps: 0,
        vertical_steps: -3,
        phase: pane::WheelPhase::MomentumChanged,
        x: 0.0,
        y: 0.0,
        modifiers: 0,
        shift_selection: false,
    };
    client_round_trip(ClientMessage::Input(Input {
        channel: Channel(1),
        serial: 9,
        generation: 3,
        events: vec![
            InputEvent::Focus(FocusTarget::PasteConfirmation { id: 4 }),
            InputEvent::Key(key),
            InputEvent::Pointer(pointer),
            InputEvent::Wheel(wheel),
            InputEvent::Paste {
                text: "a\u{0}b".into(),
                last: true,
            },
            InputEvent::ResolvePaste {
                id: 4,
                confirm: false,
            },
            InputEvent::CopyOrForward { modifiers: 8 },
            InputEvent::Resize(size()),
        ],
    }));
    client_round_trip(ClientMessage::EffectDone(EffectDone {
        channel: Channel(1),
        generation: 2,
        effect: 3,
        completion: pane::effects::Completion::Text("clip".into()),
    }));
    client_round_trip(ClientMessage::AccessibilityAck(AccessibilityAck {
        channel: Channel(1),
        demand_generation: u64::MAX,
        revision: u64::MAX,
    }));
    client_round_trip(ClientMessage::Acknowledge(Acknowledge { sequence: 3 }));
    client_round_trip(ClientMessage::Cancel(Cancel { id: RequestId(2) }));
    client_round_trip(ClientMessage::Pong(Pong { nonce: u64::MAX }));
}

fn inventory() -> hierarchy::Inventory {
    use crate::repository::{
        DirectoryFacts, GitToolStatus, PinCheckState, Repository, RepositoryHead,
        RepositoryReadError, Snapshot,
    };
    let pane = |current: Option<PathBuf>| hierarchy::Pane {
        id: [3; 32],
        source: None,
        side: hierarchy::Side::Right,
        starting_directory: PathBuf::from("/home/a"),
        current_directory: current,
        repository_directory: None,
        presentation: None,
        observers: Default::default(),
        activity: None,
        confirmed_directory: Some(PathBuf::from("/home/a")),
        creator: Some([9; 32]),
    };
    hierarchy::Inventory {
        repositories: Some(Snapshot {
            boot: [1; 32],
            revision: 2,
            git: GitToolStatus::NotFound,
            directories: vec![DirectoryFacts {
                inside_git_directory: false,
                directory: PathBuf::from("/repo"),
                repository: Some(Repository {
                    root: PathBuf::from("/repo"),
                    head: RepositoryHead::Branch("main".into()),
                    commit: None,
                    upstream: None,
                    operation: None,
                    changes: Err(RepositoryReadError::Unavailable),
                    counting: None,
                    pull_request: None,
                }),
                worktrees: None,
                failure: None,
            }],
            pinned_worktrees: vec![],
            pin_check: PinCheckState::Checking,
        }),
        revision: 4,
        workspaces: vec![hierarchy::Workspace {
            id: [1; 32],
            name: "SpaceTerm".into(),
            name_version: 1,
            group: None,
            group_version: 0,
            pin_version: 0,
            pinned_directory: None,
            root_tab: [2; 32],
            tabs: vec![hierarchy::Tab {
                worktree_membership: hierarchy::WorktreeMembership::Following,
                worktree: Some(PathBuf::from("/repo")),
                worktree_repository: None,
                id: [2; 32],
                root_pane: [3; 32],
                panes: vec![pane(None), pane(Some(PathBuf::from("/tmp")))],
            }],
        }],
        close: Some(hierarchy::CloseInventory {
            boot: [5; 32],
            sessions: vec![hierarchy::ConfirmedPane {
                id: [3; 32],
                session: Some([6; 32]),
            }],
            controls: Vec::new(),
        }),
    }
}

/// A revision whose one directory is inside a Git directory, the fact work 1.1 added.
fn git_directory_revision() -> InventoryRevision {
    use crate::repository::{DirectoryFacts, GitToolStatus, PinCheckState, Snapshot};
    InventoryRevision {
        inventory: hierarchy::Inventory {
            repositories: Some(Snapshot {
                boot: [1; 32],
                revision: 2,
                git: GitToolStatus::NotFound,
                directories: vec![DirectoryFacts {
                    directory: PathBuf::from("/r"),
                    repository: None,
                    worktrees: None,
                    failure: None,
                    inside_git_directory: true,
                }],
                pinned_worktrees: vec![],
                pin_check: PinCheckState::Checking,
            }),
            revision: 4,
            workspaces: vec![],
            close: None,
        },
        next_sequence: 9,
    }
}

fn decoded_inventory(frames: &[Vec<u8>]) -> hierarchy::Inventory {
    let mut assembler = Assembler::default();
    let mut decoded = None;
    for frame in frames {
        assert!(decoded.is_none());
        decoded = assembler.core(RawFrame::parse(frame).unwrap()).unwrap();
    }
    let Some(CoreMessage::Inventory(revision)) = decoded else {
        panic!("not an inventory");
    };
    revision.inventory
}

/// Work 1.0 is what v0.11 Cores and clients speak, so its inventory keeps their bytes: no
/// `inside_git_directory` after each directory's failure (ADR 0035).
#[test]
fn work_1_0_reads_and_writes_the_inventory_without_the_git_directory_fact() {
    let wire = encode_inventory(
        git_directory_revision(),
        version::ProtocolVersion { major: 1, minor: 0 },
    )
    .unwrap();
    let mut body = vec![1];
    body.extend([1; 32]);
    body.extend([
        2, 3, // revision, git: NotFound
        1, 2, b'/', b'r', 0, 0, 0, // one directory: path, repository, worktrees, failure
        0, 1, // pinned worktrees, pin check: Checking
        4, 0, 0, 9, // revision, workspaces, close, next sequence
    ]);
    let mut frame = vec![0, 0, 0, 49, 0x45];
    frame.extend(&body);
    assert_eq!(wire.kind, Kind::Inventory);
    assert_eq!(wire.frames, [frame]);

    let mut expected = git_directory_revision().inventory;
    expected.repositories.as_mut().unwrap().directories[0].inside_git_directory = false;
    assert_eq!(decoded_inventory(&wire.frames), expected);
}

#[test]
fn work_1_1_carries_the_git_directory_fact_in_its_own_kind() {
    let wire = encode_inventory(
        git_directory_revision(),
        version::ProtocolVersion { major: 1, minor: 1 },
    )
    .unwrap();
    assert_eq!(wire.kind, Kind::GitDirectoryInventory);
    assert_eq!(wire.frames[0][4], 0x4b);
    assert_eq!(
        decoded_inventory(&wire.frames),
        git_directory_revision().inventory
    );
}

#[test]
fn work_1_6_activity_stays_with_its_pane_and_preserves_released_inventory_bytes() {
    use hierarchy::{CloseTarget, Foreground, PaneActivity};

    let mut revision = InventoryRevision {
        inventory: inventory(),
        next_sequence: 9,
    };
    let target = CloseTarget::Pane {
        workspace: [1; 32],
        tab: [2; 32],
        pane: [3; 32],
    };
    let work_1_5 = version::ProtocolVersion { major: 1, minor: 5 };
    let released = encode_inventory(revision.clone(), work_1_5).unwrap();
    revision.inventory.workspaces[0].tabs[0].panes[0].activity = Some(PaneActivity {
        session: Some([6; 32]),
        foreground: Foreground::Program,
        needs_close_review: true,
    });
    assert_eq!(
        encode_inventory(revision.clone(), work_1_5).unwrap(),
        released
    );
    assert_eq!(
        decoded_inventory(&released.frames).close_would_end_work(target),
        None
    );

    let active = encode_inventory(revision.clone(), version::WORK).unwrap();
    assert_eq!(active.kind, Kind::PaneActivityInventory);
    assert_eq!(
        active,
        encode_core(&CoreMessage::Inventory(Box::new(revision))).unwrap()
    );
    let mut inventory = decoded_inventory(&active.frames);
    assert_eq!(inventory.close_would_end_work(target), Some(true));
    assert_eq!(
        inventory.workspaces[0].tabs[0].panes[0]
            .activity
            .unwrap()
            .foreground,
        Foreground::Program
    );
    inventory.close.as_mut().unwrap().sessions[0].session = Some([7; 32]);
    assert_eq!(inventory.close_would_end_work(target), None);
}

/// Claim kinds keep the positions released work 1.3 encodes. Work 1.4 appends Prepare, so a
/// 1.3 Core reads a 1.4 client's Take Over and directory repair, and a 1.4 Core reads a 1.3
/// client's, exactly as before.
#[test]
fn claim_kinds_keep_their_work_1_3_positions() {
    let position = |claim: &AttachmentClaim| postcard::to_allocvec(claim).unwrap()[0];
    let target = directories::Target {
        boot: [3; 32],
        pane: [4; 32],
        original: PathBuf::from("/home/a"),
    };
    assert_eq!(position(&AttachmentClaim::Select { explicit: true }), 0);
    assert_eq!(position(&AttachmentClaim::Start { core: [5; 32] }), 1);
    assert_eq!(
        position(&AttachmentClaim::Repair {
            target,
            replacement: None
        }),
        2
    );
    let take_over = AttachmentClaim::TakeOver {
        target: PaneTarget {
            core: [6; 32],
            session: [7; 32],
        },
    };
    assert_eq!(position(&take_over), 3);
    assert_eq!(position(&AttachmentClaim::Prepare { core: [5; 32] }), 4);

    // A released 1.3 Take Over: its tag, then the target's two fixed arrays.
    let released: Vec<u8> = [3].into_iter().chain([6; 32]).chain([7; 32]).collect();
    assert_eq!(postcard::to_allocvec(&take_over).unwrap(), released);
    let read: AttachmentClaim = postcard::from_bytes(&released).unwrap();
    assert!(matches!(
        read,
        AttachmentClaim::TakeOver { target } if target.core == [6; 32] && target.session == [7; 32]
    ));
    // A released 1.3 Start.
    let start: Vec<u8> = [1].into_iter().chain([5; 32]).collect();
    assert!(matches!(
        postcard::from_bytes::<AttachmentClaim>(&start).unwrap(),
        AttachmentClaim::Start { core } if core == [5; 32]
    ));
}

/// Worktree errors keep their v0.11 positions, and work 1.0 reads the error 1.1 added as the
/// nearest one it has (ADR 0035).
#[test]
fn worktree_errors_keep_their_work_1_0_positions() {
    use crate::worktree::Error;
    let position = |error: Error| postcard::to_allocvec(&error).unwrap()[0];
    assert_eq!(position(Error::Changed), 4);
    assert_eq!(position(Error::Location), 5);
    assert_eq!(position(Error::Unavailable), 11);
    assert_eq!(position(Error::Interrupted), 12);
    assert_eq!(position(Error::ChangedAfterClosing), 14);
    let older = version::ProtocolVersion { major: 1, minor: 0 };
    assert_eq!(
        Error::ChangedAfterClosing.for_selected(older),
        Error::Changed
    );
    assert_eq!(
        Error::ChangedAfterClosing.for_selected(version::WORK),
        Error::ChangedAfterClosing
    );
    assert_eq!(Error::Location.for_selected(older), Error::Location);
}

#[test]
fn every_core_message_round_trips() {
    let restored = Restored {
        fresh: true,
        session_ended: None,
        recovery: None,
        directory_unavailable: false,
        core: [1; 32],
        workspace: [2; 32],
        tab: [3; 32],
        pane: [4; 32],
    };
    let takeover = Takeover {
        session_ended: None,
        target: PaneTarget {
            core: [1; 32],
            session: [2; 32],
        },
        controller: pane::control::Controller::Client {
            name: "Build Mac".into(),
            this_client: false,
        },
    };
    let lease = pane::Lease {
        core: [1; 32],
        session: [2; 32],
        control: [3; 32],
        connection: [4; 32],
    };
    let bodies = [
        ReplyBody::Claim(ClaimReply::Attached { lease }),
        ReplyBody::Claim(ClaimReply::Takeover(takeover.clone())),
        ReplyBody::Claim(ClaimReply::Restored(Box::new(restored))),
        ReplyBody::Outcome(hierarchy::RetainedOutcome {
            sequence: 3,
            mutation: hierarchy::Mutation::CreateTab {
                workspace: [1; 32],
                source: None,
                control: crate::hierarchy::CreateControl::Creator,
            },
            outcome: hierarchy::Outcome::Accepted { target: [2; 32] },
        }),
        ReplyBody::Page(Page {
            epoch: 1,
            start: 200,
            rows: update().rows,
            styles: update().styles,
            links: vec![super::screen::LinkDefinition {
                id: 0,
                link: pane::effects::Hyperlink::Url("https://example.com".into()),
            }],
        }),
        ReplyBody::Graphics(Ok(pane::graphics::Chunk {
            image: pane::graphics::ImageKey {
                image_id: 1,
                generation: 1,
            },
            offset: 0,
            bytes: vec![0xff; 300 * 1024],
        })),
        ReplyBody::Graphics(Err(pane::graphics::Error::Missing)),
        ReplyBody::Directory(Ok(directories::Value::Listing {
            names: vec!["src".into()],
            truncated: false,
        })),
        ReplyBody::Directory(Ok(directories::Value::Match { index: None })),
        ReplyBody::Worktree(Ok(crate::worktree::ReadReply::Settings(
            crate::worktree::Settings::default(),
        ))),
        ReplyBody::Worktree(Ok(crate::worktree::ReadReply::MachineFacts(
            crate::worktree::MachineFacts::new("penguin", "Linux", "6.1").unwrap(),
        ))),
        ReplyBody::Direct(Ok(crate::direct::ManagementReply::Invitation(
            "spaceterm://pair/x".into(),
        ))),
        ReplyBody::Direct(Err(crate::direct::DirectError::Revoked)),
        ReplyBody::Done,
    ];
    for body in bodies {
        core_round_trip(reply(body));
    }
    let events = [
        PaneEvent::Takeover(takeover),
        PaneEvent::Ended,
        PaneEvent::SessionEnded,
        PaneEvent::Failed,
        PaneEvent::DirectoryUnavailable,
        PaneEvent::Effect(pane::effects::Request {
            id: 1,
            generation: 2,
            remaining_ms: 3,
            effect: pane::effects::Effect::CommandFinished {
                exit_status: Some(-1),
                duration_ms: 5,
            },
        }),
        PaneEvent::Input {
            serial: 4,
            outcome: InputOutcome::Discarded(Refusal::Stale),
        },
        PaneEvent::Input {
            serial: 5,
            outcome: InputOutcome::Paste(pane::PasteOutcome::Rejected(
                pane::PasteRejection::TooLarge { limit: 1 },
            )),
        },
        PaneEvent::Line(pane::LineState {
            epoch: 7,
            mode: pane::LineMode {
                canonical: true,
                echo: false,
                signals: true,
                shell_foreground: false,
            },
        }),
    ];
    for event in events {
        core_round_trip(CoreMessage::Pane(PaneMessage {
            channel: Channel(2),
            event,
        }));
    }
    let mut keyframe = update();
    keyframe.shift = None;
    keyframe.geometry = Some(Geometry {
        columns: 80,
        rows: 24,
        cell_pixels: Some((8, 16)),
    });
    keyframe.modes = Some(super::screen::Modes::default());
    keyframe.colors = Some(super::screen::Colors {
        foreground: [1; 3],
        background: [2; 3],
        cursor: [3; 3],
        cursor_text: [4; 3],
        palette: vec![[5; 3]; 256],
        foreground_overridden: false,
        background_overridden: true,
        cursor_overridden: false,
        palette_overrides: [0, 1, 0, u64::MAX],
    });
    keyframe.graphics = Some(Err(pane::graphics::Error::Capacity));
    keyframe.rows[0].runs.push(Run {
        style: StyleRef::Default,
        link: Some(0),
        text: "界a".into(),
        cells: Cells::Explicit(vec![3, 0, 1]),
    });
    core_round_trip(CoreMessage::Frame(Box::new(Frame {
        channel: Channel(1),
        frame: 1,
        base: None,
        input: 0,
        update: keyframe,
    })));
    core_round_trip(CoreMessage::Inventory(Box::new(InventoryRevision {
        inventory: inventory(),
        next_sequence: 9,
    })));
    core_round_trip(CoreMessage::Accessibility(Box::new(AccessibilityMessage {
        channel: Channel(2),
        update: accessibility_tail(),
    })));
    core_round_trip(CoreMessage::Accessibility(Box::new(AccessibilityMessage {
        channel: Channel(2),
        update: pane::accessibility::Update {
            header: pane::accessibility::Header {
                demand_generation: u64::MAX,
                revision: 9,
                base: None,
                screen: pane::accessibility::Screen::Alternate,
                screen_generation: u64::MAX,
            },
            splices: vec![pane::accessibility::Splice {
                at: 0,
                remove: 0,
                insert: vec![pane::accessibility::Run {
                    node_serial: u64::MAX,
                    page_row: 1,
                    count: 2,
                }],
            }],
            rows: vec![
                pane::accessibility::RowUpdate::new(
                    0,
                    3,
                    true,
                    "ab".into(),
                    [
                        pane::accessibility::CellSpan {
                            column: 0,
                            width: 1,
                            bytes: 1,
                        },
                        pane::accessibility::CellSpan {
                            column: 1,
                            width: 1,
                            bytes: 1,
                        },
                    ],
                ),
                pane::accessibility::RowUpdate::new(
                    1,
                    4,
                    false,
                    "界".into(),
                    [pane::accessibility::CellSpan {
                        column: 0,
                        width: 2,
                        bytes: 3,
                    }],
                ),
            ],
            tail: Some(pane::accessibility::Tail {
                visible_lines: 0..2,
                cursor: None,
                selection: Some(pane::accessibility::Selection {
                    start: pane::accessibility::Point { line: 0, column: 1 },
                    end: pane::accessibility::Point { line: 1, column: 0 },
                    rectangle: true,
                }),
                origin: None,
            }),
        },
    })));
    core_round_trip(CoreMessage::Ping(Ping { nonce: 1 }));
    core_round_trip(CoreMessage::Pong(Pong { nonce: 1 }));
}

#[test]
fn inventory_bounds_observer_names_and_preserves_the_overflow_count() {
    let mut inventory = inventory();
    inventory.workspaces[0].tabs[0].panes[0].observers = hierarchy::PaneObservers {
        names: vec!["Build CLI".into(), "Review CLI".into(), "Test CLI".into()],
        others: 7,
    };
    let mut message = CoreMessage::Inventory(Box::new(InventoryRevision {
        inventory,
        next_sequence: 9,
    }));
    core_round_trip(message.clone());
    let CoreMessage::Inventory(revision) = &mut message else {
        unreachable!()
    };
    revision.inventory.workspaces[0].tabs[0].panes[0]
        .observers
        .names
        .push("Fourth CLI".into());
    assert!(message.validate().is_err());
}

#[test]
fn large_messages_continue_across_frames_and_bulk_replies_use_small_chunks() {
    let wire = encode_core(&reply(ReplyBody::Graphics(Ok(pane::graphics::Chunk {
        image: pane::graphics::ImageKey {
            image_id: 1,
            generation: 1,
        },
        offset: 0,
        bytes: vec![1; 200 * 1024],
    }))))
    .unwrap();
    assert_eq!(wire.kind, Kind::BulkReply);
    assert_eq!(wire.frames.len(), 4);
    assert!(
        wire.frames
            .iter()
            .all(|frame| frame.len() <= limits::HEADER_BYTES + limits::BULK_CHUNK_BYTES)
    );

    let mut keyframe = update();
    keyframe.rows = (0..200)
        .map(|index| Row {
            index,
            wrapped: false,
            // 512 cells of 16 bytes each, such as long grapheme clusters.
            runs: vec![Run {
                style: StyleRef::Default,
                link: None,
                text: "x".repeat(8 * 1024),
                cells: Cells::Explicit(vec![16; 512]),
            }],
        })
        .collect();
    keyframe.shift = None;
    let wire = encode_core(&CoreMessage::Frame(Box::new(Frame {
        channel: Channel(1),
        frame: 1,
        base: None,
        input: 0,
        update: keyframe,
    })))
    .unwrap();
    assert_eq!(wire.frames.len(), 2);
    assert!(
        wire.frames
            .iter()
            .all(|frame| frame.len() <= limits::MAX_FRAME_BYTES)
    );

    // Frames of other kinds may interleave between continued frames, as L0 does.
    let mut reader = FrameReader::default();
    reader.feed(&wire.frames[0]);
    reader.feed(&core_bytes(&CoreMessage::Ping(Ping { nonce: 5 })));
    reader.feed(&wire.frames[1][..10]);
    let mut assembler = Assembler::default();
    let first = reader.next_frame().unwrap().unwrap();
    assert!(assembler.core(first).unwrap().is_none());
    let ping = reader.next_frame().unwrap().unwrap();
    assert!(matches!(
        assembler.core(ping).unwrap(),
        Some(CoreMessage::Ping(Ping { nonce: 5 }))
    ));
    assert!(reader.next_frame().unwrap().is_none());
    assert!(reader.partial());
    reader.feed(&wire.frames[1][10..]);
    let last = reader.next_frame().unwrap().unwrap();
    assert!(matches!(
        assembler.core(last).unwrap(),
        Some(CoreMessage::Frame(_))
    ));
}

#[test]
fn decoding_refuses_malformed_oversized_misdirected_and_out_of_bounds_frames() {
    let parse = |bytes: &[u8]| RawFrame::parse(bytes);
    assert_eq!(parse(&[0, 0, 0, 0, 1]), Err(DecodeError::Malformed));
    assert_eq!(parse(&[0, 0, 0, 2, 0x30, 1]), Err(DecodeError::UnknownKind));
    assert_eq!(parse(&[0, 0, 0, 3, 0x08, 1]), Err(DecodeError::Malformed));
    assert_eq!(parse(&[0, 0xff, 0, 0, 0x43]), Err(DecodeError::Oversized));
    assert_eq!(
        parse(&[0, 1, 0, 2, 0x42]),
        Err(DecodeError::Oversized),
        "a bulk reply frame is bounded by its chunk size"
    );

    let mut assembler = Assembler::default();
    let ping = RawFrame::parse(&core_bytes(&CoreMessage::Ping(Ping { nonce: 1 }))).unwrap();
    assert_eq!(
        assembler.client(ping).unwrap_err(),
        DecodeError::WrongDirection
    );
    let trailing = RawFrame {
        kind: Kind::ClientPing as u8,
        body: vec![1, 0],
    };
    assert_eq!(
        assembler.client(trailing).unwrap_err(),
        DecodeError::Malformed
    );

    let input = |serial, events: Vec<InputEvent>| {
        RawFrame::parse(&client_bytes(&ClientMessage::Input(Input {
            channel: Channel(1),
            serial,
            generation: 1,
            events,
        })))
        .unwrap()
    };
    let key = InputEvent::CopyOrForward { modifiers: 0 };
    for frame in [
        input(0, vec![key.clone()]),
        input(1, vec![]),
        input(1, vec![key.clone(); limits::MAX_INPUT_EVENTS + 1]),
        input(1, vec![key, InputEvent::Focus(FocusTarget::Terminal)]),
    ] {
        assert_eq!(
            assembler.client(frame).unwrap_err(),
            DecodeError::OutOfBounds
        );
    }
    let view = RawFrame::parse(&client_bytes(&ClientMessage::View(View {
        channel: Channel(1),
        visible: true,
        max_hz: 61,
    })))
    .unwrap();
    assert_eq!(
        assembler.client(view).unwrap_err(),
        DecodeError::OutOfBounds
    );
    let page = RawFrame::parse(&client_bytes(&request(Operation::ScrollbackPage {
        channel: Channel(1),
        epoch: 0,
        start: 0,
        rows: limits::MAX_PAGE_ROWS + 1,
    })))
    .unwrap();
    assert_eq!(
        assembler.client(page).unwrap_err(),
        DecodeError::OutOfBounds
    );

    let mut continued =
        RawFrame::parse(&client_bytes(&ClientMessage::Ping(Ping { nonce: 1 }))).unwrap();
    continued.kind |= 0x80;
    let mut assembler = Assembler::default();
    let mut result = Ok(None);
    for _ in 0..=limits::MAX_CONTROL_BYTES {
        result = assembler.client(continued.clone());
        if result.is_err() {
            break;
        }
    }
    assert_eq!(
        result.unwrap_err(),
        DecodeError::Oversized,
        "continued frames are bounded by the message limit of their kind"
    );
}

#[test]
fn screen_updates_refuse_inconsistent_tables_cells_and_cursors() {
    let refused = |change: &dyn Fn(&mut ScreenUpdate)| {
        let mut update = update();
        change(&mut update);
        let frame = RawFrame::parse(&core_bytes(&CoreMessage::Frame(Box::new(Frame {
            channel: Channel(1),
            frame: 2,
            base: Some(1),
            input: 0,
            update,
        }))))
        .unwrap();
        match Assembler::default().core(frame) {
            Ok(_) => false,
            Err(error) => error == DecodeError::OutOfBounds,
        }
    };
    assert!(!refused(&|_| {}));
    assert!(refused(&|update| {
        let duplicate = update.styles[0];
        update.styles.push(duplicate);
    }));
    assert!(refused(&|update| update.styles[0].style.flags = 1 << 9));
    assert!(refused(&|update| update.styles[0].style.underline = 6));
    assert!(refused(&|update| update.styles[0].id = 0));
    assert!(refused(&|update| {
        update.rows[0].runs[0].style = StyleRef::Id(limits::MAX_STYLES as u16 + 1)
    }));
    assert!(refused(&|update| {
        let mut style = update.styles[0].style;
        style.flags = u16::MAX;
        update.rows[0].runs[0].style = StyleRef::Inline(style);
    }));
    assert!(refused(&|update| {
        update.rows[0].runs[0] = Run {
            style: StyleRef::Default,
            link: None,
            text: "ab".into(),
            cells: Cells::Explicit(vec![1]),
        }
    }));
    assert!(refused(&|update| update.cursor.shape = 4));
    assert!(refused(&|update| {
        update.cursor.position = Some(CursorPosition {
            column: 0,
            row: 0,
            width: 3,
        })
    }));
    assert!(refused(&|update| {
        update.links = vec![super::screen::LinkDefinition {
            id: 0,
            link: pane::effects::Hyperlink::Url("x".repeat(limits::MAX_LINK_BYTES + 1)),
        }]
    }));
    assert!(refused(&|update| {
        update.rows[0].runs[0] = Run {
            style: StyleRef::Default,
            link: None,
            text: "界".into(),
            cells: Cells::Explicit(vec![2, 1]),
        }
    }));
    assert!(refused(&|update| {
        update.rows[0].runs[0] = Run {
            style: StyleRef::Default,
            link: None,
            text: "x".repeat(limits::MAX_CELL_BYTES + 1),
            cells: Cells::Explicit(vec![limits::MAX_CELL_BYTES as u16 + 1]),
        }
    }));
    assert!(refused(&|update| {
        update.rows[0].runs[0] = Run {
            style: StyleRef::Default,
            link: None,
            text: "x".repeat(usize::from(pane::MAX_COLUMNS) + 1),
            cells: Cells::Narrow,
        }
    }));
}

#[test]
fn a_scroll_shift_moves_its_region_and_blanks_the_rows_it_vacates() {
    let mut rows = vec![0, 1, 2, 3, 4, 5];
    let up = ScrollShift {
        top: 1,
        bottom: 5,
        lines: 2,
    };
    up.apply(&mut rows, || -1).unwrap();
    assert_eq!(rows, [0, 3, 4, -1, -1, 5]);
    let down = ScrollShift { lines: -1, ..up };
    down.apply(&mut rows, || -2).unwrap();
    assert_eq!(rows, [0, -2, 3, 4, -1, 5]);
    let outside = ScrollShift {
        top: 4,
        bottom: 7,
        lines: 1,
    };
    assert!(outside.apply(&mut rows, || 0).is_none());
    let spacer = Run {
        style: StyleRef::Default,
        link: None,
        text: "界a".into(),
        cells: Cells::Explicit(vec![3, 0, 1]),
    };
    assert_eq!(spacer.cells().collect::<Vec<_>>(), [0..3, 3..3, 3..4]);
    assert_eq!(spacer.width(), 3);
}

#[test]
fn a_row_with_too_many_cells_is_refused_before_its_lengths_are_walked() {
    // A frame of zero-length cells costs one byte per cell. The column bound must reject it from
    // the length of the list alone, without building anything per cell.
    let mut update = update();
    update.rows[0].runs[0] = Run {
        style: StyleRef::Default,
        link: None,
        text: String::new(),
        cells: Cells::Explicit(vec![0; 4 * 1024 * 1024]),
    };
    assert_eq!(update.validate(), Err(Fatal::ProtocolViolation));
    update.rows[0].runs[0].cells = Cells::Explicit(vec![0; usize::from(pane::MAX_COLUMNS)]);
    assert_eq!(update.validate(), Ok(()));
}

#[test]
fn update_facts_travel_as_their_own_kind_within_their_bound() {
    use crate::update::facts::*;
    let version = |text: &str| Version::parse(text).unwrap();
    let largest = UpdateFacts {
        revision: u64::MAX,
        platform: Platform::MacosArm64,
        running: version(&format!("{0}.{0}.{0}", u64::MAX)),
        pending: Some(PendingVersion {
            version: version("dev.0123456789ab.dirty"),
            protocols: Protocols::CURRENT,
            breaking: true,
            installed_at: u64::MAX - OVERDUE_SINCE_AFTER,
            overdue_since: Some(u64::MAX),
            stranded: (0..MAX_STRANDED)
                .map(|n| StrandedDevice {
                    pairing: [n as u8; 32],
                    name: "\u{1f427}".repeat(MAX_DEVICE_NAME_BYTES / 4),
                })
                .collect(),
        }),
        sessions: u32::MAX,
        operation: Some(Operation::Installing {
            version: version("1.0.0"),
            received: u64::MAX,
            total: u64::MAX,
        }),
        check: UpdateCheck::Failing {
            since: u64::MAX,
            last_success: Some(u64::MAX),
            reason: CheckFailure::SystemTooOld,
        },
        skipped: Some(version("1.0.0")),
        last_failure: Some(UpdateFailure {
            id: u64::MAX,
            at: u64::MAX,
            version: version("1.0.0"),
            kind: FailureKind::Install(InstallFailure::Verification),
        }),
    };
    let message = CoreMessage::UpdateFacts(Box::new(largest.clone()));
    let wire = encode_core(&message).unwrap();
    assert_eq!(wire.frames[0][4], 0x4a);
    core_round_trip(message);
    // The detailed facts carry the largest facts within their own bound.
    let detailed = crate::update::facts::DetailedUpdateFacts {
        facts: largest.clone(),
        continuation: Some(crate::update::facts::Continuation::NeedsConfirmation),
        working: u32::MAX,
        restart: None,
    };
    let message = CoreMessage::DetailedUpdateFacts(Box::new(detailed.clone()));
    let wire = encode_core(&message).unwrap();
    assert_eq!(wire.frames[0][4], 0x4c);
    core_round_trip(message);
    // More working Terminal Sessions than live ones break the bound.
    let inflated = crate::update::facts::DetailedUpdateFacts {
        facts: UpdateFacts {
            sessions: 1,
            ..largest.clone()
        },
        working: 2,
        ..detailed
    };
    let wire = encode_core(&CoreMessage::DetailedUpdateFacts(Box::new(inflated))).unwrap();
    assert_eq!(
        Assembler::default()
            .core(RawFrame::parse(&wire.frames[0]).unwrap())
            .err(),
        Some(DecodeError::OutOfBounds)
    );

    let regressed = UpdateFacts {
        operation: Some(Operation::Installing {
            version: version("1.0.0"),
            received: 2,
            total: 1,
        }),
        ..largest
    };
    let wire = encode_core(&CoreMessage::UpdateFacts(Box::new(regressed))).unwrap();
    assert_eq!(
        Assembler::default()
            .core(RawFrame::parse(&wire.frames[0]).unwrap())
            .err(),
        Some(DecodeError::OutOfBounds)
    );
}

/// Work 1.0 through 1.2 append no Pane variants before RunFinished (discriminant 9).
#[test]
fn work_1_2_pane_discriminants_and_run_receipt_are_frozen() {
    let receipt = RunReceipt {
        run: RunId([1; 16]),
        session: [2; 32],
        state: RunState::Finished {
            exit_status: Some(7),
            duration_ms: 300,
        },
        end: Some(HistoryPosition { epoch: 4, row: 5 }),
    };
    let cases = [
        (
            0,
            PaneEvent::Takeover(Takeover {
                session_ended: None,
                target: PaneTarget {
                    core: [1; 32],
                    session: [2; 32],
                },
                controller: pane::control::Controller::Client {
                    name: "peer".into(),
                    this_client: false,
                },
            }),
        ),
        (1, PaneEvent::Ended),
        (2, PaneEvent::SessionEnded),
        (3, PaneEvent::Failed),
        (4, PaneEvent::DirectoryUnavailable),
        (
            5,
            PaneEvent::Effect(pane::effects::Request {
                id: 1,
                generation: 2,
                remaining_ms: 3,
                effect: pane::effects::Effect::CommandFinished {
                    exit_status: Some(7),
                    duration_ms: 5,
                },
            }),
        ),
        (
            6,
            PaneEvent::Input {
                serial: 4,
                outcome: InputOutcome::Discarded(Refusal::Stale),
            },
        ),
        (
            7,
            PaneEvent::Line(pane::LineState {
                epoch: 7,
                mode: pane::LineMode {
                    canonical: true,
                    echo: false,
                    signals: true,
                    shell_foreground: false,
                },
            }),
        ),
        (
            8,
            PaneEvent::Progress {
                input: 4,
                output_bytes: 300,
            },
        ),
        (9, PaneEvent::RunFinished(Box::new(receipt))),
    ];
    for (old_tag, event) in cases {
        let wire = core_bytes(&CoreMessage::Pane(PaneMessage {
            channel: Channel(3),
            event,
        }));
        assert_eq!(&wire[4..7], &[0x44, 3, old_tag]);
    }
    // Independent vector: frame length 59, kind 0x44, channel 3, old RunFinished tag 9,
    // fixed-width IDs, Finished tag 2, Some(7) zigzag 14, 300 varint ac02, end Some(4,5).
    const RUN: &[u8] = &[
        0, 0, 0, 59, 0x44, 3, 9, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 2, 2, 2, 2, 2, 2,
        2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 1, 14,
        0xac, 2, 1, 4, 5,
    ];
    let decoded = Assembler::default()
        .core(RawFrame::parse(RUN).unwrap())
        .unwrap()
        .unwrap();
    assert!(
        matches!(&decoded, CoreMessage::Pane(PaneMessage { event:PaneEvent::RunFinished(run), .. }) if run.state == RunState::Finished { exit_status:Some(7), duration_ms:300 })
    );
    assert_eq!(core_bytes(&decoded), RUN);
}

#[test]
fn work_1_2_detailed_snapshot_has_a_frozen_field_order() {
    use crate::update::facts::{
        DetailedUpdateFacts, Operation, Platform, RestartCause, UpdateCheck, UpdateFacts, Version,
    };
    let snapshot = DetailedUpdateFacts {
        facts: UpdateFacts {
            revision: 7,
            platform: Platform::MacosArm64,
            running: Version::parse("1.0.0").unwrap(),
            pending: None,
            sessions: 3,
            operation: Some(Operation::RestartingSameVersion),
            check: UpdateCheck::Disabled,
            skipped: None,
            last_failure: None,
        },
        continuation: None,
        working: 2,
        restart: Some(RestartCause::NothingRunning),
    };
    // Old postcard fields: facts, continuation(None), working(2), restart(Some(tag 2)).
    const OLD: &[u8] = &[
        0, 0, 0, 20, 0x4c, 7, 0, 5, b'1', b'.', b'0', b'.', b'0', 0, 3, 1, 5, 0, 0, 0, 0, 2, 1, 2,
    ];
    assert_eq!(
        core_bytes(&CoreMessage::DetailedUpdateFacts(Box::new(
            snapshot.clone()
        ))),
        OLD
    );
    let decoded = Assembler::default()
        .core(RawFrame::parse(OLD).unwrap())
        .unwrap()
        .unwrap();
    assert!(matches!(decoded, CoreMessage::DetailedUpdateFacts(found) if *found == snapshot));
}
