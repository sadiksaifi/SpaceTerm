use super::Scratch;
use crate::transfer::*;
use std::os::unix::fs::symlink;

fn mtime() -> Mtime {
    Mtime {
        seconds: 1_700_000_000,
        nanos: 0,
    }
}

fn file(root: u32, path: Option<&str>, size: u64, source: u8) -> SourceEntry {
    SourceEntry {
        root,
        path: path.map(|path| EntryPath(path.as_bytes().to_vec())),
        kind: SourceKind::File {
            size,
            mode: 0o4755,
            mtime: mtime(),
            source: SourceToken([source; 16]),
            stream: StreamToken([0; 16]),
        },
    }
}

fn directory(root: u32, path: Option<&str>) -> SourceEntry {
    SourceEntry {
        root,
        path: path.map(|path| EntryPath(path.as_bytes().to_vec())),
        kind: SourceKind::Directory {
            mode: 0o755,
            mtime: mtime(),
        },
    }
}

fn link(root: u32, path: Option<&str>, target: &str) -> SourceEntry {
    SourceEntry {
        root,
        path: path.map(|path| EntryPath(path.as_bytes().to_vec())),
        kind: SourceKind::Symlink {
            target: LinkTarget(target.as_bytes().to_vec()),
        },
    }
}

fn sink(scratch: &Scratch, names: &[&str], if_exists: IfExists) -> FsDownloadSink {
    FsDownloadSink::new(
        scratch.0.clone(),
        names.iter().map(Into::into).collect(),
        if_exists,
    )
}

fn listing(scratch: &Scratch) -> Vec<String> {
    let mut names = std::fs::read_dir(&scratch.0)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect::<Vec<_>>();
    names.sort();
    names
}

#[test]
fn malicious_manifests_are_refused_before_anything_is_written() {
    let manifests: Vec<(&str, Vec<SourceEntry>)> = vec![
        (
            "parent",
            vec![directory(0, None), file(0, Some("../escape"), 1, 1)],
        ),
        (
            "dot",
            vec![directory(0, None), file(0, Some("a/./b"), 1, 1)],
        ),
        (
            "absolute",
            vec![directory(0, None), file(0, Some("/etc/passwd"), 1, 1)],
        ),
        (
            "empty",
            vec![directory(0, None), file(0, Some("a//b"), 1, 1)],
        ),
        (
            "below a file root",
            vec![file(0, None, 1, 1), file(0, Some("x"), 1, 2)],
        ),
        (
            "below a file",
            vec![
                directory(0, None),
                file(0, Some("a"), 1, 1),
                file(0, Some("a/b"), 1, 2),
            ],
        ),
        (
            "below a symlink",
            vec![
                directory(0, None),
                link(0, Some("l"), "/etc"),
                file(0, Some("l/passwd"), 1, 2),
            ],
        ),
        (
            "missing ancestor",
            vec![directory(0, None), file(0, Some("a/b"), 1, 2)],
        ),
        (
            "duplicate",
            vec![
                directory(0, None),
                file(0, Some("a"), 1, 1),
                file(0, Some("a"), 1, 2),
            ],
        ),
        (
            "second root entry",
            vec![file(0, None, 1, 1), file(0, None, 1, 2)],
        ),
        ("child before its root", vec![file(0, Some("a"), 1, 1)]),
        ("unrequested root", vec![file(1, None, 1, 1)]),
    ];
    for (case, manifest) in manifests {
        let scratch = Scratch::new();
        let result = sink(&scratch, &["safe"], IfExists::Replace).prepare(&manifest);
        assert_eq!(result, Err(Error::InvalidEntry), "{case}");
        assert!(listing(&scratch).is_empty(), "{case}");
    }

    let scratch = Scratch::new();
    for names in [&["a/b"][..], &[".."], &[""], &["same", "same"]] {
        let manifest = vec![file(0, None, 1, 1)];
        assert_eq!(
            sink(&scratch, names, IfExists::Replace).prepare(&manifest),
            Err(Error::InvalidEntry),
            "{names:?}"
        );
    }
}

