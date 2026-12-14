use super::*;
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::PathBuf;

/// A directory of its own for one test, removed with the test.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let mut id = [0; 8];
        getrandom::fill(&mut id).unwrap();
        let path = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("spaceterm-tree-{}", u64::from_ne_bytes(id)));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }

    /// A new directory `name` in the scratch directory.
    fn directory(&self, name: &str) -> PathBuf {
        let path = self.0.join(name);
        std::fs::create_dir(&path).unwrap();
        path
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        // A test may leave a directory without write permission.
        allow_owner(&self.0);
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Gives the owner every permission on `path` and on everything below it, without following
/// links. It runs in this process: a spawned child holds a copy of every descriptor until it
/// executes, and so for that moment the lock of another test's temporary file, which that test
/// may be about to take again.
fn allow_owner(path: &std::path::Path) {
    let Ok(metadata) = path.symlink_metadata() else {
        return;
    };
    if metadata.file_type().is_symlink() {
        return;
    }
    let mode = metadata.permissions().mode() | 0o700;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode));
    if metadata.is_dir()
        && let Ok(entries) = std::fs::read_dir(path)
    {
        for entry in entries.flatten() {
            allow_owner(&entry.path());
        }
    }
}

fn path(text: &str) -> EntryPath {
    EntryPath(text.as_bytes().to_vec())
}

fn attributes(mode: u32) -> Attributes {
    Attributes {
        mode,
        mtime: Mtime {
            seconds: 1_600_000_000,
            nanos: 5,
        },
    }
}

/// Writes one file through the writer, as a transfer does.
fn write(
    writer: &mut TreeWriter,
    entry: &str,
    bytes: &[u8],
    if_exists: IfExists,
) -> Result<Placed, Error> {
    let mut staged = writer.stage(&path(entry), TempName::random().unwrap(), Reuse::Fresh)?;
    staged.file().write_all(bytes).unwrap();
    writer.place(staged, attributes(0o644), if_exists)
}

/// Every name below `root`, sorted, so a test sees a temporary file that was left behind.
fn names(root: &Path) -> Vec<String> {
    let mut names = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in std::fs::read_dir(&directory).unwrap() {
            let entry = entry.unwrap().path();
            names.push(entry.strip_prefix(root).unwrap().display().to_string());
            if entry.symlink_metadata().unwrap().is_dir() {
                pending.push(entry);
            }
        }
    }
    names.sort();
    names
}

#[test]
fn a_file_lands_whole_with_its_mode_and_time_and_without_setuid() {
    let scratch = Scratch::new();
    let root = scratch.directory("root");
    let mut writer = TreeWriter::open(&root).unwrap();
    let mut staged = writer
        .stage(
            &path("docs/a.txt"),
            TempName::from_bytes([0xab; 8]),
            Reuse::Fresh,
        )
        .unwrap();
    staged.file().write_all(b"hello").unwrap();
    // Until it is placed, only the short temporary name exists.
    assert_eq!(
        names(&root),
        ["docs", "docs/.spaceterm-abababababababab.part"]
    );
    assert_eq!(
        writer.place(staged, attributes(0o6751), IfExists::Refuse),
        Ok(Placed::Placed)
    );
    writer.finish().unwrap();

    assert_eq!(names(&root), ["docs", "docs/a.txt"]);
    let placed = root.join("docs/a.txt");
    assert_eq!(std::fs::read(&placed).unwrap(), b"hello");
    let metadata = std::fs::metadata(&placed).unwrap();
    assert_eq!(metadata.permissions().mode() & 0o7777, 0o751);
    assert_eq!(
        (metadata.mtime(), metadata.mtime_nsec()),
        (1_600_000_000, 5)
    );
}

