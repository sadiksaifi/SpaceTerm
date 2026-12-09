//! `cp` against a real SpaceTerm Core in process: the commands' own planning and backend, the
//! client's transfer engine, and a host that serves its connections and Upload Staging from a
//! private folder.
use super::backend::CopyBackend;
use super::machine::Machine;
use super::output::Ended;
use super::run::{Context, Deadlines, Interrupts, run};
use super::{TestDir, progress};
use crate::contract::{Code, Copied, CopyDirection, CopyStatus, Failure};
use spaceterm::runtime::{Served, WorkspaceHost};
use spaceterm_client::transfer::{
    Answer, DataError, DataPaths, DownloadStream, LinkFailure, ProgressSink, ReplySink, Request,
    ResumePolicy, StreamHeader, TransferId, TransferLink, TransferRoute, Transfers, UploadStream,
    WorkLink,
};
use spaceterm_client::work::AdmittedWork;
use spaceterm_core::CoreError;
use spaceterm_core::connection::admitted::AdmittedConnection;
use spaceterm_core::connection::io::{Waker, serve};
use spaceterm_core::connection::link::CoreLink;
use spaceterm_core::connection::loopback::Loopback;
use spaceterm_core::connection::outbox::Outbox;
use spaceterm_core::connection::service::{PaneService, Peer, SharedPaneService};
use spaceterm_core::connection::sync::SyncWorker;
use spaceterm_core::protocol::version::{ProtocolVersion, WORK};
use spaceterm_core::transfer_testing::HostTransfers;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const CLIENT: [u8; 32] = [7; 32];

/// A host that serves one client's work connection and its data connections in process.
struct Core {
    service: SharedPaneService,
    stopping: Arc<AtomicBool>,
    transfers: Arc<HostTransfers>,
    link: CoreLink,
    /// Upload Staging, the machine's files and this computer's files.
    dir: TestDir,
}

impl Core {
    /// A host whose connections select the work version `work`.
    fn start(name: &str, work: ProtocolVersion) -> Self {
        let dir = TestDir::new(name);
        for folder in ["machine", "here"] {
            std::fs::create_dir(dir.path().join(folder)).unwrap();
        }
        let transfers = Arc::new(HostTransfers::open(&dir.path().join("uploads")).unwrap());
        let (sync, _) = SyncWorker::spawn().unwrap();
        let host = WorkspaceHost::local(sync.clone(), Arc::default()).unwrap();
        let service: SharedPaneService = Arc::new(Mutex::new(
            Box::new(Served::new(host)) as Box<dyn PaneService>
        ));
        let stopping = Arc::new(AtomicBool::new(false));
        // The host finishes folder reads when it ticks.
        service.lock().unwrap().ticker(Arc::new(|| {}));
        {
            let (ticking, stopping) = (Arc::downgrade(&service), Arc::clone(&stopping));
            std::thread::spawn(move || {
                while !stopping.load(Ordering::Acquire) {
                    let Some(service) = ticking.upgrade() else {
                        break;
                    };
                    service.lock().unwrap().tick(Instant::now());
                    drop(service);
                    std::thread::sleep(Duration::from_millis(5));
                }
            });
        }
        let (core, peer_end) = Loopback::pair(64).unwrap();
        let (waker, wake) = Waker::new().unwrap();
        let outbox = Outbox::new(wake, work);
        let peer = Peer {
            client: CLIENT,
            connection: [1; 32],
            pairing: None,
        };
        service
            .lock()
            .unwrap()
            .admitted(&peer, "Test".into(), outbox.clone());
        let connection = transfers.attach(AdmittedConnection::new(
            peer,
            outbox,
            sync,
            None,
            Instant::now(),
        ));
        {
            let (service, stopping) = (Arc::clone(&service), Arc::clone(&stopping));
            std::thread::spawn(move || {
                serve(Box::new(core), connection, &waker, &service, &stopping);
            });
        }
        let link = AdmittedWork {
            carrier: Box::new(peer_end),
            selected: work,
        }
        .start(Arc::new(|_| {}))
        .unwrap();
        Self {
            service,
            stopping,
            transfers,
            link,
            dir,
        }
    }

    fn machine_dir(&self) -> std::path::PathBuf {
        self.dir.path().join("machine")
    }

    fn here(&self) -> std::path::PathBuf {
        self.dir.path().join("here")
    }

