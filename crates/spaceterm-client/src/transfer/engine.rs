//! What uploads and downloads share: the engine thread and its inbox, requests that survive a
//! lost link, backoff, stopping, and progress reporting.
use super::rate::Rate;
use super::route::{Answer, DataError, LinkFailure, TransferLink, TransferRoute};
use super::{
    Capabilities, EntryStatus, Error, ItemKind, Progress, Reply, Request, ResumePolicy, Transfer,
    TransferError, TransferEvent, TransferId, TransferPhase, TransferProgress, TransferSummary,
};
use crate::CoreError;
use crate::direct::DirectError;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Bytes read or written in one step.
pub(super) const CHUNK: usize = 256 * 1024;
/// The first wait before retrying a busy partial or route; each retry doubles it up to
/// [`MAX_BACKOFF`].
const FIRST_BACKOFF: Duration = Duration::from_millis(100);
const MAX_BACKOFF: Duration = Duration::from_secs(2);
/// How long a link that is busy with other requests gets before the engine retries.
const BUSY_PAUSE: Duration = Duration::from_millis(50);
/// How long the engine waits for SpaceTerm Core to confirm a `Cancel`.
const CANCEL_WAIT: Duration = Duration::from_secs(2);
/// How often progress is reported at most, apart from phase changes.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);

/// Whether SpaceTerm Core refused this device because it was unpaired. It is never let in again, so
/// trying again cannot help.
fn unpaired(error: &CoreError) -> bool {
    *error == CoreError::Direct(DirectError::Revoked)
}

/// How a caller stopped a transfer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Stop {
    Cancel,
    Detach,
}

/// The caller's stop request, shared with the engine thread and its workers.
pub(super) struct Control {
    state: AtomicU8,
    wake: Mutex<Option<Sender<Msg>>>,
}

const RUNNING: u8 = 0;
const CANCEL: u8 = 1;
const DETACH: u8 = 2;

impl Control {
    pub(super) fn stop(&self, stop: Stop) {
        let state = match stop {
            Stop::Cancel => CANCEL,
            Stop::Detach => DETACH,
        };
        if self
            .state
            .compare_exchange(RUNNING, state, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
            && let Some(wake) = self.wake.lock().unwrap_or_else(|e| e.into_inner()).take()
        {
            let _ = wake.send(Msg::Stopped);
        }
    }

    pub(super) fn stopped(&self) -> Option<Stop> {
        match self.state.load(Ordering::Acquire) {
            CANCEL => Some(Stop::Cancel),
            DETACH => Some(Stop::Detach),
            _ => None,
        }
    }
}

/// What reaches the engine thread.
pub(super) enum Msg {
    Reply {
        seq: u64,
        answer: Answer,
    },
    Progress(Progress),
    /// A worker of generation `generation` reports. Reports of an older generation are stale.
    Worker {
        generation: u64,
        event: WorkerEvent,
    },
    Stopped,
}

pub(super) enum WorkerEvent {
    /// Entry `entry` reached byte `position`: handed to a data stream for an upload, written
    /// locally for a download.
    Moved { entry: u32, position: u64 },
    /// An upload worker finished its data stream.
    Done,
    /// A data stream failed.
    Lost,
    /// A local file failed.
    Local(Error),
    /// A download worker holds the prefix of entry `entry` and awaits its data stream, so the
    /// engine may send the `Pull`.
    Ready { entry: u32 },
    /// A download worker finished reading one file.
    Pulled(Box<super::download::Pulled>),
}

/// Where the transfer's cancel stands with SpaceTerm Core.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cancel {
    /// Not sent, or refused by a busy link: it goes before the next request.
    Unsent,
    /// Sent as the request of this sequence number, without an answer yet.
    Sent(u64),
    /// Lost with its link: it goes again on the next one.
    Lost,
    /// SpaceTerm Core answered it, so it holds the cancel.
    Answered,
}