#[test]
fn roots_take_the_requested_name_never_the_manifest_and_a_symlink_ancestor_on_disk_is_refused() {
    let scratch = Scratch::new();
    scratch.write("outside/keep", b"");
    symlink(scratch.path("outside"), scratch.path("copy")).unwrap();
    let manifest = vec![directory(0, None), file(0, Some("planted"), 3, 1)];

    // `copy` is a symlink to `outside`: writing below it would leave the parent.
    let mut refused = sink(&scratch, &["copy"], IfExists::Refuse);
    assert_eq!(refused.prepare(&manifest), Err(Error::InvalidEntry));

    let mut safe = sink(&scratch, &["fresh"], IfExists::Replace);
    let plans = safe.prepare(&manifest).unwrap();
    assert_eq!(plans, [SinkPlan::Write { offset: 0 }; 2]);
    safe.create(0).unwrap();
    let mut written = safe.open(1, 0).unwrap();
    written.write(b"abc").unwrap();
    assert_eq!(safe.place(1, written), Ok(SinkPlaced::Placed));
    assert_eq!(safe.finish().unwrap(), [scratch.path("fresh")]);
    assert_eq!(
        std::fs::read(scratch.path("fresh/planted")).unwrap(),
        b"abc"
    );
    assert_eq!(
        std::fs::read_dir(scratch.path("outside")).unwrap().count(),
        1,
        "nothing written through the link"
    );
}

#[test]
fn replace_swaps_a_symlink_at_a_downloaded_folder_itself_never_its_target() {
    let scratch = Scratch::new();
    scratch.write("outside/keep", b"");
    symlink(scratch.path("outside"), scratch.path("copy")).unwrap();
    symlink(scratch.path("missing"), scratch.path("dangling")).unwrap();
    let manifest = vec![directory(0, None), file(0, Some("planted"), 3, 1)];

    let mut swapped = sink(&scratch, &["copy"], IfExists::Replace);
    let plans = swapped.prepare(&manifest).unwrap();
    assert_eq!(plans, [SinkPlan::Write { offset: 0 }; 2]);
    assert_eq!(swapped.create(0), Ok(SinkPlaced::Placed));
    let mut written = swapped.open(1, 0).unwrap();
    written.write(b"abc").unwrap();
    assert_eq!(swapped.place(1, written), Ok(SinkPlaced::Placed));
    swapped.finish().unwrap();
    assert!(
        std::fs::symlink_metadata(scratch.path("copy"))
            .unwrap()
            .is_dir()
    );
    assert_eq!(std::fs::read(scratch.path("copy/planted")).unwrap(), b"abc");
    assert_eq!(
        std::fs::read_dir(scratch.path("outside")).unwrap().count(),
        1,
        "nothing written through the link"
    );

    // An empty folder replaces a dangling link too.
    let mut empty = sink(&scratch, &["dangling"], IfExists::Replace);
    let plans = empty.prepare(&manifest[..1]).unwrap();
    assert_eq!(plans, [SinkPlan::Write { offset: 0 }]);
    assert_eq!(empty.create(0), Ok(SinkPlaced::Placed));
    empty.finish().unwrap();
    assert!(
        std::fs::symlink_metadata(scratch.path("dangling"))
            .unwrap()
            .is_dir()
    );
    assert!(!scratch.path("missing").exists());
}

#[test]
fn a_file_appears_whole_at_its_destination_and_stale_partials_go() {
    let scratch = Scratch::new();
    let manifest = vec![file(0, None, 6, 1)];
    let mut first = sink(&scratch, &["report.pdf"], IfExists::Replace);
    first.prepare(&manifest).unwrap();
    let mut partial = first.open(0, 0).unwrap();
    partial.write(b"abc").unwrap();
    drop(partial);
    // That download ended.
    drop(first);
    let stale = listing(&scratch);
    assert_eq!(stale.len(), 1);
    assert!(stale[0].starts_with(".spaceterm-") && stale[0].ends_with(".part"));
    assert_eq!(stale[0].len(), ".spaceterm-".len() + 16 + ".part".len());

    // The same destination from a different source version uses another partial.
    let changed = vec![file(0, None, 6, 2)];
    let mut second = sink(&scratch, &["report.pdf"], IfExists::Replace);
    assert_eq!(
        second.prepare(&changed).unwrap(),
        [SinkPlan::Write { offset: 0 }]
    );
    let mut partial = second.open(0, 0).unwrap();
    partial.write(b"abcdef").unwrap();
    assert!(!scratch.path("report.pdf").exists());
    assert_eq!(second.place(0, partial), Ok(SinkPlaced::Placed));
    assert_eq!(listing(&scratch), ["report.pdf"]);
    assert_eq!(
        std::fs::read(scratch.path("report.pdf")).unwrap(),
        b"abcdef"
    );
    let mode = std::os::unix::fs::PermissionsExt::mode(
        &std::fs::metadata(scratch.path("report.pdf"))
            .unwrap()
            .permissions(),
    );
    assert_eq!(mode & 0o7777, 0o755, "setuid dropped");
}

