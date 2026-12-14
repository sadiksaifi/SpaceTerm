use super::*;
use spaceterm_protocol::protocol::{Kind as FrameKind, frame};
use std::collections::HashMap;
use std::io::{Cursor, Read};
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::sync::mpsc;
use wire::{
    Destination, Entry, EntryKind, EntryPath, EntryPlan, EntryStatus, Hash, IfExists, LinkTarget,
    MachinePath, Mtime, Owner, Plan, Request, SourceKind,
};

/// A directory of its own for one test, removed with the test.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let id = u128::from_ne_bytes(random().unwrap());
        let path = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("spaceterm-transfer-{id:x}"));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn directory(&self, name: &str) -> PathBuf {
        let path = self.0.join(name);
        std::fs::create_dir(&path).unwrap();
        path
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct TestClock(Mutex<SystemTime>);

impl Clock for TestClock {
    fn now(&self) -> SystemTime {
        *self.0.lock().unwrap()
    }
}

/// Every directory lies on filesystem 1 with a terabyte free, until a test says otherwise for
/// one directory or for all the others.
struct TestSpace {
    /// By the directory's inode.
    directories: Mutex<HashMap<u64, Space>>,
    others: Mutex<Space>,
}

const ROOMY: Space = Space {
    filesystem: 1,
    available: 1 << 40,
    total: 1 << 40,
};

impl FreeSpace for TestSpace {
    fn space(&self, directory: BorrowedFd<'_>) -> io::Result<Space> {
        let inode = fs::facts(directory)?.inode;
        let known = self.directories.lock().unwrap().get(&inode).copied();
        Ok(known.unwrap_or(*self.others.lock().unwrap()))
    }
}

struct Fixture {
    host: Arc<TransferHost>,
    clock: Arc<TestClock>,
    space: Arc<TestSpace>,
    scratch: Scratch,
}

impl Fixture {
    /// A host whose commits give up on missing bytes soon.
    fn new() -> Self {
        Self::with(Limits {
            commit_wait: Duration::from_millis(200),
            ..Limits::default()
        })
    }

    fn with(limits: Limits) -> Self {
        Self::on(limits, None)
    }

    /// A host that reads its filesystems from `system`, or from the test's own table.
    fn on(limits: Limits, system: Option<Arc<dyn FreeSpace>>) -> Self {
        let scratch = Scratch::new();
        let clock = Arc::new(TestClock(Mutex::new(SystemTime::now())));
        let space = Arc::new(TestSpace {
            directories: Mutex::default(),
            others: Mutex::new(ROOMY),
        });
        let host = TransferHost::open(
            &scratch.0.join("uploads"),
            Arc::clone(&clock) as _,
            system.unwrap_or_else(|| Arc::clone(&space) as _),
            limits,
        )
        .unwrap();
        Self {
            host,
            clock,
            space,
            scratch,
        }
    }

    fn uploads(&self) -> PathBuf {
        self.scratch.0.join("uploads")
    }

    fn advance(&self, by: Duration) {
        *self.clock.0.lock().unwrap() += by;
    }

    /// Says what room `directory` has.
    fn set_space(&self, directory: &Path, space: Space) {
        let inode = std::fs::metadata(directory).unwrap().ino();
        self.space.directories.lock().unwrap().insert(inode, space);
    }

    fn ask(&self, caller: &Caller, request: Request) -> Result<wire::Reply, Error> {
        let (sent, received) = mpsc::channel();
        self.host.request(
            caller,
            request,
            Reply::new(move |result| {
                let _ = sent.send(result);
            }),
        );
        received
            .recv_timeout(Duration::from_secs(20))
            .expect("the request was answered")
    }

    /// Opens an upload and returns its ID and plans.
    fn upload(
        &self,
        caller: &Caller,
        destination: Destination,
        entries: Vec<Entry>,
    ) -> Result<(TransferId, Vec<EntryPlan>), Error> {
        let request = Request::Upload(wire::Upload {
            destination,
            entries,
            more: false,
        });
        match self.ask(caller, request)? {
            wire::Reply::Planned { transfer, plans } => Ok((transfer, plans)),
            other => panic!("unexpected reply {other:?}"),
        }
    }

    fn resume(&self, caller: &Caller, transfer: TransferId) -> Result<Vec<EntryPlan>, Error> {
        match self.ask(caller, Request::Resume { transfer })? {
            wire::Reply::Planned { plans, .. } => Ok(plans),
            other => panic!("unexpected reply {other:?}"),
        }
    }

    fn commit(&self, caller: &Caller, transfer: TransferId) -> Result<wire::Committed, Error> {
        match self.ask(caller, Request::Commit { transfer })? {
            wire::Reply::Committed(committed) => Ok(committed),
            other => panic!("unexpected reply {other:?}"),
        }
    }

    /// Sends `bytes` as one item of a data stream, for the plan `plan`.
    fn send(&self, caller: &Caller, plan: &EntryPlan, bytes: &[u8]) {
        let mut stream = Cursor::new(item(plan, bytes));
        self.host.serve_stream(caller, &mut stream, None);
    }

    /// Uploads `entries` whole and commits them.
    fn upload_all(
        &self,
        caller: &Caller,
        destination: Destination,
        files: &[(&str, &[u8])],
    ) -> wire::Committed {
        let entries = files
            .iter()
            .map(|(path, bytes)| file(path, bytes))
            .collect();
        let (transfer, plans) = self.upload(caller, destination, entries).unwrap();
        for plan in &plans {
            if let Plan::Need { offset, .. } = plan.plan {
                let bytes = files[plan.entry as usize].1;
                self.send(caller, plan, &bytes[offset as usize..]);
            }
        }
        self.commit(caller, transfer).unwrap()
    }

    /// The names in `uploads/.partial`.
    fn partials(&self) -> Vec<String> {
        names(&self.uploads().join(".partial"))
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.host.stop();
    }
}

/// The header frame of `plan`'s data stream and `bytes` after it.
fn item(plan: &EntryPlan, bytes: &[u8]) -> Vec<u8> {
    let Plan::Need { offset, stream } = plan.plan else {
        panic!("entry {} needs no bytes", plan.entry);
    };
    let header = wire::StreamHeader { stream, offset };
    let mut item = frame::encode_stream_header(FrameKind::UploadStream, &header).unwrap();
    item.extend_from_slice(bytes);
    item
}

#[derive(Default)]
struct Progressed(Mutex<Vec<wire::Progress>>);

impl ProgressSink for Progressed {
    fn progress(&self, progress: wire::Progress) {
        self.0.lock().unwrap().push(progress);
    }
}

/// A client `client` on the connection `connection`, whose carrier lets only clients open data
/// streams.
fn caller(client: u8, connection: u8) -> Caller {
    Caller {
        client: [client; 32],
        connection: [connection; 32],
        progress: None,
        opener: None,
    }
}

const MTIME: Mtime = Mtime {
    seconds: 1_700_000_000,
    nanos: 7,
};

fn path(text: &str) -> EntryPath {
    EntryPath(text.as_bytes().to_vec())
}

fn hash(bytes: &[u8]) -> Hash {
    Hash::from_blake3(blake3::hash(bytes).as_bytes())
}

fn file(name: &str, bytes: &[u8]) -> Entry {
    Entry {
        path: path(name),
        kind: EntryKind::File {
            size: bytes.len() as u64,
            hash: hash(bytes),
            mode: 0o640,
            mtime: MTIME,
        },
    }
}

fn directory(name: &str, mode: u32) -> Entry {
    Entry {
        path: path(name),
        kind: EntryKind::Directory { mode, mtime: MTIME },
    }
}

fn link(name: &str, target: &str) -> Entry {
    Entry {
        path: path(name),
        kind: EntryKind::Symlink {
            target: LinkTarget(target.as_bytes().to_vec()),
        },
    }
}

fn pane(id: u8) -> Destination {
    Destination::Staging {
        owner: Owner::Pane([id; 32]),
    }
}

fn to(directory: &Path, if_exists: IfExists) -> Destination {
    Destination::Path {
        path: machine(directory),
        if_exists,
    }
}

fn machine(path: &Path) -> MachinePath {
    use std::os::unix::ffi::OsStrExt;
    MachinePath(path.as_os_str().as_bytes().to_vec())
}

fn local(path: &MachinePath) -> PathBuf {
    use std::os::unix::ffi::OsStrExt;
    PathBuf::from(std::ffi::OsStr::from_bytes(&path.0))
}

/// Every name below `root`, sorted. A name the host removes during the listing is left out.
fn names(root: &Path) -> Vec<String> {
    let mut names = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries.flatten() {
            let entry = entry.path();
            let Ok(metadata) = entry.symlink_metadata() else {
                continue;
            };
            names.push(entry.strip_prefix(root).unwrap().display().to_string());
            if metadata.is_dir() {
                pending.push(entry);
            }
        }
    }
    names.sort();
    names
}

/// Content that no two calls share, so tests never meet in a partial file.
fn content(seed: u8, len: usize) -> Vec<u8> {
    (0..len)
        .map(|index| seed.wrapping_add((index % 251) as u8))
        .collect()
}

/// A data stream a test feeds piece by piece. It ends when the sender drops.
struct Fed {
    pieces: mpsc::Receiver<Vec<u8>>,
    current: Cursor<Vec<u8>>,
}

fn fed() -> (mpsc::Sender<Vec<u8>>, Fed) {
    let (sender, pieces) = mpsc::channel();
    let fed = Fed {
        pieces,
        current: Cursor::new(Vec::new()),
    };
    (sender, fed)
}

impl Read for Fed {
    fn read(&mut self, into: &mut [u8]) -> io::Result<usize> {
        loop {
            let count = self.current.read(into)?;
            if count > 0 || into.is_empty() {
                return Ok(count);
            }
            match self.pieces.recv() {
                Ok(piece) => self.current = Cursor::new(piece),
                Err(_) => return Ok(0),
            }
        }
    }
}

