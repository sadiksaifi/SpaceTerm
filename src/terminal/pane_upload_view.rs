//! What a Pane shows about the uploads its drops started: one aggregate over every transfer the
//! Pane holds, and when the upload capsule appears and leaves. Time is always an input, so the
//! rules hold without a clock or a window.

use std::time::{Duration, Instant};

/// How long work runs before the capsule appears. Work that ends sooner never shows it.
pub(crate) const CAPSULE_SHOW_AFTER: Duration = Duration::from_millis(500);
/// How long the capsule takes to fade out after success when motion is not reduced.
pub(crate) const CAPSULE_EXIT: Duration = Duration::from_millis(200);

/// One transfer the Pane started, named by its owner.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct UploadId(pub(crate) u64);

/// Why an upload stopped, as far as the person can act on it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum UploadFailure {
    /// The Machine has too little free space (`insufficient_space`).
    InsufficientSpace,
    /// SpaceTerm Core may not write where the upload lands (`not_permitted`).
    NotPermitted,
    /// Another client is sending the same file now (`upload_in_progress`).
    InUse,
    /// The bytes failed verification again after one restart (`integrity_failed`).
    Damaged,
    /// A dropped file could not be read or changed while it was read.
    SourceUnreadable,
    /// The connection to SpaceTerm Core ended and did not come back in time.
    ConnectionLost,
    /// This Machine's SpaceTerm Core cannot receive files (`unsupported`).
    Unsupported,
    /// Any other refusal.
    Failed,
}

/// What the uploads are doing, as one state.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum UploadState {
    /// No bytes have moved yet: the files are being read or the Core is planning.
    Hashing,
    /// Bytes are moving.
    Running,
    /// At least one transfer stopped. Others may still run.
    Failed(UploadFailure),
    /// Every transfer placed its files.
    Done,
}

/// The aggregate of every upload a Pane holds.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct UploadView {
    pub(crate) bytes_done: u64,
    /// Every dropped file's bytes, or zero until the transfers know them.
    pub(crate) bytes_total: u64,
    pub(crate) state: UploadState,
}

impl UploadView {
    /// The share of bytes done, from zero to one. An upload with no bytes counts as done once it
    /// is done.
    pub(crate) fn fraction(&self) -> f64 {
        if self.bytes_total == 0 {
            return if self.state == UploadState::Done {
                1.0
            } else {
                0.0
            };
        }
        (self.bytes_done as f64 / self.bytes_total as f64).clamp(0.0, 1.0)
    }