/// Why the engine stopped short of an outcome.
#[derive(Debug)]
pub(super) enum Halt {
    Failed(TransferError),
    Stopped(Stop),
}

impl From<TransferError> for Halt {
    fn from(error: TransferError) -> Self {
        Self::Failed(error)
    }
}

/// Starts the engine thread for one transfer.
pub(super) fn spawn<P: Send + 'static>(
    route: Arc<dyn TransferRoute>,
    policy: ResumePolicy,
    work: impl FnOnce(&mut Run<P>) -> Result<TransferSummary, Halt> + Send + 'static,
) -> Transfer<P> {
    let (events, receiver) = async_channel::unbounded();
    let (inbox, messages) = channel();
    let control = Arc::new(Control {
        state: AtomicU8::new(RUNNING),
        wake: Mutex::new(Some(inbox.clone())),
    });
    let mut run = Run {
        route,
        policy,
        inbox,
        messages,
        events: events.clone(),
        control: Arc::clone(&control),
        link: None,
        transfer: None,
        next_seq: 0,
        lost_since: None,
        deferred: VecDeque::new(),
        board: Board::default(),
        settling: false,
        cancel: Cancel::Unsent,
        cancels: Vec::new(),
        opening: None,
    };
    let spawned = std::thread::Builder::new()
        .name("spaceterm-transfer".into())
        .spawn(move || {
            let outcome = work(&mut run);
            run.settle(outcome);
        });
    if spawned.is_err() {
        let _ = events.try_send(TransferEvent::Failed(TransferError::Core(Error::Capacity)));
    }
    Transfer {
        events: receiver,
        control,
    }
}

/// Asks for [`Capabilities`] without a running transfer.
pub(super) fn capabilities(
    route: &dyn TransferRoute,
    deadline: Instant,
) -> Result<Capabilities, TransferError> {
    let link = route.connect(deadline).map_err(TransferError::Route)?;
    let (sender, receiver) = channel();
    link.request(
        Request::Capabilities,
        Box::new(move |answer| {
            let _ = sender.send(answer);
        }),
    );
    let remaining = deadline.saturating_duration_since(Instant::now());
    match receiver.recv_timeout(remaining) {
        Ok(Ok(Ok(Reply::Capabilities(capabilities)))) => Ok(capabilities),
        Ok(Ok(Ok(_))) => Err(TransferError::Core(Error::Unavailable)),
        Ok(Ok(Err(error))) => Err(core_error(error)),
        Ok(Err(LinkFailure::Unsupported)) => Err(TransferError::Unsupported),
        Ok(Err(LinkFailure::Lost | LinkFailure::Busy)) | Err(_) => Err(TransferError::Disconnected),
    }
}

/// A refusal as the caller sees it. An unsupported kind is the same as no support.
pub(super) fn core_error(error: Error) -> TransferError {
    match error {
        Error::Unsupported => TransferError::Unsupported,
        error => TransferError::Core(error),
    }
}

/// The engine thread's state.
pub(super) struct Run<P> {
    route: Arc<dyn TransferRoute>,
    pub(super) policy: ResumePolicy,
    inbox: Sender<Msg>,
    messages: Receiver<Msg>,
    events: async_channel::Sender<TransferEvent<P>>,
    pub(super) control: Arc<Control>,
    link: Option<Arc<dyn TransferLink>>,
    /// The transfer SpaceTerm Core knows, whose progress the link follows.
    pub(super) transfer: Option<TransferId>,
    next_seq: u64,
    /// When the link was first lost without a reply since.
    lost_since: Option<Instant>,
    /// Worker reports that arrived while a request waited.
    deferred: VecDeque<Msg>,
    pub(super) board: Board,
    /// A request whose answer settles what was placed waits: a cancel tells SpaceTerm Core at
    /// once but keeps waiting for that answer.
    settling: bool,
    /// Whether SpaceTerm Core holds the transfer's cancel. Until it answers, a request whose
    /// answer settles what was placed is not sent again.
    cancel: Cancel,
    /// The sequence numbers of the `Cancel` requests that await their answers.
    cancels: Vec<u64>,
    /// The `Upload` or `Download` whose answer the engine waits for, kept when a stop ends
    /// the wait, so the transfer it opens is still cancelled.
    opening: Option<u64>,
}

