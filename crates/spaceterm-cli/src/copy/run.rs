//! One `cp` against a [`CopyBackend`]: resolve and plan without effect, then run the transfer
//! until it settles, `SIGINT` cancels it or `--timeout` leaves it.
//!
//! - `SIGINT` cancels, which discards partial files, and the result exits 130 with what settled.
//!   If it arrives while the receiving side verifies or places files and no reply settles them
//!   within the interrupt grace, the result is `outcome_unconfirmed`, exit 7.
//! - `--timeout` bounds the whole command. When it passes, the transfer is left without a
//!   cancel, so its partial files stay, a rerun resumes them, and the result is `timeout`,
//!   exit 6. Without `--timeout`, only connecting has a deadline, [`CONNECT`].
use super::backend::{CopyBackend, Event, ItemStatus, Phase, TransferItem, TransferRequest};
use super::operand::{Download, Request, Upload, usage};
use super::output::Ended;
use super::plan::{self, Destination, PathKind, Plan, Root};
use super::{glob, progress};
use crate::contract::{
    Code, Copied, CopiedItem, CopyDirection, CopyKind, CopyStatus, Failure, UsageKind,
};
use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// How long connecting may take without `--timeout`.
pub const CONNECT: Duration = Duration::from_secs(30);

/// The deadlines of one `cp`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Deadlines {
    pub connect: Instant,
    /// The copy has none unless `--timeout` gives one.
    pub copy: Option<Instant>,
}

pub fn deadlines(timeout: Option<Duration>, started: Instant) -> Deadlines {
    Deadlines {
        connect: started + timeout.unwrap_or(CONNECT),
        copy: timeout.map(|timeout| started + timeout),
    }
}

/// `SIGINT`, as [`crate::interrupt`] records it.
pub trait Interrupts {
    /// Marks the first effect. Fails with `interrupted` if `SIGINT` already arrived.
    fn dispatch(&self) -> Result<(), Failure>;
    fn interrupted(&self) -> bool;
    /// When resolving must stop after `SIGINT`.
    fn settle_by(&self) -> Option<Instant>;
}

/// This process's interrupt module.
pub struct ProcessInterrupts;

impl Interrupts for ProcessInterrupts {
    fn dispatch(&self) -> Result<(), Failure> {
        crate::interrupt::dispatch()
    }
    fn interrupted(&self) -> bool {
        crate::interrupt::interrupted()
    }
    fn settle_by(&self) -> Option<Instant> {
        crate::interrupt::settle_by()
    }
}

pub struct Context<'a, W: Write> {
    pub started: Instant,
    pub deadlines: Deadlines,
    pub interrupts: &'a dyn Interrupts,
    pub progress: progress::Line<W>,
}

/// Runs `request`. A failure before the transfer starts changed nothing and has no items.
pub fn run<W: Write>(
    request: Request,
    backend: &mut dyn CopyBackend,
    context: &mut Context<'_, W>,
) -> Result<(Copied, Ended), Failure> {
    let (transfer, mut items) = match request {
        Request::Upload(upload) => prepare_upload(upload, backend)?,
        Request::Download(download) => prepare_download(download, backend)?,
    };
    let direction = transfer.direction;
    if context
        .deadlines
        .copy
        .is_some_and(|deadline| Instant::now() >= deadline)
    {
        return Err(Failure::new(Code::Timeout));
    }
    context.interrupts.dispatch()?;
    let ended = match backend.start(transfer) {
        Ok(running) => follow(running, &mut items, context),
        Err(failure) => Ended::Failed(failure),
    };
    let placed = || {
        items
            .iter()
            .filter(|(item, _)| item.status == CopyStatus::Placed)
    };
    let copied = Copied {
        direction,
        files: placed().map(|(_, files)| files).sum(),
        bytes: items.iter().map(|(item, _)| item.bytes).sum(),
        items: items.into_iter().map(|(item, _)| item).collect(),
    };
    Ok((copied, ended))
}