#[test]
fn paths_that_leave_the_root_are_refused_and_write_nothing() {
    let scratch = Scratch::new();
    let root = scratch.directory("root");
    let mut writer = TreeWriter::open(&root).unwrap();
    for bad in [
        "/etc/passwd",
        "../escape",
        "a/../../escape",
        "a/./b",
        "a//b",
        "a/",
        "",
        ".",
        "..",
        "a/\0b",
    ] {
        assert_eq!(
            write(&mut writer, bad, b"x", IfExists::Replace),
            Err(Error::InvalidEntry),
            "{bad:?}"
        );
        assert_eq!(
            writer.directory(&path(bad), attributes(0o755), IfExists::Replace),
            Err(Error::InvalidEntry),
            "{bad:?}"
        );
        assert_eq!(
            writer.symlink(&path(bad), &LinkTarget(b"x".to_vec()), IfExists::Replace),
            Err(Error::InvalidEntry),
            "{bad:?}"
        );
    }
    assert_eq!(names(&scratch.0), ["root"]);
}

#[test]
fn a_manifest_cannot_repeat_a_path_or_put_an_entry_below_a_file_or_link() {
    let mut claims = Claims::default();
    claims.claim(&path("dir"), true).unwrap();
    claims.claim(&path("dir/file"), false).unwrap();
    claims.claim(&path("implied/deep/file"), false).unwrap();
    // A repeat, also as another kind.
    assert_eq!(
        claims.claim(&path("dir/file"), false),
        Err(Error::InvalidEntry)
    );
    assert_eq!(claims.claim(&path("dir"), true), Err(Error::InvalidEntry));
    // Below an entry that is not a directory.
    assert_eq!(
        claims.claim(&path("dir/file/below"), false),
        Err(Error::InvalidEntry)
    );
    assert_eq!(
        claims.claim(&path("dir/file/a/b"), true),
        Err(Error::InvalidEntry)
    );
    // An entry named after the entries below it, as a file or as a directory.
    assert_eq!(
        claims.claim(&path("implied"), false),
        Err(Error::InvalidEntry)
    );
    assert_eq!(
        claims.claim(&path("implied/deep"), true),
        Err(Error::InvalidEntry)
    );
    // A sibling whose name only starts like a claimed path is fine.
    claims.claim(&path("dir/file2"), false).unwrap();
    claims.claim(&path("dir2"), false).unwrap();
}

#[test]
fn a_symlink_entry_never_carries_a_later_entry_outside_the_root() {
    let scratch = Scratch::new();
    let root = scratch.directory("root");
    let outside = scratch.directory("outside");
    let mut writer = TreeWriter::open(&root).unwrap();
    let target = LinkTarget(outside.as_os_str().as_bytes().to_vec());
    assert_eq!(
        writer.symlink(&path("link"), &target, IfExists::Refuse),
        Ok(Placed::Placed)
    );
    assert_eq!(
        write(&mut writer, "link/stolen", b"x", IfExists::Replace),
        Err(Error::InvalidEntry)
    );
    assert_eq!(names(&outside), [] as [&str; 0]);
    assert_eq!(std::fs::read_link(root.join("link")).unwrap(), outside);
}

#[test]
fn a_symlink_among_the_ancestors_is_refused() {
    let scratch = Scratch::new();
    let root = scratch.directory("root");
    let outside = scratch.directory("outside");
    std::fs::create_dir(root.join("real")).unwrap();
    symlink(&outside, root.join("link")).unwrap();
    symlink(&outside, root.join("real/deep")).unwrap();
    std::fs::write(root.join("file"), b"file").unwrap();

    let mut writer = TreeWriter::open(&root).unwrap();
    for entry in ["link/a", "link/sub/a", "real/deep/a"] {
        assert_eq!(
            write(&mut writer, entry, b"x", IfExists::Replace),
            Err(Error::InvalidEntry),
            "{entry}"
        );
    }
    assert_eq!(
        writer.directory(&path("link/made"), attributes(0o755), IfExists::Replace),
        Err(Error::InvalidEntry)
    );
    assert_eq!(
        writer.symlink(
            &path("real/deep/l"),
            &LinkTarget(b"x".to_vec()),
            IfExists::Replace
        ),
        Err(Error::InvalidEntry)
    );
    // A file among the ancestors is a different refusal.
    assert_eq!(
        write(&mut writer, "file/a", b"x", IfExists::Replace),
        Err(Error::NotADirectory)
    );
    assert_eq!(names(&outside), [] as [&str; 0]);
}