#[test]
fn a_rerun_plans_from_its_partial_and_discard_removes_it() {
    let scratch = Scratch::new();
    let manifest = vec![file(0, None, 10, 1)];
    let mut first = sink(&scratch, &["data.bin"], IfExists::Replace);
    first.prepare(&manifest).unwrap();
    let mut partial = first.open(0, 0).unwrap();
    partial.write(b"0123").unwrap();
    drop(partial);
    drop(first);

    let mut rerun = sink(&scratch, &["data.bin"], IfExists::Replace);
    assert_eq!(
        rerun.prepare(&manifest).unwrap(),
        [SinkPlan::Write { offset: 4 }]
    );
    let mut partial = rerun.open(0, 4).unwrap();
    let mut prefix = [0; 4];
    assert_eq!(partial.read_at(0, &mut prefix), Ok(4));
    assert_eq!(&prefix, b"0123");
    partial.write(b"45").unwrap();
    drop(partial);
    rerun.discard();
    assert!(listing(&scratch).is_empty());
}

#[test]
fn refuse_keeps_what_exists_and_replace_swaps_a_symlink_itself_not_its_target() {
    let scratch = Scratch::new();
    scratch.write("kept.txt", b"mine");
    scratch.write("target.txt", b"untouched");
    symlink(scratch.path("target.txt"), scratch.path("swapped.txt")).unwrap();
    let manifest = vec![file(0, None, 3, 1)];

    let mut refuse = sink(&scratch, &["kept.txt"], IfExists::Refuse);
    assert_eq!(refuse.prepare(&manifest).unwrap(), [SinkPlan::Keep]);
    assert_eq!(std::fs::read(scratch.path("kept.txt")).unwrap(), b"mine");

    // A destination that appears after planning still stays under refuse.
    let mut late = sink(&scratch, &["late.txt"], IfExists::Refuse);
    assert_eq!(
        late.prepare(&manifest).unwrap(),
        [SinkPlan::Write { offset: 0 }]
    );
    let mut partial = late.open(0, 0).unwrap();
    partial.write(b"new").unwrap();
    scratch.write("late.txt", b"theirs");
    assert_eq!(late.place(0, partial), Ok(SinkPlaced::Existed));
    assert_eq!(std::fs::read(scratch.path("late.txt")).unwrap(), b"theirs");

    let mut replace = sink(&scratch, &["swapped.txt"], IfExists::Replace);
    replace.prepare(&manifest).unwrap();
    let mut partial = replace.open(0, 0).unwrap();
    partial.write(b"new").unwrap();
    assert_eq!(replace.place(0, partial), Ok(SinkPlaced::Placed));
    assert!(
        !std::fs::symlink_metadata(scratch.path("swapped.txt"))
            .unwrap()
            .is_symlink()
    );
    assert_eq!(std::fs::read(scratch.path("swapped.txt")).unwrap(), b"new");
    assert_eq!(
        std::fs::read(scratch.path("target.txt")).unwrap(),
        b"untouched"
    );
    assert!(
        listing(&scratch)
            .iter()
            .all(|name| !name.starts_with(".spaceterm-"))
    );
}