/// Each result item, and the files it placed.
type Items = Vec<(CopiedItem, u64)>;

fn follow<W: Write>(
    mut transfer: Box<dyn super::backend::Transfer>,
    items: &mut Items,
    context: &mut Context<'_, W>,
) -> Ended {
    let line = &mut context.progress;
    // Set once `SIGINT` cancelled the transfer: when waiting for it to settle ends.
    let mut settle: Option<Instant> = None;
    let mut placing = false;
    loop {
        let now = Instant::now();
        if settle.is_none() && context.interrupts.interrupted() {
            line.clear();
            transfer.cancel();
            settle = Some(
                context
                    .interrupts
                    .settle_by()
                    .unwrap_or(now + crate::interrupt::GRACE),
            );
        }
        match (settle, context.deadlines.copy) {
            (Some(until), _) if now >= until => {
                line.clear();
                return if placing {
                    Ended::Unconfirmed
                } else {
                    Ended::Interrupted
                };
            }
            (None, Some(deadline)) if now >= deadline => {
                line.clear();
                transfer.detach();
                return Ended::TimedOut {
                    elapsed: now.saturating_duration_since(context.started),
                };
            }
            _ => {}
        }
        let wait = settle
            .or(context.deadlines.copy)
            .map_or(crate::interrupt::TICK, |until| {
                until
                    .saturating_duration_since(now)
                    .min(crate::interrupt::TICK)
            });
        match transfer.next(wait) {
            None => {}
            Some(Event::Progress(progress)) => {
                placing = matches!(progress.phase, Phase::Verifying | Phase::Finishing);
                if settle.is_none() {
                    line.update(Instant::now(), &progress);
                }
            }
            Some(Event::Item { index, outcome }) => {
                if let Some((item, files)) = items.get_mut(index) {
                    (item.status, item.error) = match outcome.status {
                        ItemStatus::Placed => (CopyStatus::Placed, None),
                        ItemStatus::Skipped => (CopyStatus::Skipped, None),
                        ItemStatus::Failed(code) => (CopyStatus::Failed, Some(code)),
                    };
                    item.bytes = outcome.bytes;
                    *files = outcome.files;
                }
            }
            Some(end @ (Event::Finished | Event::Failed(_))) => {
                line.clear();
                return match (settle, end) {
                    (Some(_), _) => Ended::Interrupted,
                    (None, Event::Failed(failure)) => Ended::Failed(failure),
                    (None, _) => Ended::Settled,
                };
            }
        }
    }
}

fn prepare_upload(
    upload: Upload,
    backend: &mut dyn CopyBackend,
) -> Result<(TransferRequest, Items), Failure> {
    backend.available(CopyDirection::Upload)?;
    let home = if upload.destination.needs_home() {
        backend.home()?
    } else {
        PathBuf::new()
    };
    let destination = upload.destination.expand(&home);
    let roots: Vec<_> = upload
        .sources
        .iter()
        .map(|source| Root {
            name: &source.name,
            directory: source.directory,
        })
        .collect();
    let plan = plan_with(&roots, &destination, &mut |path| backend.classify(path))?;
    let items = upload
        .sources
        .iter()
        .enumerate()
        .map(|(index, source)| {
            pending(
                source.path.to_string_lossy().into_owned(),
                &plan,
                index,
                source.directory,
            )
        })
        .collect();
    let request = TransferRequest {
        direction: CopyDirection::Upload,
        items: upload
            .sources
            .into_iter()
            .zip(&plan.names)
            .map(|(source, name)| TransferItem {
                source: source.absolute,
                name: name.clone(),
            })
            .collect(),
        parent: plan.parent,
        recursive: upload.options.recursive,
        if_exists: upload.options.if_exists,
    };
    Ok((request, items))
}