/// Waits until `done`, for what another thread is about to do.
fn eventually(done: impl Fn() -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(std::time::Instant::now() < deadline, "it never happened");
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn an_upload_lands_in_the_panes_staging_folder_whole() {
    let fixture = Fixture::new();
    let progressed = Arc::new(Progressed::default());
    let desktop = Caller {
        progress: Some(Arc::clone(&progressed) as _),
        ..caller(1, 1)
    };
    let bytes = content(1, 300_000);
    let (transfer, plans) = fixture
        .upload(&desktop, pane(0xab), vec![file("hero.png", &bytes)])
        .unwrap();
    let [plan] = plans.as_slice() else {
        panic!("one file, one plan");
    };
    assert!(matches!(plan.plan, Plan::Need { offset: 0, .. }));
    assert_eq!((plan.entry, plan.stopped), (0, None));
    // Nothing is staged before the commit.
    assert_eq!(fixture.partials().len(), 1);
    assert_eq!(names(&fixture.uploads()).len(), 3);

    fixture.send(&desktop, plan, &bytes);
    let committed = fixture.commit(&desktop, transfer).unwrap();
    assert_eq!(committed.statuses, [EntryStatus::Placed]);
    let [root] = committed.roots.as_slice() else {
        panic!("one top-level entry, one root");
    };
    assert_eq!(root.entry, 0);

    // uploads/<16 hex of the Pane>/<16 hex upload>/hero.png
    let placed = local(&root.path);
    let relative = placed.strip_prefix(fixture.uploads()).unwrap();
    let parts: Vec<_> = relative.iter().map(|part| part.to_str().unwrap()).collect();
    assert_eq!(parts[0], "abababababababab");
    assert_eq!(parts[1].len(), 16);
    assert!(parts[1].bytes().all(|byte| byte.is_ascii_hexdigit()));
    assert_eq!(parts[2], "hero.png");
    assert_eq!(std::fs::read(&placed).unwrap(), bytes);
    let metadata = std::fs::metadata(&placed).unwrap();
    assert_eq!(metadata.permissions().mode() & 0o7777, 0o640);
    assert_eq!(
        (metadata.mtime(), metadata.mtime_nsec()),
        (1_700_000_000, 7)
    );
    assert_eq!(fixture.partials(), [] as [&str; 0]);

    // The client saw every byte confirmed.
    eventually(|| {
        progressed.0.lock().unwrap().iter().any(|progress| {
            progress.transfer == transfer
                && progress
                    .entries
                    .iter()
                    .any(|entry| entry.entry == 0 && entry.confirmed == bytes.len() as u64)
        })
    });
    assert!(!fixture.host.active());
}

#[test]
fn an_upload_without_a_pane_lands_in_the_clients_folder() {
    let fixture = Fixture::new();
    let cli = caller(0xc1, 1);
    let committed = fixture.upload_all(
        &cli,
        Destination::Staging {
            owner: Owner::Client,
        },
        &[("notes.txt", b"notes")],
    );
    let placed = local(&committed.roots[0].path);
    let relative = placed.strip_prefix(fixture.uploads()).unwrap();
    assert!(relative.starts_with("cli-c1c1c1c1c1c1c1c1"));
    assert_eq!(std::fs::read(&placed).unwrap(), b"notes");
}

#[test]
fn a_retry_resumes_from_the_last_durable_byte_from_another_client() {
    let fixture = Fixture::new();
    let (first, second) = (caller(1, 1), caller(2, 2));
    let bytes = content(2, 200_000);
    let (_, plans) = fixture
        .upload(&first, pane(1), vec![file("big", &bytes)])
        .unwrap();
    // The stream ends after 120 000 bytes, as a dropped connection ends it.
    fixture.send(&first, &plans[0], &bytes[..120_000]);
    fixture.host.disconnected(first.connection);

    let (transfer, plans) = fixture
        .upload(&second, pane(2), vec![file("renamed", &bytes)])
        .unwrap();
    assert!(matches!(
        plans[0].plan,
        Plan::Need {
            offset: 120_000,
            ..
        }
    ));
    fixture.send(&second, &plans[0], &bytes[120_000..]);
    let committed = fixture.commit(&second, transfer).unwrap();
    assert_eq!(committed.statuses, [EntryStatus::Placed]);
    assert_eq!(
        std::fs::read(local(&committed.roots[0].path)).unwrap(),
        bytes
    );
    // The transfer whose connection ended only waited, so the file moved into place and no
    // second copy stays behind for a day.
    assert!(fixture.partials().is_empty());
}

#[test]
fn a_data_stream_stops_at_the_declared_size() {
    let fixture = Fixture::new();
    let client = caller(1, 1);
    let bytes = content(3, 5_000);
    let (transfer, plans) = fixture
        .upload(&client, pane(1), vec![file("exact", &bytes)])
        .unwrap();
    // More bytes than the plan asked for follow the file on the stream.
    let mut stream = item(&plans[0], &bytes);
    stream.extend_from_slice(&content(9, 70_000));
    fixture
        .host
        .serve_stream(&client, &mut Cursor::new(stream), None);
    let committed = fixture.commit(&client, transfer).unwrap();
    assert_eq!(committed.statuses, [EntryStatus::Placed]);
    assert_eq!(
        std::fs::read(local(&committed.roots[0].path)).unwrap(),
        bytes
    );
}

#[test]
fn one_data_stream_carries_several_files_back_to_back() {
    let fixture = Fixture::new();
    let client = caller(1, 1);
    let (one, two) = (content(4, 70_000), content(5, 9));
    let (transfer, plans) = fixture
        .upload(&client, pane(1), vec![file("one", &one), file("two", &two)])
        .unwrap();
    let mut stream = item(&plans[0], &one);
    stream.extend_from_slice(&item(&plans[1], &two));
    fixture
        .host
        .serve_stream(&client, &mut Cursor::new(stream), None);
    let committed = fixture.commit(&client, transfer).unwrap();
    assert_eq!(committed.statuses, [EntryStatus::Placed; 2]);
    assert_eq!(std::fs::read(local(&committed.roots[0].path)).unwrap(), one);
    assert_eq!(std::fs::read(local(&committed.roots[1].path)).unwrap(), two);
}

#[test]
fn only_one_transfer_writes_a_partial_and_the_other_learns_why() {
    let fixture = Fixture::new();
    let (first, second) = (caller(1, 1), caller(2, 2));
    let bytes = content(6, 100_000);
    let (first_id, first_plans) = fixture
        .upload(&first, pane(1), vec![file("same", &bytes)])
        .unwrap();
    let (second_id, second_plans) = fixture
        .upload(&second, pane(2), vec![file("same", &bytes)])
        .unwrap();

    // The first transfer's stream is open and has written some bytes.
    let (feed, mut stream) = fed();
    feed.send(item(&first_plans[0], &bytes[..40_000])).unwrap();
    let writer = {
        let (host, first) = (Arc::clone(&fixture.host), first.clone());
        std::thread::spawn(move || host.serve_stream(&first, &mut stream, None))
    };
    let partial = fixture
        .uploads()
        .join(".partial")
        .join(&fixture.partials()[0]);
    eventually(|| std::fs::metadata(&partial).unwrap().len() == 40_000);

    // The second transfer's stream is refused, and its next plan says why.
    fixture.send(&second, &second_plans[0], &bytes);
    let plans = fixture.resume(&second, second_id).unwrap();
    assert_eq!(plans[0].stopped, Some(Error::UploadInProgress));
    fixture.send(&second, &plans[0], &bytes[40_000..]);
    let plans = fixture.resume(&second, second_id).unwrap();
    assert_eq!(plans[0].stopped, Some(Error::UploadInProgress));

    // Once the first stream is done, the second transfer has nothing left to send.
    feed.send(bytes[40_000..].to_vec()).unwrap();
    drop(feed);
    writer.join().unwrap();
    let plans = fixture.resume(&second, second_id).unwrap();
    assert_eq!((plans[0].plan, plans[0].stopped), (Plan::Have, None));

    // Both place the file: the first to commit copies, the last moves the partial.
    for (client, id) in [(&second, second_id), (&first, first_id)] {
        let committed = fixture.commit(client, id).unwrap();
        assert_eq!(committed.statuses, [EntryStatus::Placed]);
        assert_eq!(
            std::fs::read(local(&committed.roots[0].path)).unwrap(),
            bytes
        );
    }
    assert_eq!(fixture.partials(), [] as [&str; 0]);
}

#[test]
fn a_stale_plan_never_rewrites_a_partial_that_another_upload_finished() {
    let fixture = Fixture::new();
    let (first, second) = (caller(1, 1), caller(2, 2));
    let bytes = content(13, 100_000);
    let (first_id, first_plans) = fixture
        .upload(&first, pane(1), vec![file("same", &bytes)])
        .unwrap();
    let (_, second_plans) = fixture
        .upload(&second, pane(2), vec![file("same", &bytes)])
        .unwrap();
    assert!(matches!(second_plans[0].plan, Plan::Need { offset: 0, .. }));

    // The first upload sends the whole file, then the second uses its earlier plan with other
    // bytes of the same length.
    fixture.send(&first, &first_plans[0], &bytes);
    let other = content(14, 100_000);
    fixture.send(&second, &second_plans[0], &other);

    let committed = fixture.commit(&first, first_id).unwrap();
    assert_eq!(committed.statuses, [EntryStatus::Placed]);
    assert_eq!(
        std::fs::read(local(&committed.roots[0].path)).unwrap(),
        bytes
    );
}

#[test]
fn a_resume_takes_the_transfers_own_partial_over() {
    let fixture = Fixture::new();
    let client = caller(1, 1);
    let bytes = content(7, 100_000);
    let (transfer, plans) = fixture
        .upload(&client, pane(1), vec![file("f", &bytes)])
        .unwrap();
    // A stream of a connection SpaceTerm Core has not yet seen die.
    let (feed, mut stale) = fed();
    feed.send(item(&plans[0], &bytes[..30_000])).unwrap();
    let writer = {
        let (host, client) = (Arc::clone(&fixture.host), client.clone());
        std::thread::spawn(move || host.serve_stream(&client, &mut stale, None))
    };
    let partial = fixture
        .uploads()
        .join(".partial")
        .join(&fixture.partials()[0]);
    eventually(|| std::fs::metadata(&partial).unwrap().len() == 30_000);

    let reconnected = caller(1, 2);
    let fresh = fixture.resume(&reconnected, transfer).unwrap();
    assert!(matches!(fresh[0].plan, Plan::Need { offset: 30_000, .. }));
    // The old plan's token is void.
    fixture.send(&reconnected, &plans[0], &bytes[30_000..]);
    assert_eq!(std::fs::metadata(&partial).unwrap().len(), 30_000);
    // The fresh stream writes at once, while the old one is still open.
    fixture.send(&reconnected, &fresh[0], &bytes[30_000..]);
    assert_eq!(std::fs::metadata(&partial).unwrap().len(), 100_000);
    // What the old stream still delivers is wrong, and never reaches the file.
    feed.send(vec![0xee; 70_000]).unwrap();
    drop(feed);
    writer.join().unwrap();

    let committed = fixture.commit(&reconnected, transfer).unwrap();
    assert_eq!(committed.statuses, [EntryStatus::Placed]);
    assert_eq!(
        std::fs::read(local(&committed.roots[0].path)).unwrap(),
        bytes
    );
}

#[test]
fn a_hash_mismatch_places_nothing_discards_the_partial_and_allows_one_restart() {
    let fixture = Fixture::new();
    let client = caller(1, 1);
    let (good, bad) = (content(8, 50_000), content(9, 50_000));
    let other = content(10, 10);
    let (transfer, plans) = fixture
        .upload(
            &client,
            pane(1),
            vec![file("other", &other), file("bad", &good)],
        )
        .unwrap();
    fixture.send(&client, &plans[0], &other);
    fixture.send(&client, &plans[1], &bad);

    let committed = fixture.commit(&client, transfer).unwrap();
    assert_eq!(
        committed.statuses,
        [
            EntryStatus::NotPlaced,
            EntryStatus::Failed(Error::IntegrityFailed)
        ]
    );
    assert_eq!(committed.roots, []);
    // Only the good file's partial is left, and nothing was staged.
    assert_eq!(fixture.partials().len(), 1);
    assert_eq!(names(&fixture.uploads()).len(), 3);
    // Asking again without sending anything gives the same answer.
    let again = fixture.commit(&client, transfer).unwrap();
    assert!(matches!(again.statuses[1], EntryStatus::Failed(_)));

    let plans = fixture.resume(&client, transfer).unwrap();
    assert_eq!(plans[0].plan, Plan::Have);
    assert!(matches!(plans[1].plan, Plan::Need { offset: 0, .. }));
    fixture.send(&client, &plans[1], &good);
    let committed = fixture.commit(&client, transfer).unwrap();
    assert_eq!(committed.statuses, [EntryStatus::Placed; 2]);
    assert_eq!(
        std::fs::read(local(&committed.roots[1].path)).unwrap(),
        good
    );
}

/// A resumed file is read again for its hash, so wrong bytes from an earlier stream are caught.
#[test]
fn a_resumed_file_with_a_wrong_start_fails_its_hash() {
    let fixture = Fixture::new();
    let client = caller(1, 1);
    let bytes = content(11, 20_000);
    let (transfer, plans) = fixture
        .upload(&client, pane(1), vec![file("f", &bytes)])
        .unwrap();
    fixture.send(&client, &plans[0], &vec![0; 5_000]);
    let plans = fixture.resume(&client, transfer).unwrap();
    fixture.send(&client, &plans[0], &bytes[5_000..]);
    let committed = fixture.commit(&client, transfer).unwrap();
    assert_eq!(
        committed.statuses,
        [EntryStatus::Failed(Error::IntegrityFailed)]
    );
    assert_eq!(fixture.partials(), [] as [&str; 0]);
}

#[test]
fn a_commit_before_every_byte_arrived_places_nothing() {
    let fixture = Fixture::new();
    let client = caller(1, 1);
    let bytes = content(12, 10_000);
    let (transfer, plans) = fixture
        .upload(&client, pane(1), vec![file("f", &bytes)])
        .unwrap();
    fixture.send(&client, &plans[0], &bytes[..4_000]);
    let committed = fixture.commit(&client, transfer).unwrap();
    assert_eq!(
        committed.statuses,
        [EntryStatus::Failed(Error::Unavailable)]
    );
    // The bytes that arrived still count.
    let plans = fixture.resume(&client, transfer).unwrap();
    assert!(matches!(plans[0].plan, Plan::Need { offset: 4_000, .. }));
}

/// A commit travels ahead of file bytes, so it may arrive before its own data stream.
#[test]
fn a_commit_that_overtook_its_data_stream_waits_for_it() {
    let fixture = Fixture::with(Limits::default());
    let client = caller(1, 1);
    let bytes = content(16, 60_000);
    let (transfer, plans) = fixture
        .upload(&client, pane(1), vec![file("f", &bytes)])
        .unwrap();
    let (sent, committed) = mpsc::channel();
    fixture.host.request(
        &client,
        Request::Commit { transfer },
        Reply::new(move |result| sent.send(result).unwrap()),
    );
    assert!(committed.recv_timeout(Duration::from_millis(100)).is_err());
    fixture.send(&client, &plans[0], &bytes);
    let Ok(wire::Reply::Committed(committed)) = committed.recv().unwrap() else {
        panic!("the commit was answered");
    };
    assert_eq!(committed.statuses, [EntryStatus::Placed]);
}

#[test]
fn a_commit_waits_for_a_data_stream_that_is_still_writing() {
    // The default wait: this commit must outlast a pause in the stream, which on a loaded
    // machine can exceed the short wait other tests use to see a stalled stream fail.
    let fixture = Fixture::with(Limits::default());
    let client = caller(1, 1);
    let bytes = content(13, 60_000);
    let (transfer, plans) = fixture
        .upload(&client, pane(1), vec![file("f", &bytes)])
        .unwrap();
    let (feed, mut stream) = fed();
    feed.send(item(&plans[0], &bytes[..10_000])).unwrap();
    let writer = {
        let (host, client) = (Arc::clone(&fixture.host), client.clone());
        std::thread::spawn(move || host.serve_stream(&client, &mut stream, None))
    };
    let partial = fixture
        .uploads()
        .join(".partial")
        .join(&fixture.partials()[0]);
    eventually(|| std::fs::metadata(&partial).unwrap().len() == 10_000);

    let (sent, committed) = mpsc::channel();
    fixture.host.request(
        &client,
        Request::Commit { transfer },
        Reply::new(move |result| sent.send(result).unwrap()),
    );
    // The commit has not answered while the stream runs.
    assert!(committed.recv_timeout(Duration::from_millis(100)).is_err());
    feed.send(bytes[10_000..].to_vec()).unwrap();
    drop(feed);
    writer.join().unwrap();
    let Ok(wire::Reply::Committed(committed)) = committed.recv().unwrap() else {
        panic!("the commit was answered");
    };
    assert_eq!(committed.statuses, [EntryStatus::Placed]);
}

#[test]
fn a_tree_lands_below_a_chosen_parent_with_modes_links_and_empty_files() {
    let fixture = Fixture::new();
    let client = caller(1, 1);
    let parent = fixture.scratch.directory("parent");
    let bytes = content(14, 1_000);
    let entries = vec![
        directory("site", 0o2750),
        file("site/index.html", &bytes),
        directory("site/assets", 0o700),
        file("site/assets/copy.html", &bytes),
        link("site/latest", "assets/copy.html"),
        file("site/empty", b""),
        file("single.bin", b"single"),
    ];
    let (transfer, plans) = fixture
        .upload(&client, to(&parent, IfExists::Refuse), entries)
        .unwrap();
    // The second copy of the same content needs no bytes of its own, and an empty file no
    // plan at all.
    assert_eq!(
        plans.iter().map(|plan| plan.entry).collect::<Vec<_>>(),
        [1, 3, 6]
    );
    assert!(matches!(plans[0].plan, Plan::Need { offset: 0, .. }));
    assert_eq!(plans[1].plan, Plan::Have);
    fixture.send(&client, &plans[0], &bytes);
    fixture.send(&client, &plans[2], b"single");

    let committed = fixture.commit(&client, transfer).unwrap();
    assert_eq!(committed.statuses, [EntryStatus::Placed; 7]);
    assert_eq!(
        committed.roots,
        [
            wire::Root {
                entry: 0,
                path: machine(&parent.join("site"))
            },
            wire::Root {
                entry: 6,
                path: machine(&parent.join("single.bin"))
            }
        ]
    );
    assert_eq!(
        names(&parent),
        [
            "single.bin",
            "site",
            "site/assets",
            "site/assets/copy.html",
            "site/empty",
            "site/index.html",
            "site/latest"
        ]
    );
    assert_eq!(
        std::fs::read(parent.join("site/index.html")).unwrap(),
        bytes
    );
    assert_eq!(
        std::fs::read(parent.join("site/assets/copy.html")).unwrap(),
        bytes
    );
    assert_eq!(std::fs::read(parent.join("site/empty")).unwrap(), b"");
    assert_eq!(
        std::fs::read_link(parent.join("site/latest")).unwrap(),
        PathBuf::from("assets/copy.html")
    );
    // Permissions without setgid, and the manifest's time also on the folder that was
    // written into.
    let site = std::fs::metadata(parent.join("site")).unwrap();
    assert_eq!(site.permissions().mode() & 0o7777, 0o750);
    assert_eq!(site.mtime(), 1_700_000_000);
    assert_eq!(fixture.partials(), [] as [&str; 0]);
}

#[test]
fn refuse_keeps_what_exists_and_replace_swaps_a_link_itself() {
    let fixture = Fixture::new();
    let client = caller(1, 1);
    let parent = fixture.scratch.directory("parent");
    let outside = fixture.scratch.directory("outside");
    std::fs::write(parent.join("kept"), b"old").unwrap();
    std::fs::write(outside.join("victim"), b"victim").unwrap();
    symlink(outside.join("victim"), parent.join("linked")).unwrap();

    let files: [(&str, &[u8]); 3] = [("kept", b"new1"), ("linked", b"new2"), ("fresh", b"new3")];
    let committed = fixture.upload_all(&client, to(&parent, IfExists::Refuse), &files);
    assert_eq!(
        committed.statuses,
        [
            EntryStatus::Existed,
            EntryStatus::Existed,
            EntryStatus::Placed
        ]
    );
    // Only what was placed is a root.
    assert_eq!(committed.roots.len(), 1);
    assert_eq!(std::fs::read(parent.join("kept")).unwrap(), b"old");
    assert!(
        parent
            .join("linked")
            .symlink_metadata()
            .unwrap()
            .is_symlink()
    );

    let committed = fixture.upload_all(&client, to(&parent, IfExists::Replace), &files[..2]);
    assert_eq!(committed.statuses, [EntryStatus::Placed; 2]);
    assert_eq!(std::fs::read(parent.join("kept")).unwrap(), b"new1");
    assert!(parent.join("linked").symlink_metadata().unwrap().is_file());
    assert_eq!(std::fs::read(parent.join("linked")).unwrap(), b"new2");
    assert_eq!(std::fs::read(outside.join("victim")).unwrap(), b"victim");
    assert_eq!(names(&parent), ["fresh", "kept", "linked"]);
    assert_eq!(fixture.partials(), [] as [&str; 0]);
}

#[test]
fn placement_stops_at_the_first_failure_and_never_follows_a_link_in_the_tree() {
    let fixture = Fixture::new();
    let client = caller(1, 1);
    let parent = fixture.scratch.directory("parent");
    let outside = fixture.scratch.directory("outside");
    symlink(&outside, parent.join("escape")).unwrap();
    let files: [(&str, &[u8]); 3] = [
        ("first", b"first"),
        ("escape/stolen", b"stolen"),
        ("last", b"last"),
    ];
    let committed = fixture.upload_all(&client, to(&parent, IfExists::Replace), &files);
    assert_eq!(
        committed.statuses,
        [
            EntryStatus::Placed,
            EntryStatus::Failed(Error::InvalidEntry),
            EntryStatus::NotPlaced
        ]
    );
    assert_eq!(names(&outside), [] as [&str; 0]);
    assert_eq!(names(&parent), ["escape", "first"]);
    // The outcome is final: the same answer again, and no second placement.
    let transfer_gone = fixture.resume(&client, TransferId([0; 16]));
    assert_eq!(transfer_gone, Err(Error::NotFound));
}

#[test]
fn a_chosen_parent_must_be_an_existing_absolute_directory() {
    let fixture = Fixture::new();
    let client = caller(1, 1);
    let parent = fixture.scratch.directory("parent");
    std::fs::write(parent.join("file"), b"file").unwrap();
    let open = |path: MachinePath| {
        fixture
            .upload(
                &client,
                Destination::Path {
                    path,
                    if_exists: IfExists::Refuse,
                },
                vec![file("f", b"f")],
            )
            .map(|_| ())
    };
    assert_eq!(
        open(machine(&parent.join("missing"))),
        Err(Error::ParentMissing)
    );
    assert_eq!(
        open(machine(&parent.join("file"))),
        Err(Error::NotADirectory)
    );
    assert_eq!(
        open(MachinePath(b"relative/dir".to_vec())),
        Err(Error::InvalidEntry)
    );
    assert_eq!(
        open(MachinePath(b"~/dir".to_vec())),
        Err(Error::InvalidEntry)
    );
    // A refused open holds nothing: no transfer, no partial.
    assert!(!fixture.host.active());
    assert_eq!(fixture.partials(), [] as [&str; 0]);
}

#[test]
fn a_file_crosses_filesystems_through_a_temporary_copy() {
    let fixture = Fixture::new();
    let client = caller(1, 1);
    let parent = fixture.scratch.directory("parent");
    // Everything but Upload Staging lies on another filesystem.
    fixture.set_space(&fixture.uploads().join(".partial"), ROOMY);
    *fixture.space.others.lock().unwrap() = Space {
        filesystem: 2,
        ..ROOMY
    };
    std::fs::write(parent.join("kept"), b"old").unwrap();
    let bytes = content(15, 400_000);
    let files: [(&str, &[u8]); 2] = [("moved", &bytes), ("kept", b"new")];
    let committed = fixture.upload_all(&client, to(&parent, IfExists::Refuse), &files);
    assert_eq!(
        committed.statuses,
        [EntryStatus::Placed, EntryStatus::Existed]
    );
    assert_eq!(std::fs::read(parent.join("moved")).unwrap(), bytes);
    assert_eq!(std::fs::read(parent.join("kept")).unwrap(), b"old");
    // No temporary copy and no partial is left.
    assert_eq!(names(&parent), ["kept", "moved"]);
    assert_eq!(fixture.partials(), [] as [&str; 0]);
    let metadata = std::fs::metadata(parent.join("moved")).unwrap();
    assert_eq!(metadata.permissions().mode() & 0o7777, 0o640);
    assert_eq!(metadata.mtime(), 1_700_000_000);
}

#[test]
fn the_system_reports_the_filesystem_of_a_directory_and_its_room() {
    let scratch = Scratch::new();
    let directory = std::fs::File::open(&scratch.0).unwrap();
    let space = SystemSpace.space(directory.as_fd()).unwrap();
    assert_eq!(
        space.filesystem,
        std::fs::metadata(&scratch.0).unwrap().dev()
    );
    assert!(space.total > 0);
    assert!(space.available <= space.total);
}

/// On Linux `/dev/shm` is a filesystem of its own, so a file placed there from Upload Staging
/// crosses filesystems for real, read from the system and not from a table.
#[cfg(target_os = "linux")]
#[test]
fn a_file_crosses_real_filesystems_through_a_temporary_copy() {
    let fixture = Fixture::on(Limits::default(), Some(Arc::new(SystemSpace)));
    let shared = Path::new("/dev/shm");
    let device = |path: &Path| std::fs::metadata(path).map(|metadata| metadata.dev()).ok();
    if device(shared).is_none() || device(shared) == device(&fixture.uploads()) {
        eprintln!("skipped: /dev/shm is no second filesystem here");
        return;
    }
    let parent = Scratch(shared.join(format!(
        "spaceterm-transfer-{:x}",
        u128::from_ne_bytes(random().unwrap())
    )));
    std::fs::create_dir(&parent.0).unwrap();
    let client = caller(1, 1);
    let bytes = content(17, 3_000_000);
    let files: [(&str, &[u8]); 2] = [("crossed", &bytes), ("tree/second", b"second")];
    let committed = fixture.upload_all(&client, to(&parent.0, IfExists::Refuse), &files);
    assert_eq!(committed.statuses, [EntryStatus::Placed; 2]);
    assert_eq!(std::fs::read(parent.0.join("crossed")).unwrap(), bytes);
    assert_eq!(
        std::fs::read(parent.0.join("tree/second")).unwrap(),
        b"second"
    );
    assert_eq!(names(&parent.0), ["crossed", "tree", "tree/second"]);
    assert_eq!(fixture.partials(), [] as [&str; 0]);
}

#[test]
fn an_upload_that_would_exhaust_the_disk_is_refused_counting_what_others_owe() {
    let fixture = Fixture::new();
    let (first, second) = (caller(1, 1), caller(2, 2));
    let parent = fixture.scratch.directory("parent");
    let megabyte = 1 << 20;
    // Room for 100 MiB, of which 64 MiB must stay free.
    fixture.set_space(
        &fixture.uploads().join(".partial"),
        Space {
            filesystem: 1,
            available: 100 * megabyte,
            total: 1000 * megabyte,
        },
    );
    let sized = |name: &str, size: u64, seed: u8| Entry {
        path: path(name),
        kind: EntryKind::File {
            size,
            hash: hash(&[seed]),
            mode: 0o644,
            mtime: MTIME,
        },
    };
    assert_eq!(
        fixture
            .upload(&first, pane(1), vec![sized("huge", 37 * megabyte, 1)])
            .err(),
        Some(Error::InsufficientSpace)
    );
    assert!(
        fixture.partials().is_empty(),
        "a refused upload leaves no empty partial file behind"
    );
    let (held, _) = fixture
        .upload(&first, pane(1), vec![sized("fits", 30 * megabyte, 2)])
        .unwrap();
    // 30 MiB are owed, so 10 MiB more no longer fit, but 5 MiB do.
    assert_eq!(
        fixture
            .upload(&second, pane(2), vec![sized("more", 10 * megabyte, 3)])
            .err(),
        Some(Error::InsufficientSpace)
    );
    fixture
        .upload(&second, pane(2), vec![sized("less", 5 * megabyte, 4)])
        .unwrap();
    // A cancelled transfer owes nothing from its reply on, also while its worker is busy.
    let busy = fixture
        .host
        .registry()
        .transfers
        .get(&(first.client, held))
        .cloned()
        .unwrap();
    let (free, blocked) = mpsc::channel::<()>();
    fixture.host.submit(
        &busy,
        Box::new(move |_, _| {
            let _ = blocked.recv_timeout(Duration::from_secs(20));
        }),
    );
    fixture
        .ask(&first, Request::Cancel { transfer: held })
        .unwrap();
    let more = fixture.upload(&second, pane(2), vec![sized("more", 10 * megabyte, 3)]);
    free.send(()).unwrap();
    assert!(more.is_ok(), "{:?}", more.err());

    // A destination on another filesystem needs room for the whole files.
    *fixture.space.others.lock().unwrap() = Space {
        filesystem: 2,
        available: 70 * megabyte,
        total: 1000 * megabyte,
    };
    assert_eq!(
        fixture
            .upload(
                &first,
                to(&parent, IfExists::Refuse),
                vec![sized("big", 7 * megabyte, 5)]
            )
            .err(),
        Some(Error::InsufficientSpace)
    );
}

#[test]
fn identical_files_on_the_staging_filesystem_reserve_room_for_the_copy_placement_makes() {
    let fixture = Fixture::new();
    let client = caller(1, 1);
    let parent = fixture.scratch.directory("parent");
    let megabyte = 1 << 20;
    // Room for 100 MiB, of which 64 MiB must stay free: 36 MiB to spend.
    fixture.set_space(
        &fixture.uploads().join(".partial"),
        Space {
            filesystem: 1,
            available: 100 * megabyte,
            total: 1000 * megabyte,
        },
    );
    let twin = |name: &str| Entry {
        path: path(name),
        kind: EntryKind::File {
            size: 20 * megabyte,
            hash: hash(&[9]),
            mode: 0o644,
            mtime: MTIME,
        },
    };
    // One partial of 20 MiB, and a 20 MiB copy of it at the destination: 40 MiB.
    for destination in [pane(1), to(&parent, IfExists::Refuse)] {
        assert_eq!(
            fixture
                .upload(&client, destination, vec![twin("a"), twin("b")])
                .err(),
            Some(Error::InsufficientSpace)
        );
    }
    fixture.upload(&client, pane(1), vec![twin("a")]).unwrap();
}

#[test]
fn a_wrong_manifest_is_refused_at_open_with_a_typed_error() {
    let fixture = Fixture::new();
    let client = caller(1, 1);
    let unknown = |name: &str| Entry {
        path: path(name),
        kind: EntryKind::Unknown(wire::Tag::new("device")),
    };
    let hashed = |text: &str| Entry {
        path: path("f"),
        kind: EntryKind::File {
            size: 1,
            hash: Hash(text.to_owned()),
            mode: 0o644,
            mtime: MTIME,
        },
    };
    let cases: Vec<(Vec<Entry>, Error)> = vec![
        (vec![file("/etc/passwd", b"x")], Error::InvalidEntry),
        (vec![file("../up", b"x")], Error::InvalidEntry),
        (vec![file("a/../b", b"x")], Error::InvalidEntry),
        (vec![file("a//b", b"x")], Error::InvalidEntry),
        (vec![file("a/./b", b"x")], Error::InvalidEntry),
        (vec![file("", b"x")], Error::InvalidEntry),
        (vec![file("a\0b", b"x")], Error::InvalidEntry),
        (vec![file("a", b"x"), file("a", b"y")], Error::InvalidEntry),
        (
            vec![file("a", b"x"), file("a/b", b"y")],
            Error::InvalidEntry,
        ),
        (
            vec![link("a", "target"), file("a/b", b"y")],
            Error::InvalidEntry,
        ),
        (
            vec![file("a/b", b"y"), directory("a", 0o755)],
            Error::InvalidEntry,
        ),
        (vec![link("a", "")], Error::InvalidEntry),
        (vec![unknown("a")], Error::Unsupported),
        (
            vec![hashed(&format!("sha256:{}", "0".repeat(64)))],
            Error::Unsupported,
        ),
        (vec![hashed("blake3:abc")], Error::InvalidEntry),
        (vec![hashed("nonsense")], Error::InvalidEntry),
    ];
    for (entries, expected) in cases {
        assert_eq!(
            fixture.upload(&client, pane(1), entries).err(),
            Some(expected)
        );
    }
    let unknown_destination = Request::Upload(wire::Upload {
        destination: Destination::Unknown(wire::Tag::new("bucket")),
        entries: Vec::new(),
        more: false,
    });
    assert_eq!(
        fixture.ask(&client, unknown_destination),
        Err(Error::Unsupported)
    );
    assert!(!fixture.host.active());
    assert_eq!(fixture.partials(), [] as [&str; 0]);
}

#[test]
fn a_manifest_continues_in_append_requests_and_ends_once() {
    let fixture = Fixture::with(Limits {
        max_entries: 3,
        ..Limits::default()
    });
    let client = caller(1, 1);
    let open = |more| {
        let request = Request::Upload(wire::Upload {
            destination: pane(1),
            entries: vec![file("a", b"aa")],
            more,
        });
        match fixture.ask(&client, request).unwrap() {
            wire::Reply::Planned { transfer, plans } => (transfer, plans),
            other => panic!("unexpected reply {other:?}"),
        }
    };
    let append = |transfer, entries, more| {
        fixture.ask(
            &client,
            Request::Append {
                transfer,
                entries,
                more,
            },
        )
    };
    let (transfer, first) = open(true);
    // A commit cannot run before the manifest ended.
    assert_eq!(
        fixture.commit(&client, transfer).err(),
        Some(Error::InvalidEntry)
    );
    let Ok(wire::Reply::Planned { plans: second, .. }) = append(
        transfer,
        vec![file("b", b"bb"), directory("d", 0o755)],
        false,
    ) else {
        panic!("the manifest continued");
    };
    assert_eq!(
        second.iter().map(|plan| plan.entry).collect::<Vec<_>>(),
        [1]
    );
    fixture.send(&client, &first[0], b"aa");
    fixture.send(&client, &second[0], b"bb");
    let committed = fixture.commit(&client, transfer).unwrap();
    assert_eq!(committed.statuses, [EntryStatus::Placed; 3]);

    // An entry past the limit, or one that repeats an earlier part, ends the whole upload.
    let (transfer, _) = open(true);
    assert_eq!(
        append(
            transfer,
            vec![file("b", b"b"), file("c", b"c"), file("d", b"d")],
            false
        )
        .err(),
        Some(Error::Capacity)
    );
    assert_eq!(
        append(transfer, vec![file("e", b"e")], false).err(),
        Some(Error::NotFound)
    );
    let (transfer, _) = open(true);
    assert_eq!(
        append(transfer, vec![file("a", b"again")], false).err(),
        Some(Error::InvalidEntry)
    );
    // A manifest that ended takes no more entries.
    let (transfer, _) = open(false);
    assert_eq!(
        append(transfer, vec![file("z", b"z")], false).err(),
        Some(Error::InvalidEntry)
    );
}

#[test]
fn only_open_transfers_count_toward_a_clients_limit() {
    let fixture = Fixture::with(Limits {
        max_transfers: 2,
        ..Limits::default()
    });
    let (client, other) = (caller(1, 1), caller(2, 2));
    let open = |client: &Caller, seed: u8| {
        fixture.upload(client, pane(1), vec![file("f", &content(seed, 100))])
    };
    // A committed transfer no longer counts.
    fixture.upload_all(&client, pane(1), &[("done", b"done")]);
    let (first, _) = open(&client, 20).unwrap();
    let (_, second_plans) = open(&client, 21).unwrap();
    assert_eq!(open(&client, 22).err(), Some(Error::Capacity));
    // Another Client Identity has its own count.
    open(&other, 23).unwrap();

    // A released one makes room.
    fixture
        .ask(&client, Request::Cancel { transfer: first })
        .unwrap();
    eventually(|| open(&client, 24).is_ok());
    assert_eq!(open(&client, 25).err(), Some(Error::Capacity));

    // After the connection ended, a transfer that never received a byte makes room first.
    // One that did stays.
    fixture.send(&client, &second_plans[0], &content(21, 100)[..50]);
    fixture.host.disconnected(client.connection);
    let back = caller(1, 9);
    open(&back, 26).unwrap();
    assert_eq!(open(&back, 27).err(), Some(Error::Capacity));
    // And after its retention that one goes too, keeping its partial file.
    fixture.advance(ORPHAN_RETENTION);
    open(&back, 27).unwrap();
    assert!(fixture.partials().len() >= 2);
}

#[test]
fn the_same_file_for_the_same_owner_returns_the_staged_upload() {
    let fixture = Fixture::new();
    let client = caller(1, 1);
    let bytes = content(30, 10_000);
    let first = fixture.upload_all(&client, pane(1), &[("shot.png", &bytes)]);
    let staged = local(&first.roots[0].path);

    // Again: nothing to send, and the same path.
    let (transfer, plans) = fixture
        .upload(&client, pane(1), vec![file("shot.png", &bytes)])
        .unwrap();
    assert_eq!(plans[0].plan, Plan::Have);
    let again = fixture.commit(&client, transfer).unwrap();
    assert_eq!(again.statuses, [EntryStatus::Placed]);
    assert_eq!(again.roots, first.roots);
    // No second Staged Upload appeared.
    assert_eq!(names(staged.parent().unwrap().parent().unwrap()).len(), 2);

    // A second file with the same content in the same upload is copied from the first.
    let twice: [(&str, &[u8]); 2] = [("shot.png", &bytes), ("copy.png", &bytes)];
    let both = fixture.upload_all(&client, pane(1), &twice);
    assert_eq!(both.statuses, [EntryStatus::Placed; 2]);
    assert_eq!(both.roots[0], first.roots[0]);
    assert_eq!(std::fs::read(local(&both.roots[1].path)).unwrap(), bytes);

    // Another owner, another name or changed bytes on disk get their own copy.
    let other_owner = fixture.upload_all(&client, pane(2), &[("shot.png", &bytes)]);
    assert_ne!(other_owner.roots, first.roots);
    let other_name = fixture.upload_all(&client, pane(1), &[("shot2.png", &bytes)]);
    assert_ne!(other_name.roots[0].path, first.roots[0].path);
    std::fs::write(&staged, b"edited in place").unwrap();
    let edited = fixture.upload_all(&client, pane(1), &[("shot.png", &bytes)]);
    assert_ne!(edited.roots, first.roots);
    assert_eq!(std::fs::read(local(&edited.roots[0].path)).unwrap(), bytes);
}

#[test]
fn a_staged_upload_about_to_expire_is_not_handed_out_again() {
    let fixture = Fixture::new();
    let client = caller(1, 1);
    let bytes = content(31, 1_000);
    let first = fixture.upload_all(&client, pane(1), &[("f", &bytes)]);
    fixture.advance(Duration::from_secs(6 * 86_400 - 60));
    let near = fixture.upload_all(&client, pane(1), &[("f", &bytes)]);
    assert_eq!(near.roots, first.roots);
    fixture.advance(Duration::from_secs(120));
    let fresh = fixture.upload_all(&client, pane(1), &[("f", &bytes)]);
    assert_ne!(fresh.roots, first.roots);
    assert_eq!(std::fs::read(local(&fresh.roots[0].path)).unwrap(), bytes);
}

#[test]
fn sweeps_remove_staged_uploads_after_seven_days_and_idle_partials_after_one() {
    let fixture = Fixture::new();
    let client = caller(1, 1);
    let parent = fixture.scratch.directory("parent");
    let old = fixture.upload_all(&client, pane(1), &[("old", b"old")]);
    let chosen = fixture.upload_all(&client, to(&parent, IfExists::Refuse), &[("mine", b"mine")]);
    assert_eq!(chosen.statuses, [EntryStatus::Placed]);
    // A partial nobody holds, and one an open transfer holds.
    let (abandoned, plans) = fixture
        .upload(&client, pane(1), vec![file("a", &content(40, 1_000))])
        .unwrap();
    fixture.send(&client, &plans[0], &content(40, 1_000)[..10]);
    fixture.host.disconnected(client.connection);
    let _ = abandoned;
    // Names SpaceTerm did not write stay.
    std::fs::write(fixture.uploads().join("stranger"), b"x").unwrap();
    std::fs::write(fixture.uploads().join(".partial/stranger"), b"x").unwrap();

    fixture.advance(Duration::from_secs(86_400 + 1));
    let holding = caller(2, 2);
    let (_, held_plans) = fixture
        .upload(&holding, pane(2), vec![file("h", &content(41, 1_000))])
        .unwrap();
    fixture.send(&holding, &held_plans[0], &content(41, 1_000)[..10]);
    let newer = fixture.upload_all(&client, pane(1), &[("new", b"new")]);
    fixture.advance(Duration::from_secs(6 * 86_400));

    // Seven days and a second after the first upload; the held partial is six days old.
    fixture.host.sweep();
    assert!(!local(&old.roots[0].path).exists());
    assert!(!local(&old.roots[0].path).parent().unwrap().exists());
    assert_eq!(std::fs::read(local(&newer.roots[0].path)).unwrap(), b"new");
    assert_eq!(std::fs::read(parent.join("mine")).unwrap(), b"mine");
    let partials = fixture.partials();
    assert_eq!(partials.len(), 2, "{partials:?}");
    assert!(partials.contains(&"stranger".to_owned()));
    assert!(fixture.uploads().join("stranger").exists());
    assert!(fixture.uploads().join(".key").exists());

    // The newer upload goes with its owner's folder once its own seven days passed.
    fixture.advance(Duration::from_secs(86_400 + 2));
    fixture.host.sweep();
    assert!(!local(&newer.roots[0].path).exists());
    let left = names(&fixture.uploads());
    assert!(
        !left.iter().any(|name| name.starts_with("0101010101010101")),
        "{left:?}"
    );
}

#[test]
fn a_staged_folder_without_write_permission_still_expires() {
    let fixture = Fixture::new();
    let client = caller(1, 1);
    let bytes = content(42, 100);
    let (transfer, plans) = fixture
        .upload(
            &client,
            pane(1),
            vec![directory("kept", 0o555), file("kept/f", &bytes)],
        )
        .unwrap();
    fixture.send(&client, &plans[0], &bytes);
    let committed = fixture.commit(&client, transfer).unwrap();
    let folder = local(&committed.roots[0].path);
    assert_eq!(
        std::fs::metadata(&folder).unwrap().permissions().mode() & 0o777,
        0o555
    );

    fixture.advance(Duration::from_secs(7 * 86_400 + 1));
    fixture.host.sweep();
    let upload = folder.parent().unwrap();
    let left = upload.exists();
    if left {
        // Let the scratch directory go.
        let _ = std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755));
    }
    assert!(!left, "the expired Staged Upload stays");
}