impl<P> Run<P> {
    pub(super) fn emit(&self, event: TransferEvent<P>) {
        let _ = self.events.try_send(event);
    }

    pub(super) fn sender(&self) -> Sender<Msg> {
        self.inbox.clone()
    }

    fn check(&self) -> Result<(), Halt> {
        match self.control.stopped() {
            Some(Stop::Cancel) if self.settling => Ok(()),
            Some(stop) => Err(Halt::Stopped(stop)),
            None => Ok(()),
        }
    }

    /// The live link, connecting within the policy's reconnect window if there is none.
    pub(super) fn link(&mut self) -> Result<Arc<dyn TransferLink>, Halt> {
        if let Some(link) = &self.link {
            return Ok(Arc::clone(link));
        }
        let since = *self.lost_since.get_or_insert_with(Instant::now);
        let deadline = since + self.policy.reconnect_for;
        let mut backoff = FIRST_BACKOFF;
        loop {
            self.check()?;
            match self.route.connect(deadline) {
                Ok(link) => {
                    if let Some(transfer) = self.transfer {
                        self.follow(&link, transfer);
                    }
                    self.link = Some(Arc::clone(&link));
                    return Ok(link);
                }
                Err(error) if Instant::now() >= deadline || unpaired(&error) => {
                    return Err(Halt::Failed(TransferError::Route(error)));
                }
                Err(_) => {
                    self.pause(backoff.min(deadline.saturating_duration_since(Instant::now())))?;
                    backoff = (backoff * 2).min(MAX_BACKOFF);
                }
            }
        }
    }

    /// Forgets a link that failed, so the next request reconnects. Fails once the link stayed
    /// down past the reconnect window.
    pub(super) fn lost(&mut self) -> Result<(), Halt> {
        if let Some(link) = self.link.take()
            && let Some(transfer) = self.transfer
        {
            link.unfollow(transfer);
        }
        if matches!(self.cancel, Cancel::Sent(_) | Cancel::Lost) {
            self.cancel = Cancel::Unsent;
        }
        let since = *self.lost_since.get_or_insert_with(Instant::now);
        if since.elapsed() >= self.policy.reconnect_for {
            return Err(Halt::Failed(TransferError::Disconnected));
        }
        Ok(())
    }

    /// SpaceTerm Core answered on the live link, so a later loss starts a new reconnect window.
    pub(super) fn alive(&mut self) {
        self.lost_since = None;
    }

    fn follow(&self, link: &Arc<dyn TransferLink>, transfer: TransferId) {
        let inbox = Mutex::new(self.inbox.clone());
        link.follow(
            transfer,
            Box::new(move |progress| {
                let _ = inbox
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .send(Msg::Progress(progress));
            }),
        );
    }

    /// Records the transfer SpaceTerm Core opened and follows its progress.
    pub(super) fn opened(&mut self, transfer: TransferId) {
        if let Some(link) = &self.link {
            if let Some(previous) = self.transfer {
                link.unfollow(previous);
            }
            self.follow(link, transfer);
        }
        self.transfer = Some(transfer);
    }

    /// Sends `request` on the live link and returns its sequence number. Its answer arrives as
    /// [`Msg::Reply`].
    pub(super) fn send(&mut self, request: Request) -> Result<u64, Halt> {
        let link = self.link()?;
        let seq = self.next_seq;
        self.next_seq += 1;
        let inbox = self.inbox.clone();
        link.request(
            request,
            Box::new(move |answer| {
                let _ = inbox.send(Msg::Reply { seq, answer });
            }),
        );
        Ok(seq)
    }