/// A folder swapped for a symlink while the writer runs: the writer keeps writing into the
/// folder it opened, and a new walk refuses the link.
#[test]
fn a_symlink_planted_during_the_write_is_never_followed() {
    let scratch = Scratch::new();
    let root = scratch.directory("root");
    let outside = scratch.directory("outside");
    let mut writer = TreeWriter::open(&root).unwrap();
    write(&mut writer, "a/one", b"1", IfExists::Refuse).unwrap();

    std::fs::rename(root.join("a"), scratch.0.join("moved")).unwrap();
    symlink(&outside, root.join("a")).unwrap();

    write(&mut writer, "a/two", b"2", IfExists::Refuse).unwrap();
    assert_eq!(
        write(&mut writer, "a/b/three", b"3", IfExists::Refuse),
        Err(Error::InvalidEntry)
    );
    assert_eq!(names(&outside), [] as [&str; 0]);
    assert_eq!(names(&scratch.0.join("moved")), ["one", "two"]);
}

#[test]
fn refuse_keeps_what_exists_and_replace_replaces_it() {
    let scratch = Scratch::new();
    let root = scratch.directory("root");
    std::fs::write(root.join("kept"), b"old").unwrap();
    std::fs::write(root.join("swapped"), b"old").unwrap();
    let mut writer = TreeWriter::open(&root).unwrap();
    assert_eq!(
        write(&mut writer, "kept", b"new", IfExists::Refuse),
        Ok(Placed::Existed)
    );
    assert_eq!(
        write(&mut writer, "swapped", b"new", IfExists::Replace),
        Ok(Placed::Placed)
    );
    assert_eq!(std::fs::read(root.join("kept")).unwrap(), b"old");
    assert_eq!(std::fs::read(root.join("swapped")).unwrap(), b"new");
    // The refused file's temporary copy is gone.
    assert_eq!(names(&root), ["kept", "swapped"]);
}

#[test]
fn a_symlink_at_the_destination_is_replaced_itself_and_its_target_stays() {
    let scratch = Scratch::new();
    let root = scratch.directory("root");
    let outside = scratch.directory("outside");
    std::fs::write(outside.join("victim"), b"victim").unwrap();
    symlink(outside.join("victim"), root.join("replaced")).unwrap();
    symlink(outside.join("victim"), root.join("refused")).unwrap();
    symlink(outside.join("missing"), root.join("dangling")).unwrap();
    symlink(outside.join("victim"), root.join("relinked")).unwrap();

    let mut writer = TreeWriter::open(&root).unwrap();
    assert_eq!(
        write(&mut writer, "replaced", b"new", IfExists::Replace),
        Ok(Placed::Placed)
    );
    assert_eq!(
        write(&mut writer, "refused", b"new", IfExists::Refuse),
        Ok(Placed::Existed)
    );
    // A link to nothing still exists, so it is never written through.
    assert_eq!(
        write(&mut writer, "dangling", b"new", IfExists::Refuse),
        Ok(Placed::Existed)
    );
    assert_eq!(
        writer.symlink(
            &path("relinked"),
            &LinkTarget(b"elsewhere".to_vec()),
            IfExists::Replace
        ),
        Ok(Placed::Placed)
    );

    assert_eq!(std::fs::read(outside.join("victim")).unwrap(), b"victim");
    assert_eq!(names(&outside), ["victim"]);
    assert!(root.join("replaced").symlink_metadata().unwrap().is_file());
    assert_eq!(std::fs::read(root.join("replaced")).unwrap(), b"new");
    assert!(
        root.join("refused")
            .symlink_metadata()
            .unwrap()
            .is_symlink()
    );
    assert_eq!(
        std::fs::read_link(root.join("relinked")).unwrap(),
        PathBuf::from("elsewhere")
    );
}

