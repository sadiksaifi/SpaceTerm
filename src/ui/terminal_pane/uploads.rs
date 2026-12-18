//! A remote Pane's drop uploads: the transfers a file drop starts, what they report to the
//! upload capsule, and the paste of the staged paths once an upload is placed.
//!
//! - Each drop becomes one transfer, or one per group of items whose names differ. A Pane may
//!   run several at once, and the capsule shows them as one.
//! - The capsule's Cancel cancels every transfer, which discards its partial files. Try Again
//!   starts each failed transfer over, and SpaceTerm Core continues the files it already holds.
//! - Once every transfer of a drop placed its items, the drop pastes all its staged paths,
//!   quoted, in drop order and separated by spaces, into the Terminal Session its files were
//!   dropped on, once the Pane has Terminal Input Focus. While one of them failed, nothing is
//!   pasted until Try Again places it. A Terminal Session that ended since takes nothing.
//! - Closing the Pane cancels its transfers.
use super::{PasteRetry, PasteTaken, PasteWait, StatusIntent, TerminalPane};
use crate::terminal::pane_upload::{self, RemoteUploads};
use crate::terminal::pane_upload_view::{CAPSULE_EXIT, CapsuleVisibility, PaneUploads, UploadId};
use crate::terminal::paste::PastePayload;
use gpui::{Context, ExternalPaths, Task, Window};
use spaceterm_client::transfer::{MachinePath, Transfer, TransferEvent, TransferPhase};
use spaceterm_ui::ControlMotion;
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// The server Terminal Session a drop was made on, as the screen the Pane drew named it. The
/// connection admits its paste only while attached to that Session, through whichever route.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct PasteTarget([u8; 32]);

/// How long a drop waits before asking again behind a confirmation held for another window or
/// device, of whose answer this one hears nothing.
const ELSEWHERE_RETRY: Duration = Duration::from_secs(2);

/// The warning a drop of too many items shows in place of the upload capsule.
const DROP_LIMIT: &str = "Drop up to 256 files at a time.";
/// How long assistive technology may take to announce that the uploads finished.
const UPLOAD_FINISHED_ANNOUNCEMENT: Duration = Duration::from_secs(3);

/// One transfer a drop started.
pub(super) struct UploadTransfer {
    id: UploadId,
    /// The drop the transfer belongs to, named by its first transfer.
    drop: UploadId,
    /// The place of each of `paths` among the drop's items.
    places: Vec<usize>,
    /// The transfer placed every item and waits for the rest of its drop.
    pub(super) finished: bool,
    /// The dropped items, kept so Try Again can send them again.
    paths: Vec<PathBuf>,
    /// The Terminal Session the items were dropped on.
    session: PasteTarget,
    /// Counts the transfer's starts, so a late event of an earlier one changes nothing.
    attempt: u64,
    transfer: Transfer<MachinePath>,
    /// Where each item landed, by its place in `paths`.
    staged: Vec<Option<MachinePath>>,
    _events: Task<()>,
}

impl Drop for UploadTransfer {
    /// A transfer nobody follows any more would hold its place among the client's open
    /// transfers on SpaceTerm Core. Cancelling one that already ended changes nothing.
    fn drop(&mut self) {
        self.transfer.cancel();
    }
}

impl TerminalPane {
    pub(super) fn upload_dropped_files(
        &mut self,
        paths: &ExternalPaths,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.upload_dropped_file_paths(paths.paths(), window, cx);
    }