#[test]
fn repeating_a_commit_returns_the_same_outcome() {
    let fixture = Fixture::new();
    let client = caller(1, 1);
    let (transfer, plans) = fixture
        .upload(&client, pane(1), vec![file("f", b"content")])
        .unwrap();
    fixture.send(&client, &plans[0], b"content");
    let first = fixture.commit(&client, transfer).unwrap();
    // The reply was lost; the client asks again on a new connection.
    let again = fixture.commit(&caller(1, 2), transfer).unwrap();
    assert_eq!(again, first);
    assert_eq!(names(local(&first.roots[0].path).parent().unwrap()), ["f"]);
    // Another Client Identity learns nothing about it.
    assert_eq!(
        fixture.commit(&caller(2, 3), transfer).err(),
        Some(Error::NotFound)
    );
}

#[test]
fn cancel_discards_partial_files_and_a_lost_connection_keeps_them() {
    let fixture = Fixture::new();
    let client = caller(1, 1);
    let bytes = content(50, 10_000);
    let (transfer, plans) = fixture
        .upload(&client, pane(1), vec![file("f", &bytes)])
        .unwrap();
    fixture.send(&client, &plans[0], &bytes[..6_000]);
    assert!(fixture.host.active());
    fixture.host.disconnected(client.connection);
    assert!(!fixture.host.active());
    assert_eq!(fixture.partials().len(), 1);

    // The client comes back, finds its transfer and cancels it.
    let back = caller(1, 2);
    let plans = fixture.resume(&back, transfer).unwrap();
    assert!(matches!(plans[0].plan, Plan::Need { offset: 6_000, .. }));
    assert!(fixture.host.active());
    assert_eq!(
        fixture.ask(&back, Request::Cancel { transfer }),
        Ok(wire::Reply::Cancelled)
    );
    eventually(|| fixture.partials().is_empty());
    assert_eq!(fixture.resume(&back, transfer), Err(Error::NotFound));
    assert!(!fixture.host.active());
    // Cancelling what is gone is fine.
    assert_eq!(
        fixture.ask(&back, Request::Cancel { transfer }),
        Ok(wire::Reply::Cancelled)
    );
}