#[test]
fn a_symlink_keeps_its_target_as_given_and_respects_what_exists() {
    let scratch = Scratch::new();
    let root = scratch.directory("root");
    std::fs::write(root.join("taken"), b"file").unwrap();
    let mut writer = TreeWriter::open(&root).unwrap();
    let target = LinkTarget(b"../up/and/away".to_vec());
    assert_eq!(
        writer.symlink(&path("sub/link"), &target, IfExists::Refuse),
        Ok(Placed::Placed)
    );
    assert_eq!(
        writer.symlink(&path("taken"), &target, IfExists::Refuse),
        Ok(Placed::Existed)
    );
    assert_eq!(
        writer.symlink(&path("empty"), &LinkTarget(Vec::new()), IfExists::Refuse),
        Err(Error::InvalidEntry)
    );
    assert_eq!(
        std::fs::read_link(root.join("sub/link")).unwrap(),
        PathBuf::from("../up/and/away")
    );
    assert_eq!(std::fs::read(root.join("taken")).unwrap(), b"file");
    assert_eq!(names(&root), ["sub", "sub/link", "taken"]);
}

#[test]
fn a_directory_gets_its_mode_and_time_after_its_contents() {
    let scratch = Scratch::new();
    let root = scratch.directory("root");
    let mut writer = TreeWriter::open(&root).unwrap();
    // No write permission in the end, which must not stop the files below it.
    assert_eq!(
        writer.directory(&path("locked"), attributes(0o2555), IfExists::Refuse),
        Ok(Placed::Placed)
    );
    assert_eq!(
        writer.directory(&path("locked/inner"), attributes(0o700), IfExists::Refuse),
        Ok(Placed::Placed)
    );
    write(&mut writer, "locked/inner/file", b"x", IfExists::Refuse).unwrap();
    write(&mut writer, "locked/file", b"x", IfExists::Refuse).unwrap();
    writer.finish().unwrap();

    for (name, mode) in [("locked", 0o555), ("locked/inner", 0o700)] {
        let metadata = std::fs::metadata(root.join(name)).unwrap();
        assert_eq!(metadata.permissions().mode() & 0o7777, mode, "{name}");
        assert_eq!(
            (metadata.mtime(), metadata.mtime_nsec()),
            (1_600_000_000, 5),
            "{name}"
        );
    }
    assert_eq!(std::fs::read(root.join("locked/file")).unwrap(), b"x");
}

#[test]
fn a_directory_whose_mode_cannot_be_set_is_reported_and_the_others_still_get_theirs() {
    let scratch = Scratch::new();
    let root = scratch.directory("root");
    let mut writer = TreeWriter::open(&root).unwrap();
    for name in ["first", "gone", "last"] {
        assert_eq!(
            writer.directory(&path(name), attributes(0o700), IfExists::Refuse),
            Ok(Placed::Placed)
        );
    }
    std::fs::remove_dir(root.join("gone")).unwrap();
    assert!(writer.finish().is_err());
    for name in ["first", "last"] {
        let metadata = std::fs::metadata(root.join(name)).unwrap();
        assert_eq!(metadata.permissions().mode() & 0o7777, 0o700, "{name}");
        assert_eq!(metadata.mtime(), 1_600_000_000, "{name}");
    }
}