    /// Uploads the dropped `paths` to this Pane's Upload Staging on its Machine.
    pub(super) fn upload_dropped_file_paths(
        &mut self,
        paths: &[PathBuf],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if paths.is_empty() || !self.interactive_input_available() {
            return;
        }
        let Some(remote) = self.terminal_session.session_factory.remote_uploads() else {
            return;
        };
        if paths.len() > crate::terminal::native_services::file_insertion::MAX_FILE_ITEMS {
            self.status = Some(DROP_LIMIT.to_owned());
            self.status_intent = StatusIntent::Warning;
            cx.notify();
            return;
        }
        // The warning would hide the capsule of this drop and its Cancel.
        if self.status.as_deref() == Some(DROP_LIMIT) {
            self.status = None;
        }
        self.upload_finished_announcement = None;
        let now = Instant::now();
        let exit = if cx.try_global::<ControlMotion>() == Some(&ControlMotion::Reduced) {
            Duration::ZERO
        } else {
            CAPSULE_EXIT
        };
        // A drop is for the shell the person saw. With no server Session drawn, it has none.
        let Some(session) = self.paste_target() else {
            return;
        };
        let drop = UploadId(self.next_upload);
        for places in pane_upload::batches(paths) {
            let batch: Vec<PathBuf> = places.iter().map(|&place| paths[place].clone()).collect();
            let id = UploadId(self.next_upload);
            self.next_upload += 1;
            self.uploads
                .get_or_insert_with(|| PaneUploads::new(exit))
                .begin(id, now);
            let (transfer, events) = self.start_upload(&remote, id, 0, &batch, cx);
            self.upload_transfers.push(UploadTransfer {
                id,
                drop,
                places,
                finished: false,
                staged: vec![None; batch.len()],
                paths: batch,
                session,
                attempt: 0,
                transfer,
                _events: events,
            });
        }
        // The drop gives the Pane focus, as a local drop does, so the paste finds it.
        window.activate_window();
        self.request_focus(window, cx);
        self.uploads_changed(cx);
    }

    /// Starts the transfer of `paths` and follows its events as attempt `attempt` of `id`.
    fn start_upload(
        &self,
        remote: &RemoteUploads,
        id: UploadId,
        attempt: u64,
        paths: &[PathBuf],
        cx: &mut Context<Self>,
    ) -> (Transfer<MachinePath>, Task<()>) {
        let transfer = remote.start(paths);
        let events = transfer.events().clone();
        let task = cx.spawn(async move |this, cx| {
            while let Ok(event) = events.recv().await {
                let followed = this.update(cx, |pane, cx| {
                    pane.upload_event(id, attempt, event, cx);
                });
                if followed.is_err() {
                    return;
                }
            }
        });
        (transfer, task)
    }

    fn upload_event(
        &mut self,
        id: UploadId,
        attempt: u64,
        event: TransferEvent<MachinePath>,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self
            .upload_transfers
            .iter()
            .position(|upload| upload.id == id && upload.attempt == attempt)
        else {
            return;
        };
        let Some(uploads) = &mut self.uploads else {
            return;
        };
        let now = Instant::now();
        match event {
            // While the files are hashed, the size is known and no byte has moved yet.
            TransferEvent::Progress(progress) if progress.phase == TransferPhase::Preparing => {
                uploads.hashing(id, progress.transfer_total);
            }
            TransferEvent::Progress(progress) => {
                uploads.progress(id, progress.transfer_done, progress.transfer_total);
            }
            TransferEvent::Placed { item, path } => {
                if let Some(staged) = self.upload_transfers[index].staged.get_mut(item as usize) {
                    *staged = Some(path);
                }
            }
            TransferEvent::Finished(summary) => match pane_upload::entry_failure(&summary) {
                Some(failure) => uploads.failed(id, failure, now),
                None => {
                    uploads.finished(id, now);
                    self.upload_transfers[index].finished = true;
                    let drop = self.upload_transfers[index].drop;
                    self.paste_drop(drop, cx);
                }
            },
            TransferEvent::Failed(error) => match pane_upload::failure(error) {
                Some(failure) => uploads.failed(id, failure, now),
                // The person cancelled it, and its capsule is gone already.
                None => drop(self.upload_transfers.remove(index)),
            },
        }
        self.uploads_changed(cx);
    }