#[test]
fn a_cancel_keeps_a_partial_another_transfer_holds() {
    let fixture = Fixture::new();
    let (first, second) = (caller(1, 1), caller(2, 2));
    let bytes = content(51, 10_000);
    let (transfer, plans) = fixture
        .upload(&first, pane(1), vec![file("f", &bytes)])
        .unwrap();
    fixture.send(&first, &plans[0], &bytes[..6_000]);
    let (other, _) = fixture
        .upload(&second, pane(2), vec![file("f", &bytes)])
        .unwrap();
    fixture.ask(&first, Request::Cancel { transfer }).unwrap();
    eventually(|| fixture.resume(&first, transfer) == Err(Error::NotFound));
    let plans = fixture.resume(&second, other).unwrap();
    assert!(matches!(plans[0].plan, Plan::Need { offset: 6_000, .. }));
}

#[test]
fn a_data_stream_must_match_its_plan_and_its_client() {
    let fixture = Fixture::with(Limits {
        parallel_streams: 1,
        ..Limits::default()
    });
    let client = caller(1, 1);
    let (one, two) = (content(60, 50_000), content(61, 50_000));
    let (transfer, plans) = fixture
        .upload(&client, pane(1), vec![file("one", &one), file("two", &two)])
        .unwrap();

    // Another Client Identity's stream with this transfer's token writes nothing.
    fixture.send(&caller(2, 2), &plans[0], &one);
    // A stream that starts elsewhere than planned is stopped.
    let Plan::Need { stream, .. } = plans[1].plan else {
        panic!("the file needs bytes");
    };
    let shifted = EntryPlan {
        plan: Plan::Need { offset: 10, stream },
        ..plans[1]
    };
    fixture.send(&client, &shifted, &two[10..]);
    // A stream past the connection's limit is stopped as capacity.
    let (feed, mut open) = fed();
    feed.send(item(&plans[0], &one[..10])).unwrap();
    let writer = {
        let (host, client) = (Arc::clone(&fixture.host), client.clone());
        std::thread::spawn(move || host.serve_stream(&client, &mut open, None))
    };
    let partials = fixture.uploads().join(".partial");
    eventually(|| {
        fixture
            .partials()
            .iter()
            .any(|name| std::fs::metadata(partials.join(name)).unwrap().len() == 10)
    });
    fixture.send(&client, &plans[1], &two);
    drop(feed);
    writer.join().unwrap();

    let plans = fixture.resume(&client, transfer).unwrap();
    assert!(matches!(plans[0].plan, Plan::Need { offset: 10, .. }));
    assert_eq!(plans[0].stopped, None);
    assert!(matches!(plans[1].plan, Plan::Need { offset: 0, .. }));
    // The latest stop is the one reported.
    assert_eq!(plans[1].stopped, Some(Error::InvalidEntry));
}