    /// Sends `request` until it is answered: through a busy link, across lost links within the
    /// reconnect window, and past [`Error::UploadInProgress`] within the policy. SpaceTerm
    /// Core's other refusals come back as they are.
    pub(super) fn call(&mut self, request: Request) -> Result<Result<Reply, Error>, Halt> {
        self.call_with(request, true)
            .map(|answer| answer.expect("a repeated request is answered"))
    }

    /// [`Self::call`] for a request that must not repeat once SpaceTerm Core may have applied
    /// it: `None` when the link was lost before its answer.
    pub(super) fn call_once(
        &mut self,
        request: Request,
    ) -> Result<Option<Result<Reply, Error>>, Halt> {
        self.call_with(request, false)
    }

    fn call_with(
        &mut self,
        request: Request,
        repeat: bool,
    ) -> Result<Option<Result<Reply, Error>>, Halt> {
        let mut busy = Backoff::new(self.policy.in_progress_for);
        loop {
            self.check()?;
            self.link()?;
            // A cancel goes before the request again, and SpaceTerm Core answers it first, so
            // a request that settles what was placed never repeats past a cancel it lost.
            if self.settling
                && self.control.stopped() == Some(Stop::Cancel)
                && self.transfer.is_some()
                && self.cancel != Cancel::Answered
            {
                if self.cancel == Cancel::Unsent {
                    self.send_cancel();
                }
                while matches!(self.cancel, Cancel::Sent(_)) {
                    if let Some(msg) = self.receive(None)? {
                        self.deferred.push_back(msg);
                    }
                }
                match self.cancel {
                    Cancel::Answered => {}
                    Cancel::Lost => {
                        self.lost()?;
                        continue;
                    }
                    Cancel::Unsent | Cancel::Sent(_) => {
                        self.pause(BUSY_PAUSE)?;
                        continue;
                    }
                }
            }
            let seq = self.send(request.clone())?;
            self.opening =
                matches!(request, Request::Upload(_) | Request::Download(_)).then_some(seq);
            let answer = self.wait(seq)?;
            self.opening = None;
            match answer {
                Ok(Err(Error::UploadInProgress)) => {
                    let pause = busy
                        .next()
                        .ok_or(Halt::Failed(TransferError::Core(Error::UploadInProgress)))?;
                    self.pause(pause)?;
                }
                Ok(result) => {
                    self.lost_since = None;
                    return Ok(Some(result));
                }
                Err(LinkFailure::Lost) => {
                    self.lost()?;
                    if !repeat {
                        return Ok(None);
                    }
                }
                Err(LinkFailure::Busy) => self.pause(BUSY_PAUSE)?,
                Err(LinkFailure::Unsupported) => {
                    return Err(Halt::Failed(TransferError::Unsupported));
                }
            }
        }
    }

    /// [`Self::call`] for a request whose answer settles what SpaceTerm Core placed, as a
    /// `Commit`: a cancel that arrives meanwhile is sent to SpaceTerm Core at once, and the
    /// answer is still awaited, so what was placed is reported. A detach still leaves.
    pub(super) fn call_settling(&mut self, request: Request) -> Result<Result<Reply, Error>, Halt> {
        self.check()?;
        self.settling = true;
        let answer = self.call(request);
        self.settling = false;
        answer
    }

    /// Tells SpaceTerm Core to cancel the transfer without waiting for its answer, which
    /// [`Self::receive`] takes.
    fn send_cancel(&mut self) {
        let (Some(transfer), Some(link)) = (self.transfer, self.link.clone()) else {
            return;
        };
        let seq = self.next_seq;
        self.next_seq += 1;
        let inbox = self.inbox.clone();
        link.request(
            Request::Cancel { transfer },
            Box::new(move |answer| {
                let _ = inbox.send(Msg::Reply { seq, answer });
            }),
        );
        self.cancels.push(seq);
        if self.cancel != Cancel::Answered {
            self.cancel = Cancel::Sent(seq);
        }
    }