    /// The share of bytes done as a whole percentage that reaches 100 only when it is done.
    pub(crate) fn percent(&self) -> u8 {
        let percent = (self.fraction() * 100.0).floor() as u8;
        if self.state == UploadState::Done {
            100
        } else {
            percent.min(99)
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Phase {
    Hashing,
    Sending,
    Failed(UploadFailure),
    Done,
}

#[derive(Clone, Debug)]
struct Upload {
    id: UploadId,
    bytes_done: u64,
    bytes_total: u64,
    phase: Phase,
}

/// Every upload one Pane holds, with the capsule's timing.
///
/// Several drops may run at once; they share one capsule. Work that begins while nothing is
/// outstanding starts a new batch, and the finished uploads of the previous batch leave the view.
#[derive(Debug)]
pub(crate) struct PaneUploads {
    uploads: Vec<Upload>,
    timer: Option<CapsuleTimer>,
    exit: Duration,
}

impl PaneUploads {
    /// `exit` is the capsule's fade: [`CAPSULE_EXIT`], or zero when motion is reduced.
    pub(crate) fn new(exit: Duration) -> Self {
        Self {
            uploads: Vec::new(),
            timer: None,
            exit,
        }
    }

    /// Records a transfer whose size is not known yet. The capsule's clock starts with the
    /// first outstanding transfer.
    pub(crate) fn begin(&mut self, id: UploadId, now: Instant) {
        if !self.outstanding() {
            self.uploads.clear();
        }
        self.uploads.push(Upload {
            id,
            bytes_done: 0,
            bytes_total: 0,
            phase: Phase::Hashing,
        });
        self.work_started(now);
    }

    /// Folds a report from while the files are hashed: the size is known, and no byte moved.
    pub(crate) fn hashing(&mut self, id: UploadId, bytes_total: u64) {
        if let Some(upload) = self.upload(id)
            && upload.phase == Phase::Hashing
        {
            upload.bytes_total = bytes_total;
        }
    }

    /// Folds a progress report. A report after a failure or the end changes nothing.
    pub(crate) fn progress(&mut self, id: UploadId, bytes_done: u64, bytes_total: u64) {
        if let Some(upload) = self.upload(id)
            && matches!(upload.phase, Phase::Hashing | Phase::Sending)
        {
            upload.phase = Phase::Sending;
            upload.bytes_total = bytes_total;
            upload.bytes_done = bytes_done.min(bytes_total);
        }
    }

    pub(crate) fn finished(&mut self, id: UploadId, now: Instant) {
        let Some(upload) = self.upload(id) else {
            return;
        };
        upload.phase = Phase::Done;
        upload.bytes_done = upload.bytes_total;
        if self
            .uploads
            .iter()
            .all(|upload| upload.phase == Phase::Done)
            && let Some(timer) = &mut self.timer
        {
            timer.succeeded(now);
        }
    }

    pub(crate) fn failed(&mut self, id: UploadId, failure: UploadFailure, now: Instant) {
        let Some(upload) = self.upload(id) else {
            return;
        };
        upload.phase = Phase::Failed(failure);
        if let Some(timer) = &mut self.timer {
            timer.failed(now);
        }
    }

    /// Try Again: every failed transfer hashes again. Returns the transfers to restart.
    pub(crate) fn retry(&mut self, now: Instant) -> Vec<UploadId> {
        let failed = self
            .uploads
            .iter_mut()
            .filter(|upload| matches!(upload.phase, Phase::Failed(_)))
            .map(|upload| {
                upload.phase = Phase::Hashing;
                upload.id
            })
            .collect::<Vec<_>>();
        if !failed.is_empty() {
            self.work_started(now);
        }
        failed
    }

    /// Cancel: the capsule leaves at once. Returns the transfers to cancel.
    pub(crate) fn cancel(&mut self) -> Vec<UploadId> {
        if let Some(timer) = &mut self.timer {
            timer.cancelled();
        }
        self.uploads
            .drain(..)
            .filter(|upload| upload.phase != Phase::Done)
            .map(|upload| upload.id)
            .collect()
    }

    /// Every transfer's aggregate, or `None` when the Pane holds no upload.
    pub(crate) fn view(&self) -> Option<UploadView> {
        if self.uploads.is_empty() {
            return None;
        }
        let sum = |field: fn(&Upload) -> u64| {
            self.uploads
                .iter()
                .fold(0u64, |sum, upload| sum.saturating_add(field(upload)))
        };
        let phases = || self.uploads.iter().map(|upload| upload.phase);
        let state = phases()
            .find_map(|phase| match phase {
                Phase::Failed(failure) => Some(UploadState::Failed(failure)),
                _ => None,
            })
            .unwrap_or_else(|| {
                if phases().any(|phase| phase == Phase::Sending) {
                    UploadState::Running
                } else if phases().any(|phase| phase == Phase::Hashing) {
                    UploadState::Hashing
                } else {
                    UploadState::Done
                }
            });
        Some(UploadView {
            bytes_done: sum(|upload| upload.bytes_done),
            bytes_total: sum(|upload| upload.bytes_total),
            state,
        })
    }

    /// Whether the capsule shows at `now`. The owner drops these uploads once it is
    /// [`CapsuleVisibility::Finished`].
    pub(crate) fn visibility(&self, now: Instant) -> CapsuleVisibility {
        self.timer
            .map_or(CapsuleVisibility::Finished, |timer| timer.visibility(now))
    }

    /// When [`Self::visibility`] next changes without another event, for the owner's wake-up.
    pub(crate) fn next_change(&self, now: Instant) -> Option<Instant> {
        self.timer.and_then(|timer| timer.next_change(now))
    }

    /// Whether every upload succeeded after the capsule showed, so the person who saw it start
    /// hears that it finished.
    pub(crate) fn finished_after_showing(&self) -> bool {
        self.timer
            .is_some_and(|timer| timer.finished_after_showing())
    }

    fn outstanding(&self) -> bool {
        self.uploads
            .iter()
            .any(|upload| upload.phase != Phase::Done)
    }

    fn upload(&mut self, id: UploadId) -> Option<&mut Upload> {
        self.uploads.iter_mut().find(|upload| upload.id == id)
    }

    fn work_started(&mut self, now: Instant) {
        match &mut self.timer {
            Some(timer) => timer.work_started(now),
            None => self.timer = Some(CapsuleTimer::start(now, self.exit)),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Activity {
    Running,
    Failed,
    Succeeded(Instant),
    Cancelled,
}

/// Whether the upload capsule shows.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CapsuleVisibility {
    /// The work has not run long enough to show.
    Hidden,
    Visible,
    /// The uploads succeeded at `since`, and the capsule fades out from then.
    Leaving {
        since: Instant,
    },
    /// Nothing remains to show.
    Finished,
}

/// When the upload capsule appears and leaves.
///
/// - The clock starts at the drop, so reading the files counts.
/// - Work still running [`CAPSULE_SHOW_AFTER`] after the drop shows the capsule.
/// - A failure shows it at once, so Try Again is reachable.
/// - Success and Cancel remove it at once. After success it fades unless motion is reduced.
/// - Work that starts again while it shows keeps it showing, with no new wait.
#[derive(Clone, Copy, Debug)]
pub(crate) struct CapsuleTimer {
    started: Instant,
    shown_at: Option<Instant>,
    activity: Activity,
    exit: Duration,
}

impl CapsuleTimer {
    /// Starts the clock at the drop. `exit` is the fade after success.
    pub(crate) fn start(dropped_at: Instant, exit: Duration) -> Self {
        Self {
            started: dropped_at,
            shown_at: None,
            activity: Activity::Running,
            exit,
        }
    }

    /// New or restarted work: a drop, or Try Again.
    pub(crate) fn work_started(&mut self, now: Instant) {
        self.settle(now);
        if self.visibility(now) == CapsuleVisibility::Finished {
            self.started = now;
            self.shown_at = None;
        }
        self.activity = Activity::Running;
    }

    pub(crate) fn failed(&mut self, now: Instant) {
        self.settle(now);
        self.shown_at.get_or_insert(now);
        self.activity = Activity::Failed;
    }

    pub(crate) fn succeeded(&mut self, now: Instant) {
        self.settle(now);
        self.activity = Activity::Succeeded(now);
    }

    pub(crate) fn cancelled(&mut self) {
        self.activity = Activity::Cancelled;
    }

    pub(crate) fn visibility(&self, now: Instant) -> CapsuleVisibility {
        match (self.activity, self.shown_at(now)) {
            (Activity::Cancelled, _) | (Activity::Succeeded(_), None) => {
                CapsuleVisibility::Finished
            }
            (Activity::Running, None) => CapsuleVisibility::Hidden,
            (Activity::Running | Activity::Failed, _) => CapsuleVisibility::Visible,
            (Activity::Succeeded(at), Some(_)) if now < at + self.exit => {
                CapsuleVisibility::Leaving { since: at }
            }
            (Activity::Succeeded(_), Some(_)) => CapsuleVisibility::Finished,
        }
    }

    /// When [`Self::visibility`] next changes without another event.
    pub(crate) fn next_change(&self, now: Instant) -> Option<Instant> {
        match self.visibility(now) {
            CapsuleVisibility::Hidden => Some(self.started + CAPSULE_SHOW_AFTER),
            CapsuleVisibility::Leaving { since } => Some(since + self.exit),
            CapsuleVisibility::Visible | CapsuleVisibility::Finished => None,
        }
    }

    fn finished_after_showing(&self) -> bool {
        matches!(self.activity, Activity::Succeeded(_)) && self.shown_at.is_some()
    }

    /// When the capsule appeared, or when it would have by `now` had anyone looked.
    fn shown_at(&self, now: Instant) -> Option<Instant> {
        self.shown_at.or_else(|| {
            let due = self.started + CAPSULE_SHOW_AFTER;
            (self.activity == Activity::Running && now >= due).then_some(due)
        })
    }

    fn settle(&mut self, now: Instant) {
        self.shown_at = self.shown_at(now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXIT: Duration = Duration::from_millis(200);

    #[derive(Clone, Copy, Debug)]
    enum Event {
        Work,
        Fail,
        Succeed,
        Cancel,
    }

    /// A name, the events after the drop, and the visibility each read expects.
    type Case<'a> = (&'a str, &'a [(u64, Event)], &'a [(u64, CapsuleVisibility)]);

    use CapsuleVisibility::{Finished, Hidden, Visible};
    use Event::{Cancel, Fail, Succeed, Work};

    fn leaving(base: Instant, ms: u64) -> CapsuleVisibility {
        CapsuleVisibility::Leaving {
            since: base + Duration::from_millis(ms),
        }
    }

    #[test]
    fn the_capsule_follows_the_timing_rules() {
        let base = Instant::now();
        let at = |ms: u64| base + Duration::from_millis(ms);
        // Each case drops at 0 ms. Before each read, the events due by then apply.
        let cases: &[Case] = &[
            (
                "fast work never shows",
                &[(300, Succeed)],
                &[(0, Hidden), (300, Finished), (600, Finished)],
            ),
            (
                "running work shows at 500 ms",
                &[],
                &[(499, Hidden), (500, Visible), (5_000, Visible)],
            ),
            (
                "success fades out at once, however briefly it showed",
                &[(700, Succeed)],
                &[
                    (699, Visible),
                    (700, leaving(base, 700)),
                    (899, leaving(base, 700)),
                    (900, Finished),
                ],
            ),
            (
                "an unobserved show still fades out",
                &[(1_200, Succeed)],
                &[(1_200, leaving(base, 1_200)), (1_400, Finished)],
            ),
            (
                "failure shows at once and stays",
                &[(100, Fail)],
                &[(100, Visible), (60_000, Visible)],
            ),
            (
                "cancel removes it at once",
                &[(700, Cancel)],
                &[(600, Visible), (700, Finished)],
            ),
            (
                "cancel before showing never shows",
                &[(200, Cancel)],
                &[(200, Finished), (600, Finished)],
            ),
            (
                "try again while shown stays shown until success",
                &[(100, Fail), (200, Work), (300, Succeed)],
                &[(200, Visible), (299, Visible), (300, leaving(base, 300))],
            ),
            (
                "a second drop while hidden keeps the first clock",
                &[(300, Work)],
                &[(499, Hidden), (500, Visible)],
            ),
            (
                "a second drop while it fades shows it again",
                &[(700, Succeed), (800, Work)],
                &[(799, leaving(base, 700)), (800, Visible), (9_000, Visible)],
            ),
            (
                "a drop after it finished starts a new clock",
                &[(100, Succeed), (1_000, Work)],
                &[(1_499, Hidden), (1_500, Visible)],
            ),
        ];
        for (name, events, reads) in cases {
            let mut timer = CapsuleTimer::start(base, EXIT);
            let mut pending = events.iter().peekable();
            for (ms, expected) in *reads {
                while let Some((event_ms, event)) = pending.next_if(|(event_ms, _)| event_ms <= ms)
                {
                    let now = at(*event_ms);
                    match event {
                        Work => timer.work_started(now),
                        Fail => timer.failed(now),
                        Succeed => timer.succeeded(now),
                        Cancel => timer.cancelled(),
                    }
                }
                assert_eq!(timer.visibility(at(*ms)), *expected, "{name} at {ms} ms");
            }
        }
    }

    #[test]
    fn the_next_change_names_each_timed_transition() {
        let base = Instant::now();
        let at = |ms: u64| base + Duration::from_millis(ms);
        let mut timer = CapsuleTimer::start(base, EXIT);
        assert_eq!(timer.next_change(at(100)), Some(at(500)));
        assert_eq!(timer.next_change(at(600)), None);
        timer.succeeded(at(700));
        assert_eq!(timer.next_change(at(700)), Some(at(900)));
        assert_eq!(timer.next_change(at(900)), None);

        // Reduced motion removes it the moment the uploads succeed.
        let mut reduced = CapsuleTimer::start(base, Duration::ZERO);
        assert_eq!(reduced.visibility(at(2_999)), Visible);
        reduced.succeeded(at(3_000));
        assert_eq!(reduced.visibility(at(3_000)), Finished);
        assert_eq!(reduced.next_change(at(3_000)), None);
    }

    #[test]
    fn concurrent_transfers_fold_into_one_view() {
        let base = Instant::now();
        let at = |ms: u64| base + Duration::from_millis(ms);
        let (first, second) = (UploadId(1), UploadId(2));
        let mut uploads = PaneUploads::new(EXIT);
        assert_eq!(uploads.view(), None);

        uploads.begin(first, at(0));
        uploads.hashing(first, 1_000);
        let view = uploads.view().unwrap();
        assert_eq!(
            (view.bytes_total, view.state),
            (1_000, UploadState::Hashing)
        );

        uploads.begin(second, at(100));
        uploads.progress(first, 500, 1_000);
        uploads.progress(second, 1_500, 3_000);
        let view = uploads.view().unwrap();
        assert_eq!(
            view,
            UploadView {
                bytes_done: 2_000,
                bytes_total: 4_000,
                state: UploadState::Running,
            }
        );
        assert_eq!(view.percent(), 50);
        assert_eq!(uploads.visibility(at(499)), Hidden);

        uploads.failed(second, UploadFailure::InsufficientSpace, at(200));
        assert_eq!(
            uploads.view().unwrap().state,
            UploadState::Failed(UploadFailure::InsufficientSpace)
        );
        assert_eq!(uploads.visibility(at(200)), Visible);
        assert_eq!(uploads.retry(at(300)), vec![second]);
        assert_eq!(uploads.view().unwrap().state, UploadState::Running);

        uploads.finished(first, at(400));
        assert!(!uploads.finished_after_showing());
        uploads.finished(second, at(500));
        let view = uploads.view().unwrap();
        assert_eq!((view.state, view.percent()), (UploadState::Done, 100));
        assert!(uploads.finished_after_showing());
        assert_eq!(uploads.visibility(at(500)), leaving(base, 500));
        assert_eq!(uploads.visibility(at(700)), Finished);

        // A drop after everything finished starts a fresh batch without the finished uploads.
        uploads.begin(UploadId(3), at(2_000));
        assert_eq!(uploads.view().unwrap().bytes_total, 0);
        assert!(!uploads.finished_after_showing());
        assert_eq!(uploads.visibility(at(2_499)), Hidden);
        assert_eq!(uploads.cancel(), vec![UploadId(3)]);
        assert_eq!(uploads.visibility(at(2_499)), Finished);
        assert_eq!(uploads.view(), None);
    }

    #[test]
    fn work_that_never_showed_finishes_without_saying_so() {
        let base = Instant::now();
        let mut uploads = PaneUploads::new(EXIT);
        uploads.begin(UploadId(1), base);
        uploads.finished(UploadId(1), base + Duration::from_millis(300));
        assert!(!uploads.finished_after_showing());
    }
}