#[test]
fn an_existing_directory_stays_and_a_file_never_becomes_one() {
    let scratch = Scratch::new();
    let root = scratch.directory("root");
    let outside = scratch.directory("outside");
    std::fs::create_dir(root.join("kept")).unwrap();
    std::fs::set_permissions(root.join("kept"), PermissionsExt::from_mode(0o750)).unwrap();
    std::fs::create_dir(root.join("merged")).unwrap();
    std::fs::set_permissions(root.join("merged"), PermissionsExt::from_mode(0o751)).unwrap();
    let merged_time = std::fs::metadata(root.join("merged")).unwrap().mtime();
    std::fs::write(root.join("file"), b"file").unwrap();
    symlink(&outside, root.join("link")).unwrap();
    symlink(&outside, root.join("kept-link")).unwrap();

    let mut writer = TreeWriter::open(&root).unwrap();
    assert_eq!(
        writer.directory(&path("kept"), attributes(0o700), IfExists::Refuse),
        Ok(Placed::Existed)
    );
    assert_eq!(
        writer.directory(&path("merged"), attributes(0o700), IfExists::Replace),
        Ok(Placed::Placed)
    );
    assert_eq!(
        writer.directory(&path("file"), attributes(0o700), IfExists::Replace),
        Err(Error::NotADirectory)
    );
    // Replace swaps a link for the directory. Refuse keeps the link.
    assert_eq!(
        writer.directory(&path("link"), attributes(0o700), IfExists::Replace),
        Ok(Placed::Placed)
    );
    assert_eq!(
        writer.directory(&path("kept-link"), attributes(0o700), IfExists::Refuse),
        Ok(Placed::Existed)
    );
    // A file never replaces a directory.
    assert_eq!(
        write(&mut writer, "newdir/x", b"x", IfExists::Replace),
        Ok(Placed::Placed)
    );
    writer.finish().unwrap();
    let mut writer = TreeWriter::open(&root).unwrap();
    assert_eq!(
        write(&mut writer, "newdir", b"x", IfExists::Replace),
        Err(Error::NotADirectory)
    );

    let mode = |name: &str| {
        std::fs::symlink_metadata(root.join(name))
            .unwrap()
            .permissions()
            .mode()
            & 0o7777
    };
    assert_eq!(mode("kept"), 0o750);
    // A folder that existed takes the entries below it and keeps its own mode and time.
    assert_eq!(mode("merged"), 0o751);
    assert_eq!(
        std::fs::metadata(root.join("merged")).unwrap().mtime(),
        merged_time
    );
    assert_eq!(mode("link"), 0o700);
    assert!(root.join("link").symlink_metadata().unwrap().is_dir());
    assert!(
        root.join("kept-link")
            .symlink_metadata()
            .unwrap()
            .is_symlink()
    );
    assert_eq!(std::fs::read(root.join("file")).unwrap(), b"file");
    assert_eq!(names(&outside), [] as [&str; 0]);
    assert!(
        names(&root)
            .iter()
            .all(|name| !name.contains(".spaceterm-"))
    );
}

#[test]
fn a_temporary_file_resumes_only_when_it_is_this_writers_own_plain_file() {
    let scratch = Scratch::new();
    let root = scratch.directory("root");
    let outside = scratch.directory("outside");
    let name = TempName::from_bytes([1; 8]);
    let temp = root.join(".spaceterm-0101010101010101.part");

    // An honest partial file continues.
    let mut writer = TreeWriter::open(&root).unwrap();
    let mut staged = writer.stage(&path("big"), name, Reuse::Resume).unwrap();
    assert_eq!(staged.len(), Ok(0));
    staged.file().write_all(b"first ").unwrap();
    drop(staged);
    let mut writer = TreeWriter::open(&root).unwrap();
    let mut staged = writer.stage(&path("big"), name, Reuse::Resume).unwrap();
    assert_eq!(staged.len(), Ok(6));
    staged.file().seek(SeekFrom::End(0)).unwrap();
    staged.file().write_all(b"second").unwrap();
    writer
        .place(staged, attributes(0o600), IfExists::Refuse)
        .unwrap();
    assert_eq!(std::fs::read(root.join("big")).unwrap(), b"first second");

    // A hard link to another file under the temporary name would let the writer change that
    // file. It starts over with a file of its own instead.
    std::fs::write(outside.join("victim"), b"victim").unwrap();
    std::fs::hard_link(outside.join("victim"), &temp).unwrap();
    let mut writer = TreeWriter::open(&root).unwrap();
    let mut staged = writer.stage(&path("other"), name, Reuse::Resume).unwrap();
    assert_eq!(staged.len(), Ok(0));
    staged.file().write_all(b"mine").unwrap();
    staged.discard();
    assert_eq!(std::fs::read(outside.join("victim")).unwrap(), b"victim");
    assert!(!temp.exists());

    // A symlink under the temporary name is never opened.
    symlink(outside.join("victim"), &temp).unwrap();
    for reuse in [Reuse::Resume, Reuse::Fresh] {
        let mut writer = TreeWriter::open(&root).unwrap();
        let mut staged = writer.stage(&path("third"), name, reuse).unwrap();
        staged.file().write_all(b"mine").unwrap();
        let mut read = String::new();
        staged.file().seek(SeekFrom::Start(0)).unwrap();
        staged.file().read_to_string(&mut read).unwrap();
        assert_eq!(read, "mine");
        drop(staged);
        assert!(temp.symlink_metadata().unwrap().is_file());
        assert_eq!(std::fs::read(outside.join("victim")).unwrap(), b"victim");
        std::fs::remove_file(&temp).unwrap();
        symlink(outside.join("victim"), &temp).unwrap();
    }
}

