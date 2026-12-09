//! What a client's `Transfers` must do against a real SpaceTerm Core, whatever carries them.
//! The paired QUIC tests and the account-local IPC tests each run these scenarios over their
//! own route, with the Core's Upload Staging and the test's scratch folder on this machine.
use spaceterm_client::transfer::{
    Destination, EntryStatus, Error, FsDownloadSink, FsUploadSource, IfExists, MachinePath, Owner,
    SourceFile, SourceItem, Transfer, TransferError, TransferEvent, TransferSummary, Transfers,
    UploadRoot, UploadSource,
};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

/// How long a scenario waits for a transfer to settle.
const SETTLE: Duration = Duration::from_secs(60);

pub(crate) fn content(seed: u8, len: usize) -> Vec<u8> {
    (0..len)
        .map(|index| seed.wrapping_add((index % 251) as u8))
        .collect()
}

fn machine_path(path: &Path) -> MachinePath {
    MachinePath(path.as_os_str().as_bytes().to_vec())
}

fn local(path: &MachinePath) -> PathBuf {
    PathBuf::from(std::ffi::OsStr::from_bytes(&path.0))
}

fn root(path: &Path) -> UploadRoot {
    UploadRoot {
        path: path.to_path_buf(),
        name: path.file_name().unwrap().to_owned(),
    }
}

fn staging() -> Destination {
    Destination::Staging {
        owner: Owner::Client,
    }
}

