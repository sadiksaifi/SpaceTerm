//! What a Pane shows about the uploads its drops started: one aggregate over every transfer the
//! Pane holds, and when the upload capsule appears and leaves. Time is always an input, so the
//! rules hold without a clock or a window.

use std::time::{Duration, Instant};

/// How long work runs before the capsule appears. Work that ends sooner never shows it.
pub(crate) const CAPSULE_SHOW_AFTER: Duration = Duration::from_millis(500);
/// How long the capsule stays once it appears, unless the person cancels.
pub(crate) const CAPSULE_MIN_VISIBLE: Duration = Duration::from_secs(1);
/// How long a capsule that showed says the uploads succeeded before it leaves, also when motion
/// is reduced and it leaves without a fade.
pub(crate) const CAPSULE_SUCCESS_HOLD: Duration = Duration::from_secs(1);
/// How long the capsule takes to fade out when motion is not reduced.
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
    Preparing,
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
    /// Dropped files and folders.
    pub(crate) items: u32,
    /// Dropped items whose files the Core placed.
    pub(crate) done_items: u32,
    /// The dropped item's name while the uploads carry exactly one.
    pub(crate) name: Option<String>,
    pub(crate) bytes_done: u64,
    pub(crate) bytes_total: u64,
    pub(crate) bytes_per_second: u64,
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
    Preparing,
    Sending,
    Failed(UploadFailure),
    Done,
}

#[derive(Clone, Debug)]
struct Upload {
    id: UploadId,
    items: u32,
    name: Option<String>,
    done_items: u32,
    bytes_done: u64,
    bytes_total: u64,
    bytes_per_second: u64,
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

    /// Records a transfer for the dropped items `names`, whose files hold `bytes_total` bytes
    /// when known. The capsule's clock starts with the first outstanding transfer.
    pub(crate) fn begin(
        &mut self,
        id: UploadId,
        names: Vec<String>,
        bytes_total: u64,
        now: Instant,
    ) {
        if !self.outstanding() {
            self.uploads.clear();
        }
        let items = u32::try_from(names.len()).unwrap_or(u32::MAX);
        self.uploads.push(Upload {
            id,
            items,
            name: (names.len() == 1)
                .then(|| names.into_iter().next())
                .flatten(),
            done_items: 0,
            bytes_done: 0,
            bytes_total,
            bytes_per_second: 0,
            phase: Phase::Preparing,
        });
        self.work_started(now);
    }

    /// Folds a progress report. A report after a failure or the end changes nothing.
    pub(crate) fn progress(
        &mut self,
        id: UploadId,
        bytes_done: u64,
        bytes_total: u64,
        bytes_per_second: u64,
    ) {
        if let Some(upload) = self.upload(id)
            && matches!(upload.phase, Phase::Preparing | Phase::Sending)
        {
            upload.phase = Phase::Sending;
            upload.bytes_total = bytes_total;
            upload.bytes_done = bytes_done.min(bytes_total);
            upload.bytes_per_second = bytes_per_second;
        }
    }

    /// The Core placed one dropped item.
    pub(crate) fn placed(&mut self, id: UploadId) {
        if let Some(upload) = self.upload(id) {
            upload.done_items = upload.done_items.saturating_add(1).min(upload.items);
        }
    }

    pub(crate) fn finished(&mut self, id: UploadId, now: Instant) {
        let Some(upload) = self.upload(id) else {
            return;
        };
        upload.phase = Phase::Done;
        upload.done_items = upload.items;
        upload.bytes_done = upload.bytes_total;
        upload.bytes_per_second = 0;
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
        upload.bytes_per_second = 0;
        if let Some(timer) = &mut self.timer {
            timer.failed(now);
        }
    }