#[test]
fn capabilities_advertise_the_cores_limits() {
    let fixture = Fixture::with(Limits {
        parallel_streams: 3,
        max_transfers: 5,
        max_entries: 7,
        max_manifest_bytes: 11,
        ..Limits::default()
    });
    let Ok(wire::Reply::Capabilities(capabilities)) =
        fixture.ask(&caller(1, 1), Request::Capabilities)
    else {
        panic!("capabilities were answered");
    };
    let names = |tags: &[wire::Tag]| tags.iter().map(|tag| tag.0.clone()).collect::<Vec<_>>();
    assert_eq!(names(&capabilities.directions), ["to_core", "from_core"]);
    assert_eq!(names(&capabilities.destinations), ["staging", "path"]);
    assert_eq!(names(&capabilities.hashes), ["blake3"]);
    assert_eq!(
        names(&capabilities.entries),
        ["file", "directory", "symlink"]
    );
    assert_eq!(
        (
            capabilities.parallel_streams,
            capabilities.max_transfers,
            capabilities.max_entries,
            capabilities.max_manifest_bytes
        ),
        (3, 5, 7, 11)
    );
    assert_eq!(capabilities.staged_retention_seconds, 604_800);
    assert_eq!(capabilities.partial_retention_seconds, 86_400);

    // A manifest past the byte limit is refused as capacity.
    assert_eq!(
        fixture
            .upload(&caller(1, 1), pane(1), vec![file("f", b"x")])
            .err(),
        Some(Error::Capacity)
    );
}