    /// Waits for the answer to `seq`, handling progress and keeping worker reports and the
    /// answers to other requests, such as parallel pulls, for later.
    fn wait(&mut self, seq: u64) -> Result<Answer, Halt> {
        loop {
            match self.receive(None)? {
                Some(Msg::Reply {
                    seq: answered,
                    answer,
                }) if answered == seq => return Ok(answer),
                None => {}
                Some(msg) => self.deferred.push_back(msg),
            }
        }
    }

    /// The next message for the transfer's own loop: deferred worker reports first. Handles
    /// progress pushes, stops and the answers to cancels itself. `None` when `timeout` passed or
    /// a cancel was answered.
    pub(super) fn next(&mut self, timeout: Option<Duration>) -> Result<Option<Msg>, Halt> {
        if let Some(msg) = self.deferred.pop_front() {
            return Ok(Some(msg));
        }
        self.receive(timeout)
    }

    fn receive(&mut self, timeout: Option<Duration>) -> Result<Option<Msg>, Halt> {
        loop {
            self.check()?;
            let msg = match timeout {
                Some(timeout) => match self.messages.recv_timeout(timeout) {
                    Ok(msg) => msg,
                    Err(RecvTimeoutError::Timeout) => return Ok(None),
                    Err(RecvTimeoutError::Disconnected) => unreachable!("the run holds a sender"),
                },
                None => self.messages.recv().expect("the run holds a sender"),
            };
            match msg {
                Msg::Stopped => {
                    if self.settling
                        && self.control.stopped() == Some(Stop::Cancel)
                        && self.cancel == Cancel::Unsent
                    {
                        self.send_cancel();
                    }
                }
                Msg::Reply { seq, answer } if self.cancels.contains(&seq) => {
                    self.cancels.retain(|sent| *sent != seq);
                    match answer {
                        Ok(_) => self.cancel = Cancel::Answered,
                        Err(failure) if self.cancel == Cancel::Sent(seq) => {
                            self.cancel = match failure {
                                LinkFailure::Busy => Cancel::Unsent,
                                LinkFailure::Lost | LinkFailure::Unsupported => Cancel::Lost,
                            };
                        }
                        Err(_) => {}
                    }
                    return Ok(None);
                }
                Msg::Progress(progress) => {
                    if Some(progress.transfer) == self.transfer {
                        self.board.core_progress(&progress);
                        self.report(false);
                    }
                }
                msg => return Ok(Some(msg)),
            }
        }
    }