#[test]
fn a_file_of_the_same_filesystem_moves_in_whole() {
    let scratch = Scratch::new();
    let root = scratch.directory("root");
    let partials = scratch.directory("partials");
    std::fs::write(root.join("taken"), b"old").unwrap();
    let source = File::open(&partials).unwrap();
    let offer = |name: &str| {
        std::fs::write(partials.join(name), b"content").unwrap();
        (
            CString::new(name).unwrap(),
            File::options()
                .read(true)
                .write(true)
                .open(partials.join(name))
                .unwrap(),
        )
    };

    let mut writer = TreeWriter::open(&root).unwrap();
    let (name, file) = offer("p1");
    assert_eq!(
        writer.adopt(
            source.as_fd(),
            &name,
            &file,
            &path("deep/moved"),
            attributes(0o4640),
            IfExists::Refuse
        ),
        Ok(Adopted::Placed)
    );
    let (name, file) = offer("p2");
    assert_eq!(
        writer.adopt(
            source.as_fd(),
            &name,
            &file,
            &path("taken"),
            attributes(0o640),
            IfExists::Refuse
        ),
        Ok(Adopted::Existed)
    );

    let metadata = std::fs::metadata(root.join("deep/moved")).unwrap();
    assert_eq!(std::fs::read(root.join("deep/moved")).unwrap(), b"content");
    assert_eq!(metadata.permissions().mode() & 0o7777, 0o640);
    assert_eq!(metadata.mtime(), 1_600_000_000);
    assert_eq!(std::fs::read(root.join("taken")).unwrap(), b"old");
    // The refused file stays for its owner to decide.
    assert_eq!(names(&partials), ["p2"]);
}

#[test]
fn the_root_must_be_an_existing_directory_and_may_be_a_link_to_one() {
    let scratch = Scratch::new();
    let root = scratch.directory("root");
    std::fs::write(scratch.0.join("file"), b"file").unwrap();
    symlink(&root, scratch.0.join("link")).unwrap();
    assert_eq!(
        TreeWriter::open(&scratch.0.join("missing")).err(),
        Some(Error::ParentMissing)
    );
    assert_eq!(
        TreeWriter::open(&scratch.0.join("file")).err(),
        Some(Error::NotADirectory)
    );
    let mut writer = TreeWriter::open(&scratch.0.join("link")).unwrap();
    write(&mut writer, "a", b"x", IfExists::Refuse).unwrap();
    assert_eq!(names(&root), ["a"]);
}

#[test]
fn a_directory_that_refuses_writes_is_not_permitted() {
    // SAFETY: geteuid has no preconditions.
    if unsafe { libc::geteuid() } == 0 {
        // The superuser writes anywhere.
        return;
    }
    let scratch = Scratch::new();
    let root = scratch.directory("root");
    std::fs::set_permissions(&root, PermissionsExt::from_mode(0o555)).unwrap();
    let mut writer = TreeWriter::open(&root).unwrap();
    assert_eq!(
        write(&mut writer, "a", b"x", IfExists::Refuse),
        Err(Error::NotPermitted)
    );
    assert_eq!(
        writer.directory(&path("d"), attributes(0o755), IfExists::Refuse),
        Err(Error::NotPermitted)
    );
}

#[test]
fn a_time_outside_a_second_is_refused_before_anything_is_placed() {
    let scratch = Scratch::new();
    let root = scratch.directory("root");
    let bad = Attributes {
        mode: 0o644,
        mtime: Mtime {
            seconds: 0,
            nanos: 1_000_000_000,
        },
    };
    let mut writer = TreeWriter::open(&root).unwrap();
    assert_eq!(
        writer.directory(&path("d"), bad, IfExists::Refuse),
        Err(Error::InvalidEntry)
    );
    let mut staged = writer
        .stage(&path("f"), TempName::random().unwrap(), Reuse::Fresh)
        .unwrap();
    staged.file().write_all(b"x").unwrap();
    assert_eq!(
        writer.place(staged, bad, IfExists::Refuse),
        Err(Error::InvalidEntry)
    );
    assert_eq!(names(&root), [] as [&str; 0]);
}