/// The bytes one data stream carried, and whether it ended whole.
type Carried = Arc<Mutex<(Vec<u8>, bool)>>;

/// What a download's data streams carried, for a carrier whose Core opens them.
#[derive(Default)]
struct Opened {
    streams: Mutex<Vec<Carried>>,
    /// Streams the client still allows.
    credit: Mutex<Option<usize>>,
}

struct Collected(Carried);

impl io::Write for Collected {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().0.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl DataSink for Collected {
    fn finish(self: Box<Self>) -> io::Result<()> {
        self.0.lock().unwrap().1 = true;
        Ok(())
    }
}

impl StreamOpener for Opened {
    fn open(&self) -> Option<Box<dyn DataSink>> {
        if let Some(credit) = self.credit.lock().unwrap().as_mut() {
            *credit = credit.checked_sub(1)?;
        }
        let stream = Arc::new(Mutex::new((Vec::new(), false)));
        self.streams.lock().unwrap().push(Arc::clone(&stream));
        Some(Box::new(Collected(stream)))
    }
}

/// A paired client, whose carrier lets SpaceTerm Core open data streams.
fn paired(client: u8, connection: u8) -> (Caller, Arc<Opened>) {
    let opened = Arc::new(Opened::default());
    let caller = Caller {
        opener: Some(Arc::clone(&opened) as _),
        ..caller(client, connection)
    };
    (caller, opened)
}

fn download(
    fixture: &Fixture,
    caller: &Caller,
    paths: &[&Path],
    recurse: bool,
) -> Result<(TransferId, Vec<wire::SourceEntry>), Error> {
    let request = Request::Download(wire::Download {
        paths: paths.iter().map(|path| machine(path)).collect(),
        recurse,
    });
    match fixture.ask(caller, request)? {
        wire::Reply::Manifest { transfer, entries } => Ok((transfer, entries)),
        other => panic!("unexpected reply {other:?}"),
    }
}

/// The download header frame and the bytes after it.
fn split(stream: &[u8]) -> (wire::StreamHeader, &[u8]) {
    let (header, used) = frame::decode_stream_header(FrameKind::DownloadStream, stream)
        .unwrap()
        .unwrap();
    (header, &stream[used..])
}

#[test]
fn a_download_lists_what_the_paths_hold_and_never_follows_a_link_inside() {
    let fixture = Fixture::new();
    let (client, _) = paired(1, 1);
    let source = fixture.scratch.directory("source");
    std::fs::create_dir_all(source.join("tree/sub")).unwrap();
    std::fs::write(source.join("tree/b.txt"), b"bee").unwrap();
    std::fs::write(source.join("tree/sub/a.txt"), b"a").unwrap();
    std::fs::set_permissions(source.join("tree/b.txt"), PermissionsExt::from_mode(0o600)).unwrap();
    symlink("/etc", source.join("tree/outside")).unwrap();
    symlink(source.join("tree/b.txt"), source.join("pointer")).unwrap();
    let fifo = std::ffi::CString::new(source.join("tree/fifo").to_str().unwrap()).unwrap();
    // SAFETY: mkfifo reads the live NUL-terminated path.
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);

