//! A remote Pane's drop uploads: the transfers a file drop starts, what they report to the
//! upload capsule, and the paste of the staged paths once an upload is placed.
//!
//! - Each drop becomes one transfer, or one per group of items whose names differ. A Pane may
//!   run several at once, and the capsule shows them as one.
//! - The capsule's Cancel cancels every transfer, which discards its partial files. Try Again
//!   starts each failed transfer over, and SpaceTerm Core continues the files it already holds.
//! - A placed upload pastes its staged paths, quoted, into the Terminal Session its files were
//!   dropped on, once the Pane has Terminal Input Focus. A Terminal Session that ended since
//!   takes nothing.
//! - Closing the Pane cancels its transfers.
use super::{StatusIntent, TerminalPane};
use crate::terminal::pane_upload::{self, RemoteUploads};
use crate::terminal::pane_upload_view::{CAPSULE_EXIT, CapsuleVisibility, PaneUploads, UploadId};
use crate::terminal::paste::PastePayload;
use gpui::{Context, ExternalPaths, Task, Window};
use spaceterm_client::transfer::{MachinePath, Transfer, TransferEvent, TransferPhase};
use spaceterm_ui::ControlMotion;
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// One transfer a drop started.
pub(super) struct UploadTransfer {
    id: UploadId,
    /// The dropped items, kept so Try Again can send them again.
    paths: Vec<PathBuf>,
    /// The Terminal Session the items were dropped on.
    session: u64,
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
            self.status = Some("Drop up to 256 files at a time.".to_owned());
            self.status_intent = StatusIntent::Warning;
            cx.notify();
            return;
        }
        let now = Instant::now();
        let exit = if cx.try_global::<ControlMotion>() == Some(&ControlMotion::Reduced) {
            Duration::ZERO
        } else {
            CAPSULE_EXIT
        };
        let session = self.terminal_session.native_service_session_identity;
        for batch in pane_upload::batches(paths) {
            let id = UploadId(self.next_upload);
            self.next_upload += 1;
            let names = batch
                .iter()
                .map(|path| pane_upload::display_name(path))
                .collect();
            self.uploads
                .get_or_insert_with(|| PaneUploads::new(exit))
                .begin(id, names, 0, now);
            let (transfer, events) = self.start_upload(&remote, id, 0, &batch, cx);
            self.upload_transfers.push(UploadTransfer {
                id,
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
            // While the files are read, no byte has moved yet.
            TransferEvent::Progress(progress) if progress.phase == TransferPhase::Preparing => {
                return;
            }
            TransferEvent::Progress(progress) => uploads.progress(
                id,
                progress.transfer_done,
                progress.transfer_total,
                progress.rate,
            ),
            TransferEvent::Placed { item, path } => {
                if let Some(staged) = self.upload_transfers[index].staged.get_mut(item as usize) {
                    *staged = Some(path);
                    uploads.placed(id);
                }
            }
            TransferEvent::Finished(summary) => match pane_upload::entry_failure(&summary) {
                Some(failure) => uploads.failed(id, failure, now),
                None => {
                    uploads.finished(id, now);
                    let placed = self.upload_transfers.remove(index);
                    self.paste_staged(&placed, cx);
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

    /// Queues the staged paths of `placed` for the Terminal Session its files were dropped on.
    fn paste_staged(&mut self, placed: &UploadTransfer, cx: &mut Context<Self>) {
        let paths = placed
            .staged
            .iter()
            .map(|staged| {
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
                self.pending_upload_pastes.push((paste, placed.session));
                self.flush_pending_file_insertion(cx);
            }
            Err(message) => {
                self.status = Some(message.to_owned());
                self.status_intent = StatusIntent::Warning;
            }
        }
    }

    /// Pastes the staged paths that wait, now that the Pane has Terminal Input Focus. Paths
    /// dropped on a Terminal Session that ended since are discarded.
    pub(super) fn flush_upload_pastes(&mut self, cx: &mut Context<Self>) {
        if self.pending_upload_pastes.is_empty() || !self.interactive_input_available() {
            return;
        }
        let current = self.terminal_session.native_service_session_identity;
        for (paste, session) in std::mem::take(&mut self.pending_upload_pastes) {
            if session == current {
                self.request_paste_text(paste, cx);
            }
        }
    }

    /// Redraws the capsule, forgets uploads with nothing left to show, and wakes the Pane when
    /// the capsule is next due to appear or leave.
    fn uploads_changed(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        self._upload_wake = None;
        if let Some(uploads) = &self.uploads {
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

    /// Cancel in the upload capsule: it leaves at once, and every transfer is cancelled.
    pub(super) fn cancel_uploads(&mut self, cx: &mut Context<Self>) {
        if let Some(uploads) = &mut self.uploads {
            let cancelled = uploads.cancel();
            // Dropping a transfer cancels it.
            self.upload_transfers
                .retain(|upload| !cancelled.contains(&upload.id));
        }
        self.uploads = None;
        self._upload_wake = None;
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