/// Whether `root` lies on a filesystem that folds case, as APFS does by default.
fn folds_case(root: &Path) -> bool {
    std::fs::write(root.join("Probe"), b"").unwrap();
    let folds = root.join("probe").exists();
    std::fs::remove_file(root.join("Probe")).unwrap();
    folds
}

#[test]
fn names_that_differ_only_in_case_never_replace_each_other_where_case_folds() {
    let scratch = Scratch::new();
    if !folds_case(&scratch.0) {
        return;
    }
    for (index, if_exists) in [IfExists::Replace, IfExists::Refuse]
        .into_iter()
        .enumerate()
    {
        let root = scratch.directory(&format!("root{index}"));
        let mut writer = TreeWriter::open(&root).unwrap();
        assert_eq!(
            write(&mut writer, "Report.txt", b"upper", if_exists),
            Ok(Placed::Placed)
        );
        assert_eq!(
            write(&mut writer, "report.txt", b"lower", if_exists),
            Err(Error::DestinationExists),
            "{if_exists:?}"
        );
        assert_eq!(std::fs::read(root.join("Report.txt")).unwrap(), b"upper");
        assert_eq!(
            writer.directory(&path("Docs"), attributes(0o755), if_exists),
            Ok(Placed::Placed)
        );
        assert_eq!(
            writer.directory(&path("docs"), attributes(0o755), if_exists),
            Err(Error::DestinationExists),
            "{if_exists:?}"
        );
        let target = LinkTarget(b"Report.txt".to_vec());
        assert_eq!(
            writer.symlink(&path("Latest"), &target, if_exists),
            Ok(Placed::Placed)
        );
        assert_eq!(
            writer.symlink(&path("latest"), &target, if_exists),
            Err(Error::DestinationExists),
            "{if_exists:?}"
        );
        assert_eq!(names(&root), ["Docs", "Latest", "Report.txt"]);
    }
}

/// A writable folder on another filesystem than `than`, if this host has one: `/dev/shm` on
/// most Linux systems, or the folder `SPACETERM_TEST_OTHER_FILESYSTEM` names.
fn other_filesystem(than: &Path) -> Option<PathBuf> {
    let device = std::fs::metadata(than).ok()?.dev();
    std::env::var_os("SPACETERM_TEST_OTHER_FILESYSTEM")
        .map(PathBuf::from)
        .into_iter()
        .chain([PathBuf::from("/dev/shm")])
        .find(|candidate| {
            std::fs::metadata(candidate)
                .is_ok_and(|metadata| metadata.is_dir() && metadata.dev() != device)
        })
        .and_then(|candidate| {
            let mut id = [0; 8];
            getrandom::fill(&mut id).ok()?;
            let folder = candidate.join(format!("spaceterm-tree-{}", u64::from_ne_bytes(id)));
            std::fs::create_dir(&folder).ok()?;
            Some(folder)
        })
}

#[test]
fn a_file_on_another_filesystem_stays_unplaced_so_its_copy_can_take_the_entry() {
    let scratch = Scratch::new();
    let root = scratch.directory("root");
    let Some(partials) = other_filesystem(&scratch.0) else {
        return;
    };
    std::fs::write(partials.join("p"), b"content").unwrap();
    let file = File::options()
        .read(true)
        .write(true)
        .open(partials.join("p"))
        .unwrap();
    let source = File::open(&partials).unwrap();
    let mut writer = TreeWriter::open(&root).unwrap();
    let adopted = writer.adopt(
        source.as_fd(),
        c"p",
        &file,
        &path("nested/moved"),
        attributes(0o640),
        IfExists::Replace,
    );
    let copied = writer
        .stage(
            &path("nested/moved"),
            TempName::random().unwrap(),
            Reuse::Fresh,
        )
        .and_then(|mut staged| {
            staged.file().write_all(b"content").unwrap();
            writer.place(staged, attributes(0o640), IfExists::Replace)
        });
    let _ = std::fs::remove_dir_all(&partials);
    assert_eq!(adopted, Ok(Adopted::CrossDevice));
    assert_eq!(copied, Ok(Placed::Placed));
    assert_eq!(
        std::fs::read(root.join("nested/moved")).unwrap(),
        b"content"
    );
}