    let (_, entries) = download(
        &fixture,
        &client,
        &[&source.join("pointer"), &source.join("tree")],
        true,
    )
    .unwrap();
    let listed: Vec<(u32, Option<String>, &str)> = entries
        .iter()
        .map(|entry| {
            let kind = match &entry.kind {
                SourceKind::File { .. } => "file",
                SourceKind::Directory { .. } => "directory",
                SourceKind::Symlink { .. } => "symlink",
                SourceKind::Unknown(_) => "unknown",
            };
            let path = entry
                .path
                .as_ref()
                .map(|path| String::from_utf8(path.0.clone()).unwrap());
            (entry.root, path, kind)
        })
        .collect();
    // The named link is followed; the link in the tree is listed as a link, in name order,
    // and the FIFO is left out.
    assert_eq!(
        listed,
        [
            (0, None, "file"),
            (1, None, "directory"),
            (1, Some("b.txt".to_owned()), "file"),
            (1, Some("outside".to_owned()), "symlink"),
            (1, Some("sub".to_owned()), "directory"),
            (1, Some("sub/a.txt".to_owned()), "file"),
        ]
    );
    let SourceKind::File { size, mode, .. } = &entries[2].kind else {
        panic!("a file");
    };
    assert_eq!((*size, *mode), (3, 0o600));
    assert_eq!(
        entries[3].kind,
        SourceKind::Symlink {
            target: LinkTarget(b"/etc".to_vec())
        }
    );

    // Without recursion a folder is only itself.
    let (_, entries) = download(&fixture, &client, &[&source.join("tree")], false).unwrap();
    assert_eq!(entries.len(), 1);

    assert_eq!(
        download(&fixture, &client, &[&source.join("missing")], true).err(),
        Some(Error::NotFound)
    );
    assert_eq!(
        download(&fixture, &client, &[&source.join("tree/fifo")], true).err(),
        Some(Error::Unsupported)
    );
    assert_eq!(
        download(&fixture, &client, &[Path::new("relative")], true).err(),
        Some(Error::InvalidEntry)
    );
}

#[test]
fn a_pull_sends_the_file_from_an_offset_and_the_whole_files_hash() {
    let fixture = Fixture::new();
    let (client, opened) = paired(1, 1);
    let source = fixture.scratch.directory("source");
    let bytes = content(70, 600_000);
    std::fs::write(source.join("big"), &bytes).unwrap();
    let (transfer, entries) = download(&fixture, &client, &[&source.join("big")], false).unwrap();
    let SourceKind::File { stream, size, .. } = entries[0].kind else {
        panic!("a file");
    };
    assert_eq!(size, 600_000);

    for offset in [0_u64, 250_000, 600_000] {
        let reply = fixture.ask(
            &client,
            Request::Pull {
                transfer,
                entry: 0,
                offset,
            },
        );
        assert_eq!(reply, Ok(wire::Reply::Pulled { hash: hash(&bytes) }));
        let carried = opened.streams.lock().unwrap().pop().unwrap();
        let carried = carried.lock().unwrap();
        assert!(carried.1, "the stream ended whole");
        let (header, data) = split(&carried.0);
        assert_eq!(header, wire::StreamHeader { stream, offset });
        assert_eq!(data, &bytes[offset as usize..]);
    }
    assert_eq!(
        fixture.ask(
            &client,
            Request::Pull {
                transfer,
                entry: 0,
                offset: 600_001
            }
        ),
        Err(Error::InvalidEntry)
    );
    assert_eq!(
        fixture.ask(
            &client,
            Request::Pull {
                transfer,
                entry: 5,
                offset: 0
            }
        ),
        Err(Error::NotFound)
    );
    // A client that allows no further stream gets a refusal it may retry.
    *opened.credit.lock().unwrap() = Some(0);
    assert_eq!(
        fixture.ask(
            &client,
            Request::Pull {
                transfer,
                entry: 0,
                offset: 0
            }
        ),
        Err(Error::Capacity)
    );

    // Releasing the download ends it.
    assert!(fixture.host.active());
    fixture.ask(&client, Request::Cancel { transfer }).unwrap();
    eventually(|| !fixture.host.active());
}

