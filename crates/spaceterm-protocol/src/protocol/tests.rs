//! Golden vectors pin the wire bytes. Round trips cover every operation and every reused payload
//! type, including optional fields in both states, because postcard has no field names.
use super::frame::{Assembler, DecodeError, FrameReader, Kind, encode_client, encode_core};
use super::screen::{
    Cells, Cursor, CursorPosition, Geometry, History, Row, Run, ScrollShift, Style,
    StyleDefinition, StyleRef,
};
use super::*;
use crate::hierarchy;
use crate::pane::{self, AttachmentClaim, FocusTarget, PaneSize, directories};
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
        [0, 0, 0, 4, 0x41, 7, 1, 1]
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
        DirectoryFacts, GitToolStatus, Repository, RepositoryHead, RepositoryReadError, Snapshot,
    };
    let pane = |current: Option<PathBuf>| hierarchy::Pane {
        id: [3; 32],
        source: None,
        side: hierarchy::Side::Right,
        starting_directory: PathBuf::from("/home/a"),
        current_directory: current,
        repository_directory: None,
        presentation: None,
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
        }),
        revision: 4,
        workspaces: vec![hierarchy::Workspace {
            id: [1; 32],
            name: "SpaceTerm".into(),
            name_version: 1,
            group: None,
            group_version: 0,
            split_from: None,
            pin_version: 0,
            pinned_directory: None,
            root_tab: [2; 32],
            tabs: vec![hierarchy::Tab {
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

#[test]
fn inventory_activity_stays_with_its_pane() {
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
    revision.inventory.workspaces[0].tabs[0].panes[0].activity = Some(PaneActivity {
        session: Some([6; 32]),
        foreground: Foreground::Program,
        needs_close_review: true,
    });
    let active = encode_core(&CoreMessage::Inventory(Box::new(revision))).unwrap();
    assert_eq!(active.kind, Kind::Inventory);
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
    let lease = pane::Lease {
        core: [1; 32],
        session: [2; 32],
        control: [3; 32],
        connection: [4; 32],
    };
    let bodies = [
        ReplyBody::Claim(ClaimReply::Attached { lease }),
        ReplyBody::Claim(ClaimReply::Restored(Box::new(restored))),
        ReplyBody::Outcome(hierarchy::RetainedOutcome {
            sequence: 3,
            mutation: hierarchy::Mutation::CreateTab {
                workspace: [1; 32],
                source: None,
                position: None,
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
    assert!(refused(&|update| {
        update.rows[0].runs[0] = Run {
            style: StyleRef::Default,
            link: None,
            text: " ".into(),
            cells: Cells::SpacerHead,
        }
    }));
    let head = Run {
        style: StyleRef::Default,
        link: None,
        text: String::new(),
        cells: Cells::SpacerHead,
    };
    // A spacer head ends a soft-wrapped row.
    assert!(refused(&|update| {
        update.rows[0].wrapped = false;
        update.rows[0].runs = vec![head.clone()];
    }));
    assert!(refused(&|update| {
        update.rows[0].wrapped = true;
        let text = update.rows[0].runs[0].clone();
        update.rows[0].runs = vec![head.clone(), text];
    }));
}

#[test]
fn a_spacer_head_is_one_empty_cell_that_only_work_3_1_carries() {
    let run = Run {
        style: StyleRef::Default,
        link: None,
        text: String::new(),
        cells: Cells::SpacerHead,
    };
    assert_eq!(run.width(), 1);
    let cells = run.cells().collect::<Vec<_>>();
    assert_eq!(cells.len(), 1);
    assert!(cells[0].is_empty());
    let page = Page {
        epoch: 1,
        start: 0,
        rows: vec![Row {
            index: 0,
            wrapped: true,
            runs: vec![run],
        }],
        styles: Vec::new(),
        links: Vec::new(),
    };
    assert!(page.validate().is_ok());
    let version = |minor| crate::version::ProtocolVersion { major: 3, minor };
    assert!(!crate::version::spacer_heads(version(0)));
    assert!(crate::version::spacer_heads(version(1)));
    assert!(crate::version::spacer_heads(crate::version::WORK));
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

    let regressed = crate::update::facts::DetailedUpdateFacts {
        facts: UpdateFacts {
            operation: Some(Operation::Installing {
                version: version("1.0.0"),
                received: 2,
                total: 1,
            }),
            ..largest
        },
        continuation: None,
        working: 0,
        restart: None,
    };
    let wire = encode_core(&CoreMessage::DetailedUpdateFacts(Box::new(regressed))).unwrap();
    assert_eq!(
        Assembler::default()
            .core(RawFrame::parse(&wire.frames[0]).unwrap())
            .err(),
        Some(DecodeError::OutOfBounds)
    );
}

/// Work 3 Pane event discriminants and the run receipt's encoding.
#[test]
fn pane_discriminants_and_run_receipt_are_frozen() {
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
        (0, PaneEvent::Ended),
        (1, PaneEvent::SessionEnded),
        (2, PaneEvent::Failed),
        (3, PaneEvent::DirectoryUnavailable),
        (
            4,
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
            5,
            PaneEvent::Input {
                serial: 4,
                outcome: InputOutcome::Discarded(Refusal::Stale),
            },
        ),
        (
            6,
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
            7,
            PaneEvent::Progress {
                input: 4,
                output_bytes: 300,
            },
        ),
        (8, PaneEvent::RunFinished(Box::new(receipt))),
    ];
    for (tag, event) in cases {
        let wire = core_bytes(&CoreMessage::Pane(PaneMessage {
            channel: Channel(3),
            event,
        }));
        assert_eq!(&wire[4..7], &[0x44, 3, tag]);
    }
    // Independent vector: frame length 59, kind 0x44, channel 3, RunFinished tag 8,
    // fixed-width IDs, Finished tag 2, Some(7) zigzag 14, 300 varint ac02, end Some(4,5).
    const RUN: &[u8] = &[
        0, 0, 0, 59, 0x44, 3, 8, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 2, 2, 2, 2, 2, 2,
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
fn the_detailed_snapshot_has_the_service_lane_field_order() {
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

fn transfer(transfer: crate::transfer::Request) -> ClientMessage {
    request(Operation::Transfer(transfer))
}

/// Decodes one whole client frame, as SpaceTerm Core does.
fn decode_client(bytes: &[u8]) -> Result<Option<ClientMessage>, DecodeError> {
    Assembler::default().client(RawFrame::parse(bytes).unwrap())
}

/// Work 3.2's Transfer bytes, derived by hand from postcard's rules: varint lengths and indices,
/// zigzag signed integers, fixed-width arrays, and each open kind as a tag and a length-prefixed
/// body.
#[test]
fn transfer_messages_have_frozen_wire_bytes() {
    use crate::transfer::*;
    assert_eq!(
        client_bytes(&transfer(Request::Capabilities)),
        [0, 0, 0, 4, 0x01, 7, 26, 0]
    );
    let upload = transfer(Request::Upload(Upload {
        destination: Destination::Path {
            path: MachinePath(b"/t".to_vec()),
            if_exists: IfExists::Replace,
        },
        entries: vec![Entry {
            path: EntryPath(b"d".to_vec()),
            kind: EntryKind::Directory {
                mode: 0o755,
                mtime: Mtime {
                    seconds: 1,
                    nanos: 2,
                },
            },
        }],
        more: false,
    }));
    let mut expected = vec![0, 0, 0, 33, 0x01, 7, 26, 1]; // header, id, Transfer, Upload
    expected.extend_from_slice(b"\x04path\x04\x02/t\x01"); // tag "path", body: "/t", Replace
    expected.extend_from_slice(b"\x01\x01d"); // one entry at "d"
    expected.extend_from_slice(b"\x09directory\x04\xed\x03\x02\x02"); // 0o755, 1 s, 2 ns
    expected.push(0); // no more entries
    assert_eq!(client_bytes(&upload), expected);
    assert_eq!(
        client_bytes(&transfer(Request::Pull {
            transfer: TransferId([3; 16]),
            entry: 2,
            offset: 300,
        }))[..8],
        [0, 0, 0, 23, 0x01, 7, 26, 5]
    );

    assert_eq!(
        core_bytes(&reply(ReplyBody::Transfer(Ok(Reply::Cancelled)))),
        [0, 0, 0, 6, 0x41, 7, 0, 12, 0, 5]
    );
    assert_eq!(
        core_bytes(&reply(ReplyBody::Transfer(Err(Error::UploadInProgress)))),
        [0, 0, 0, 6, 0x41, 7, 0, 12, 1, 2]
    );
    let plans = core_bytes(&reply(ReplyBody::Transfer(Ok(Reply::Planned {
        transfer: TransferId([1; 16]),
        plans: vec![EntryPlan {
            entry: 4,
            plan: Plan::Have,
            stopped: Some(Error::IntegrityFailed),
        }],
    }))));
    // Plans grow with the manifest, so they travel as a bulk reply.
    assert_eq!(plans[..9], [0, 0, 0, 27, 0x42, 7, 0, 12, 0]);
    assert_eq!(plans[9], 1, "Planned");
    assert_eq!(
        plans[26..],
        [1, 4, 1, 1, 1],
        "entry 4, Have, IntegrityFailed"
    );

    let mut progress = vec![0, 0, 0, 22, 0x4e];
    progress.extend_from_slice(&[1; 16]);
    progress.extend_from_slice(&[1, 0, 0xac, 0x02, 1]); // entry 0, 300 bytes, Verifying
    assert_eq!(
        core_bytes(&CoreMessage::TransferProgress(Box::new(Progress {
            transfer: TransferId([1; 16]),
            entries: vec![EntryProgress {
                entry: 0,
                confirmed: 300,
                phase: Phase::Verifying,
            }],
        }))),
        progress
    );

    let header = StreamHeader {
        stream: StreamToken([2; 16]),
        offset: 300,
    };
    for kind in [Kind::UploadStream, Kind::DownloadStream] {
        let mut expected = vec![0, 0, 0, 19, kind as u8];
        expected.extend_from_slice(&[2; 16]);
        expected.extend_from_slice(&[0xac, 0x02]);
        assert_eq!(
            super::frame::encode_stream_header(kind, &header).unwrap(),
            expected
        );
    }
    assert_eq!(
        (Kind::UploadStream as u8, Kind::DownloadStream as u8),
        (0x0b, 0x4f)
    );

    assert_eq!(
        client_bytes(&request(Operation::DirectoryRead(
            directories::Operation::Entries {
                path: MachinePath(b"/a".to_vec())
            }
        ))),
        [0, 0, 0, 7, 0x01, 7, 12, 5, 2, b'/', b'a']
    );
    assert_eq!(
        core_bytes(&reply(ReplyBody::Directory(Ok(
            directories::Value::Entries {
                entries: vec![directories::DirectoryEntry {
                    name: b"a".to_vec(),
                    kind: directories::EntryType::Symlink { directory: true },
                }],
                truncated: false,
            }
        )))),
        [0, 0, 0, 12, 0x42, 7, 0, 5, 0, 3, 1, 1, b'a', 2, 1, 0],
        "a listing travels as a bulk reply"
    );
}

#[test]
fn every_transfer_message_round_trips() {
    use crate::transfer::*;
    let id = TransferId([1; 16]);
    let mtime = Mtime {
        seconds: -1,
        nanos: 999_999_999,
    };
    let entries = vec![
        Entry {
            path: EntryPath(b"a.png".to_vec()),
            kind: EntryKind::File {
                size: 3,
                hash: Hash::from_blake3(&[7; 32]),
                mode: 0o644,
                mtime,
            },
        },
        Entry {
            path: EntryPath(b"dir".to_vec()),
            kind: EntryKind::Directory { mode: 0o700, mtime },
        },
        Entry {
            path: EntryPath(b"dir/link".to_vec()),
            kind: EntryKind::Symlink {
                target: LinkTarget(b"../a.png".to_vec()),
            },
        },
        Entry {
            path: EntryPath(b"dir/pipe".to_vec()),
            kind: EntryKind::Unknown(Tag::new("fifo")),
        },
    ];
    let requests = [
        Request::Capabilities,
        Request::Upload(Upload {
            destination: Destination::Staging {
                owner: Owner::Pane([2; 32]),
            },
            entries: entries.clone(),
            more: true,
        }),
        Request::Upload(Upload {
            destination: Destination::Staging {
                owner: Owner::Client,
            },
            entries: Vec::new(),
            more: false,
        }),
        Request::Upload(Upload {
            destination: Destination::Path {
                path: MachinePath(b"/home/a/\xff".to_vec()),
                if_exists: IfExists::Refuse,
            },
            entries: Vec::new(),
            more: false,
        }),
        Request::Upload(Upload {
            destination: Destination::Unknown(Tag::new("cloud")),
            entries: Vec::new(),
            more: false,
        }),
        Request::Download(Download {
            paths: vec![MachinePath(b"/var/log".to_vec())],
            recurse: true,
        }),
        Request::Append {
            transfer: id,
            entries,
            more: false,
        },
        Request::Resume { transfer: id },
        Request::Pull {
            transfer: id,
            entry: 1,
            offset: u64::MAX,
        },
        Request::Commit { transfer: id },
        Request::Cancel { transfer: id },
    ];
    for request in requests {
        let message = transfer(request.clone());
        client_round_trip(message.clone());
        let Some(ClientMessage::Request(decoded)) = decode_client(&client_bytes(&message)).unwrap()
        else {
            panic!("a request decodes as a request");
        };
        assert!(matches!(decoded.operation, Operation::Transfer(ref back) if *back == request));
    }

    let stream = StreamToken([5; 16]);
    let replies = [
        Reply::Capabilities(Capabilities {
            directions: vec![Tag::new(tags::TO_CORE), Tag::new(tags::FROM_CORE)],
            destinations: vec![Tag::new(tags::STAGING), Tag::new(tags::PATH)],
            hashes: vec![Tag::new(tags::BLAKE3)],
            entries: vec![
                Tag::new(tags::FILE),
                Tag::new(tags::DIRECTORY),
                Tag::new(tags::SYMLINK),
            ],
            parallel_streams: 4,
            max_transfers: 16,
            max_entries: 100_000,
            max_manifest_bytes: 8 << 20,
            staged_retention_seconds: 604_800,
            partial_retention_seconds: 86_400,
        }),
        Reply::Planned {
            transfer: id,
            plans: vec![
                EntryPlan {
                    entry: 0,
                    plan: Plan::Need { offset: 9, stream },
                    stopped: None,
                },
                EntryPlan {
                    entry: 3,
                    plan: Plan::Have,
                    stopped: Some(Error::Unavailable),
                },
            ],
        },
        Reply::Manifest {
            transfer: id,
            entries: vec![
                SourceEntry {
                    root: 0,
                    path: None,
                    kind: SourceKind::Directory { mode: 0o755, mtime },
                },
                SourceEntry {
                    root: 0,
                    path: Some(EntryPath(b"f".to_vec())),
                    kind: SourceKind::File {
                        size: 1,
                        mode: 0o600,
                        mtime,
                        source: SourceToken([6; 16]),
                        stream,
                    },
                },
                SourceEntry {
                    root: 1,
                    path: None,
                    kind: SourceKind::Symlink {
                        target: LinkTarget(b"/etc".to_vec()),
                    },
                },
                SourceEntry {
                    root: 1,
                    path: Some(EntryPath(b"x".to_vec())),
                    kind: SourceKind::Unknown(Tag::new("door")),
                },
            ],
        },
        Reply::Pulled {
            hash: Hash::from_blake3(&[1; 32]),
        },
        Reply::Committed(Committed {
            roots: vec![Root {
                entry: 0,
                path: MachinePath(b"/home/a/.local/state/x".to_vec()),
            }],
            statuses: vec![
                EntryStatus::Placed,
                EntryStatus::Existed,
                EntryStatus::NotPlaced,
                EntryStatus::Failed(Error::NotPermitted),
            ],
        }),
        Reply::Cancelled,
    ];
    for reply_value in replies {
        core_round_trip(reply(ReplyBody::Transfer(Ok(reply_value))));
    }
    for (index, error) in [
        Error::InsufficientSpace,
        Error::IntegrityFailed,
        Error::UploadInProgress,
        Error::DestinationExists,
        Error::ParentMissing,
        Error::NotADirectory,
        Error::NotPermitted,
        Error::SourceChanged,
        Error::Unsupported,
        Error::Cancelled,
        Error::NotFound,
        Error::InvalidEntry,
        Error::Capacity,
        Error::Unavailable,
    ]
    .into_iter()
    .enumerate()
    {
        let wire = core_bytes(&reply(ReplyBody::Transfer(Err(error))));
        assert_eq!(wire[9], index as u8, "{error:?} keeps its index");
        core_round_trip(reply(ReplyBody::Transfer(Err(error))));
    }
    for phase in [Phase::Receiving, Phase::Verifying, Phase::Finishing] {
        core_round_trip(CoreMessage::TransferProgress(Box::new(Progress {
            transfer: id,
            entries: vec![EntryProgress {
                entry: 1,
                confirmed: 2,
                phase,
            }],
        })));
    }
    for kind in [
        directories::EntryType::File,
        directories::EntryType::Directory,
        directories::EntryType::Symlink { directory: false },
        directories::EntryType::Other,
    ] {
        core_round_trip(reply(ReplyBody::Directory(Ok(
            directories::Value::Entries {
                entries: vec![directories::DirectoryEntry {
                    name: b"\xff".to_vec(),
                    kind,
                }],
                truncated: true,
            },
        ))));
    }
}

/// A kind this build doesn't know decodes as `Unknown`, so SpaceTerm Core can refuse it with a
/// typed error instead of ending the connection. A known kind's body must decode whole.
#[test]
fn unknown_transfer_kinds_decode_and_malformed_known_ones_do_not() {
    use crate::transfer::*;
    let mut bytes = vec![0, 0, 0, 0, 0x01, 7, 26, 1]; // header, id, Transfer, Upload
    bytes.extend_from_slice(b"\x05cloud\x03\x01\x02\x03"); // a destination from a newer build
    bytes.extend_from_slice(b"\x01\x01x\x04fifo\x00"); // one entry of an unknown kind
    bytes.push(0);
    let length = (bytes.len() - 4) as u32;
    bytes[..4].copy_from_slice(&length.to_be_bytes());
    let Some(ClientMessage::Request(decoded)) = decode_client(&bytes).unwrap() else {
        panic!("an unknown kind still decodes");
    };
    let Operation::Transfer(Request::Upload(upload)) = decoded.operation else {
        panic!("an upload decodes as an upload");
    };
    assert_eq!(upload.destination, Destination::Unknown(Tag::new("cloud")));
    assert_eq!(upload.entries[0].kind, EntryKind::Unknown(Tag::new("fifo")));

    let frame = |destination: &[u8]| {
        let mut bytes = vec![0, 0, 0, 0, 0x01, 7, 26, 1];
        bytes.extend_from_slice(destination);
        bytes.extend_from_slice(&[0, 0]); // no entries, no more
        let length = (bytes.len() - 4) as u32;
        bytes[..4].copy_from_slice(&length.to_be_bytes());
        bytes
    };
    assert!(decode_client(&frame(b"\x04path\x04\x02/t\x01")).is_ok());
    assert_eq!(
        decode_client(&frame(b"\x04path\x05\x02/t\x01\x00")).unwrap_err(),
        DecodeError::Malformed,
        "a known body has no bytes left over"
    );
    assert_eq!(
        decode_client(&frame(b"\x04path\x01\x02")).unwrap_err(),
        DecodeError::Malformed,
        "a known body decodes whole"
    );
    assert_eq!(
        decode_client(&frame(b"\x04Path\x00")).unwrap_err(),
        DecodeError::OutOfBounds,
        "a tag is lowercase letters, digits and underscores"
    );
}

/// The protocol bounds bytes only. Content such as `..` or a relative Machine path decodes, and
/// SpaceTerm Core refuses it with a typed error.
#[test]
fn transfer_validation_bounds_bytes_and_leaves_content_to_typed_errors() {
    use crate::transfer::*;
    let upload = |path: Vec<u8>, kind: EntryKind| {
        transfer(Request::Upload(Upload {
            destination: Destination::Path {
                path: MachinePath(b"relative".to_vec()),
                if_exists: IfExists::Refuse,
            },
            entries: vec![Entry {
                path: EntryPath(path),
                kind,
            }],
            more: false,
        }))
    };
    let directory = EntryKind::Directory {
        mode: 0,
        mtime: Mtime {
            seconds: 0,
            nanos: 0,
        },
    };
    assert!(
        decode_client(&client_bytes(&upload(
            b"../../etc".to_vec(),
            directory.clone()
        )))
        .is_ok()
    );
    let file = |hash: String| EntryKind::File {
        size: 0,
        hash: Hash(hash),
        mode: 0,
        mtime: Mtime {
            seconds: 0,
            nanos: 0,
        },
    };
    assert!(
        decode_client(&client_bytes(&upload(
            b"a".to_vec(),
            file("sha1:00".into())
        )))
        .is_ok()
    );
    for refused in [
        upload(vec![b'a'; limits::MAX_PATH_BYTES + 1], directory.clone()),
        upload(b"a".to_vec(), file("b".repeat(MAX_HASH_BYTES + 1))),
        upload(
            b"a".to_vec(),
            EntryKind::Symlink {
                target: LinkTarget(vec![b'a'; limits::MAX_PATH_BYTES + 1]),
            },
        ),
        upload(b"a".to_vec(), EntryKind::Unknown(Tag::new(&"a".repeat(33)))),
        upload(b"a".to_vec(), EntryKind::Unknown(Tag::new(""))),
        transfer(Request::Download(Download {
            paths: vec![MachinePath(vec![b'/'; limits::MAX_PATH_BYTES + 1])],
            recurse: false,
        })),
        request(Operation::DirectoryRead(directories::Operation::Entries {
            path: MachinePath(vec![b'/'; limits::MAX_PATH_BYTES + 1]),
        })),
    ] {
        assert_eq!(
            decode_client(&client_bytes(&refused)).unwrap_err(),
            DecodeError::OutOfBounds
        );
    }

    let listing = |rows: usize, name: usize| {
        let wire = encode_core(&reply(ReplyBody::Directory(Ok(
            directories::Value::Entries {
                entries: vec![
                    directories::DirectoryEntry {
                        name: vec![b'a'; name],
                        kind: directories::EntryType::File,
                    };
                    rows
                ],
                truncated: true,
            },
        ))))
        .unwrap();
        let mut assembler = Assembler::default();
        let mut decoded = Ok(None);
        for frame in &wire.frames {
            decoded = assembler.core(RawFrame::parse(frame).unwrap());
        }
        decoded.map(|message| message.is_some())
    };
    assert_eq!(listing(directories::MAX_ENTRY_ROWS, 1), Ok(true));
    assert_eq!(
        listing(directories::MAX_ENTRY_ROWS + 1, 1),
        Err(DecodeError::OutOfBounds)
    );
    assert_eq!(
        listing(2, directories::MAX_ENTRIES_BYTES / 2 + 1),
        Err(DecodeError::OutOfBounds)
    );
}

/// A data stream's header is its own frame, never a work message, and the item's raw bytes
/// start right after it.
#[test]
fn stream_headers_decode_only_on_data_streams() {
    use super::frame::{decode_stream_header, encode_stream_header};
    use crate::transfer::{StreamHeader, StreamToken};
    let header = StreamHeader {
        stream: StreamToken([2; 16]),
        offset: 7,
    };
    let mut stream = encode_stream_header(Kind::UploadStream, &header).unwrap();
    let used = stream.len();
    stream.extend_from_slice(b"raw bytes");
    for partial in 0..used {
        assert_eq!(
            decode_stream_header(Kind::UploadStream, &stream[..partial]),
            Ok(None)
        );
    }
    assert_eq!(
        decode_stream_header(Kind::UploadStream, &stream),
        Ok(Some((header, used)))
    );
    assert_eq!(
        decode_stream_header(Kind::DownloadStream, &stream),
        Err(DecodeError::Malformed),
        "each direction has its own kind"
    );
    assert_eq!(
        decode_stream_header(Kind::UploadStream, &[0, 0, 1, 2, 0x0b]),
        Err(DecodeError::Oversized),
        "a header is bounded before its body arrives"
    );
    assert_eq!(
        encode_stream_header(Kind::Request, &header),
        Err(super::frame::EncodeError::Unencodable)
    );

    let upload = RawFrame::parse(&stream[..used]).unwrap();
    assert_eq!(
        Assembler::default().client(upload).unwrap_err(),
        DecodeError::WrongDirection,
        "a header on a work connection is a violation"
    );
    let download =
        RawFrame::parse(&encode_stream_header(Kind::DownloadStream, &header).unwrap()).unwrap();
    assert_eq!(
        Assembler::default().core(download).unwrap_err(),
        DecodeError::WrongDirection
    );
}

fn preview_window() -> preview::Window {
    preview::Window {
        stamp: preview::Stamp(u64::MAX),
        source_columns: 120,
        source_rows: 40,
        columns: 80,
        row_count: 30,
        colors: screen::Colors {
            foreground: [1, 2, 3],
            background: [4, 5, 6],
            cursor: [7, 8, 9],
            cursor_text: [10, 11, 12],
            palette: vec![[0; 3]; 256],
            foreground_overridden: true,
            background_overridden: false,
            cursor_overridden: false,
            palette_overrides: [1, 0, 0, 1 << 63],
        },
        reversed: false,
        rows: vec![Row {
            index: 29,
            wrapped: true,
            runs: vec![Run {
                style: StyleRef::Default,
                link: None,
                text: "界".into(),
                cells: Cells::Explicit(vec![3, 0]),
            }],
        }],
    }
}

/// Work 3.3 replaced both preview operations in place, so the variants after them keep the
/// indices that released builds send: `Activate` stays 25 and `Transfer` 26.
#[test]
fn preview_windows_take_the_preview_slot_and_keep_later_indices() {
    use preview::{Anchor, Target};
    let target = Target {
        pane: [1; 32],
        anchor: Anchor::TopLeft,
        columns: 2,
        rows: 3,
        known: None,
    };
    let mut expected = vec![0, 0, 0, 40, 0x01, 7, 23, 1];
    expected.extend_from_slice(&[1; 32]);
    expected.extend_from_slice(&[0, 2, 3, 0]); // TopLeft, columns, rows, no stamp
    assert_eq!(
        client_bytes(&request(Operation::PanePreviewWindows(vec![target]))),
        expected
    );
    assert_eq!(
        client_bytes(&request(Operation::Activate {
            channel: Channel(1)
        })),
        [0, 0, 0, 4, 0x01, 7, 25, 1]
    );
    assert_eq!(
        core_bytes(&reply(ReplyBody::PanePreviewWindows(vec![
            preview::PaneWindow {
                pane: [2; 32],
                state: preview::WindowState::Missing,
            }
        ])))[..10],
        [0, 0, 0, 38, 0x42, 7, 0, 11, 1, 2]
    );
}

/// Work 3.4 appends why a session ended after the variants a work 3.3 client reads, and a work
/// 3.3 connection receives only the cause-free state.
#[test]
fn an_ended_cause_is_appended_and_left_out_below_work_3_4() {
    use preview::{PaneWindow, WindowState};
    let ended = WindowState::EndedWithCause {
        session: Some([7; 32]),
        cause: Some(pane::SessionEnd::Exited { code: 1 }),
    };
    let bytes = core_bytes(&reply(ReplyBody::PanePreviewWindows(vec![PaneWindow {
        pane: [2; 32],
        state: ended.clone(),
    }])));
    // The reply variant, one window, its Pane, then the state's variant index.
    assert_eq!(bytes[7..10], [11, 1, 2]);
    assert_eq!(bytes[41], 4);
    for cause in [
        None,
        Some(pane::SessionEnd::EndAllSessions),
        Some(pane::SessionEnd::Exited { code: u32::MAX }),
        Some(pane::SessionEnd::Signaled),
    ] {
        core_round_trip(reply(ReplyBody::PanePreviewWindows(vec![PaneWindow {
            pane: [2; 32],
            state: WindowState::EndedWithCause {
                session: None,
                cause,
            },
        }])));
    }
    let work = |minor| version::ProtocolVersion { major: 3, minor };
    assert_eq!(ended.clone().at(work(4)), ended);
    assert_eq!(
        ended.at(work(3)),
        WindowState::Ended {
            session: Some([7; 32])
        }
    );
    assert_eq!(WindowState::NotStarted.at(work(3)), WindowState::NotStarted);
}

/// A Work 3.3 reply with an ended session, as Work 3.3 builds encode it: request id 7, one
/// window for Pane `[2; 32]` whose session `[7; 32]` ended.
fn work_3_3_ended_reply() -> Vec<u8> {
    let mut bytes = vec![0, 0, 0, 71, 0x42, 7, 0, 11, 1];
    bytes.extend_from_slice(&[2; 32]);
    bytes.extend_from_slice(&[3, 1]); // `Ended`, then `Some`.
    bytes.extend_from_slice(&[7; 32]);
    bytes
}

/// An ended cause sent to a Work 3.3 connection encodes exactly as Work 3.3 builds send `Ended`.
#[test]
fn an_ended_cause_downgraded_to_work_3_3_encodes_as_work_3_3_did() {
    use preview::{PaneWindow, WindowState};
    let work_3_3 = version::ProtocolVersion { major: 3, minor: 3 };
    for cause in [None, Some(pane::SessionEnd::Exited { code: 1 })] {
        let state = WindowState::EndedWithCause {
            session: Some([7; 32]),
            cause,
        }
        .at(work_3_3);
        assert_eq!(
            core_bytes(&reply(ReplyBody::PanePreviewWindows(vec![PaneWindow {
                pane: [2; 32],
                state,
            }]))),
            work_3_3_ended_reply()
        );
    }
}

/// A window cut to a byte bound loses rows from the bottom, keeps its width, and encodes within
/// the bound whatever its stamp.
#[test]
fn a_preview_window_cut_to_a_bound_keeps_its_width_and_top_rows() {
    let row = |index| Row {
        index,
        wrapped: false,
        runs: vec![Run {
            style: StyleRef::Default,
            link: None,
            text: "x".repeat(80),
            cells: Cells::Narrow,
        }],
    };
    let mut window = preview::Window {
        stamp: preview::Stamp(0),
        // Rows 1, 3 and 5 are blank.
        rows: [0, 2, 4, 6].map(row).to_vec(),
        row_count: 8,
        ..preview_window()
    };
    let whole = window.encoded().unwrap().len();
    let mut same = window.clone();
    assert!(same.cut_to(whole + 9), "the widest stamp still fits");
    assert_eq!(same, window);

    assert!(window.cut_to(whole - 1));
    assert_eq!(window.row_count, 6, "the blank rows above the cut row stay");
    assert_eq!(window.rows, [0, 2, 4].map(row));
    assert_eq!(window.columns, 80);
    window.stamp = preview::Stamp(u64::MAX);
    assert!(window.encoded().unwrap().len() < whole);
    window.stamp = preview::Stamp(0);

    let bytes = window.encoded().unwrap().len();
    let mut top = window.clone();
    assert!(top.cut_to(bytes - 81 * 2));
    assert_eq!((top.row_count, top.rows.len()), (2, 1));
    assert!(!window.cut_to(bytes - 81 * 3), "not even the top row fits");
}

/// A cut that crosses 128 also shortens the varints of the row count and the rows' length, and
/// drops only blank rows when that alone fits.
#[test]
fn a_preview_window_cut_below_128_rows_counts_the_shorter_varints() {
    let row = |index| Row {
        index,
        wrapped: false,
        runs: vec![Run {
            style: StyleRef::Default,
            link: None,
            text: "x".into(),
            cells: Cells::Narrow,
        }],
    };
    let widest = |window: &preview::Window| {
        let mut window = window.clone();
        window.stamp = preview::Stamp(u64::MAX);
        window.encoded().unwrap().len()
    };
    // Only the row count crosses 128, then both counts do.
    for populated in [vec![0, 127], (0..128).collect()] {
        let window = preview::Window {
            row_count: 128,
            rows: populated.iter().copied().map(row).collect(),
            ..preview_window()
        };
        let kept = preview::Window {
            row_count: 127,
            rows: populated[..populated.len() - 1]
                .iter()
                .copied()
                .map(row)
                .collect(),
            ..window.clone()
        };
        let mut cut = window.clone();
        assert!(cut.cut_to(widest(&kept)), "{} rows", populated.len());
        assert_eq!(cut, kept, "{} rows", populated.len());
    }

    // A window one byte over whose last row is blank fits by dropping blank rows to 127, and
    // keeps every stored row.
    let window = preview::Window {
        row_count: 128,
        rows: vec![row(0), row(100)],
        ..preview_window()
    };
    let mut cut = window.clone();
    assert!(cut.cut_to(widest(&window) - 1));
    assert_eq!(
        cut,
        preview::Window {
            row_count: 127,
            ..window
        }
    );
}

#[test]
fn preview_windows_round_trip_and_refuse_what_no_request_can_ask_for() {
    use preview::{Anchor, Capture, PaneWindow, Stamp, Target, WindowState};
    let target = |pane: u8| Target {
        pane: [pane; 32],
        anchor: Anchor::TopLeft,
        columns: u16::MAX,
        rows: u16::MAX,
        known: Some(Stamp(9)),
    };
    let accepted = |operation: Operation| {
        decode_client(&client_bytes(&request(operation)))
            .unwrap()
            .is_some()
    };
    // A size beyond any grid is clamped by SpaceTerm Core, never refused.
    let most: Vec<_> = (0..preview::MAX_WINDOW_PANES as u8).map(target).collect();
    assert!(accepted(Operation::PanePreviewWindows(most.clone())));
    client_round_trip(request(Operation::PanePreviewWindows(most.clone())));
    for refused in [
        Vec::new(),
        (0..=preview::MAX_WINDOW_PANES as u8).map(target).collect(),
        vec![target(1), target(1)],
        vec![Target {
            columns: 0,
            ..target(1)
        }],
        vec![Target {
            rows: 0,
            ..target(1)
        }],
    ] {
        let wire = encode_client(&request(Operation::PanePreviewWindows(refused))).unwrap();
        assert_eq!(
            Assembler::default()
                .client(RawFrame::parse(&wire.frames[0]).unwrap())
                .unwrap_err(),
            DecodeError::OutOfBounds
        );
    }

    let live = |capture| PaneWindow {
        pane: [3; 32],
        state: WindowState::Live {
            session: [4; 32],
            capture,
        },
    };
    core_round_trip(reply(ReplyBody::PanePreviewWindows(vec![
        PaneWindow {
            pane: [1; 32],
            state: WindowState::Missing,
        },
        PaneWindow {
            pane: [2; 32],
            state: WindowState::NotStarted,
        },
        live(Capture::Screen(preview_window())),
        live(Capture::Unchanged),
        live(Capture::Unavailable),
        PaneWindow {
            pane: [5; 32],
            state: WindowState::Ended { session: None },
        },
        PaneWindow {
            pane: [6; 32],
            state: WindowState::Ended {
                session: Some([7; 32]),
            },
        },
    ])));
    let refused = |change: &dyn Fn(&mut preview::Window)| {
        let mut window = preview_window();
        change(&mut window);
        let message = reply(ReplyBody::PanePreviewWindows(vec![live(Capture::Screen(
            window,
        ))]));
        let wire = encode_core(&message).unwrap();
        Assembler::default()
            .core(RawFrame::parse(&wire.frames[0]).unwrap())
            .err()
            == Some(DecodeError::OutOfBounds)
    };
    assert!(!refused(&|_| {}));
    // Sent larger than the source is a later anchor's business, not a bound.
    assert!(!refused(&|window| window.source_rows = 1));
    assert!(refused(&|window| window.columns = pane::MAX_COLUMNS + 1));
    assert!(refused(&|window| window.row_count = 0));
    assert!(refused(&|window| window.source_columns = 0));
    assert!(refused(&|window| window.source_rows = pane::MAX_ROWS + 1));
    assert!(refused(&|window| window
        .colors
        .palette
        .pop()
        .map_or((), drop)));
    assert!(refused(&|window| window.rows[0].index = 30));
    assert!(refused(&|window| window.columns = 1));
    assert!(refused(&|window| window.rows[0].runs[0].link = Some(0)));
    assert!(refused(
        &|window| window.rows[0].runs[0].style = StyleRef::Id(1)
    ));
    // A spacer head ends a soft-wrapped row, as in a screen update.
    let head = Run {
        style: StyleRef::Default,
        link: None,
        text: String::new(),
        cells: Cells::SpacerHead,
    };
    let narrow = Run {
        style: StyleRef::Default,
        link: None,
        text: "x".into(),
        cells: Cells::Narrow,
    };
    // The spacer head fills the window's last column.
    let wide_text = Run {
        text: "x".repeat(79),
        ..narrow.clone()
    };
    assert!(!refused(&|window| {
        window.rows[0].runs = vec![wide_text.clone(), head.clone()];
    }));
    assert!(refused(&|window| {
        window.rows[0].runs = vec![narrow.clone(), head.clone()];
    }));
    assert!(refused(&|window| {
        window.rows[0].wrapped = false;
        window.rows[0].runs = vec![head.clone(), narrow.clone()];
    }));
    assert!(refused(&|window| {
        window.rows[0].runs = vec![head.clone(), narrow.clone()];
    }));
    assert!(refused(&|window| {
        window.rows[0].wrapped = false;
        window.rows[0].runs = vec![narrow.clone(), head.clone()];
    }));
    let empty = reply(ReplyBody::PanePreviewWindows(Vec::new()));
    let wire = encode_core(&empty).unwrap();
    assert_eq!(
        Assembler::default()
            .core(RawFrame::parse(&wire.frames[0]).unwrap())
            .unwrap_err(),
        DecodeError::OutOfBounds
    );
}