    /// The route `cp` takes, whose data connections `cut` counts and may cut.
    fn machine(&self, cut: &Arc<Cut>) -> Machine {
        let route = Arc::new(Route {
            link: self.link.clone(),
            transfers: Arc::clone(&self.transfers),
            cut: Arc::clone(cut),
        });
        let policy = ResumePolicy {
            reconnect_for: Duration::from_millis(300),
            ..ResumePolicy::default()
        };
        Machine::new(
            self.link.clone(),
            Transfers::new(route, policy),
            Instant::now() + Duration::from_secs(30),
        )
    }

    /// Runs `spaceterm cp ARGV` in this computer's folder.
    fn cp(&self, argv: &[&str], cut: &Arc<Cut>) -> Result<(Copied, Ended), Failure> {
        use clap::Parser;
        let cli = crate::args::Cli::try_parse_from(
            ["spaceterm", "cp"].into_iter().chain(argv.iter().copied()),
        )
        .unwrap();
        let crate::args::Command::Cp(args) = cli.command else {
            unreachable!()
        };
        let request = super::operand::parse(&args, &self.here())?;
        let started = Instant::now();
        let mut context = Context {
            started,
            deadlines: Deadlines {
                connect: started + Duration::from_secs(30),
                copy: None,
            },
            interrupts: &Uninterrupted,
            progress: progress::Line::new(Vec::new(), false, CopyDirection::Upload, started),
        };
        let mut machine = self.machine(cut);
        run(request, &mut machine, &mut context)
    }

    /// `cp` with nothing cut, which must settle.
    fn copied(&self, argv: &[&str]) -> Copied {
        let (copied, ended) = self.cp(argv, &Cut::never()).unwrap();
        assert_eq!(ended, Ended::Settled, "{copied:?}");
        copied
    }

    /// An argument that names `path` on the machine.
    fn remote(&self, path: &str) -> String {
        format!(":{}", self.machine_dir().join(path).display())
    }
}

impl Drop for Core {
    fn drop(&mut self) {
        self.link.close();
        let _ = self.service.lock().unwrap().shutdown();
        self.stopping.store(true, Ordering::Release);
    }
}

struct Uninterrupted;

impl Interrupts for Uninterrupted {
    fn dispatch(&self) -> Result<(), Failure> {
        Ok(())
    }
    fn interrupted(&self) -> bool {
        false
    }
    fn settle_by(&self) -> Option<Instant> {
        None
    }
}

/// Counts the file bytes of one `cp`, and cuts its connection to the host for good once
/// `limit` of them moved, as a network that goes away does.
struct Cut {
    limit: Option<u64>,
    moved: AtomicU64,
    gone: AtomicBool,
}

impl Cut {
    fn never() -> Arc<Self> {
        Arc::new(Self {
            limit: None,
            moved: AtomicU64::new(0),
            gone: AtomicBool::new(false),
        })
    }

    fn after(limit: u64) -> Arc<Self> {
        Arc::new(Self {
            limit: Some(limit),
            moved: AtomicU64::new(0),
            gone: AtomicBool::new(false),
        })
    }

    fn gone(&self) -> bool {
        self.gone.load(Ordering::SeqCst)
    }

    /// Counts `bytes` and reports whether the connection is still there.
    fn moved(&self, bytes: usize) -> Result<(), DataError> {
        let moved = self.moved.fetch_add(bytes as u64, Ordering::SeqCst) + bytes as u64;
        if self.limit.is_some_and(|limit| moved >= limit) {
            self.gone.store(true, Ordering::SeqCst);
        }
        if self.gone() {
            Err(DataError::Lost)
        } else {
            Ok(())
        }
    }
}

struct Route {
    link: CoreLink,
    transfers: Arc<HostTransfers>,
    cut: Arc<Cut>,
}

impl TransferRoute for Route {
    fn connect(&self, _deadline: Instant) -> Result<Arc<dyn TransferLink>, CoreError> {
        if self.cut.gone() {
            return Err(CoreError::NotRunning);
        }
        let transfers = Arc::clone(&self.transfers);
        let inner = WorkLink::with_connections(
            self.link.clone(),
            Arc::new(move || {
                let (client, core) = UnixStream::pair().map_err(|_| DataError::Lost)?;
                transfers.serve_data_connection(CLIENT, core);
                Ok(client)
            }),
        );
        Ok(Arc::new(CutLink {
            inner,
            cut: Arc::clone(&self.cut),
        }))
    }
}

struct CutLink {
    inner: Arc<dyn TransferLink>,
    cut: Arc<Cut>,
}