fn prepare_download(
    download: Download,
    backend: &mut dyn CopyBackend,
) -> Result<(TransferRequest, Items), Failure> {
    backend.available(CopyDirection::Download)?;
    let home = if download.sources.iter().any(|source| source.needs_home()) {
        backend.home()?
    } else {
        PathBuf::new()
    };
    let mut sources = Vec::new();
    for source in &download.sources {
        let path = source.expand(&home);
        if glob::is_pattern(&path) {
            sources.extend(glob::expand(&path, &mut |folder| backend.entries(folder))?);
        } else {
            sources.push(path);
        }
    }
    let mut facts: Vec<(PathBuf, OsString, bool)> = Vec::with_capacity(sources.len());
    for source in sources {
        let directory = match backend.classify(&source)? {
            PathKind::Missing => return Err(Failure::new(Code::NotFound)),
            PathKind::Directory if !download.options.recursive => {
                return Err(usage("<SOURCE>", UsageKind::FolderWithoutRecursive));
            }
            kind => kind == PathKind::Directory,
        };
        let source: PathBuf = source.components().collect();
        let name = source
            .file_name()
            .ok_or(usage("<SOURCE>", UsageKind::InvalidValue))?
            .to_owned();
        facts.push((source, name, directory));
    }
    let roots: Vec<_> = facts
        .iter()
        .map(|(_, name, directory)| Root {
            name,
            directory: *directory,
        })
        .collect();
    let plan = plan_with(&roots, &download.destination, &mut local_kind)?;
    let items = facts
        .iter()
        .enumerate()
        .map(|(index, (source, _, directory))| {
            pending(
                source.to_string_lossy().into_owned(),
                &plan,
                index,
                *directory,
            )
        })
        .collect();
    let request = TransferRequest {
        direction: CopyDirection::Download,
        items: facts
            .into_iter()
            .zip(&plan.names)
            .map(|((source, _, _), name)| TransferItem {
                source,
                name: name.clone(),
            })
            .collect(),
        parent: plan.parent,
        recursive: download.options.recursive,
        if_exists: download.options.if_exists,
    };
    Ok((request, items))
}

/// Plans with DEST classified by `classify`, and DEST's folder too when DEST is missing.
fn plan_with(
    roots: &[Root<'_>],
    destination: &Path,
    classify: &mut dyn FnMut(&Path) -> Result<PathKind, Failure>,
) -> Result<Plan, Failure> {
    let kind = classify(destination)?;
    let parent = match (kind, destination.parent()) {
        (PathKind::Missing, Some(parent)) => Some(classify(parent)?),
        _ => None,
    };
    plan::plan(
        roots,
        &Destination {
            path: destination,
            kind,
            parent,
        },
    )
}

/// What is at a local path. The DEST of a download is the local authority the command gives.
fn local_kind(path: &Path) -> Result<PathKind, Failure> {
    match std::fs::metadata(path) {
        Ok(metadata) if metadata.is_dir() => Ok(PathKind::Directory),
        Ok(_) => Ok(PathKind::NotDirectory),
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
            Err(Failure::new(Code::NotPermitted))
        }
        Err(_) => Ok(PathKind::Missing),
    }
}