#[test]
fn a_partial_planted_as_a_hard_link_to_another_file_is_never_continued_or_written_through() {
    let scratch = Scratch::new();
    let manifest = vec![file(0, None, 10, 1)];
    let mut probe = sink(&scratch, &["data.bin"], IfExists::Replace);
    probe.prepare(&manifest).unwrap();
    drop(probe.open(0, 0).unwrap());
    let partial = scratch.path(&listing(&scratch)[0]);
    std::fs::remove_file(&partial).unwrap();
    let victim = scratch.write("victim", b"precious");
    std::fs::hard_link(&victim, &partial).unwrap();

    // The planted bytes are not this download's, so the plan starts the file over.
    let mut planted = sink(&scratch, &["data.bin"], IfExists::Replace);
    assert_eq!(
        planted.prepare(&manifest).unwrap(),
        [SinkPlan::Write { offset: 0 }]
    );
    assert_eq!(planted.open(0, 8).err(), Some(Error::InvalidEntry));
    // Starting over replaces the planted name by a new file and leaves the other file alone.
    let mut fresh = planted.open(0, 0).unwrap();
    fresh.write(b"0123456789").unwrap();
    assert_eq!(std::fs::read(&victim).unwrap(), b"precious");
    assert_eq!(planted.place(0, fresh), Ok(SinkPlaced::Placed));
    assert_eq!(
        std::fs::read(scratch.path("data.bin")).unwrap(),
        b"0123456789"
    );
    assert_eq!(std::fs::read(&victim).unwrap(), b"precious");
}

#[test]
fn a_second_download_of_the_same_file_waits_for_the_writer_and_never_truncates_its_partial() {
    let scratch = Scratch::new();
    let manifest = vec![file(0, None, 6, 1)];
    let mut first = sink(&scratch, &["report.pdf"], IfExists::Replace);
    first.prepare(&manifest).unwrap();
    let mut written = first.open(0, 0).unwrap();
    written.write(b"abcdef").unwrap();

    // The same source to the same destination names the same partial.
    let mut second = sink(&scratch, &["report.pdf"], IfExists::Replace);
    assert_eq!(
        second.prepare(&manifest).unwrap(),
        [SinkPlan::Write { offset: 6 }]
    );
    assert_eq!(second.open(0, 0).err(), Some(Error::UploadInProgress));

    assert_eq!(first.place(0, written), Ok(SinkPlaced::Placed));
    assert_eq!(
        std::fs::read(scratch.path("report.pdf")).unwrap(),
        b"abcdef"
    );
}

#[test]
fn placing_removes_only_stale_partials_no_writer_holds_and_nothing_else_links_to() {
    use std::os::fd::AsRawFd;
    let scratch = Scratch::new();
    let manifest = vec![file(0, None, 3, 1)];
    let mut probe = sink(&scratch, &["data.bin"], IfExists::Replace);
    probe.prepare(&manifest).unwrap();
    drop(probe.open(0, 0).unwrap());
    let own = listing(&scratch)[0].clone();
    probe.discard();
    // Siblings that carry the destination's half of the name: one a live writer holds, one
    // linked to another file, and one an ended writer left.
    let sibling = |tail: &str| format!("{}{tail}.part", &own[..".spaceterm-".len() + 8]);
    let held = scratch.write(&sibling("00000001"), b"live");
    let holder = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&held)
        .unwrap();
    // SAFETY: `holder` is an open descriptor.
    assert_eq!(
        unsafe { libc::flock(holder.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
        0
    );
    let victim = scratch.write("victim", b"precious");
    std::fs::hard_link(&victim, scratch.path(&sibling("00000002"))).unwrap();
    scratch.write(&sibling("00000003"), b"left");

    let mut download = sink(&scratch, &["data.bin"], IfExists::Replace);
    download.prepare(&manifest).unwrap();
    let mut written = download.open(0, 0).unwrap();
    written.write(b"new").unwrap();
    assert_eq!(download.place(0, written), Ok(SinkPlaced::Placed));
    assert_eq!(
        listing(&scratch),
        [
            sibling("00000001"),
            sibling("00000002"),
            "data.bin".into(),
            "victim".into()
        ]
    );
    assert_eq!(std::fs::read(&held).unwrap(), b"live");
    assert_eq!(std::fs::read(&victim).unwrap(), b"precious");
}
