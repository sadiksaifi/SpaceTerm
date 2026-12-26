use super::fake::{Core, FakeKind};
use super::{Scratch, contents, events};
use crate::transfer::*;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

fn quick() -> ResumePolicy {
    ResumePolicy {
        reconnect_for: Duration::from_secs(5),
        in_progress_for: Duration::from_secs(5),
    }
}

fn download(
    core: &Arc<Core>,
    policy: ResumePolicy,
    paths: &[&str],
    parent: &Path,
    names: &[&str],
) -> Vec<TransferEvent<PathBuf>> {
    let sink = FsDownloadSink::new(
        parent.to_path_buf(),
        names.iter().map(Into::into).collect(),
        IfExists::Replace,
    );
    let transfer = Transfers::new(core.route(), policy).download(
        paths
            .iter()
            .map(|path| MachinePath(path.as_bytes().to_vec()))
            .collect(),
        true,
        Box::new(sink),
    );
    events(&transfer)
}

fn finished(events: &[TransferEvent<PathBuf>]) -> &TransferSummary {
    match events.last() {
        Some(TransferEvent::Finished(summary)) => summary,
        other => panic!("the download did not finish: {other:?}"),
    }
}

/// Names in `folder` that look like download partials.
fn partials(folder: &Path) -> Vec<String> {
    std::fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.starts_with(".spaceterm-"))
        .collect()
}