impl TransferLink for CutLink {
    fn request(&self, request: Request, reply: ReplySink) {
        if self.cut.gone() {
            let answer: Answer = Err(LinkFailure::Lost);
            return reply(answer);
        }
        self.inner.request(request, reply);
    }
    fn follow(&self, transfer: TransferId, progress: ProgressSink) {
        self.inner.follow(transfer, progress);
    }
    fn unfollow(&self, transfer: TransferId) {
        self.inner.unfollow(transfer);
    }
    fn data(&self) -> Arc<dyn DataPaths> {
        Arc::new(CutData {
            inner: self.inner.data(),
            cut: Arc::clone(&self.cut),
        })
    }
}

struct CutData {
    inner: Arc<dyn DataPaths>,
    cut: Arc<Cut>,
}

impl DataPaths for CutData {
    fn open_upload(&self) -> Result<Box<dyn UploadStream>, DataError> {
        Ok(Box::new(CutUpload {
            inner: self.inner.open_upload()?,
            cut: Arc::clone(&self.cut),
        }))
    }
    fn receive(
        &self,
        header: StreamHeader,
        deadline: Instant,
    ) -> Result<Box<dyn DownloadStream>, DataError> {
        Ok(Box::new(CutDownload {
            inner: self.inner.receive(header, deadline)?,
            cut: Arc::clone(&self.cut),
        }))
    }
}

struct CutUpload {
    inner: Box<dyn UploadStream>,
    cut: Arc<Cut>,
}

impl UploadStream for CutUpload {
    fn begin(&mut self, header: StreamHeader) -> Result<(), DataError> {
        self.inner.begin(header)
    }
    fn write(&mut self, bytes: &[u8]) -> Result<(), DataError> {
        self.inner.write(bytes)?;
        self.cut.moved(bytes.len())
    }
    fn finish(self: Box<Self>) -> Result<(), DataError> {
        self.inner.finish()
    }
}

struct CutDownload {
    inner: Box<dyn DownloadStream>,
    cut: Arc<Cut>,
}

impl DownloadStream for CutDownload {
    fn read(&mut self, into: &mut [u8]) -> Result<usize, DataError> {
        let count = self.inner.read(into)?;
        self.cut.moved(count)?;
        Ok(count)
    }
    fn done(self: Box<Self>) {
        self.inner.done();
    }
}

fn content(seed: u8, len: usize) -> Vec<u8> {
    (0..len)
        .map(|index| seed.wrapping_add((index % 251) as u8))
        .collect()
}

fn statuses(copied: &Copied) -> Vec<CopyStatus> {
    copied.items.iter().map(|item| item.status).collect()
}

fn write_tree(folder: &Path) {
    std::fs::create_dir_all(folder.join("nested")).unwrap();
    std::fs::write(folder.join("a.txt"), content(1, 40_000)).unwrap();
    std::fs::write(folder.join("nested/b.bin"), content(2, 300_000)).unwrap();
    std::fs::write(folder.join("nested/empty"), b"").unwrap();
    std::os::unix::fs::symlink("a.txt", folder.join("link")).unwrap();
}

fn assert_tree(folder: &Path) {
    assert_eq!(
        std::fs::read(folder.join("a.txt")).unwrap(),
        content(1, 40_000)
    );
    assert_eq!(
        std::fs::read(folder.join("nested/b.bin")).unwrap(),
        content(2, 300_000)
    );
    assert_eq!(std::fs::read(folder.join("nested/empty")).unwrap(), b"");
    assert_eq!(
        std::fs::read_link(folder.join("link")).unwrap(),
        Path::new("a.txt")
    );
}

