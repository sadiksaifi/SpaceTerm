use super::fake::{Core, blake3_hash, capabilities};
use super::{MemorySource, contents, events};
use crate::transfer::*;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

fn staging() -> Destination {
    Destination::Staging {
        owner: Owner::Pane([7; 32]),
    }
}

fn transfers(core: &std::sync::Arc<Core>, policy: ResumePolicy) -> Transfers {
    Transfers::new(core.route(), policy)
}

fn quick() -> ResumePolicy {
    ResumePolicy {
        reconnect_for: Duration::from_secs(5),
        in_progress_for: Duration::from_secs(5),
    }
}

fn finished(events: &[TransferEvent<MachinePath>]) -> &TransferSummary {
    match events.last() {
        Some(TransferEvent::Finished(summary)) => summary,
        other => panic!("the upload did not finish: {other:?}"),
    }
}

fn placed(events: &[TransferEvent<MachinePath>]) -> Vec<(u32, Vec<u8>)> {
    events
        .iter()
        .filter_map(|event| match event {
            TransferEvent::Placed { item, path } => Some((*item, path.0.clone())),
            _ => None,
        })
        .collect()
}

#[test]
fn upload_hashes_streams_and_commits_a_file_and_a_folder_tree() {
    let core = Core::new();
    let photo = contents(1, 700 * 1024);
    let nested = contents(2, 300 * 1024);
    let source = MemorySource::new()
        .file(0, "photo.png", photo.clone())
        .directory(1, "notes")
        .file(1, "notes/today.txt", nested.clone())
        .file(1, "notes/empty", Vec::new())
        .symlink(1, "notes/latest", b"today.txt");
    let transfer = transfers(&core, quick()).upload(Box::new(source), staging());
    let events = events(&transfer);

    let summary = finished(&events);
    assert!(
        summary
            .entries
            .iter()
            .all(|entry| entry.status == EntryStatus::Placed)
    );
    assert_eq!(
        summary
            .entries
            .iter()
            .map(|entry| (entry.item, entry.kind, entry.bytes))
            .collect::<Vec<_>>(),
        [
            (0, ItemKind::File, photo.len() as u64),
            (1, ItemKind::Directory, 0),
            (1, ItemKind::File, nested.len() as u64),
            (1, ItemKind::File, 0),
            (1, ItemKind::Symlink, 0),
        ]
    );
    assert_eq!(
        placed(&events),
        [
            (0, b"/staging/photo.png".to_vec()),
            (1, b"/staging/notes".to_vec())
        ]
    );
    let state = core.state();
    assert_eq!(state.placed[&b"/staging/photo.png"[..]], photo);
    assert_eq!(state.placed[&b"/staging/notes/today.txt"[..]], nested);
    assert_eq!(state.received.values().sum::<u64>(), 1000 * 1024);
    drop(state);

    let progress = events
        .iter()
        .filter_map(|event| match event {
            TransferEvent::Progress(progress) => Some(*progress),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(progress[0].phase, TransferPhase::Preparing);
    assert!(
        progress
            .iter()
            .any(|progress| progress.phase == TransferPhase::Receiving)
    );
    let last = progress.last().unwrap();
    assert_eq!(last.transfer_total, 1000 * 1024);
    assert_eq!(last.transfer_done, 1000 * 1024);
    let last_photo = progress
        .iter()
        .rfind(|progress| progress.item == 0)
        .unwrap();
    assert_eq!(
        (last_photo.confirmed, last_photo.item_total),
        (700 * 1024, 700 * 1024)
    );
}

#[test]
fn upload_sends_only_what_core_lacks_and_skips_hashing_a_supplied_hash() {
    let core = Core::new();
    let whole = contents(3, 400 * 1024);
    let half = contents(4, 600 * 1024);
    {
        let mut state = core.state();
        state.partials.insert(blake3_hash(&whole), whole.clone());
        state
            .partials
            .insert(blake3_hash(&half), half[..200 * 1024].to_vec());
    }
    let source = MemorySource::new()
        .hashed_file(0, "whole.bin", whole.clone(), blake3_hash(&whole))
        .hashed_file(1, "half.bin", half.clone(), blake3_hash(&half));
    let read = source.read.clone();
    let transfer = transfers(&core, quick()).upload(Box::new(source), staging());
    let events = events(&transfer);

    finished(&events);
    let state = core.state();
    assert_eq!(
        state.received.get(&0),
        None,
        "Core already had the whole file"
    );
    assert_eq!(state.received[&1], 400 * 1024, "only the missing tail");
    assert_eq!(state.placed[&b"/staging/half.bin"[..]], half);
    assert_eq!(state.placed[&b"/staging/whole.bin"[..]], whole);
    assert_eq!(
        read.load(Ordering::Relaxed),
        400 * 1024,
        "nothing read to hash"
    );
}

#[test]
fn upload_splits_a_large_manifest_into_append_requests_that_each_fit_one_request() {
    let core = Core::new();
    let name = "n".repeat(240);
    let paths = (0..5000)
        .map(|index| &*format!("tree/{index:05}{name}").leak())
        .collect::<Vec<&'static str>>();
    let mut source = MemorySource::new().directory(0, "tree");
    for path in &paths {
        source = source.symlink(0, path, &[b'x'; 200]);
    }
    let transfer = transfers(&core, quick()).upload(Box::new(source), staging());
    finished(&events(&transfer));

    let state = core.state();
    let opening = state
        .requests
        .iter()
        .filter(|request| matches!(request, Request::Upload(_) | Request::Append { .. }))
        .collect::<Vec<_>>();
    assert!(opening.len() >= 3, "{} requests", opening.len());
    let mut sent = Vec::new();
    for (index, request) in opening.iter().enumerate() {
        let (entries, more) = match request {
            Request::Upload(upload) if index == 0 => (&upload.entries, upload.more),
            Request::Append { entries, more, .. } if index > 0 => (entries, *more),
            _ => panic!("Upload opens and Append continues"),
        };
        assert_eq!(more, index + 1 < opening.len());
        let encoded = crate::protocol::frame::encode_client(
            &crate::protocol::ClientMessage::Request(Box::new(crate::protocol::Request {
                id: crate::protocol::RequestId(1),
                operation: crate::protocol::Operation::Transfer((*request).clone()),
            })),
        )
        .expect("each request fits one frame");
        assert_eq!(encoded.frames.len(), 1);
        sent.extend(entries.iter().map(|entry| entry.path.0.clone()));
    }
    let mut expected = vec![b"tree".to_vec()];
    expected.extend(paths.iter().map(|path| path.as_bytes().to_vec()));
    assert_eq!(sent, expected);
}

#[test]
fn upload_opens_again_after_the_reply_to_an_applied_append_was_lost() {
    let core = Core::new();
    core.state().faults.lose_append_reply = true;
    let name = "n".repeat(240);
    let paths = (0..3000)
        .map(|index| &*format!("tree/{index:05}{name}").leak())
        .collect::<Vec<&'static str>>();
    let mut source =
        MemorySource::new()
            .directory(0, "tree")
            .file(0, "tree/data.bin", contents(11, 64 * 1024));
    for path in &paths {
        source = source.symlink(0, path, &[b'x'; 200]);
    }
    let transfer = transfers(&core, quick()).upload(Box::new(source), staging());
    let events = events(&transfer);
    assert!(
        finished(&events)
            .entries
            .iter()
            .all(|entry| entry.status == EntryStatus::Placed)
    );
    assert_eq!(
        core.requests(|request| matches!(request, Request::Upload(_))),
        2
    );
    assert_eq!(core.state().received[&1], 64 * 1024, "no byte sent twice");
    // The superseded transfer lets go of what it reserved before the new one opens.
    let opening = core
        .state()
        .requests
        .iter()
        .filter_map(|request| match request {
            Request::Upload(_) => Some("upload"),
            Request::Cancel { .. } => Some("cancel"),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(opening[..3], ["upload", "cancel", "upload"]);
}

#[test]
fn upload_refuses_what_core_cannot_take_before_opening() {
    let source = || {
        MemorySource::new()
            .directory(0, "d")
            .file(0, "d/a", vec![1])
            .file(0, "d/b", vec![2])
    };
    type Limit = fn(&mut Capabilities);
    let cases: [(Limit, TransferError); 4] = [
        (|c| c.max_entries = 2, TransferError::Core(Error::Capacity)),
        (
            |c| c.max_manifest_bytes = 100,
            TransferError::Core(Error::Capacity),
        ),
        (
            |c| c.directions.retain(|tag| tag.0 != tags::TO_CORE),
            TransferError::Unsupported,
        ),
        (
            |c| c.entries.retain(|tag| tag.0 != tags::DIRECTORY),
            TransferError::Unsupported,
        ),
    ];
    for (limit, expected) in cases {
        let core = Core::new();
        let mut capabilities = capabilities();
        limit(&mut capabilities);
        core.state().capabilities = Some(capabilities);
        let transfer = transfers(&core, quick()).upload(Box::new(source()), staging());
        let events = events(&transfer);
        assert_eq!(events.last(), Some(&TransferEvent::Failed(expected)));
        assert_eq!(
            core.requests(|request| matches!(request, Request::Upload(_))),
            0
        );
    }
}

#[test]
fn upload_resumes_from_what_core_holds_after_the_link_drops() {
    let core = Core::new();
    let bytes = contents(5, 1024 * 1024);
    core.state().faults.drop_link_after = Some(400 * 1024);
    let source = MemorySource::new().file(0, "big.bin", bytes.clone());
    let transfer = transfers(&core, quick()).upload(Box::new(source), staging());
    finished(&events(&transfer));

    let state = core.state();
    assert_eq!(state.placed[&b"/staging/big.bin"[..]], bytes);
    assert_eq!(state.received[&0], bytes.len() as u64, "no byte sent twice");
    assert_eq!(
        state
            .requests
            .iter()
            .filter(|request| matches!(request, Request::Resume { .. }))
            .count(),
        1
    );
}

#[test]
fn upload_opens_again_after_core_forgot_it_and_resumes_the_partial_by_digest() {
    let core = Core::new();
    let bytes = contents(6, 1024 * 1024);
    {
        let mut state = core.state();
        state.faults.drop_link_after = Some(300 * 1024);
        state.faults.restart_on_drop = true;
    }
    let source = MemorySource::new().file(0, "big.bin", bytes.clone());
    let transfer = transfers(&core, quick()).upload(Box::new(source), staging());
    finished(&events(&transfer));

    let state = core.state();
    assert_eq!(state.placed[&b"/staging/big.bin"[..]], bytes);
    assert_eq!(state.received[&0], bytes.len() as u64);
    assert_eq!(
        state
            .requests
            .iter()
            .filter(|request| matches!(request, Request::Upload(_)))
            .count(),
        2
    );
}

#[test]
fn upload_sends_a_file_again_once_after_it_fails_verification() {
    let core = Core::new();
    let bytes = contents(7, 300 * 1024);
    core.state().faults.corrupt_once.insert(0);
    let source = MemorySource::new().file(0, "a.bin", bytes.clone());
    let transfer = transfers(&core, quick()).upload(Box::new(source), staging());
    let seen = events(&transfer);
    assert_eq!(finished(&seen).entries[0].status, EntryStatus::Placed);
    assert_eq!(core.state().placed[&b"/staging/a.bin"[..]], bytes);
    assert_eq!(core.state().received[&0], 2 * bytes.len() as u64);

    let core = Core::new();
    core.state().faults.corrupt_always.insert(0);
    let source = MemorySource::new().file(0, "a.bin", bytes.clone());
    let transfer = transfers(&core, quick()).upload(Box::new(source), staging());
    let seen = events(&transfer);
    assert_eq!(
        finished(&seen).entries[0].status,
        EntryStatus::Failed(Error::IntegrityFailed)
    );
    assert_eq!(
        core.state().received[&0],
        2 * bytes.len() as u64,
        "one restart only"
    );
    assert!(placed(&seen).is_empty());
}

#[test]
fn upload_waits_while_another_writer_holds_the_partial_within_the_policy() {
    let core = Core::new();
    let bytes = contents(8, 64 * 1024);
    let started = Instant::now();
    core.state().faults.in_progress_until = Some(started + Duration::from_millis(300));
    let source = MemorySource::new().file(0, "a.bin", bytes.clone());
    let transfer = transfers(&core, quick()).upload(Box::new(source.clone()), staging());
    finished(&events(&transfer));
    assert!(started.elapsed() >= Duration::from_millis(300));
    assert_eq!(core.state().placed[&b"/staging/a.bin"[..]], bytes);

    let core = Core::new();
    core.state().faults.in_progress_until = Some(Instant::now() + Duration::from_secs(60));
    let policy = ResumePolicy {
        in_progress_for: Duration::from_millis(300),
        ..quick()
    };
    let transfer = transfers(&core, policy).upload(Box::new(source), staging());
    assert_eq!(
        events(&transfer).last(),
        Some(&TransferEvent::Failed(TransferError::Core(
            Error::UploadInProgress
        )))
    );
}

#[test]
fn upload_repeats_a_commit_whose_reply_was_lost() {
    let core = Core::new();
    let bytes = contents(9, 10 * 1024);
    core.state().faults.lose_commit_reply = true;
    let source = MemorySource::new().file(0, "a.bin", bytes.clone());
    let transfer = transfers(&core, quick()).upload(Box::new(source), staging());
    let events = events(&transfer);
    assert_eq!(placed(&events), [(0, b"/staging/a.bin".to_vec())]);
    assert_eq!(
        core.requests(|request| matches!(request, Request::Commit { .. })),
        2
    );
    assert_eq!(
        core.requests(|request| matches!(request, Request::Upload(_))),
        1
    );
}

#[test]
fn a_cancel_while_the_commit_runs_waits_for_its_outcome_and_reports_what_was_placed() {
    let core = Core::new();
    core.state().faults.hold_commit_reply = true;
    let source = MemorySource::new().file(0, "a.bin", contents(12, 10 * 1024));
    let transfer = transfers(&core, quick()).upload(Box::new(source), staging());
    core.wait_until("the commit runs", |state| state.held_reply.is_some());
    transfer.cancel();
    core.wait_until("Core hears of the cancel", |state| {
        state
            .requests
            .iter()
            .any(|request| matches!(request, Request::Cancel { .. }))
    });
    core.release_held_reply();
    let events = events(&transfer);
    assert_eq!(placed(&events), [(0, b"/staging/a.bin".to_vec())]);
    finished(&events);
}

#[test]
fn a_cancel_while_the_commit_reconnects_reaches_core_before_the_commit_again() {
    let core = Core::new();
    core.state().faults.lose_commit_unapplied = true;
    let source = MemorySource::new().file(0, "a.bin", contents(15, 10 * 1024));
    let transfer = transfers(&core, quick()).upload(Box::new(source), staging());
    core.wait_until("the commit waits for a new link", |state| {
        state.refused_connects > 0
    });
    transfer.cancel();
    // The cancel arrives while there is no link to tell.
    std::thread::sleep(Duration::from_millis(50));
    core.state().faults.refuse_connects = false;
    let events = events(&transfer);
    assert_eq!(
        events.last(),
        Some(&TransferEvent::Failed(TransferError::Cancelled))
    );
    assert!(placed(&events).is_empty());
    assert!(core.state().placed.is_empty(), "Core placed nothing");
    let state = core.state();
    let after_loss = state
        .requests
        .iter()
        .skip_while(|request| !matches!(request, Request::Commit { .. }))
        .skip(1)
        .find(|request| matches!(request, Request::Commit { .. } | Request::Cancel { .. }));
    assert!(
        matches!(after_loss, Some(Request::Cancel { .. })),
        "the cancel goes first on the new link"
    );
}

#[test]
fn a_cancel_lost_with_its_link_reaches_core_before_the_commit_is_sent_again() {
    let core = Core::new();
    {
        let mut state = core.state();
        state.faults.hold_commit_request = true;
        state.faults.lose_cancel = true;
    }
    let source = MemorySource::new().file(0, "a.bin", contents(17, 10 * 1024));
    let transfer = transfers(&core, quick()).upload(Box::new(source), staging());
    core.wait_until("the commit waits unapplied", |state| {
        state.held_request.is_some()
    });
    transfer.cancel();
    core.wait_until("the cancel is lost with the link", |state| {
        state.lost_cancels == 1
    });
    // The commit never applied on the link that ended, so the engine sends it again.
    core.release_held_request();
    let events = events(&transfer);
    assert_eq!(
        events.last(),
        Some(&TransferEvent::Failed(TransferError::Cancelled))
    );
    assert!(core.state().placed.is_empty(), "Core placed nothing");
    let state = core.state();
    let first = state
        .requests
        .iter()
        .find(|request| matches!(request, Request::Commit { .. } | Request::Cancel { .. }));
    assert!(
        matches!(first, Some(Request::Cancel { .. })),
        "the cancel reaches Core before any commit"
    );
}

#[test]
fn a_cancel_before_the_first_plan_still_releases_the_transfer_on_core() {
    let core = Core::new();
    core.state().faults.hold_upload_reply = true;
    let source = MemorySource::new().file(0, "a.bin", contents(16, 10 * 1024));
    let transfer = transfers(&core, quick()).upload(Box::new(source), staging());
    core.wait_until("Core opened the upload", |state| state.held_reply.is_some());
    transfer.cancel();
    // The engine stops before the late reply names the transfer.
    std::thread::sleep(Duration::from_millis(50));
    core.release_held_reply();
    let events = events(&transfer);
    assert_eq!(
        events.last(),
        Some(&TransferEvent::Failed(TransferError::Cancelled))
    );
    assert_eq!(
        core.requests(|request| matches!(request, Request::Cancel { .. })),
        1
    );
}

#[test]
fn a_cancel_while_the_link_reconnects_still_reaches_core_when_the_link_returns() {
    let core = Core::new();
    let bytes = contents(18, 2 * 1024 * 1024);
    core.state().faults.gate_after = Some(256 * 1024);
    let source = MemorySource::new().file(0, "a.bin", bytes.clone());
    let hash = blake3_hash(&bytes);
    let transfer = transfers(&core, quick()).upload(Box::new(source), staging());
    core.wait_for_gate();
    // The link ends, and no new one comes up for now.
    core.state().faults.refuse_connects = true;
    core.release();
    core.wait_until("the engine reconnects", |state| state.refused_connects > 0);
    transfer.cancel();
    let refused = core.state().refused_connects;
    core.wait_until("the cancel waits for a link", |state| {
        state.refused_connects > refused
    });
    core.state().faults.refuse_connects = false;
    let events = events(&transfer);
    assert_eq!(
        events.last(),
        Some(&TransferEvent::Failed(TransferError::Cancelled))
    );
    assert_eq!(
        core.requests(|request| matches!(request, Request::Cancel { .. })),
        1
    );
    assert!(!core.state().partials.contains_key(&hash));
}

#[test]
fn cancel_discards_partials_on_core_and_detach_keeps_them() {
    for stop in [Stop::Cancel, Stop::Detach] {
        let core = Core::new();
        let bytes = contents(10, 2 * 1024 * 1024);
        core.state().faults.gate_after = Some(256 * 1024);
        let source = MemorySource::new().file(0, "a.bin", bytes.clone());
        let hash = blake3_hash(&bytes);
        let transfer = transfers(&core, quick()).upload(Box::new(source), staging());
        core.wait_for_gate();
        match stop {
            Stop::Cancel => transfer.cancel(),
            Stop::Detach => transfer.detach(),
        }
        let events = events(&transfer);
        core.release();
        let cancels = core.requests(|request| matches!(request, Request::Cancel { .. }));
        match stop {
            Stop::Cancel => {
                assert_eq!(
                    events.last(),
                    Some(&TransferEvent::Failed(TransferError::Cancelled))
                );
                assert_eq!(cancels, 1);
                assert!(!core.state().partials.contains_key(&hash));
            }
            Stop::Detach => {
                assert!(
                    events
                        .iter()
                        .all(|event| matches!(event, TransferEvent::Progress(_)))
                );
                assert_eq!(cancels, 0);
                assert!(!core.state().partials[&hash].is_empty());
            }
        }
    }
}

#[derive(Clone, Copy)]
enum Stop {
    Cancel,
    Detach,
}