fn serve(core: &Arc<Core>, path: &str, tree: Vec<(Option<&'static str>, FakeKind)>) {
    core.state().trees.insert(path.as_bytes().to_vec(), tree);
}

fn pulls(core: &Arc<Core>, entry: u32) -> usize {
    core.requests(
        |request| matches!(request, Request::Pull { entry: pulled, .. } if *pulled == entry),
    )
}

#[test]
fn download_writes_a_file_and_a_tree_under_the_requested_names_and_releases_the_transfer() {
    let core = Core::new();
    let note = contents(20, 100 * 1024);
    let big = contents(21, 700 * 1024);
    serve(
        &core,
        "/srv/note.txt",
        vec![(None, FakeKind::File(note.clone()))],
    );
    serve(
        &core,
        "/srv/project",
        vec![
            (None, FakeKind::Directory),
            (Some("sub"), FakeKind::Directory),
            (Some("sub/big.bin"), FakeKind::File(big.clone())),
            (Some("sub/empty"), FakeKind::File(Vec::new())),
            (Some("latest"), FakeKind::Symlink(b"sub/big.bin")),
        ],
    );
    let scratch = Scratch::new();
    let events = download(
        &core,
        quick(),
        &["/srv/note.txt", "/srv/project"],
        &scratch.0,
        &["renamed.txt", "copy"],
    );

    let summary = finished(&events);
    assert!(
        summary
            .entries
            .iter()
            .all(|entry| entry.status == EntryStatus::Placed)
    );
    let placed = events
        .iter()
        .filter_map(|event| match event {
            TransferEvent::Placed { item, path } => Some((*item, path.clone())),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        placed,
        [(0, scratch.path("renamed.txt")), (1, scratch.path("copy"))]
    );
    assert_eq!(std::fs::read(scratch.path("renamed.txt")).unwrap(), note);
    assert_eq!(
        std::fs::read(scratch.path("copy/sub/big.bin")).unwrap(),
        big
    );
    assert_eq!(std::fs::read(scratch.path("copy/sub/empty")).unwrap(), b"");
    assert_eq!(
        std::fs::read_link(scratch.path("copy/latest")).unwrap(),
        Path::new("sub/big.bin")
    );
    let mode = |path: &str| {
        std::fs::metadata(scratch.path(path))
            .unwrap()
            .permissions()
            .mode()
            & 0o7777
    };
    assert_eq!(
        (mode("renamed.txt"), mode("copy"), mode("copy/sub")),
        (0o640, 0o750, 0o750)
    );
    assert_eq!(
        std::fs::metadata(scratch.path("renamed.txt"))
            .unwrap()
            .modified()
            .unwrap(),
        std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000)
    );
    assert!(partials(&scratch.0).is_empty());
    assert!(partials(&scratch.path("copy/sub")).is_empty());
    assert_eq!(
        core.requests(|request| matches!(request, Request::Cancel { .. })),
        1
    );
    let last = events
        .iter()
        .rev()
        .find_map(|event| match event {
            TransferEvent::Progress(progress) => Some(*progress),
            _ => None,
        })
        .unwrap();
    assert_eq!(
        (last.transfer_done, last.transfer_total),
        (800 * 1024, 800 * 1024)
    );
}

#[test]
fn a_rerun_resumes_the_partial_an_interrupted_download_left_beside_its_destination() {
    let core = Core::new();
    let bytes = contents(22, 1024 * 1024);
    serve(
        &core,
        "/srv/big.bin",
        vec![(None, FakeKind::File(bytes.clone()))],
    );
    core.state().faults.drop_download_after = Some(300 * 1024);
    let scratch = Scratch::new();
    let gone = ResumePolicy {
        reconnect_for: Duration::ZERO,
        ..quick()
    };
    let events = download(&core, gone, &["/srv/big.bin"], &scratch.0, &["big.bin"]);
    assert_eq!(
        events.last(),
        Some(&TransferEvent::Failed(TransferError::Disconnected))
    );
    assert!(
        !scratch.path("big.bin").exists(),
        "nothing half-written in place"
    );
    assert_eq!(partials(&scratch.0).len(), 1);
    let served = core.state().served_total;
    assert!(served >= 300 * 1024);

    let events = download(&core, quick(), &["/srv/big.bin"], &scratch.0, &["big.bin"]);
    finished(&events);
    assert_eq!(std::fs::read(scratch.path("big.bin")).unwrap(), bytes);
    assert_eq!(
        core.state().served_total,
        bytes.len() as u64,
        "the rerun pulled only the missing tail"
    );
    assert!(partials(&scratch.0).is_empty());
}

#[test]
fn download_reconnects_and_pulls_from_the_bytes_written_after_the_link_drops() {
    let core = Core::new();
    let bytes = contents(23, 1024 * 1024);
    serve(
        &core,
        "/srv/big.bin",
        vec![(None, FakeKind::File(bytes.clone()))],
    );
    core.state().faults.drop_download_after = Some(400 * 1024);
    let scratch = Scratch::new();
    finished(&download(
        &core,
        quick(),
        &["/srv/big.bin"],
        &scratch.0,
        &["big.bin"],
    ));
    assert_eq!(std::fs::read(scratch.path("big.bin")).unwrap(), bytes);
    assert_eq!(core.state().served_total, bytes.len() as u64);
    assert_eq!(pulls(&core, 0), 2);
}

#[test]
fn a_download_whose_device_was_unpaired_ends_without_waiting_to_reconnect() {
    let core = Core::new();
    let bytes = contents(29, 1024 * 1024);
    serve(&core, "/srv/big.bin", vec![(None, FakeKind::File(bytes))]);
    {
        let mut state = core.state();
        state.faults.drop_download_after = Some(400 * 1024);
        state.faults.revoke_on_drop = true;
    }
    let scratch = Scratch::new();
    let events = download(&core, quick(), &["/srv/big.bin"], &scratch.0, &["big.bin"]);
    assert_eq!(
        events.last(),
        Some(&TransferEvent::Failed(TransferError::Route(
            crate::CoreError::Direct(crate::direct::DirectError::Revoked)
        )))
    );
    // One attempt to resume, and one to cancel.
    assert_eq!(core.state().refused_connects, 2);
}

#[test]
fn download_asks_for_its_manifest_again_after_core_forgot_it_and_pulls_on_from_its_partial() {
    let core = Core::new();
    let bytes = contents(28, 1024 * 1024);
    serve(
        &core,
        "/srv/big.bin",
        vec![(None, FakeKind::File(bytes.clone()))],
    );
    {
        let mut state = core.state();
        state.faults.drop_download_after = Some(400 * 1024);
        state.faults.restart_on_drop = true;
    }
    let scratch = Scratch::new();
    finished(&download(
        &core,
        quick(),
        &["/srv/big.bin"],
        &scratch.0,
        &["big.bin"],
    ));
    assert_eq!(std::fs::read(scratch.path("big.bin")).unwrap(), bytes);
    assert_eq!(
        core.state().served_total,
        bytes.len() as u64,
        "no byte served twice"
    );
    assert_eq!(
        core.requests(|request| matches!(request, Request::Download(_))),
        2
    );
}

#[test]
fn a_core_restart_with_two_pulls_in_flight_pulls_both_on() {
    let core = Core::new();
    let (one, two) = (contents(29, 1024 * 1024), contents(30, 1024 * 1024));
    serve(
        &core,
        "/srv/pair",
        vec![
            (None, FakeKind::Directory),
            (Some("one.bin"), FakeKind::File(one.clone())),
            (Some("two.bin"), FakeKind::File(two.clone())),
        ],
    );
    // Core forgets the download before both files pull, and both refusals arrive together.
    {
        let mut state = core.state();
        state.faults.forget_download_once = true;
        state.faults.hold_pull_replies = 2;
    }
    let scratch = Scratch::new();
    let sink = FsDownloadSink::new(scratch.0.clone(), vec!["pair".into()], IfExists::Replace);
    let transfer = Transfers::new(core.route(), quick()).download(
        vec![MachinePath(b"/srv/pair".to_vec())],
        true,
        Box::new(sink),
    );
    core.wait_until("both pulls wait for their replies", |state| {
        state.held_pulls.len() == 2
    });
    core.release_held_pulls();
    finished(&events(&transfer));
    assert_eq!(std::fs::read(scratch.path("pair/one.bin")).unwrap(), one);
    assert_eq!(std::fs::read(scratch.path("pair/two.bin")).unwrap(), two);
}

#[test]
fn download_starts_a_file_over_once_after_a_hash_mismatch() {
    let core = Core::new();
    let bytes = contents(24, 300 * 1024);
    serve(
        &core,
        "/srv/a.bin",
        vec![(None, FakeKind::File(bytes.clone()))],
    );
    core.state().faults.serve_corrupt_once.insert(0);
    let scratch = Scratch::new();
    finished(&download(
        &core,
        quick(),
        &["/srv/a.bin"],
        &scratch.0,
        &["a.bin"],
    ));
    assert_eq!(std::fs::read(scratch.path("a.bin")).unwrap(), bytes);
    assert_eq!(pulls(&core, 0), 2);
}

#[test]
fn a_changed_source_fails_its_entry_and_stops_placement() {
    let core = Core::new();
    serve(
        &core,
        "/srv/tree",
        vec![
            (None, FakeKind::Directory),
            (Some("a"), FakeKind::File(contents(25, 10))),
            (Some("b"), FakeKind::File(contents(26, 10))),
        ],
    );
    core.state().faults.source_changed.insert(1);
    let scratch = Scratch::new();
    let mut capabilities = super::fake::capabilities();
    capabilities.parallel_streams = 1;
    core.state().capabilities = Some(capabilities);
    let events = download(&core, quick(), &["/srv/tree"], &scratch.0, &["tree"]);
    let statuses = finished(&events)
        .entries
        .iter()
        .map(|entry| entry.status)
        .collect::<Vec<_>>();
    assert_eq!(
        statuses,
        [
            EntryStatus::Placed,
            EntryStatus::Failed(Error::SourceChanged),
            EntryStatus::NotPlaced
        ]
    );
    assert!(!scratch.path("tree/a").exists());
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, TransferEvent::Placed { .. }))
    );
}