#[test]
fn cp_uploads_files_and_a_folder_and_downloads_them_back() {
    let core = Core::start("machine-both-ways", WORK);
    std::fs::write(core.here().join("hero.png"), content(3, 1_500_000)).unwrap();
    std::fs::write(core.here().join("notes.txt"), b"notes").unwrap();
    write_tree(&core.here().join("project"));

    // Several sources land in the folder DEST names, a single one under a new name.
    let copied = core.copied(&["hero.png", "notes.txt", &core.remote("")]);
    assert_eq!(statuses(&copied), [CopyStatus::Placed; 2]);
    assert_eq!((copied.files, copied.bytes), (2, 1_500_005));
    let renamed = core.copied(&["notes.txt", &core.remote("renamed.txt")]);
    assert_eq!(
        renamed.items[0].destination,
        core.machine_dir().join("renamed.txt").to_string_lossy()
    );
    assert_eq!(
        std::fs::read(core.machine_dir().join("hero.png")).unwrap(),
        content(3, 1_500_000)
    );
    assert_eq!(
        std::fs::read(core.machine_dir().join("renamed.txt")).unwrap(),
        b"notes"
    );
    let folder = core.copied(&["-r", "project", &core.remote("")]);
    assert_eq!(statuses(&folder), [CopyStatus::Placed]);
    assert_eq!((folder.files, folder.bytes), (3, 340_000));
    assert_tree(&core.machine_dir().join("project"));

    // And back, into a folder and under a new name.
    std::fs::create_dir(core.here().join("back")).unwrap();
    let back = core.copied(&[
        "-r",
        &core.remote("hero.png"),
        &core.remote("project"),
        "back",
    ]);
    assert_eq!(back.direction, CopyDirection::Download);
    assert_eq!(statuses(&back), [CopyStatus::Placed; 2]);
    assert_eq!((back.files, back.bytes), (4, 1_840_000));
    assert_eq!(
        std::fs::read(core.here().join("back/hero.png")).unwrap(),
        content(3, 1_500_000)
    );
    assert_tree(&core.here().join("back/project"));
    core.copied(&[&core.remote("renamed.txt"), "local-name.txt"]);
    assert_eq!(
        std::fs::read(core.here().join("local-name.txt")).unwrap(),
        b"notes"
    );
    // A pattern on the machine expands there.
    std::fs::create_dir(core.here().join("texts")).unwrap();
    let matched = core.copied(&[&core.remote("*.txt"), "texts"]);
    assert_eq!(statuses(&matched), [CopyStatus::Placed; 2]);
    for name in ["notes.txt", "renamed.txt"] {
        assert_eq!(
            std::fs::read(core.here().join("texts").join(name)).unwrap(),
            b"notes"
        );
    }
}

#[test]
fn cp_n_keeps_what_exists_on_either_side_and_reports_it_skipped() {
    let core = Core::start("machine-no-clobber", WORK);
    std::fs::write(core.here().join("a.txt"), b"new").unwrap();
    std::fs::write(core.here().join("b.txt"), b"fresh").unwrap();
    std::fs::write(core.machine_dir().join("a.txt"), b"kept on the machine").unwrap();

    let copied = core.copied(&["-n", "a.txt", "b.txt", &core.remote("")]);
    assert_eq!(statuses(&copied), [CopyStatus::Skipped, CopyStatus::Placed]);
    assert_eq!((copied.files, copied.bytes), (1, 5));
    assert_eq!(
        std::fs::read(core.machine_dir().join("a.txt")).unwrap(),
        b"kept on the machine"
    );
    // Without `-n` the copy replaces it.
    core.copied(&["a.txt", &core.remote("")]);
    assert_eq!(
        std::fs::read(core.machine_dir().join("a.txt")).unwrap(),
        b"new"
    );

    std::fs::write(core.here().join("b.txt"), b"kept here").unwrap();
    let down = core.copied(&["-n", &core.remote("b.txt"), "."]);
    assert_eq!(statuses(&down), [CopyStatus::Skipped]);
    assert_eq!(
        std::fs::read(core.here().join("b.txt")).unwrap(),
        b"kept here"
    );
}

#[test]
fn a_rerun_continues_an_upload_and_a_download_whose_connection_went_away() {
    let core = Core::start("machine-rerun", WORK);
    let size = 12 * 1024 * 1024;
    std::fs::write(core.here().join("big.bin"), content(4, size)).unwrap();

    let cut = Cut::after(size as u64 / 2);
    let (copied, ended) = core.cp(&["big.bin", &core.remote("")], &cut).unwrap();
    assert!(matches!(ended, Ended::Failed(_)), "{ended:?}");
    assert_eq!(statuses(&copied), [CopyStatus::NotPlaced]);
    assert!(
        !core.machine_dir().join("big.bin").exists(),
        "nothing half-written at the destination"
    );
    let rerun = Cut::never();
    let (copied, ended) = core.cp(&["big.bin", &core.remote("")], &rerun).unwrap();
    assert_eq!(ended, Ended::Settled);
    assert_eq!(statuses(&copied), [CopyStatus::Placed]);
    assert_eq!(
        std::fs::read(core.machine_dir().join("big.bin")).unwrap(),
        content(4, size)
    );
    let sent = rerun.moved.load(Ordering::SeqCst);
    assert!(
        sent > 0 && sent < size as u64 * 3 / 4,
        "the rerun sent only what the machine lacked: {sent}"
    );

    std::fs::create_dir(core.here().join("down")).unwrap();
    let cut = Cut::after(size as u64 / 2);
    let (copied, ended) = core.cp(&[&core.remote("big.bin"), "down"], &cut).unwrap();
    assert!(matches!(ended, Ended::Failed(_)), "{ended:?}");
    assert_eq!(statuses(&copied), [CopyStatus::NotPlaced]);
    assert!(!core.here().join("down/big.bin").exists());
    let rerun = Cut::never();
    let (_, ended) = core.cp(&[&core.remote("big.bin"), "down"], &rerun).unwrap();
    assert_eq!(ended, Ended::Settled);
    assert_eq!(
        std::fs::read(core.here().join("down/big.bin")).unwrap(),
        content(4, size)
    );
    let received = rerun.moved.load(Ordering::SeqCst);
    assert!(
        received > 0 && received < size as u64 * 3 / 4,
        "the rerun received only what the partial lacked: {received}"
    );
    assert_eq!(
        std::fs::read_dir(core.here().join("down")).unwrap().count(),
        1,
        "the partial is gone"
    );
}