    /// Queues the staged paths of the drop `drop` for the Terminal Session its files were
    /// dropped on, in drop order, once every transfer of the drop finished.
    fn paste_drop(&mut self, drop: UploadId, cx: &mut Context<Self>) {
        if self
            .upload_transfers
            .iter()
            .any(|upload| upload.drop == drop && !upload.finished)
        {
            return;
        }
        let (placed, kept) = std::mem::take(&mut self.upload_transfers)
            .into_iter()
            .partition::<Vec<_>, _>(|upload| upload.drop == drop);
        self.upload_transfers = kept;
        let Some(session) = placed.first().map(|upload| upload.session) else {
            return;
        };
        let mut staged = placed
            .iter()
            .flat_map(|upload| upload.places.iter().zip(&upload.staged))
            .collect::<Vec<_>>();
        staged.sort_by_key(|(place, _)| **place);
        let paths = staged
            .into_iter()
            .map(|(_, staged)| {
                staged
                    .as_ref()
                    .and_then(|path| std::str::from_utf8(&path.0).ok())
            })
            .collect::<Option<Vec<_>>>();
        match paths
            .ok_or("Couldn\u{2019}t paste these paths.")
            .and_then(|paths| PastePayload::remote_paths(&paths))
        {
            Ok(paste) => {
                // They go on the next redraw, after the Pane reads its focus.
                self.pending_upload_pastes.push((paste, session));
                cx.notify();
            }
            Err(message) => {
                self.status = Some(message.to_owned());
                self.status_intent = StatusIntent::Warning;
            }
        }
    }

    /// Pastes the staged paths that wait, now that the Pane has Terminal Input Focus. Paths
    /// dropped on a Terminal Session that ended since are discarded. The Terminal Session
    /// takes one paste request at a time, so the drops paste in turn, and each stays queued
    /// until it is taken.
    /// Sends the next staged paths. Called only right after the Pane read its focus from the
    /// window, on a redraw or a surface refresh, so a Modal that opened since is never missed;
    /// everything else that lets paths go asks for a redraw instead.
    pub(super) fn flush_upload_pastes(&mut self, cx: &mut Context<Self>) {
        // A wait ends with the paths that waited.
        if self.pending_upload_pastes.is_empty() {
            self.upload_paste_blocked = false;
        }
        if self.upload_paste_in_flight
            || self.upload_paste_blocked
            || !self.terminal_input_focus
            || !self.interactive_input_available()
        {
            return;
        }
        if self.pending_upload_pastes.is_empty() {
            return;
        }
        let (paste, session) = self.pending_upload_pastes.remove(0);
        self.upload_paste_in_flight = true;
        self.request_paste_text_then(
            paste.clone(),
            Some(session.0),
            PasteRetry::Later,
            cx,
            move |pane, taken, cx| {
                pane.upload_paste_in_flight = false;
                match taken {
                    // The next paths go on the Pane's next redraw, which first reads where focus
                    // is and whether a Modal holds the window.
                    PasteTaken::Taken | PasteTaken::Never => cx.notify(),
                    PasteTaken::Later(wait) => {
                        pane.pending_upload_pastes.insert(0, (paste, session));
                        pane.wait_for(wait, cx);
                    }
                }
            },
        );
    }