#[test]
fn cancel_discards_local_partials_and_detach_keeps_them() {
    for cancel in [true, false] {
        let core = Core::new();
        serve(
            &core,
            "/srv/big.bin",
            vec![(None, FakeKind::File(contents(27, 2 << 20)))],
        );
        core.state().faults.download_gate_after = Some(256 * 1024);
        let scratch = Scratch::new();
        let sink =
            FsDownloadSink::new(scratch.0.clone(), vec!["big.bin".into()], IfExists::Replace);
        let transfer = Transfers::new(core.route(), quick()).download(
            vec![MachinePath(b"/srv/big.bin".to_vec())],
            false,
            Box::new(sink),
        );
        core.wait_for_gate();
        if cancel {
            transfer.cancel();
        } else {
            transfer.detach();
        }
        let events = events(&transfer);
        core.release();
        if cancel {
            assert_eq!(
                events.last(),
                Some(&TransferEvent::Failed(TransferError::Cancelled))
            );
            assert!(partials(&scratch.0).is_empty());
            assert_eq!(
                core.requests(|request| matches!(request, Request::Cancel { .. })),
                1
            );
        } else {
            assert!(
                events
                    .iter()
                    .all(|event| matches!(event, TransferEvent::Progress(_)))
            );
            assert_eq!(partials(&scratch.0).len(), 1);
            assert_eq!(
                core.requests(|request| matches!(request, Request::Cancel { .. })),
                0
            );
        }
        assert!(!scratch.path("big.bin").exists());
    }
}