fn pending(source: String, plan: &Plan, index: usize, directory: bool) -> (CopiedItem, u64) {
    let item = CopiedItem {
        source,
        destination: plan.destination(index).to_string_lossy().into_owned(),
        kind: if directory {
            CopyKind::Directory
        } else {
            CopyKind::File
        },
        bytes: 0,
        status: CopyStatus::NotPlaced,
        error: None,
    };
    (item, 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::copy::TestDir;
    use crate::copy::backend::{Entry, ItemOutcome, Listing, Progress, Transfer};
    use crate::copy::operand::IfExists;
    use std::cell::{Cell, RefCell};
    use std::collections::BTreeMap;
    use std::rc::Rc;

    enum Step {
        Send(Event),
        /// `SIGINT` arrives.
        Interrupt,
    }

    /// What the fake machine saw.
    #[derive(Default)]
    struct Seen {
        started: Option<TransferRequest>,
        calls: Vec<&'static str>,
    }

    /// A machine whose transfer replays `script`, then stays silent.
    struct Machine {
        kinds: BTreeMap<PathBuf, PathKind>,
        listings: BTreeMap<PathBuf, Vec<Entry>>,
        available: Result<(), Failure>,
        script: Vec<Step>,
        seen: Rc<RefCell<Seen>>,
        interrupt: Rc<Cell<Option<Instant>>>,
    }

    impl Machine {
        fn new(kinds: &[(&str, PathKind)], script: Vec<Step>) -> Self {
            Self {
                kinds: kinds.iter().map(|(p, k)| (PathBuf::from(p), *k)).collect(),
                listings: BTreeMap::new(),
                available: Ok(()),
                script,
                seen: Rc::default(),
                interrupt: Rc::default(),
            }
        }
    }

    impl CopyBackend for Machine {
        fn available(&mut self, _: CopyDirection) -> Result<(), Failure> {
            self.available.clone()
        }
        fn home(&mut self) -> Result<PathBuf, Failure> {
            Ok("/home/me".into())
        }
        fn classify(&mut self, path: &Path) -> Result<PathKind, Failure> {
            let path: PathBuf = path.components().collect();
            Ok(self.kinds.get(&path).copied().unwrap_or(PathKind::Missing))
        }
        fn entries(&mut self, folder: &Path) -> Result<Listing, Failure> {
            let entries = self.listings.get(folder).cloned();
            entries
                .map(|entries| Listing {
                    entries,
                    truncated: false,
                })
                .ok_or(Failure::new(Code::NotFound))
        }
        fn start(&mut self, request: TransferRequest) -> Result<Box<dyn Transfer>, Failure> {
            self.seen.borrow_mut().started = Some(request);
            Ok(Box::new(Running {
                script: std::mem::take(&mut self.script).into(),
                seen: self.seen.clone(),
                interrupt: self.interrupt.clone(),
            }))
        }
    }

    struct Running {
        script: std::collections::VecDeque<Step>,
        seen: Rc<RefCell<Seen>>,
        interrupt: Rc<Cell<Option<Instant>>>,
    }

    impl Transfer for Running {
        fn next(&mut self, wait: Duration) -> Option<Event> {
            match self.script.pop_front() {
                Some(Step::Send(event)) => Some(event),
                Some(Step::Interrupt) => {
                    self.interrupt.set(Some(Instant::now()));
                    None
                }
                None => {
                    std::thread::sleep(wait);
                    None
                }
            }
        }
        fn cancel(&mut self) {
            self.seen.borrow_mut().calls.push("cancel");
        }
        fn detach(self: Box<Self>) {
            self.seen.borrow_mut().calls.push("detach");
        }
    }

    /// `SIGINT` as the fake transfer delivers it, with a short grace.
    struct Signals(Rc<Cell<Option<Instant>>>);

    impl Interrupts for Signals {
        fn dispatch(&self) -> Result<(), Failure> {
            Ok(())
        }
        fn interrupted(&self) -> bool {
            self.0.get().is_some()
        }
        fn settle_by(&self) -> Option<Instant> {
            self.0.get().map(|at| at + Duration::from_millis(50))
        }
    }

    fn copy(
        dir: &Path,
        argv: &[&str],
        machine: &mut Machine,
        timeout: Option<Duration>,
    ) -> Result<(Copied, Ended), Failure> {
        use clap::Parser;
        let cli = crate::args::Cli::try_parse_from(
            ["spaceterm", "cp"].into_iter().chain(argv.iter().copied()),
        )
        .unwrap();
        let crate::args::Command::Cp(args) = cli.command else {
            unreachable!()
        };
        let request = crate::copy::operand::parse(&args, dir)?;
        let started = Instant::now();
        let signals = Signals(machine.interrupt.clone());
        let mut context = Context {
            started,
            deadlines: deadlines(timeout, started),
            interrupts: &signals,
            progress: progress::Line::new(Vec::new(), false, CopyDirection::Upload, started),
        };
        run(request, machine, &mut context)
    }

    fn files(dir: &TestDir) {
        std::fs::write(dir.path().join("a.png"), b"aa").unwrap();
        std::fs::write(dir.path().join("b.png"), b"bb").unwrap();
    }

    fn settled(index: usize, status: ItemStatus, bytes: u64) -> Step {
        Step::Send(Event::Item {
            index,
            outcome: ItemOutcome {
                status,
                files: u64::from(status == ItemStatus::Placed),
                bytes,
            },
        })
    }

    fn progress(phase: Phase) -> Step {
        Step::Send(Event::Progress(Progress {
            done_items: 0,
            total_items: 2,
            bytes: 2,
            total_bytes: 4,
            rate: 0,
            phase,
        }))
    }

    fn statuses(copied: &Copied) -> Vec<CopyStatus> {
        copied.items.iter().map(|item| item.status).collect()
    }

    #[test]
    fn an_upload_sends_one_planned_transfer_and_reports_each_item() {
        let dir = TestDir::new("run-upload");
        files(&dir);
        let mut machine = Machine::new(
            &[("/home/me/assets", PathKind::Directory)],
            vec![
                progress(Phase::Transferring),
                settled(0, ItemStatus::Placed, 2),
                settled(1, ItemStatus::Skipped, 0),
                Step::Send(Event::Finished),
            ],
        );
        let (copied, ended) = copy(
            dir.path(),
            &["-n", "a.png", "b.png", ":~/assets"],
            &mut machine,
            None,
        )
        .unwrap();
        assert_eq!(ended, Ended::Settled);
        assert_eq!(statuses(&copied), [CopyStatus::Placed, CopyStatus::Skipped]);
        assert_eq!((copied.files, copied.bytes), (1, 2));
        assert_eq!(copied.items[0].destination, "/home/me/assets/a.png");
        assert_eq!(copied.items[1].source, "b.png");
        let seen = machine.seen.borrow();
        assert_eq!(
            seen.started,
            Some(TransferRequest {
                direction: CopyDirection::Upload,
                parent: "/home/me/assets".into(),
                items: ["a.png", "b.png"]
                    .map(|name| TransferItem {
                        source: dir.path().join(name),
                        name: name.into(),
                    })
                    .into(),
                recursive: false,
                if_exists: IfExists::Refuse,
            })
        );
    }

    #[test]
    fn a_download_matches_patterns_on_the_machine_and_names_copies_locally() {
        let dir = TestDir::new("run-download");
        let mut machine = Machine::new(
            &[
                ("/var/log/a.log", PathKind::NotDirectory),
                ("/var/log/b.log", PathKind::NotDirectory),
                ("/var/log/old", PathKind::Directory),
            ],
            vec![Step::Send(Event::Finished)],
        );
        machine.listings.insert(
            "/var/log".into(),
            ["a.log", "b.log", ".c.log", "old"]
                .map(|name| Entry {
                    name: name.into(),
                    directory: name == "old",
                })
                .into(),
        );
        let (copied, ended) =
            copy(dir.path(), &[":/var/log/*.log", "."], &mut machine, None).unwrap();
        assert_eq!(ended, Ended::Settled);
        let started = machine.seen.borrow_mut().started.take().unwrap();
        assert_eq!(started.parent, dir.path());
        let names: Vec<_> = started.items.iter().map(|item| item.name.clone()).collect();
        assert_eq!(names, ["a.log", "b.log"]);
        assert_eq!(copied.items[1].source, "/var/log/b.log");
        assert_eq!(statuses(&copied), [CopyStatus::NotPlaced; 2]);

        // A folder on the machine without -r, a missing parent, and a Core without transfers
        // are refused before the transfer starts.
        let folder = copy(dir.path(), &[":/var/log/old", "."], &mut machine, None).unwrap_err();
        assert_eq!(folder.code, Code::InvalidArguments);
        let parent = copy(
            dir.path(),
            &[":/var/log/a.log", "none/x"],
            &mut machine,
            None,
        );
        assert_eq!(parent.unwrap_err().code, Code::ParentMissing);
        machine.available = Err(Failure::new(Code::Unsupported));
        let unsupported = copy(dir.path(), &[":/var/log/a.log", "."], &mut machine, None);
        assert_eq!(unsupported.unwrap_err().code, Code::Unsupported);
        assert!(machine.seen.borrow().started.is_none());
    }

    #[test]
    fn a_download_to_a_file_followed_by_slash_dot_is_refused_and_leaves_the_file() {
        let dir = TestDir::new("run-slash-dot");
        let report = dir.path().join("report");
        std::fs::write(&report, b"keep").unwrap();
        let mut machine = Machine::new(
            &[("/remote/new", PathKind::NotDirectory)],
            vec![Step::Send(Event::Finished)],
        );
        let refused = copy(
            dir.path(),
            &[":/remote/new", "report/."],
            &mut machine,
            None,
        );
        assert_eq!(refused.unwrap_err().code, Code::NotADirectory);
        assert!(machine.seen.borrow().started.is_none());
        assert_eq!(std::fs::read(&report).unwrap(), b"keep");
    }

    #[test]
    fn sigint_cancels_and_reports_what_settled() {
        let dir = TestDir::new("run-interrupt");
        files(&dir);
        let mut machine = Machine::new(
            &[("/srv", PathKind::Directory)],
            vec![
                settled(0, ItemStatus::Placed, 2),
                Step::Interrupt,
                Step::Send(Event::Failed(Failure::new(Code::Cancelled))),
            ],
        );
        let (copied, ended) =
            copy(dir.path(), &["a.png", "b.png", ":/srv"], &mut machine, None).unwrap();
        assert_eq!(ended, Ended::Interrupted);
        assert_eq!(
            statuses(&copied),
            [CopyStatus::Placed, CopyStatus::NotPlaced]
        );
        assert_eq!(machine.seen.borrow().calls, ["cancel"]);
    }

    #[test]
    fn sigint_while_files_are_placed_without_a_reply_is_unconfirmed() {
        let dir = TestDir::new("run-unconfirmed");
        files(&dir);
        for (phase, expected) in [
            (Phase::Transferring, Ended::Interrupted),
            (Phase::Verifying, Ended::Unconfirmed),
            (Phase::Finishing, Ended::Unconfirmed),
        ] {
            let mut machine = Machine::new(
                &[("/srv", PathKind::Directory)],
                vec![progress(phase), Step::Interrupt],
            );
            let (_, ended) = copy(dir.path(), &["a.png", ":/srv"], &mut machine, None).unwrap();
            assert_eq!(ended, expected, "{phase:?}");
            assert_eq!(machine.seen.borrow().calls, ["cancel"]);
        }
    }

    #[test]
    fn timeout_leaves_the_transfer_to_resume_and_only_timeout_bounds_the_copy() {
        let dir = TestDir::new("run-timeout");
        files(&dir);
        let mut machine = Machine::new(
            &[("/srv", PathKind::Directory)],
            vec![progress(Phase::Transferring)],
        );
        let timeout = Duration::from_millis(50);
        let (copied, ended) =
            copy(dir.path(), &["a.png", ":/srv"], &mut machine, Some(timeout)).unwrap();
        let Ended::TimedOut { elapsed } = ended else {
            panic!("{ended:?}");
        };
        assert!(elapsed >= timeout);
        assert_eq!(statuses(&copied), [CopyStatus::NotPlaced]);
        assert_eq!(machine.seen.borrow().calls, ["detach"]);

        let now = Instant::now();
        assert_eq!(
            deadlines(None, now),
            Deadlines {
                connect: now + CONNECT,
                copy: None,
            }
        );
    }
}