    /// Waits `duration` while handling progress and stops; keeps other messages for later.
    pub(super) fn pause(&mut self, duration: Duration) -> Result<(), Halt> {
        let until = Instant::now() + duration;
        loop {
            let remaining = until.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Ok(());
            }
            if let Some(msg) = self.receive(Some(remaining))? {
                self.deferred.push_back(msg);
            }
        }
    }

    /// Reports progress of the items that moved, at most every [`PROGRESS_INTERVAL`] unless
    /// `now` forces it.
    pub(super) fn report(&mut self, force: bool) {
        for progress in self.board.take(Instant::now(), force) {
            self.emit(TransferEvent::Progress(progress));
        }
    }

    pub(super) fn phase(&mut self, phase: TransferPhase) {
        if self.board.set_phase(phase) {
            self.report(true);
        }
    }

    /// Asks SpaceTerm Core to drop the transfer, waiting briefly. A finished download is
    /// released the same way.
    pub(super) fn cancel_on_core(&mut self) {
        let Some(transfer) = self.transfer else {
            return;
        };
        if self.cancel == Cancel::Answered {
            return;
        }
        self.release(transfer);
    }

    /// Asks SpaceTerm Core to drop `transfer`, for at most [`CANCEL_WAIT`]. A link that is
    /// down or ends meanwhile is opened again within that time, so a cancel during a reconnect
    /// still reaches SpaceTerm Core when the link returns soon. Otherwise its partial files
    /// wait for their sweep.
    fn release(&mut self, transfer: TransferId) {
        let deadline = Instant::now() + CANCEL_WAIT;
        let mut backoff = FIRST_BACKOFF;
        loop {
            let link = match self.link.clone() {
                Some(link) => link,
                None => match self.route.connect(deadline) {
                    Ok(link) => {
                        self.link = Some(Arc::clone(&link));
                        link
                    }
                    Err(error) => {
                        let left = deadline.saturating_duration_since(Instant::now());
                        if left.is_zero() || unpaired(&error) {
                            return;
                        }
                        std::thread::sleep(backoff.min(left));
                        backoff = (backoff * 2).min(MAX_BACKOFF);
                        continue;
                    }
                },
            };
            link.unfollow(transfer);
            let (sender, receiver) = channel();
            link.request(
                Request::Cancel { transfer },
                Box::new(move |answer| {
                    let _ = sender.send(answer);
                }),
            );
            let left = deadline.saturating_duration_since(Instant::now());
            match receiver.recv_timeout(left) {
                Ok(Err(LinkFailure::Lost)) => {
                    self.link = None;
                    std::thread::sleep(backoff.min(left));
                    backoff = (backoff * 2).min(MAX_BACKOFF);
                }
                Ok(Err(LinkFailure::Busy)) => {
                    std::thread::sleep(BUSY_PAUSE.min(left));
                }
                // An answer, a link without transfers, or no answer in time.
                Ok(Ok(_) | Err(LinkFailure::Unsupported)) | Err(_) => return,
            }
            if Instant::now() >= deadline {
                return;
            }
        }
    }

    /// The transfer that an `Upload` or `Download` a stop interrupted opened after all, when
    /// its answer arrives within [`CANCEL_WAIT`].
    fn late_opened(&mut self) -> Option<TransferId> {
        let seq = self.opening.take()?;
        let opened = |answer: Answer| match answer {
            Ok(Ok(Reply::Planned { transfer, .. } | Reply::Manifest { transfer, .. })) => {
                Some(transfer)
            }
            _ => None,
        };
        let mut deferred = std::mem::take(&mut self.deferred);
        if let Some(index) = deferred
            .iter()
            .position(|msg| matches!(msg, Msg::Reply { seq: answered, .. } if *answered == seq))
            && let Some(Msg::Reply { answer, .. }) = deferred.remove(index)
        {
            return opened(answer);
        }
        let deadline = Instant::now() + CANCEL_WAIT;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            match self.messages.recv_timeout(remaining) {
                Ok(Msg::Reply {
                    seq: answered,
                    answer,
                }) if answered == seq => return opened(answer),
                Ok(_) => {}
                Err(_) => return None,
            }
        }
    }

    fn settle(&mut self, outcome: Result<TransferSummary, Halt>) {
        if !matches!(outcome, Err(Halt::Stopped(Stop::Detach))) {
            self.report(true);
        }
        match outcome {
            Ok(summary) => self.emit(TransferEvent::Finished(summary)),
            Err(Halt::Failed(error)) => self.emit(TransferEvent::Failed(error)),
            Err(Halt::Stopped(Stop::Cancel)) => {
                let late = self.late_opened();
                self.cancel_on_core();
                if let Some(late) = late.filter(|late| Some(*late) != self.transfer) {
                    self.release(late);
                }
                self.emit(TransferEvent::Failed(TransferError::Cancelled));
            }
            Err(Halt::Stopped(Stop::Detach)) => {}
        }
        if let (Some(transfer), Some(link)) = (self.transfer, &self.link) {
            link.unfollow(transfer);
        }
        self.events.close();
    }
}

/// Waits that double up to [`MAX_BACKOFF`] until a window passes.
pub(super) struct Backoff {
    until: Option<Instant>,
    window: Duration,
    next: Duration,
}