    /// Try Again: every failed transfer prepares again. Returns the transfers to restart.
    pub(crate) fn retry(&mut self, now: Instant) -> Vec<UploadId> {
        let failed = self
            .uploads
            .iter_mut()
            .filter(|upload| matches!(upload.phase, Phase::Failed(_)))
            .map(|upload| {
                upload.phase = Phase::Preparing;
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
        let items = self
            .uploads
            .iter()
            .fold(0u32, |sum, upload| sum.saturating_add(upload.items));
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
                } else if phases().any(|phase| phase == Phase::Preparing) {
                    UploadState::Preparing
                } else {
                    UploadState::Done
                }
            });
        Some(UploadView {
            items,
            done_items: self
                .uploads
                .iter()
                .fold(0u32, |sum, upload| sum.saturating_add(upload.done_items)),
            name: match self.uploads.as_slice() {
                [upload] if items == 1 => upload.name.clone(),
                _ => None,
            },
            bytes_done: sum(|upload| upload.bytes_done),
            bytes_total: sum(|upload| upload.bytes_total),
            bytes_per_second: sum(|upload| upload.bytes_per_second),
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
    /// The capsule fades out from `since`.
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
/// - Once shown, it stays at least [`CAPSULE_MIN_VISIBLE`], and after success it says so for
///   [`CAPSULE_SUCCESS_HOLD`] before it fades.
/// - Cancel removes it at once.
/// - Work that starts again while it shows keeps it showing, with no new wait.
#[derive(Clone, Copy, Debug)]
pub(crate) struct CapsuleTimer {
    started: Instant,
    shown_at: Option<Instant>,
    activity: Activity,
    exit: Duration,
}

impl CapsuleTimer {
    /// Starts the clock at the drop. `exit` is the fade after the capsule's last moment.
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
            (Activity::Succeeded(at), Some(shown)) => {
                let leave = (shown + CAPSULE_MIN_VISIBLE).max(at + CAPSULE_SUCCESS_HOLD);
                if now < leave {
                    CapsuleVisibility::Visible
                } else if now < leave + self.exit {
                    CapsuleVisibility::Leaving { since: leave }
                } else {
                    CapsuleVisibility::Finished
                }
            }
        }
    }

    /// When [`Self::visibility`] next changes without another event.
    pub(crate) fn next_change(&self, now: Instant) -> Option<Instant> {
        match (self.visibility(now), self.activity, self.shown_at(now)) {
            (CapsuleVisibility::Hidden, ..) => Some(self.started + CAPSULE_SHOW_AFTER),
            (CapsuleVisibility::Visible, Activity::Succeeded(at), Some(shown)) => {
                Some((shown + CAPSULE_MIN_VISIBLE).max(at + CAPSULE_SUCCESS_HOLD))
            }
            (CapsuleVisibility::Leaving { since }, ..) => Some(since + self.exit),
            _ => None,
        }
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
                "success says so for 1 s, then it fades",
                &[(700, Succeed)],
                &[
                    (700, Visible),
                    (1_699, Visible),
                    (1_700, leaving(base, 1_700)),
                    (1_899, leaving(base, 1_700)),
                    (1_900, Finished),
                ],
            ),
            (
                "success after the minimum still says so for 1 s",
                &[(2_000, Succeed)],
                &[
                    (2_000, Visible),
                    (2_999, Visible),
                    (3_000, leaving(base, 3_000)),
                    (3_200, Finished),
                ],
            ),
            (
                "an unobserved show still shows the success",
                &[(1_200, Succeed)],
                &[(1_200, Visible), (2_200, leaving(base, 2_200))],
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
                "try again while shown stays shown",
                &[(100, Fail), (200, Work), (300, Succeed)],
                &[
                    (200, Visible),
                    (300, Visible),
                    (1_299, Visible),
                    (1_300, leaving(base, 1_300)),
                ],
            ),
            (
                "a second drop while hidden keeps the first clock",
                &[(300, Work)],
                &[(499, Hidden), (500, Visible)],
            ),
            (
                "a second drop while it fades shows it again",
                &[(700, Succeed), (1_800, Work)],
                &[
                    (1_799, leaving(base, 1_700)),
                    (1_800, Visible),
                    (9_000, Visible),
                ],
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
        assert_eq!(timer.next_change(at(700)), Some(at(1_700)));
        assert_eq!(timer.next_change(at(1_700)), Some(at(1_900)));
        assert_eq!(timer.next_change(at(1_900)), None);

        // Reduced motion leaves without a fade, but a long upload still says it succeeded.
        let mut reduced = CapsuleTimer::start(base, Duration::ZERO);
        reduced.succeeded(at(3_000));
        assert_eq!(reduced.visibility(at(3_000)), Visible);
        assert_eq!(reduced.next_change(at(3_000)), Some(at(4_000)));
        assert_eq!(reduced.visibility(at(4_000)), Finished);
    }

    #[test]
    fn concurrent_transfers_fold_into_one_view() {
        let base = Instant::now();
        let at = |ms: u64| base + Duration::from_millis(ms);
        let (first, second) = (UploadId(1), UploadId(2));
        let mut uploads = PaneUploads::new(EXIT);
        assert_eq!(uploads.view(), None);

        uploads.begin(first, vec!["hero.png".into()], 1_000, at(0));
        let view = uploads.view().unwrap();
        assert_eq!(
            (view.name.as_deref(), view.items, view.state),
            (Some("hero.png"), 1, UploadState::Preparing)
        );

        uploads.begin(second, vec!["a".into(), "b".into()], 3_000, at(100));
        uploads.progress(first, 500, 1_000, 10);
        uploads.progress(second, 1_500, 3_000, 20);
        uploads.placed(second);
        let view = uploads.view().unwrap();
        assert_eq!(
            view,
            UploadView {
                items: 3,
                done_items: 1,
                name: None,
                bytes_done: 2_000,
                bytes_total: 4_000,
                bytes_per_second: 30,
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
        uploads.finished(second, at(500));
        let view = uploads.view().unwrap();
        assert_eq!(
            (view.state, view.percent(), view.done_items),
            (UploadState::Done, 100, 3)
        );
        assert_eq!(uploads.visibility(at(1_499)), Visible);
        assert_eq!(uploads.visibility(at(1_700)), Finished);

        // A drop after everything finished starts a fresh batch without the finished uploads.
        uploads.begin(UploadId(3), vec!["c".into()], 10, at(2_000));
        let view = uploads.view().unwrap();
        assert_eq!((view.items, view.name.as_deref()), (1, Some("c")));
        assert_eq!(uploads.visibility(at(2_499)), Hidden);
        assert_eq!(uploads.cancel(), vec![UploadId(3)]);
        assert_eq!(uploads.visibility(at(2_499)), Finished);
        assert_eq!(uploads.view(), None);
    }
}