/// Every event of `transfer` until it settles.
fn events<P>(transfer: &Transfer<P>) -> Vec<TransferEvent<P>> {
    let deadline = Instant::now() + SETTLE;
    let mut events = Vec::new();
    loop {
        match transfer.events().try_recv() {
            Ok(event) => events.push(event),
            Err(error) if error.is_closed() => return events,
            Err(_) => {
                assert!(Instant::now() < deadline, "the transfer never settled");
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }
}

fn summary<P: std::fmt::Debug>(events: &[TransferEvent<P>]) -> &TransferSummary {
    match events.last() {
        Some(TransferEvent::Finished(summary)) => summary,
        other => panic!("the transfer ended with {other:?}"),
    }
}

fn placed<P: Clone>(events: &[TransferEvent<P>]) -> Vec<(u32, P)> {
    events
        .iter()
        .filter_map(|event| match event {
            TransferEvent::Placed { item, path } => Some((*item, path.clone())),
            _ => None,
        })
        .collect()
}

fn statuses(summary: &TransferSummary) -> Vec<EntryStatus> {
    summary.entries.iter().map(|entry| entry.status).collect()
}

/// A folder with a nested folder, files of several sizes, an empty file and a link.
fn write_tree(folder: &Path) {
    std::fs::create_dir_all(folder.join("nested/deeper")).unwrap();
    std::fs::write(folder.join("a.txt"), content(1, 70_000)).unwrap();
    std::fs::write(folder.join("empty"), b"").unwrap();
    std::fs::write(folder.join("nested/b.bin"), content(2, 600_000)).unwrap();
    std::fs::write(folder.join("nested/deeper/c.bin"), content(3, 5)).unwrap();
    std::os::unix::fs::symlink("a.txt", folder.join("link")).unwrap();
    std::fs::set_permissions(
        folder.join("nested/b.bin"),
        std::fs::Permissions::from_mode(0o640),
    )
    .unwrap();
    let old = SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000);
    std::fs::File::options()
        .write(true)
        .open(folder.join("a.txt"))
        .unwrap()
        .set_modified(old)
        .unwrap();
}

fn assert_tree(folder: &Path) {
    assert_eq!(
        std::fs::read(folder.join("a.txt")).unwrap(),
        content(1, 70_000)
    );
    assert_eq!(std::fs::read(folder.join("empty")).unwrap(), b"");
    assert_eq!(
        std::fs::read(folder.join("nested/b.bin")).unwrap(),
        content(2, 600_000)
    );
    assert_eq!(
        std::fs::read(folder.join("nested/deeper/c.bin")).unwrap(),
        content(3, 5)
    );
    assert_eq!(
        std::fs::read_link(folder.join("link")).unwrap(),
        Path::new("a.txt")
    );
    let file = std::fs::metadata(folder.join("nested/b.bin")).unwrap();
    assert_eq!(file.permissions().mode() & 0o7777, 0o640, "the mode stays");
    assert_eq!(
        std::fs::metadata(folder.join("a.txt")).unwrap().mtime(),
        1_600_000_000,
        "the modification time stays"
    );
}

/// A file lands in Upload Staging, the same file again names the Staged Upload that exists,
/// and a folder tree lands whole below a chosen path.
pub(crate) fn uploads_to_staging_and_to_a_path(
    transfers: &Transfers,
    scratch: &Path,
    uploads: &Path,
) {
    let source = scratch.join("report.pdf");
    let bytes = content(9, 3_000_000);
    std::fs::write(&source, &bytes).unwrap();
    let upload = || {
        transfers.upload(
            Box::new(FsUploadSource::new(vec![root(&source)], false)),
            staging(),
        )
    };
    let first = events(&upload());
    assert_eq!(statuses(summary(&first)), [EntryStatus::Placed]);
    let [(0, staged)] = &placed(&first)[..] else {
        panic!("one staged path");
    };
    let staged = local(staged);
    assert!(staged.starts_with(uploads), "staged below Upload Staging");
    assert_eq!(staged.file_name().unwrap(), "report.pdf");
    assert_eq!(std::fs::read(&staged).unwrap(), bytes);

    // The same file for the same owner is there already.
    let again = events(&upload());
    assert_eq!(statuses(summary(&again)), [EntryStatus::Placed]);
    assert_eq!(placed(&again), [(0, machine_path(&staged))]);
    let owner = staged.parent().and_then(Path::parent).unwrap();
    assert_eq!(
        std::fs::read_dir(owner).unwrap().count(),
        1,
        "no second Staged Upload"
    );

    let tree = scratch.join("project");
    write_tree(&tree);
    let destination = scratch.join("machine");
    std::fs::create_dir(&destination).unwrap();
    let events = events(&transfers.upload(
        Box::new(FsUploadSource::new(vec![root(&tree)], true)),
        Destination::Path {
            path: machine_path(&destination),
            if_exists: IfExists::Replace,
        },
    ));
    assert!(
        statuses(summary(&events))
            .iter()
            .all(|status| *status == EntryStatus::Placed),
        "{:?}",
        summary(&events)
    );
    assert_eq!(
        placed(&events),
        [(0, machine_path(&destination.join("project")))]
    );
    assert_tree(&destination.join("project"));
}

/// A file and a folder tree download under the names the caller chose.
pub(crate) fn downloads_a_file_and_a_tree(transfers: &Transfers, scratch: &Path) {
    let machine = scratch.join("served");
    std::fs::create_dir(&machine).unwrap();
    let bytes = content(4, 2_500_000);
    std::fs::write(machine.join("big.bin"), &bytes).unwrap();
    write_tree(&machine.join("tree"));
    let into = scratch.join("received");
    std::fs::create_dir(&into).unwrap();
    let sink = FsDownloadSink::new(
        into.clone(),
        vec!["renamed.bin".into(), "copy".into()],
        IfExists::Replace,
    );
    let events = events(&transfers.download(
        vec![
            machine_path(&machine.join("big.bin")),
            machine_path(&machine.join("tree")),
        ],
        true,
        Box::new(sink),
    ));
    assert!(
        statuses(summary(&events))
            .iter()
            .all(|status| *status == EntryStatus::Placed),
        "{:?}",
        summary(&events)
    );
    let mut landed = placed(&events);
    landed.sort();
    assert_eq!(
        landed,
        [(0, into.join("renamed.bin")), (1, into.join("copy"))]
    );
    assert_eq!(std::fs::read(into.join("renamed.bin")).unwrap(), bytes);
    assert_tree(&into.join("copy"));
    let leftovers = std::fs::read_dir(&into)
        .unwrap()
        .filter(|entry| {
            entry
                .as_ref()
                .unwrap()
                .file_name()
                .as_bytes()
                .starts_with(b".spaceterm-")
        })
        .count();
    assert_eq!(leftovers, 0, "no partial stays beside a finished download");
}

/// A file source that runs `hook` once, when a data stream first reads at or past `at`.
/// Hashing reads the file first, through an earlier open, and never runs the hook.
struct Hooked {
    inner: FsUploadSource,
    at: u64,
    hook: Arc<dyn Fn() + Send + Sync>,
    shared: Arc<Reads>,
}

#[derive(Default)]
struct Reads {
    opens: AtomicUsize,
    fired: AtomicBool,
    /// Where each open first read.
    starts: Mutex<Vec<u64>>,
    /// Bytes read after the hook ran.
    after: AtomicU64,
}

struct HookedFile {
    inner: Box<dyn SourceFile>,
    open: usize,
    started: bool,
    at: u64,
    hook: Arc<dyn Fn() + Send + Sync>,
    shared: Arc<Reads>,
}

impl UploadSource for Hooked {
    fn entries(&mut self, cancelled: &dyn Fn() -> bool) -> Result<Vec<SourceItem>, Error> {
        self.inner.entries(cancelled)
    }

    fn open(&mut self, entry: u32) -> Result<Box<dyn SourceFile>, Error> {
        Ok(Box::new(HookedFile {
            inner: self.inner.open(entry)?,
            open: self.shared.opens.fetch_add(1, Ordering::SeqCst),
            started: false,
            at: self.at,
            hook: Arc::clone(&self.hook),
            shared: Arc::clone(&self.shared),
        }))
    }
}

impl SourceFile for HookedFile {
    fn read_at(&mut self, offset: u64, into: &mut [u8]) -> Result<usize, Error> {
        if !std::mem::replace(&mut self.started, true) {
            self.shared.starts.lock().unwrap().push(offset);
        }
        if self.open > 0 && offset >= self.at && !self.shared.fired.swap(true, Ordering::SeqCst) {
            (self.hook)();
        }
        let count = self.inner.read_at(offset, into)?;
        if self.shared.fired.load(Ordering::SeqCst) {
            self.shared.after.fetch_add(count as u64, Ordering::SeqCst);
        }
        Ok(count)
    }

    fn check(&self) -> Result<(), Error> {
        self.inner.check()
    }
}

fn hooked(
    source: &Path,
    at: u64,
    hook: impl Fn() + Send + Sync + 'static,
) -> (Box<dyn UploadSource>, Arc<Reads>) {
    let shared = Arc::new(Reads::default());
    let source = Hooked {
        inner: FsUploadSource::new(vec![root(source)], false),
        at,
        hook: Arc::new(hook),
        shared: Arc::clone(&shared),
    };
    (Box::new(source), shared)
}

/// The partial files Upload Staging holds.
fn partials(uploads: &Path) -> usize {
    std::fs::read_dir(uploads.join(".partial")).map_or(0, Iterator::count)
}

/// An upload whose connection is cut halfway continues from the bytes SpaceTerm Core holds,
/// instead of sending the file again. `sever` cuts the connection, or all of them.
pub(crate) fn an_upload_resumes_after_its_connection_is_severed(
    transfers: &Transfers,
    scratch: &Path,
    sever: impl Fn() + Send + Sync + 'static,
) {
    let source = scratch.join("resumed.bin");
    let size = 24 * 1024 * 1024;
    let bytes = content(5, size);
    std::fs::write(&source, &bytes).unwrap();
    let (upload, reads) = hooked(&source, size as u64 * 2 / 3, sever);
    let events = events(&transfers.upload(upload, staging()));
    assert_eq!(statuses(summary(&events)), [EntryStatus::Placed]);
    let [(0, staged)] = &placed(&events)[..] else {
        panic!("one staged path");
    };
    assert_eq!(std::fs::read(local(staged)).unwrap(), bytes);
    let starts = reads.starts.lock().unwrap().clone();
    // Hashing, the stream that was cut, and the one that continued.
    assert!(starts.len() >= 3, "the upload sent again: {starts:?}");
    assert!(
        starts[2..].iter().all(|start| *start > 0),
        "the upload continued where SpaceTerm Core stopped: {starts:?}"
    );
    assert!(
        reads.after.load(Ordering::SeqCst) < size as u64,
        "less than the whole file was sent again"
    );
}

/// Cancelling an upload in flight ends it as cancelled and discards its partial file.
pub(crate) fn cancel_discards_the_partial(transfers: &Transfers, scratch: &Path, uploads: &Path) {
    let source = scratch.join("cancelled.bin");
    let size = 16 * 1024 * 1024;
    std::fs::write(&source, content(6, size)).unwrap();
    let (reached, waiting) = std::sync::mpsc::channel();
    let reached = Mutex::new(reached);
    let (release, gate) = std::sync::mpsc::channel::<()>();
    let gate = Mutex::new(gate);
    // The data stream stops halfway until the test cancelled.
    let (upload, _) = hooked(&source, size as u64 / 2, move || {
        let _ = reached.lock().unwrap().send(());
        let _ = gate.lock().unwrap().recv_timeout(SETTLE);
    });
    let transfer = transfers.upload(upload, staging());
    waiting.recv_timeout(SETTLE).expect("the upload began");
    assert_eq!(partials(uploads), 1, "bytes arrived in a partial file");
    transfer.cancel();
    drop(release);
    assert_eq!(
        events(&transfer).last(),
        Some(&TransferEvent::Failed(TransferError::Cancelled))
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while partials(uploads) > 0 {
        assert!(Instant::now() < deadline, "the partial file stayed");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Two uploads of the same bytes: only one writes the partial file at a time. The other is
/// stopped, learns why, and keeps asking until the first lets go. It asks more often than a
/// connection has data streams, so each stopped stream must give its place back.
pub(crate) fn uploads_of_one_file_take_turns(transfers: &Transfers, scratch: &Path) {
    let size = 8 * 1024 * 1024;
    let bytes = content(8, size);
    let (first, second) = (scratch.join("first.bin"), scratch.join("second.bin"));
    std::fs::write(&first, &bytes).unwrap();
    std::fs::write(&second, &bytes).unwrap();
    let (reached, waiting) = std::sync::mpsc::channel();
    let reached = Mutex::new(reached);
    let (release, gate) = std::sync::mpsc::channel::<()>();
    let gate = Mutex::new(gate);
    // The first upload stops halfway with its data stream open.
    let (holding, _) = hooked(&first, size as u64 / 2, move || {
        let _ = reached.lock().unwrap().send(());
        let _ = gate.lock().unwrap().recv_timeout(SETTLE);
    });
    let holder = transfers.upload(holding, staging());
    waiting
        .recv_timeout(SETTLE)
        .expect("the first upload began");
    let waiter = transfers.upload(
        Box::new(FsUploadSource::new(vec![root(&second)], false)),
        staging(),
    );
    // Long enough for the second upload to be stopped more often than it has streams.
    std::thread::sleep(Duration::from_secs(6));
    assert!(
        waiter
            .events()
            .try_recv()
            .into_iter()
            .all(|event| !matches!(event, TransferEvent::Finished(_) | TransferEvent::Failed(_))),
        "the second upload waits while the first writes"
    );
    drop(release);
    for (transfer, name) in [(&holder, "first.bin"), (&waiter, "second.bin")] {
        let events = events(transfer);
        assert_eq!(statuses(summary(&events)), [EntryStatus::Placed], "{name}");
        let [(0, staged)] = &placed(&events)[..] else {
            panic!("one staged path for {name}");
        };
        assert_eq!(std::fs::read(local(staged)).unwrap(), bytes, "{name}");
    }
}

/// A peer whose work version has no Transfers answers `unsupported` to everything.
pub(crate) fn transfers_are_unsupported(transfers: &Transfers, scratch: &Path) {
    assert_eq!(
        transfers.capabilities(Instant::now() + Duration::from_secs(10)),
        Err(TransferError::Unsupported)
    );
    let source = scratch.join("never.bin");
    std::fs::write(&source, b"never sent").unwrap();
    let upload = transfers.upload(
        Box::new(FsUploadSource::new(vec![root(&source)], false)),
        staging(),
    );
    assert_eq!(
        events(&upload).last(),
        Some(&TransferEvent::Failed(TransferError::Unsupported))
    );
    let into = scratch.join("nothing");
    std::fs::create_dir(&into).unwrap();
    let download = transfers.download(
        vec![machine_path(&source)],
        false,
        Box::new(FsDownloadSink::new(
            into.clone(),
            vec!["never.bin".into()],
            IfExists::Replace,
        )),
    );
    assert_eq!(
        events(&download).last(),
        Some(&TransferEvent::Failed(TransferError::Unsupported))
    );
    assert_eq!(std::fs::read_dir(&into).unwrap().count(), 0);
}