    /// Holds the staged paths refused for now until what they wait for happens, so they never
    /// ask again on every redraw. Focus returning wakes every wait.
    fn wait_for(&mut self, wait: PasteWait, cx: &mut Context<Self>) {
        match wait {
            PasteWait::Nothing => cx.notify(),
            PasteWait::Focus => self.upload_paste_blocked = true,
            PasteWait::ConfirmationElsewhere => {
                self.upload_paste_blocked = true;
                self._upload_paste_settle = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(ELSEWHERE_RETRY).await;
                    let _ = this.update(cx, |pane, cx| pane.wake_on_next_redraw(cx));
                }));
            }
            PasteWait::EarlierPaste => {
                self.upload_paste_blocked = true;
                let Some(session) = &self.terminal_session.session else {
                    return;
                };
                let settled = session.paste_settled();
                self._upload_paste_settle = Some(cx.spawn(async move |this, cx| {
                    let _ = settled.recv().await;
                    let _ = this.update(cx, |pane, cx| pane.wake_on_next_redraw(cx));
                }));
            }
        }
    }

    /// Lets staged paths refused for now ask again on the next redraw. An asynchronous wake
    /// never sends them itself: a Modal may have opened since the Pane last read its focus.
    fn wake_on_next_redraw(&mut self, cx: &mut Context<Self>) {
        self.upload_paste_blocked = false;
        cx.notify();
    }

    /// Lets staged paths refused for now ask again, since what held them back may have changed.
    /// Only for a caller that has just read the Pane's focus.
    pub(super) fn wake_upload_pastes(&mut self, cx: &mut Context<Self>) {
        self.upload_paste_blocked = false;
        self.flush_upload_pastes(cx);
    }

    /// The Terminal Session a drop pastes into: the one the frame the Pane last drew names.
    /// A newer Screen it has yet to draw, or failed to, may already be of another Session.
    fn paste_target(&self) -> Option<PasteTarget> {
        self.last_valid_screen.terminal_session.map(PasteTarget)
    }

    /// Redraws the capsule, forgets uploads with nothing left to show, and wakes the Pane when
    /// the capsule is next due to appear or leave. Uploads that succeeded after the capsule
    /// showed are announced as finished, with nothing shown.
    fn uploads_changed(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        self._upload_wake = None;
        if let Some(uploads) = &self.uploads {
            if uploads.finished_after_showing() && self.upload_finished_announcement.is_none() {
                self.upload_finished_announcement = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(UPLOAD_FINISHED_ANNOUNCEMENT)
                        .await;
                    let _ = this.update(cx, |pane, cx| {
                        pane.upload_finished_announcement = None;
                        cx.notify();
                    });
                }));
            }
            if uploads.visibility(now) == CapsuleVisibility::Finished {
                self.uploads = None;
            } else if let Some(at) = uploads.next_change(now) {
                let wait = at.saturating_duration_since(now);
                self._upload_wake = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(wait).await;
                    let _ = this.update(cx, |pane, cx| pane.uploads_changed(cx));
                }));
            }
        }
        cx.notify();
    }

    /// Cancel in the upload capsule: it leaves at once, and every transfer is cancelled. A
    /// finished transfer whose drop had not finished pastes nothing.
    pub(super) fn cancel_uploads(&mut self, cx: &mut Context<Self>) {
        if let Some(uploads) = &mut self.uploads {
            uploads.cancel();
        }
        // Dropping a transfer cancels it.
        self.upload_transfers.clear();
        self.uploads = None;
        self._upload_wake = None;
        self.upload_finished_announcement = None;
        cx.notify();
    }

    /// Try Again in the upload capsule: the failed uploads start over, and it stays.
    pub(super) fn retry_uploads(&mut self, cx: &mut Context<Self>) {
        let Some(uploads) = &mut self.uploads else {
            return;
        };
        let restarted = uploads.retry(Instant::now());
        match self.terminal_session.session_factory.remote_uploads() {
            Some(remote) => {
                for id in restarted {
                    let Some(index) = self
                        .upload_transfers
                        .iter()
                        .position(|upload| upload.id == id)
                    else {
                        continue;
                    };
                    let attempt = self.upload_transfers[index].attempt + 1;
                    let paths = self.upload_transfers[index].paths.clone();
                    let (transfer, events) = self.start_upload(&remote, id, attempt, &paths, cx);
                    let upload = &mut self.upload_transfers[index];
                    upload.attempt = attempt;
                    upload.staged = vec![None; paths.len()];
                    // The transfer that failed ended, so dropping it cancels nothing.
                    upload.transfer = transfer;
                    upload._events = events;
                }
            }
            // The Machine's SpaceTerm Core takes no Transfers any more.
            None => {
                if let Some(uploads) = &mut self.uploads {
                    let now = Instant::now();
                    for id in restarted {
                        uploads.failed(
                            id,
                            crate::terminal::pane_upload_view::UploadFailure::Unsupported,
                            now,
                        );
                    }
                }
            }
        }
        self.uploads_changed(cx);
    }
}