#[test]
fn a_read_only_file_that_was_not_moved_in_stays_writable_for_its_owner() {
    let scratch = Scratch::new();
    let root = scratch.directory("root");
    let partials = scratch.directory("partials");
    std::fs::write(root.join("taken"), b"old").unwrap();
    std::fs::write(partials.join("p"), b"content").unwrap();
    let file = File::options()
        .read(true)
        .write(true)
        .open(partials.join("p"))
        .unwrap();
    let source = File::open(&partials).unwrap();
    let mut writer = TreeWriter::open(&root).unwrap();
    assert_eq!(
        writer.adopt(
            source.as_fd(),
            c"p",
            &file,
            &path("taken"),
            attributes(0o444),
            IfExists::Refuse
        ),
        Ok(Adopted::Existed)
    );
    let mode = std::fs::metadata(partials.join("p"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o7777, 0o600);
    // A retry opens it to continue writing.
    File::options()
        .write(true)
        .open(partials.join("p"))
        .unwrap();
}

#[test]
fn a_second_writer_that_finds_a_held_temporary_file_never_removes_it() {
    let scratch = Scratch::new();
    let root = scratch.directory("root");
    let name = TempName::from_bytes([2; 8]);
    let mut first = TreeWriter::open(&root).unwrap();
    let mut held = first.stage(&path("same"), name, Reuse::Fresh).unwrap();
    held.file().write_all(b"first").unwrap();

    // A second writer that looked before the first created the file creates it too.
    let mut second = TreeWriter::open(&root).unwrap();
    assert_eq!(
        second.stage(&path("same"), name, Reuse::Fresh).err(),
        Some(Error::UploadInProgress)
    );

    first
        .place(held, attributes(0o644), IfExists::Refuse)
        .unwrap();
    assert_eq!(std::fs::read(root.join("same")).unwrap(), b"first");
}

#[test]
fn placing_refuses_a_temporary_name_that_no_longer_names_the_written_file() {
    let scratch = Scratch::new();
    let root = scratch.directory("root");
    let name = TempName::from_bytes([3; 8]);
    let temp = root.join(".spaceterm-0303030303030303.part");
    let mut writer = TreeWriter::open(&root).unwrap();
    let mut staged = writer.stage(&path("dest"), name, Reuse::Fresh).unwrap();
    staged.file().write_all(b"verified").unwrap();
    // Another file takes the temporary name meanwhile.
    std::fs::remove_file(&temp).unwrap();
    std::fs::write(&temp, b"half").unwrap();

    assert!(
        writer
            .place(staged, attributes(0o644), IfExists::Replace)
            .is_err()
    );
    assert!(!root.join("dest").exists());
    assert_eq!(
        std::fs::read(&temp).unwrap(),
        b"half",
        "the other file stays"
    );
}

#[test]
fn a_temporary_file_published_before_its_lock_was_taken_is_never_emptied() {
    let scratch = Scratch::new();
    let root = scratch.directory("root");
    let temp = root.join(".spaceterm-0404040404040404.part");
    std::fs::write(&temp, b"published").unwrap();
    let directory = OwnedFd::from(File::open(&root).unwrap());
    let name = TempName::from_bytes([4; 8]).file_name();
    // A second writer opens the first writer's temporary file, and the first places it
    // before the second takes the lock.
    let opened = resume(directory.as_fd(), &name).unwrap().unwrap();
    std::fs::rename(&temp, root.join("dest")).unwrap();

    assert!(
        empty_own(directory.as_fd(), &name, opened)
            .unwrap()
            .is_none()
    );
    assert_eq!(std::fs::read(root.join("dest")).unwrap(), b"published");
}