impl Backoff {
    pub(super) fn new(window: Duration) -> Self {
        Self {
            until: None,
            window,
            next: FIRST_BACKOFF,
        }
    }

    /// The next wait, or `None` once the window, counted from the first call, passed.
    pub(super) fn next(&mut self) -> Option<Duration> {
        let until = *self
            .until
            .get_or_insert_with(|| Instant::now() + self.window);
        let remaining = until.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return None;
        }
        let wait = self.next.min(remaining);
        self.next = (self.next * 2).min(MAX_BACKOFF);
        Some(wait)
    }
}

/// Retries opening a data stream while the route reports it busy.
pub(super) fn retry_busy<T>(
    mut open: impl FnMut() -> Result<T, DataError>,
    window: Duration,
    stopped: impl Fn() -> bool,
) -> Result<T, DataError> {
    let mut backoff = Backoff::new(window);
    loop {
        match open() {
            Err(DataError::Busy) if !stopped() => {
                std::thread::sleep(backoff.next().ok_or(DataError::Busy)?);
            }
            result => return result,
        }
    }
}

/// Per-entry and per-item byte counts, and what was last reported.
#[derive(Debug)]
pub(super) struct Board {
    entries: Vec<Meter>,
    items: Vec<ItemMeter>,
    phase: TransferPhase,
    rate: Rate,
    last_report: Option<Instant>,
    /// Bytes hashed while preparing.
    hashed: u64,
}

impl Default for Board {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            items: Vec::new(),
            phase: TransferPhase::Preparing,
            rate: Rate::default(),
            last_report: None,
            hashed: 0,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Meter {
    item: u32,
    kind: ItemKind,
    size: u64,
    sent: u64,
    confirmed: u64,
}

#[derive(Debug, Default, Clone, Copy)]
struct ItemMeter {
    total: u64,
    hashed: u64,
    sent: u64,
    confirmed: u64,
    changed: bool,
}

impl Board {
    /// Starts counting `entries`: (item, kind, size) in manifest order.
    pub(super) fn start(&mut self, entries: impl IntoIterator<Item = (u32, ItemKind, u64)>) {
        self.entries = entries
            .into_iter()
            .map(|(item, kind, size)| Meter {
                item,
                kind,
                size,
                sent: 0,
                confirmed: 0,
            })
            .collect();
        let items = self
            .entries
            .iter()
            .map(|meter| meter.item as usize + 1)
            .max()
            .unwrap_or(0);
        self.items = vec![ItemMeter::default(); items];
        for meter in &self.entries {
            self.items[meter.item as usize].total += meter.size;
        }
        self.touch_all();
    }

    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }

    pub(super) fn size(&self, entry: u32) -> u64 {
        self.entries[entry as usize].size
    }

    pub(super) fn kind(&self, entry: u32) -> ItemKind {
        self.entries[entry as usize].kind
    }

    pub(super) fn item(&self, entry: u32) -> u32 {
        self.entries[entry as usize].item
    }

    /// `added` more bytes of entry `entry` were read for hashing.
    pub(super) fn hashed(&mut self, entry: u32, added: u64) {
        self.hashed += added;
        let item = &mut self.items[self.entries[entry as usize].item as usize];
        item.hashed += added;
        item.changed = true;
    }

    /// Entry `entry` was handed to or received from a data stream up to `position`.
    pub(super) fn sent(&mut self, entry: u32, position: u64) {
        self.set(entry, Some(position), None);
    }

    /// The receiving side holds `confirmed` bytes of entry `entry`. Never below what it
    /// confirmed before, unless `reset`.
    pub(super) fn confirmed(&mut self, entry: u32, confirmed: u64, reset: bool) {
        let meter = &self.entries[entry as usize];
        let confirmed = if reset {
            confirmed
        } else {
            confirmed.max(meter.confirmed)
        };
        let sent = if reset {
            confirmed
        } else {
            meter.sent.max(confirmed)
        };
        self.set(entry, Some(sent), Some(confirmed));
    }