#[test]
fn what_the_machine_refuses_before_the_copy_changes_nothing() {
    let core = Core::start("machine-refusals", WORK);
    std::fs::write(core.here().join("a.txt"), b"a").unwrap();
    std::fs::create_dir(core.machine_dir().join("folder")).unwrap();
    std::fs::write(core.machine_dir().join("folder/inside"), b"x").unwrap();
    let cut = Cut::never();
    let refused = |argv: &[&str]| core.cp(argv, &cut).unwrap_err().code;

    // A folder on the machine needs `-r`, which only the machine can tell.
    assert_eq!(
        refused(&[&core.remote("folder"), "."]),
        Code::InvalidArguments
    );
    assert_eq!(refused(&[&core.remote("missing"), "."]), Code::NotFound);
    assert_eq!(
        refused(&["a.txt", &core.remote("no-such-folder/a.txt")]),
        Code::ParentMissing
    );
    assert_eq!(
        refused(&["a.txt", "a.txt", &core.remote("folder/inside")]),
        Code::NotADirectory
    );
    assert_eq!(cut.moved.load(Ordering::SeqCst), 0, "no file byte moved");
    assert_eq!(
        std::fs::read_dir(core.here()).unwrap().count(),
        1,
        "nothing was written here"
    );
    assert_eq!(std::fs::read_dir(core.machine_dir()).unwrap().count(), 1);
    assert_eq!(
        std::fs::read_dir(core.dir.path().join("uploads/.partial"))
            .unwrap()
            .count(),
        0,
        "no upload was opened"
    );
}

#[test]
fn cp_is_unsupported_against_a_core_whose_connection_selected_work_3_1() {
    let core = Core::start("machine-old", ProtocolVersion { major: 3, minor: 1 });
    std::fs::write(core.here().join("a.txt"), b"a").unwrap();
    let cut = Cut::never();
    for argv in [
        vec!["a.txt".to_owned(), core.remote("")],
        vec![core.remote("a.txt"), ".".to_owned()],
    ] {
        let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
        let failure = core.cp(&argv, &cut).unwrap_err();
        assert_eq!(failure.code, Code::Unsupported);
        assert_eq!(failure.code.exit(), 5);
    }
    assert_eq!(std::fs::read_dir(core.machine_dir()).unwrap().count(), 0);
    let mut machine = core.machine(&cut);
    assert_eq!(
        machine.available(CopyDirection::Upload).unwrap_err().code,
        Code::Unsupported
    );
}

/// A route whose link takes requests and never answers them.
#[derive(Default)]
struct Silent {
    held: Arc<Mutex<Vec<ReplySink>>>,
}

impl TransferRoute for Silent {
    fn connect(&self, _deadline: Instant) -> Result<Arc<dyn TransferLink>, CoreError> {
        Ok(Arc::new(SilentLink {
            held: Arc::clone(&self.held),
        }))
    }
}

struct SilentLink {
    held: Arc<Mutex<Vec<ReplySink>>>,
}

impl TransferLink for SilentLink {
    fn request(&self, _request: Request, reply: ReplySink) {
        self.held.lock().unwrap().push(reply);
    }
    fn follow(&self, _transfer: TransferId, _progress: ProgressSink) {}
    fn unfollow(&self, _transfer: TransferId) {}
    fn data(&self) -> Arc<dyn DataPaths> {
        unreachable!("no transfer starts")
    }
}

#[test]
fn a_capabilities_reply_that_misses_the_timeout_is_a_timeout() {
    let core = Core::start("machine-silent", WORK);
    let route = Arc::new(Silent::default());
    let mut machine = Machine::new(
        core.link.clone(),
        Transfers::new(route, ResumePolicy::default()),
        Instant::now() + Duration::from_millis(50),
    );
    let failure = machine.available(CopyDirection::Upload).unwrap_err();
    assert_eq!(failure.code, Code::Timeout);
    assert_eq!(failure.code.exit(), 6);
}