/// Waits until the filesystem stamps a later change time than `file` has, by writing `probe`.
/// Some filesystems advance their stamps only every few milliseconds, and a change within one
/// stamp of the listing is one no client could tell either.
fn after_change_time(file: &Path, probe: &Path) {
    use std::os::unix::fs::MetadataExt;
    let stamp = |path: &Path| {
        let metadata = std::fs::metadata(path).unwrap();
        (metadata.ctime(), metadata.ctime_nsec())
    };
    let listed = stamp(file);
    loop {
        std::fs::write(probe, b"").unwrap();
        if stamp(probe) > listed {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    std::fs::remove_file(probe).unwrap();
}

#[test]
fn a_source_that_changed_since_it_was_listed_fails_the_pull() {
    let fixture = Fixture::new();
    let (client, opened) = paired(1, 1);
    let source = fixture.scratch.directory("source");
    std::fs::create_dir(source.join("tree")).unwrap();
    for name in ["rewritten", "replaced", "removed", "linked"] {
        std::fs::write(source.join("tree").join(name), b"original").unwrap();
    }
    let (transfer, entries) = download(&fixture, &client, &[&source.join("tree")], true).unwrap();
    let pull = |name: &str| {
        let entry = entries
            .iter()
            .position(|entry| {
                entry
                    .path
                    .as_ref()
                    .is_some_and(|path| path.0 == name.as_bytes())
            })
            .unwrap() as u32;
        fixture.ask(
            &client,
            Request::Pull {
                transfer,
                entry,
                offset: 0,
            },
        )
    };
    // Same size and, restored, the same modification time: only the change time tells.
    let rewritten = source.join("tree/rewritten");
    let before = std::fs::metadata(&rewritten).unwrap().modified().unwrap();
    after_change_time(&rewritten, &source.join("probe"));
    std::fs::write(&rewritten, b"0riginal").unwrap();
    std::fs::File::options()
        .write(true)
        .open(&rewritten)
        .unwrap()
        .set_modified(before)
        .unwrap();
    std::fs::remove_file(source.join("tree/replaced")).unwrap();
    std::fs::write(source.join("tree/replaced"), b"original").unwrap();
    std::fs::remove_file(source.join("tree/removed")).unwrap();
    // A link that took a file's place is never followed.
    std::fs::write(source.join("secret"), b"original").unwrap();
    std::fs::remove_file(source.join("tree/linked")).unwrap();
    symlink(source.join("secret"), source.join("tree/linked")).unwrap();

    for name in ["rewritten", "replaced", "removed", "linked"] {
        assert_eq!(pull(name), Err(Error::SourceChanged), "{name}");
    }
    // No stream carried a byte of any of them.
    assert!(
        opened
            .streams
            .lock()
            .unwrap()
            .iter()
            .all(|stream| stream.lock().unwrap().0.is_empty())
    );
}

/// On a carrier without Core-opened streams, a data connection names the file it carries and
/// the `Pull` joins it.
#[test]
fn a_pull_meets_the_data_connection_that_names_its_file() {
    let fixture = Fixture::new();
    let client = caller(1, 1);
    let source = fixture.scratch.directory("source");
    let (one, two) = (content(80, 100_000), content(81, 50));
    std::fs::write(source.join("one"), &one).unwrap();
    std::fs::write(source.join("two"), &two).unwrap();
    let (transfer, entries) = download(
        &fixture,
        &client,
        &[&source.join("one"), &source.join("two")],
        false,
    )
    .unwrap();
    let token = |entry: usize| match entries[entry].kind {
        SourceKind::File { stream, .. } => stream,
        _ => panic!("a file"),
    };
    let header = |entry: usize, offset: u64| {
        let header = wire::StreamHeader {
            stream: token(entry),
            offset,
        };
        frame::encode_stream_header(FrameKind::UploadStream, &header).unwrap()
    };

    // One data connection asks for both files, one after the other.
    let (feed, mut input) = fed();
    let carried = Arc::new(Mutex::new((Vec::new(), false)));
    let connection = {
        let (host, client) = (Arc::clone(&fixture.host), caller(1, 7));
        let carried = Arc::clone(&carried);
        std::thread::spawn(move || {
            let mut output =
                || Some(Box::new(Collected(Arc::clone(&carried))) as Box<dyn DataSink>);
            host.serve_stream(&client, &mut input, Some(&mut output));
        })
    };
    feed.send(header(0, 40_000)).unwrap();
    let pulled = fixture.ask(
        &client,
        Request::Pull {
            transfer,
            entry: 0,
            offset: 40_000,
        },
    );
    assert_eq!(pulled, Ok(wire::Reply::Pulled { hash: hash(&one) }));
    feed.send(header(1, 0)).unwrap();
    let pulled = fixture.ask(
        &client,
        Request::Pull {
            transfer,
            entry: 1,
            offset: 0,
        },
    );
    assert_eq!(pulled, Ok(wire::Reply::Pulled { hash: hash(&two) }));
    drop(feed);
    connection.join().unwrap();

    let carried = carried.lock().unwrap();
    let (first, rest) = split(&carried.0);
    assert_eq!(
        first,
        wire::StreamHeader {
            stream: token(0),
            offset: 40_000
        }
    );
    let (first_bytes, rest) = rest.split_at(60_000);
    assert_eq!(first_bytes, &one[40_000..]);
    let (second, second_bytes) = split(rest);
    assert_eq!(
        second,
        wire::StreamHeader {
            stream: token(1),
            offset: 0
        }
    );
    assert_eq!(second_bytes, two);
}

#[test]
fn a_pull_and_its_data_connection_must_mean_the_same_bytes() {
    let fixture = Fixture::new();
    let client = caller(1, 1);
    let source = fixture.scratch.directory("source");
    std::fs::write(source.join("f"), b"0123456789").unwrap();
    let (transfer, entries) = download(&fixture, &client, &[&source.join("f")], false).unwrap();
    let SourceKind::File { stream, .. } = entries[0].kind else {
        panic!("a file");
    };
    let header = wire::StreamHeader { stream, offset: 4 };
    let mut input =
        Cursor::new(frame::encode_stream_header(FrameKind::UploadStream, &header).unwrap());
    let carried = Arc::new(Mutex::new((Vec::new(), false)));
    let connection = {
        let (host, client) = (Arc::clone(&fixture.host), caller(1, 7));
        let carried = Arc::clone(&carried);
        std::thread::spawn(move || {
            let mut output =
                || Some(Box::new(Collected(Arc::clone(&carried))) as Box<dyn DataSink>);
            host.serve_stream(&client, &mut input, Some(&mut output));
        })
    };
    let pulled = fixture.ask(
        &client,
        Request::Pull {
            transfer,
            entry: 0,
            offset: 0,
        },
    );
    assert_eq!(pulled, Err(Error::InvalidEntry));
    connection.join().unwrap();
    assert_eq!(*carried.lock().unwrap(), (Vec::new(), false));
}

#[test]
fn source_tokens_survive_a_restart_of_the_core() {
    let fixture = Fixture::new();
    let (client, _) = paired(1, 1);
    let source = fixture.scratch.directory("source");
    std::fs::write(source.join("f"), b"same").unwrap();
    let token = |host: &Fixture| {
        let (_, entries) = download(host, &client, &[&source.join("f")], false).unwrap();
        match entries[0].kind {
            SourceKind::File { source, .. } => source,
            _ => panic!("a file"),
        }
    };
    let before = token(&fixture);
    let uploads = fixture.uploads();
    fixture.host.stop();
    let restarted = TransferHost::open(
        &uploads,
        Arc::clone(&fixture.clock) as _,
        Arc::clone(&fixture.space) as _,
        Limits::default(),
    )
    .unwrap();
    let request = Request::Download(wire::Download {
        paths: vec![machine(&source.join("f"))],
        recurse: false,
    });
    let (sent, received) = mpsc::channel();
    restarted.request(
        &client,
        request,
        Reply::new(move |result| sent.send(result).unwrap()),
    );
    let Ok(wire::Reply::Manifest { entries, .. }) = received.recv().unwrap() else {
        panic!("a manifest");
    };
    let SourceKind::File { source: after, .. } = entries[0].kind else {
        panic!("a file");
    };
    assert_eq!(after, before);
    restarted.stop();
}

#[test]
fn a_commit_places_only_the_partial_it_verified() {
    let fixture = Fixture::new();
    let progressed = Arc::new(Progressed::default());
    let client = Caller {
        progress: Some(Arc::clone(&progressed) as _),
        ..caller(1, 1)
    };
    let (first, second) = (content(43, 200_000), content(44, 300_000));
    let (transfer, plans) = fixture
        .upload(
            &client,
            pane(1),
            vec![file("first", &first), file("second", &second)],
        )
        .unwrap();
    fixture.send(&client, &plans[0], &first);
    fixture.send(&client, &plans[1], &second);

    let placing = fixture.host.placement.lock().unwrap();
    std::thread::scope(|scope| {
        let commit = scope.spawn(|| fixture.commit(&client, transfer));
        // The second file's verification starts once the first one's is done.
        eventually(|| {
            progressed.0.lock().unwrap().iter().any(|progress| {
                progress
                    .entries
                    .iter()
                    .any(|entry| entry.entry == 1 && entry.phase == wire::Phase::Verifying)
            })
        });
        // Another upload moves the verified partial away, and a third starts one anew under
        // the same name.
        let partial = fixture
            .partials()
            .into_iter()
            .find(|name| name.ends_with(&format!("-{}", first.len())))
            .unwrap();
        let partial = fixture.uploads().join(".partial").join(partial);
        std::fs::rename(&partial, fixture.scratch.0.join("moved")).unwrap();
        std::fs::write(&partial, &first[..1_000]).unwrap();
        drop(placing);

        let committed = commit.join().unwrap().unwrap();
        assert!(
            matches!(committed.statuses[0], EntryStatus::Failed(_)),
            "{:?}",
            committed.statuses
        );
        assert!(committed.roots.is_empty());
    });
}

#[test]
fn a_staged_tree_of_any_depth_an_upload_accepts_expires() {
    let fixture = Fixture::new();
    let client = caller(1, 1);
    let mut entries = Vec::new();
    let mut nested = String::from("d");
    for _ in 0..300 {
        entries.push(directory(&nested, 0o755));
        nested.push_str("/d");
    }
    let (transfer, _) = fixture.upload(&client, pane(1), entries).unwrap();
    let committed = fixture.commit(&client, transfer).unwrap();
    assert!(
        committed
            .statuses
            .iter()
            .all(|status| *status == EntryStatus::Placed)
    );
    let upload = local(&committed.roots[0].path)
        .parent()
        .unwrap()
        .to_path_buf();

    fixture.advance(Duration::from_secs(7 * 86_400 + 1));
    fixture.host.sweep();
    assert!(!upload.exists(), "the expired Staged Upload stays");
}

#[test]
fn a_staged_file_edited_on_the_machine_is_never_handed_out_or_copied_again() {
    let fixture = Fixture::new();
    let client = caller(1, 1);
    let bytes = content(40, 10_000);
    let first = fixture.upload_all(&client, pane(1), &[("shot.png", &bytes)]);
    let staged = local(&first.roots[0].path);
    let twice: [(&str, &[u8]); 2] = [("shot.png", &bytes), ("copy.png", &bytes)];
    let entries = || {
        twice
            .iter()
            .map(|(name, bytes)| file(name, bytes))
            .collect()
    };

    // Edited in place after the plan found it: same size, the same modification time.
    let (transfer, plans) = fixture.upload(&client, pane(1), entries()).unwrap();
    assert!(plans.iter().all(|plan| plan.plan == Plan::Have));
    let before = std::fs::metadata(&staged).unwrap().modified().unwrap();
    after_change_time(&staged, &fixture.scratch.0.join("probe"));
    let mut edited = bytes.clone();
    edited[0] ^= 0xff;
    std::fs::write(&staged, &edited).unwrap();
    std::fs::File::options()
        .write(true)
        .open(&staged)
        .unwrap()
        .set_modified(before)
        .unwrap();
    // The copy is checked against the hash the client sent, so the edited bytes never land.
    let committed = fixture.commit(&client, transfer).unwrap();
    assert_eq!(
        committed.statuses,
        [
            EntryStatus::Placed,
            EntryStatus::Failed(Error::IntegrityFailed)
        ]
    );
    assert_eq!(committed.roots.len(), 1);

    // The next upload of the same file sends its bytes again.
    let again = fixture.upload_all(&client, pane(1), &twice);
    assert_eq!(again.statuses, [EntryStatus::Placed; 2]);
    assert_ne!(again.roots[0], first.roots[0]);
    for root in &again.roots {
        assert_eq!(std::fs::read(local(&root.path)).unwrap(), bytes);
    }
}

#[test]
fn a_rerun_after_a_lost_connection_counts_the_shared_partials_room_once() {
    let fixture = Fixture::new();
    let (first, rerun) = (caller(1, 1), caller(1, 2));
    let megabyte = 1 << 20;
    // Room for 100 MiB, of which 64 MiB must stay free: 36 MiB to spend.
    fixture.set_space(
        &fixture.uploads().join(".partial"),
        Space {
            filesystem: 1,
            available: 100 * megabyte,
            total: 1000 * megabyte,
        },
    );
    let big = || Entry {
        path: path("big"),
        kind: EntryKind::File {
            size: 30 * megabyte,
            hash: hash(&[41]),
            mode: 0o644,
            mtime: MTIME,
        },
    };
    let (_, plans) = fixture.upload(&first, pane(1), vec![big()]).unwrap();
    fixture.send(&first, &plans[0], &vec![0; megabyte as usize]);
    fixture.host.disconnected(first.connection);

    // 29 MiB are still owed for the partial, by whichever transfer finishes it.
    let (_, plans) = fixture.upload(&rerun, pane(1), vec![big()]).unwrap();
    assert!(matches!(plans[0].plan, Plan::Need { offset, .. } if offset == megabyte));
}