    /// Every entry is done.
    pub(super) fn complete(&mut self) {
        for entry in 0..self.entries.len() as u32 {
            let size = self.entries[entry as usize].size;
            self.set(entry, Some(size), Some(size));
        }
    }

    fn set(&mut self, entry: u32, sent: Option<u64>, confirmed: Option<u64>) {
        let Some(meter) = self.entries.get_mut(entry as usize) else {
            return;
        };
        let item = &mut self.items[meter.item as usize];
        if let Some(sent) = sent {
            let sent = sent.min(meter.size);
            item.sent = item.sent - meter.sent + sent;
            meter.sent = sent;
        }
        if let Some(confirmed) = confirmed {
            let confirmed = confirmed.min(meter.size);
            item.confirmed = item.confirmed - meter.confirmed + confirmed;
            meter.confirmed = confirmed;
        }
        item.changed = true;
    }

    fn core_progress(&mut self, progress: &Progress) {
        for entry in &progress.entries {
            if (entry.entry as usize) < self.entries.len() {
                self.confirmed(entry.entry, entry.confirmed, false);
            }
            // SpaceTerm Core's phase moves the display forward, never back.
            let phase = match entry.phase {
                super::Phase::Receiving => TransferPhase::Receiving,
                super::Phase::Verifying => TransferPhase::Verifying,
                super::Phase::Finishing => TransferPhase::Finishing,
            };
            if phase > self.phase {
                self.set_phase(phase);
            }
        }
    }

    /// Moves to `phase`. Leaving [`TransferPhase::Preparing`] restarts the rate, which counted
    /// hashed bytes until then.
    pub(super) fn set_phase(&mut self, phase: TransferPhase) -> bool {
        if self.phase == phase {
            return false;
        }
        if self.phase == TransferPhase::Preparing {
            self.rate = Rate::default();
        }
        self.phase = phase;
        self.touch_all();
        true
    }

    fn touch_all(&mut self) {
        for item in &mut self.items {
            item.changed = true;
        }
    }

    fn take(&mut self, now: Instant, force: bool) -> Vec<TransferProgress> {
        if !force
            && self
                .last_report
                .is_some_and(|last| now.duration_since(last) < PROGRESS_INTERVAL)
        {
            return Vec::new();
        }
        let total = self.items.iter().map(|item| item.total).sum::<u64>();
        let done = match self.phase {
            TransferPhase::Preparing => self.hashed,
            _ => self.items.iter().map(|item| item.confirmed).sum(),
        };
        let rate = self.rate.update(now, done);
        let eta = self.rate.eta(total.saturating_sub(done));
        self.last_report = Some(now);
        let phase = self.phase;
        self.items
            .iter_mut()
            .enumerate()
            .filter_map(|(index, item)| std::mem::take(&mut item.changed).then_some((index, item)))
            .map(|(index, item)| TransferProgress {
                item: index as u32,
                sent: if phase == TransferPhase::Preparing {
                    item.hashed
                } else {
                    item.sent
                },
                confirmed: if phase == TransferPhase::Preparing {
                    0
                } else {
                    item.confirmed
                },
                item_total: item.total,
                transfer_done: done,
                transfer_total: total,
                rate,
                eta,
                phase,
            })
            .collect()
    }
}

/// The summary of `statuses`, one per entry the board counts.
pub(super) fn summary(board: &Board, statuses: &[EntryStatus]) -> TransferSummary {
    TransferSummary {
        entries: (0..board.len() as u32)
            .map(|entry| super::EntrySummary {
                item: board.item(entry),
                kind: board.kind(entry),
                bytes: board.size(entry),
                status: statuses
                    .get(entry as usize)
                    .copied()
                    .unwrap_or(EntryStatus::NotPlaced),
            })
            .collect(),
    }
}
