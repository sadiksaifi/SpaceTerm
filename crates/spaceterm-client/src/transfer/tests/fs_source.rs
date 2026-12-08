use super::fake::Core;
use super::{Scratch, events, mkfifo};
use crate::transfer::*;
use std::os::unix::fs::{PermissionsExt, symlink};

fn root(path: std::path::PathBuf, name: &str) -> UploadRoot {
    UploadRoot {
        path,
        name: name.into(),
    }
}

fn listing(items: &[SourceItem]) -> Vec<(u32, String, &'static str)> {
    items
        .iter()
        .map(|item| {
            let kind = match item.kind {
                LocalKind::File { .. } => "file",
                LocalKind::Directory { .. } => "directory",
                LocalKind::Symlink { .. } => "symlink",
            };
            (
                item.item,
                String::from_utf8(item.path.0.clone()).unwrap(),
                kind,
            )
        })
        .collect()
}

#[test]
fn sources_follow_a_named_symlink_keep_links_inside_folders_and_skip_special_files() {
    let scratch = Scratch::new();
    scratch.write("real.txt", b"hello");
    symlink(scratch.path("real.txt"), scratch.path("named-link")).unwrap();
    scratch.write("tree/a.txt", b"a");
    scratch.write("tree/sub/b.txt", b"bb");
    symlink("../real.txt", scratch.path("tree/link")).unwrap();
    mkfifo(&scratch.path("tree/fifo"));
    let _socket = std::os::unix::net::UnixListener::bind(scratch.path("tree/sock")).unwrap();
    symlink(scratch.path("tree"), scratch.path("tree-link")).unwrap();

    let mut source = FsUploadSource::new(
        vec![
            root(scratch.path("named-link"), "renamed.txt"),
            root(scratch.path("tree-link"), "copy"),
        ],
        true,
    );
    let items = source.entries(&|| false).unwrap();
    assert_eq!(
        listing(&items),
        [
            (0, "renamed.txt".into(), "file"),
            (1, "copy".into(), "directory"),
            (1, "copy/a.txt".into(), "file"),
            (1, "copy/link".into(), "symlink"),
            (1, "copy/sub".into(), "directory"),
            (1, "copy/sub/b.txt".into(), "file"),
        ]
    );
    assert_eq!(
        items[3].kind,
        LocalKind::Symlink {
            target: LinkTarget(b"../real.txt".to_vec())
        }
    );
    let LocalKind::File { size, mode, .. } = items[0].kind else {
        panic!("a file");
    };
    let expected_mode = std::fs::metadata(scratch.path("real.txt"))
        .unwrap()
        .permissions()
        .mode()
        & 0o7777;
    assert_eq!((size, mode), (5, expected_mode));
    let mut file = source.open(5).unwrap();
    let mut buffer = [0; 8];
    assert_eq!(file.read_at(0, &mut buffer), Ok(2));
    assert_eq!(&buffer[..2], b"bb");
}

#[test]
fn sources_refuse_a_folder_without_recurse_a_special_file_and_a_path_as_name() {
    let scratch = Scratch::new();
    scratch.write("dir/a", b"a");
    mkfifo(&scratch.path("fifo"));
    let refused = |root: UploadRoot, recurse: bool| {
        FsUploadSource::new(vec![root], recurse).entries(&|| false)
    };
    assert_eq!(
        refused(root(scratch.path("dir"), "dir"), false),
        Err(Error::InvalidEntry)
    );
    assert_eq!(
        refused(root(scratch.path("fifo"), "fifo"), true),
        Err(Error::Unsupported)
    );
    assert_eq!(
        refused(root(scratch.path("missing"), "m"), true),
        Err(Error::NotFound)
    );
    for name in ["", ".", "..", "a/b"] {
        assert_eq!(
            refused(root(scratch.path("dir/a"), name), true),
            Err(Error::InvalidEntry)
        );
    }
}

#[test]
fn a_file_that_changes_or_is_swapped_after_the_walk_fails_as_source_changed() {
    let scratch = Scratch::new();
    scratch.write("tree/grows.txt", b"one");
    scratch.write("tree/swapped.txt", b"two");
    scratch.write("tree/fifo.txt", b"three");
    scratch.write("elsewhere.txt", b"secret");
    let mut source = FsUploadSource::new(vec![root(scratch.path("tree"), "tree")], true);
    let items = listing(&source.entries(&|| false).unwrap());
    let index = |name: &str| {
        items
            .iter()
            .position(|(_, path, _)| path == &format!("tree/{name}"))
            .unwrap() as u32
    };

    let open = source.open(index("grows.txt")).unwrap();
    std::fs::write(scratch.path("tree/grows.txt"), b"one more").unwrap();
    assert_eq!(open.check(), Err(Error::SourceChanged));

    std::fs::remove_file(scratch.path("tree/swapped.txt")).unwrap();
    symlink(
        scratch.path("elsewhere.txt"),
        scratch.path("tree/swapped.txt"),
    )
    .unwrap();
    assert_eq!(
        source.open(index("swapped.txt")).err(),
        Some(Error::SourceChanged)
    );

    // A FIFO swapped in never blocks the open.
    std::fs::remove_file(scratch.path("tree/fifo.txt")).unwrap();
    mkfifo(&scratch.path("tree/fifo.txt"));
    assert_eq!(
        source.open(index("fifo.txt")).err(),
        Some(Error::SourceChanged)
    );
}

#[test]
fn a_folder_uploads_from_disk_through_the_engine() {
    let scratch = Scratch::new();
    let big = super::contents(12, 600 * 1024);
    scratch.write("photos/big.raw", &big);
    scratch.write("photos/small.txt", b"small");
    let core = Core::new();
    let source = FsUploadSource::new(vec![root(scratch.path("photos"), "photos")], true);
    let transfer = Transfers::new(core.route(), ResumePolicy::default()).upload(
        Box::new(source),
        Destination::Path {
            path: MachinePath(b"/home/me".to_vec()),
            if_exists: IfExists::Refuse,
        },
    );
    let events = events(&transfer);
    assert!(matches!(events.last(), Some(TransferEvent::Finished(_))));
    let state = core.state();
    assert_eq!(state.placed[&b"/home/me/photos/big.raw"[..]], big);
    assert_eq!(state.placed[&b"/home/me/photos/small.txt"[..]], b"small");
}
