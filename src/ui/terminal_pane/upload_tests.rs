//! A file drop on a Pane whose Terminal Session runs on another Machine: the Pane's own drop
//! handling and the real transfer engine, against a scripted SpaceTerm Core at the network
//! boundary.
use super::*;
use crate::terminal::pane_upload::RemoteUploads;
use spaceterm_client::CoreError;
use spaceterm_client::transfer::{
    Capabilities, Committed, DataError, DataPaths, DownloadStream, EntryKind, EntryPlan,
    EntryStatus, Error, MachinePath, Plan, ProgressSink, Reply, ReplySink, Request, ResumePolicy,
    Root, StreamHeader, Tag, TransferId, TransferLink, TransferRoute, Transfers, UploadStream,
    tags,
};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// A SpaceTerm Core that already holds every file it is offered, so an upload needs no data
/// stream: it plans, and places on commit.
#[derive(Default)]
struct Machine {
    state: Mutex<MachineState>,
}

#[derive(Default)]
struct MachineState {
    uploads: Vec<Vec<String>>,
    cancelled: usize,
    /// Commits wait here while the gate is closed.
    held: Vec<(TransferId, ReplySink)>,
    hold_commits: bool,
    /// The next commit fails every entry with this.
    fail_commit: Option<Error>,
}

impl Machine {
    fn uploads(&self) -> Vec<Vec<String>> {
        self.state.lock().unwrap().uploads.clone()
    }

    fn cancelled(&self) -> usize {
        self.state.lock().unwrap().cancelled
    }

    fn hold_commits(&self) {
        self.state.lock().unwrap().hold_commits = true;
    }

    fn fail_next_commit(&self, error: Error) {
        self.state.lock().unwrap().fail_commit = Some(error);
    }

    /// Answers the commit that waited longest, and keeps holding the others.
    fn release_commit(&self) {
        let held = self.state.lock().unwrap().held.remove(0);
        let (transfer, reply) = held;
        reply(Ok(self.commit(transfer)));
    }

    fn held(&self) -> usize {
        self.state.lock().unwrap().held.len()
    }

    /// Answers the commits that waited.
    fn release_commits(&self) {
        let held = {
            let mut state = self.state.lock().unwrap();
            state.hold_commits = false;
            std::mem::take(&mut state.held)
        };
        for (transfer, reply) in held {
            reply(Ok(self.commit(transfer)));
        }
    }

    fn commit(&self, transfer: TransferId) -> Result<Reply, Error> {
        let mut state = self.state.lock().unwrap();
        let names = state.uploads[transfer.0[0] as usize].clone();
        if let Some(error) = state.fail_commit.take() {
            return Ok(Reply::Committed(Committed {
                roots: Vec::new(),
                statuses: vec![EntryStatus::Failed(error); names.len()],
            }));
        }
        Ok(Reply::Committed(Committed {
            roots: names
                .iter()
                .enumerate()
                .map(|(entry, name)| Root {
                    entry: entry as u32,
                    path: MachinePath(format!("/staging/{name}").into_bytes()),
                })
                .collect(),
            statuses: vec![EntryStatus::Placed; names.len()],
        }))
    }
}

struct Route(Arc<Machine>);

impl TransferRoute for Route {
    fn connect(&self, _: Instant) -> Result<Arc<dyn TransferLink>, CoreError> {
        Ok(Arc::new(Link(Arc::clone(&self.0))))
    }
}

struct Link(Arc<Machine>);

impl TransferLink for Link {
    fn request(&self, request: Request, reply: ReplySink) {
        let tags = |names: &[&str]| names.iter().map(|name| Tag::new(name)).collect();
        let answer = match request {
            Request::Capabilities => Ok(Reply::Capabilities(Capabilities {
                directions: tags(&[tags::TO_CORE]),
                destinations: tags(&[tags::STAGING]),
                hashes: tags(&[tags::BLAKE3]),
                entries: tags(&[tags::FILE, tags::DIRECTORY, tags::SYMLINK]),
                parallel_streams: 1,
                max_transfers: 16,
                max_entries: 1000,
                max_manifest_bytes: 1024 * 1024,
                staged_retention_seconds: 0,
                partial_retention_seconds: 0,
            })),
            Request::Upload(upload) => {
                let mut state = self.0.state.lock().unwrap();
                let transfer = TransferId([state.uploads.len() as u8; 16]);
                let plans = upload
                    .entries
                    .iter()
                    .enumerate()
                    .filter(
                        |(_, entry)| matches!(entry.kind, EntryKind::File { size, .. } if size > 0),
                    )
                    .map(|(entry, _)| EntryPlan {
                        entry: entry as u32,
                        plan: Plan::Have,
                        stopped: None,
                    })
                    .collect();
                state.uploads.push(
                    upload
                        .entries
                        .iter()
                        .map(|entry| String::from_utf8(entry.path.0.clone()).unwrap())
                        .collect(),
                );
                Ok(Reply::Planned { transfer, plans })
            }
            Request::Commit { transfer } => {
                let mut state = self.0.state.lock().unwrap();
                if state.hold_commits {
                    state.held.push((transfer, reply));
                    return;
                }
                drop(state);
                self.0.commit(transfer)
            }
            Request::Cancel { .. } => {
                self.0.state.lock().unwrap().cancelled += 1;
                Ok(Reply::Cancelled)
            }
            _ => Err(Error::Unavailable),
        };
        reply(Ok(answer));
    }
    fn follow(&self, _: TransferId, _: ProgressSink) {}
    fn unfollow(&self, _: TransferId) {}
    fn data(&self) -> Arc<dyn DataPaths> {
        Arc::new(NoData)
    }
}

/// The scripted Core holds every file, so no data stream ever opens.
struct NoData;

impl DataPaths for NoData {
    fn open_upload(&self) -> Result<Box<dyn UploadStream>, DataError> {
        Err(DataError::Lost)
    }
    fn receive(&self, _: StreamHeader, _: Instant) -> Result<Box<dyn DownloadStream>, DataError> {
        Err(DataError::Lost)
    }
}

/// A focused Pane on another Machine, which uploads drops when `machine` is given.
fn remote_pane<'a>(
    cx: &'a mut TestAppContext,
    machine: Option<&Arc<Machine>>,
) -> (
    Entity<TerminalPane>,
    &'a mut VisualTestContext,
    TestTerminalSessionRecords,
) {
    remote_pane_with(cx, machine, |sessions| sessions)
}

/// [`remote_pane`] with Terminal Sessions that `sessions` adjusts.
fn remote_pane_with<'a>(
    cx: &'a mut TestAppContext,
    machine: Option<&Arc<Machine>>,
    sessions: impl FnOnce(TestTerminalSessionFactory) -> TestTerminalSessionFactory,
) -> (
    Entity<TerminalPane>,
    &'a mut VisualTestContext,
    TestTerminalSessionRecords,
) {
    // A transfer reports from its own thread.
    cx.executor().allow_parking();
    let records = TestTerminalSessionRecords::default();
    let uploads = machine.map(|machine| {
        RemoteUploads::new(
            Transfers::new(
                Arc::new(Route(Arc::clone(machine))),
                ResumePolicy::default(),
            ),
            [8; 32],
        )
    });
    let (pane, cx) = focused_pane(
        cx,
        sessions(core_sessions(records.clone()).on_another_machine(uploads)),
    );
    // The connection draws its Terminal Session, which a drop is for.
    if let Some(start) = records.starts().first() {
        records.attach_terminal_session(start.session_id, REMOTE_SESSION);
        show_session(&records, cx, 1, REMOTE_SESSION);
    }
    (pane, cx, records)
}

/// Files to drop, in a private folder that goes with the value.
struct Dropped(PathBuf);

impl Dropped {
    fn new(names: &[&str]) -> (Self, Vec<PathBuf>) {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let folder = std::env::temp_dir().join(format!(
            "spaceterm-drop-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let paths = names
            .iter()
            .map(|name| {
                let path = folder.join(name);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(&path, name.as_bytes()).unwrap();
                path
            })
            .collect();
        (Self(folder), paths)
    }
}

impl Drop for Dropped {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Runs the app until `done`, while the transfer's own threads work.
fn until(
    cx: &mut VisualTestContext,
    what: &str,
    mut done: impl FnMut(&mut VisualTestContext) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        cx.run_until_parked();
        if done(cx) {
            return;
        }
        assert!(Instant::now() < deadline, "never happened: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn pastes(records: &TestTerminalSessionRecords) -> Vec<String> {
    records
        .commands()
        .into_iter()
        .filter_map(|call| match call.command {
            RecordedCommand::RequestPaste(text) => Some(text),
            _ => None,
        })
        .collect()
}

fn center(cx: &mut VisualTestContext) -> gpui::Point<gpui::Pixels> {
    cx.debug_bounds("terminal-pane").unwrap().center()
}

#[gpui::test]
fn a_drop_on_a_remote_pane_uploads_and_pastes_the_quoted_staged_paths(cx: &mut TestAppContext) {
    let machine = Arc::new(Machine::default());
    let (_pane, cx, records) = remote_pane(cx, Some(&machine));
    let (_files, paths) = Dropped::new(&["notes.txt", "my photo.png"]);
    let position = center(cx);
    drop_file_paths(cx, position, paths);
    until(cx, "the staged paths are pasted", |_| {
        !pastes(&records).is_empty()
    });
    assert_eq!(
        pastes(&records),
        ["'/staging/notes.txt' '/staging/my photo.png'"],
        "the paths on the Machine, never the local ones"
    );
    assert_eq!(machine.uploads(), [["notes.txt", "my photo.png"]]);
}

#[gpui::test]
fn a_drop_on_a_local_pane_still_pastes_its_local_path_and_uploads_nothing(cx: &mut TestAppContext) {
    let (_files, paths) = Dropped::new(&["notes.txt"]);
    // This computer's own Pane keeps the local path paste.
    let (pane, local, records) = connected_terminal_pane(cx);
    let position = center(local);
    drop_file_paths(local, position, paths.clone());
    assert_eq!(
        pastes(&records),
        [format!("'{}'", paths[0].to_str().unwrap())]
    );
    assert!(pane.read_with(local, |pane, _| pane.uploads.is_none()
        && pane.upload_transfers.is_empty()));
}

#[gpui::test]
fn a_remote_pane_whose_core_takes_no_transfers_refuses_the_drop(cx: &mut TestAppContext) {
    let (_files, paths) = Dropped::new(&["notes.txt"]);
    let (pane, cx, records) = remote_pane(cx, None);
    let position = center(cx);
    drop_file_paths(cx, position, paths);
    cx.run_until_parked();
    assert!(pastes(&records).is_empty());
    assert!(pane.read_with(cx, |pane, _| pane.uploads.is_none()
        && pane.upload_transfers.is_empty()
        && pane.pending_file_insertion.is_none()));
}

#[gpui::test]
fn staged_paths_wait_for_terminal_input_focus_and_never_reach_another_terminal_session(
    cx: &mut TestAppContext,
) {
    let machine = Arc::new(Machine::default());
    machine.hold_commits();
    let (pane, cx, records) = remote_pane(cx, Some(&machine));
    let (_files, paths) = Dropped::new(&["a.txt"]);
    cx.update(|window, cx| {
        pane.update(cx, |pane, cx| {
            pane.upload_dropped_file_paths(&paths, window, cx)
        });
    });
    until(cx, "the upload waits for its commit", |_| {
        !machine.state.lock().unwrap().held.is_empty()
    });
    // The person looks elsewhere while the upload finishes.
    cx.update(|window, cx| window.blur(cx));
    cx.run_until_parked();
    machine.release_commits();
    until(cx, "the upload is placed", |cx| {
        pane.read_with(cx, |pane, _| !pane.pending_upload_pastes.is_empty())
    });
    assert!(
        pastes(&records).is_empty(),
        "nothing is pasted without focus"
    );
    cx.update(|window, cx| pane.update(cx, |pane, cx| pane.focus(window, cx)));
    until(cx, "the paste follows the focus", |_| {
        !pastes(&records).is_empty()
    });
    assert_eq!(pastes(&records), ["'/staging/a.txt'"]);

    // A drop whose Terminal Session ended before its upload did pastes nothing.
    machine.hold_commits();
    cx.update(|window, cx| {
        pane.update(cx, |pane, cx| {
            pane.upload_dropped_file_paths(&paths, window, cx)
        });
    });
    until(cx, "the second upload waits for its commit", |_| {
        !machine.state.lock().unwrap().held.is_empty()
    });
    // The connection attaches to another Terminal Session.
    records.attach_terminal_session(records.starts()[0].session_id, [8; 32]);
    machine.release_commits();
    until(cx, "the second upload is placed", |cx| {
        pane.read_with(cx, |pane, _| pane.upload_transfers.is_empty())
    });
    cx.run_until_parked();
    assert_eq!(pastes(&records), ["'/staging/a.txt'"]);
    assert!(pane.read_with(cx, |pane, _| pane.pending_upload_pastes.is_empty()));
}

#[gpui::test]
fn drops_placed_while_unfocused_paste_one_at_a_time_and_none_is_lost(cx: &mut TestAppContext) {
    let machine = Arc::new(Machine::default());
    machine.hold_commits();
    // The Terminal Session answers each paste only when the test says.
    let (answer, answers) = async_channel::unbounded();
    let (pane, cx, records) = remote_pane_with(cx, Some(&machine), |sessions| {
        sessions.with_pending_paste_response(answers)
    });
    let (_first, first) = Dropped::new(&["a.txt"]);
    let (_second, second) = Dropped::new(&["b.txt"]);
    for paths in [&first, &second] {
        cx.update(|window, cx| {
            pane.update(cx, |pane, cx| {
                pane.upload_dropped_file_paths(paths, window, cx)
            });
        });
    }
    until(cx, "both uploads wait for their commits", |_| {
        machine.held() == 2
    });
    cx.update(|window, cx| window.blur(cx));
    cx.run_until_parked();
    machine.release_commits();
    until(cx, "both drops wait for focus", |cx| {
        pane.read_with(cx, |pane, _| pane.pending_upload_pastes.len() == 2)
    });

    // Focus returns: the Pane takes one paste request at a time.
    cx.update(|window, cx| pane.update(cx, |pane, cx| pane.focus(window, cx)));
    until(cx, "one drop pastes", |_| !pastes(&records).is_empty());
    cx.run_until_parked();
    assert_eq!(pastes(&records).len(), 1, "the other drop waits its turn");
    answer.try_send(Ok(PasteRequestOutcome::Written)).unwrap();
    until(cx, "the other drop pastes", |_| pastes(&records).len() == 2);
    let mut pasted = pastes(&records);
    pasted.sort();
    assert_eq!(pasted, ["'/staging/a.txt'", "'/staging/b.txt'"]);
    answer.try_send(Ok(PasteRequestOutcome::Written)).unwrap();
    cx.run_until_parked();
    assert!(pane.read_with(cx, |pane, _| pane.pending_upload_pastes.is_empty()));
}

#[gpui::test]
fn cancel_cancels_the_transfer_and_try_again_starts_the_failed_one_over(cx: &mut TestAppContext) {
    let machine = Arc::new(Machine::default());
    machine.hold_commits();
    let (pane, cx, records) = remote_pane(cx, Some(&machine));
    let (_files, paths) = Dropped::new(&["a.txt"]);
    let drop_files = |cx: &mut VisualTestContext| {
        cx.update(|window, cx| {
            pane.update(cx, |pane, cx| {
                pane.upload_dropped_file_paths(&paths, window, cx)
            });
        });
    };
    drop_files(cx);
    until(cx, "the upload waits for its commit", |_| {
        !machine.state.lock().unwrap().held.is_empty()
    });
    pane.update(cx, |pane, cx| pane.cancel_uploads(cx));
    assert!(pane.read_with(cx, |pane, _| pane.uploads.is_none()
        && pane.upload_transfers.is_empty()));
    until(cx, "the Core is told to cancel", |_| {
        machine.cancelled() == 1
    });
    machine.release_commits();
    cx.run_until_parked();
    assert!(
        pastes(&records).is_empty(),
        "a cancelled upload pastes nothing"
    );

    // A failure keeps the capsule with Try Again, which sends the same items again.
    machine.fail_next_commit(Error::InsufficientSpace);
    drop_files(cx);
    until(cx, "the failure shows", |cx| {
        pane.read_with(cx, |pane, _| {
            pane.uploads
                .as_ref()
                .and_then(|uploads| uploads.view())
                .is_some_and(|view| {
                    view.state
                        == crate::terminal::pane_upload_view::UploadState::Failed(
                            crate::terminal::pane_upload_view::UploadFailure::InsufficientSpace,
                        )
                })
        })
    });
    assert!(
        pane.read_with(cx, |pane, _| pane
            .uploads
            .as_ref()
            .is_some_and(|uploads| uploads.visibility(Instant::now())
                == crate::terminal::pane_upload_view::CapsuleVisibility::Visible)),
        "a failure shows the capsule at once"
    );
    assert!(pastes(&records).is_empty());
    let before = machine.uploads().len();
    pane.update(cx, |pane, cx| pane.retry_uploads(cx));
    until(cx, "the retried upload is pasted", |_| {
        !pastes(&records).is_empty()
    });
    assert_eq!(machine.uploads().len(), before + 1);
    assert_eq!(pastes(&records), ["'/staging/a.txt'"]);
    // The capsule leaves as the paths paste, and says it finished only to assistive technology.
    pane.read_with(cx, |pane, _| {
        assert!(pane.uploads.as_ref().is_none_or(|uploads| matches!(
            uploads.visibility(Instant::now()),
            crate::terminal::pane_upload_view::CapsuleVisibility::Leaving { .. }
                | crate::terminal::pane_upload_view::CapsuleVisibility::Finished
        )));
        assert!(pane.upload_finished_announcement.is_some());
    });
}

/// Transfers that placed every item and wait for the rest of their drop.
fn placed_transfers(pane: &Entity<TerminalPane>, cx: &mut VisualTestContext) -> usize {
    pane.read_with(cx, |pane, _| {
        pane.upload_transfers
            .iter()
            .filter(|upload| upload.finished)
            .count()
    })
}

#[gpui::test]
fn one_drop_pastes_every_path_together_in_drop_order_once_all_its_transfers_placed(
    cx: &mut TestAppContext,
) {
    let machine = Arc::new(Machine::default());
    machine.hold_commits();
    let (pane, cx, records) = remote_pane(cx, Some(&machine));
    let (_first, first) = Dropped::new(&["notes.txt", "photo.png"]);
    let (_second, second) = Dropped::new(&["notes.txt"]);
    // Two items named notes.txt need two transfers.
    let paths = vec![first[0].clone(), second[0].clone(), first[1].clone()];
    let expected = "'/staging/notes.txt' '/staging/notes.txt' '/staging/photo.png'";
    let drop_files = |cx: &mut VisualTestContext| {
        cx.update(|window, cx| {
            pane.update(cx, |pane, cx| {
                pane.upload_dropped_file_paths(&paths, window, cx)
            });
        });
    };
    drop_files(cx);
    until(cx, "both transfers wait for their commits", |_| {
        machine.held() == 2
    });
    machine.release_commit();
    until(cx, "one transfer places its items", |cx| {
        placed_transfers(&pane, cx) > 0
    });
    assert!(
        pastes(&records).is_empty(),
        "nothing is pasted while the drop still uploads"
    );
    machine.release_commit();
    until(cx, "the drop pastes", |_| !pastes(&records).is_empty());
    assert_eq!(pastes(&records), [expected]);

    // While one transfer of a drop failed, nothing is pasted until Try Again places it.
    drop_files(cx);
    until(cx, "both transfers wait again", |_| machine.held() == 2);
    machine.release_commit();
    until(cx, "one transfer places again", |cx| {
        placed_transfers(&pane, cx) > 0
    });
    machine.fail_next_commit(Error::InsufficientSpace);
    machine.release_commit();
    until(cx, "the failure shows", |cx| {
        pane.read_with(cx, |pane, _| {
            pane.uploads
                .as_ref()
                .and_then(|uploads| uploads.view())
                .is_some_and(|view| {
                    matches!(
                        view.state,
                        crate::terminal::pane_upload_view::UploadState::Failed(_)
                    )
                })
        })
    });
    assert_eq!(pastes(&records), [expected]);
    pane.update(cx, |pane, cx| pane.retry_uploads(cx));
    until(cx, "the retried transfer waits", |_| machine.held() == 1);
    machine.release_commits();
    until(cx, "the drop pastes again", |_| pastes(&records).len() == 2);
    assert_eq!(pastes(&records), [expected, expected]);
}

#[gpui::test]
fn a_drop_after_one_of_too_many_items_clears_the_warning_so_its_capsule_shows(
    cx: &mut TestAppContext,
) {
    let machine = Arc::new(Machine::default());
    machine.hold_commits();
    let (pane, cx, _records) = remote_pane(cx, Some(&machine));
    let too_many = (0..257)
        .map(|index| PathBuf::from(format!("/nowhere/{index}")))
        .collect::<Vec<_>>();
    let (_files, paths) = Dropped::new(&["a.txt"]);
    for (paths, warned) in [(&too_many, true), (&paths, false)] {
        cx.update(|window, cx| {
            pane.update(cx, |pane, cx| {
                pane.upload_dropped_file_paths(paths, window, cx)
            });
        });
        cx.run_until_parked();
        assert_eq!(pane.read_with(cx, |pane, _| pane.status.is_some()), warned);
    }
    assert!(pane.read_with(cx, |pane, _| !pane.upload_transfers.is_empty()));
    machine.release_commits();
}

/// A Pane whose shell exited is about to close, so its upload capsule no longer shows on it.
#[gpui::test]
fn an_exited_pane_hides_its_upload_capsule(cx: &mut TestAppContext) {
    let machine = Arc::new(Machine::default());
    let (pane, cx, _records) = remote_pane(cx, Some(&machine));
    let (_files, paths) = Dropped::new(&["a.txt"]);
    machine.fail_next_commit(Error::InsufficientSpace);
    cx.update(|window, cx| {
        pane.update(cx, |pane, cx| {
            pane.upload_dropped_file_paths(&paths, window, cx)
        });
    });
    until(cx, "the failed upload's capsule shows", |cx| {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        cx.debug_bounds("upload-capsule-try-again").is_some()
    });

    pane.update(cx, |pane, cx| {
        pane.handle_event(
            TerminalSessionEvent::Exited(crate::terminal::TerminalSessionExit::Success),
            cx,
        );
    });
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert!(cx.debug_bounds("upload-capsule-try-again").is_none());
}

/// A drop's paste refused behind this client's earlier paste waits, with no notice and no
/// asking again on every redraw, and asks again once that paste settles. A notice would be
/// false, since the paths still paste, and every attempt scrolls the Pane and clears the
/// Selection.
#[gpui::test]
fn a_drop_refused_behind_an_earlier_paste_waits_for_it_quietly(cx: &mut TestAppContext) {
    use crate::terminal::native_services::paste::PasteRejection;

    let machine = Arc::new(Machine::default());
    let (answer, answers) = async_channel::unbounded();
    let (pane, cx, records) = remote_pane_with(cx, Some(&machine), |sessions| {
        sessions.with_pending_paste_response(answers)
    });
    records.hold_paste_settles();
    let (_files, paths) = Dropped::new(&["a.txt"]);
    cx.update(|window, cx| {
        pane.update(cx, |pane, cx| {
            pane.upload_dropped_file_paths(&paths, window, cx)
        });
    });
    until(cx, "the drop asks to paste", |_| {
        !pastes(&records).is_empty()
    });
    answer
        .try_send(Ok(PasteRequestOutcome::Rejected(
            PasteRejection::EarlierPasteUnsettled,
        )))
        .unwrap();
    cx.run_until_parked();
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert_eq!(
        pastes(&records).len(),
        1,
        "it waits instead of asking again"
    );
    assert_eq!(
        pane.read_with(cx, |pane, _| pane.authoritative_status()),
        None
    );

    records.settle_pastes();
    until(cx, "the drop asks again", |_| pastes(&records).len() == 2);
    answer.try_send(Ok(PasteRequestOutcome::Written)).unwrap();
    cx.run_until_parked();
    assert_eq!(
        pane.read_with(cx, |pane, _| pane.authoritative_status()),
        None
    );
    assert!(pane.read_with(cx, |pane, _| pane.pending_upload_pastes.is_empty()));
}

/// A drop refused because the Pane lost Terminal Input Focus waits for focus to return, with no
/// asking again while it is away.
#[gpui::test]
fn a_drop_refused_while_unfocused_waits_for_focus(cx: &mut TestAppContext) {
    use crate::terminal::native_services::paste::PasteRejection;

    let machine = Arc::new(Machine::default());
    let (answer, answers) = async_channel::unbounded();
    let (pane, cx, records) = remote_pane_with(cx, Some(&machine), |sessions| {
        sessions.with_pending_paste_response(answers)
    });
    let (_files, paths) = Dropped::new(&["a.txt"]);
    cx.update(|window, cx| {
        pane.update(cx, |pane, cx| {
            pane.upload_dropped_file_paths(&paths, window, cx)
        });
    });
    until(cx, "the drop asks to paste", |_| {
        !pastes(&records).is_empty()
    });
    cx.update(|window, cx| window.blur(cx));
    cx.run_until_parked();
    answer
        .try_send(Ok(PasteRequestOutcome::Rejected(
            PasteRejection::TerminalUnfocused,
        )))
        .unwrap();
    cx.run_until_parked();
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert_eq!(pastes(&records).len(), 1, "nothing is asked without focus");
    cx.update(|window, cx| pane.update(cx, |pane, cx| pane.focus(window, cx)));
    until(cx, "the drop asks again with focus", |_| {
        pastes(&records).len() == 2
    });
}

/// A drop's paste refused after the person looked away and back is offered again on its own: the
/// redraw that focus brought came while the paste was still in flight.
#[gpui::test]
fn a_drop_refused_across_a_focus_change_is_offered_again(cx: &mut TestAppContext) {
    use crate::terminal::native_services::paste::PasteRejection;

    let machine = Arc::new(Machine::default());
    let (answer, answers) = async_channel::unbounded();
    let (pane, cx, records) = remote_pane_with(cx, Some(&machine), |sessions| {
        sessions.with_pending_paste_response(answers)
    });
    let (_files, paths) = Dropped::new(&["a.txt"]);
    cx.update(|window, cx| {
        pane.update(cx, |pane, cx| {
            pane.upload_dropped_file_paths(&paths, window, cx)
        });
    });
    until(cx, "the drop asks to paste", |_| {
        !pastes(&records).is_empty()
    });
    cx.update(|window, cx| window.blur(cx));
    cx.run_until_parked();
    cx.update(|window, cx| pane.update(cx, |pane, cx| pane.focus(window, cx)));
    cx.run_until_parked();
    answer
        .try_send(Ok(PasteRequestOutcome::Rejected(
            PasteRejection::TerminalUnfocused,
        )))
        .unwrap();
    until(cx, "the drop asks again", |_| pastes(&records).len() == 2);
    assert_eq!(
        pane.read_with(cx, |pane, _| pane.authoritative_status()),
        None
    );
}

/// A drop's confirmation that arrives after the person looked away is withdrawn, not shown, so
/// the drop asks again instead of losing its paths.
#[gpui::test]
fn a_drop_whose_confirmation_arrives_after_a_focus_change_is_offered_again(
    cx: &mut TestAppContext,
) {
    let machine = Arc::new(Machine::default());
    let (answer, answers) = async_channel::unbounded();
    let (pane, cx, records) = remote_pane_with(cx, Some(&machine), |sessions| {
        sessions.with_pending_paste_response(answers)
    });
    let (_files, paths) = Dropped::new(&["a.txt"]);
    cx.update(|window, cx| {
        pane.update(cx, |pane, cx| {
            pane.upload_dropped_file_paths(&paths, window, cx)
        });
    });
    until(cx, "the drop asks to paste", |_| {
        !pastes(&records).is_empty()
    });
    cx.update(|window, cx| window.blur(cx));
    cx.run_until_parked();
    cx.update(|window, cx| pane.update(cx, |pane, cx| pane.focus(window, cx)));
    cx.run_until_parked();
    answer
        .try_send(Ok(PasteRequestOutcome::ConfirmationRequired(
            PasteConfirmation {
                id: crate::terminal::PasteConfirmationId::new(7),
                byte_len: 16,
                line_count: 2,
                risk: crate::terminal::PasteRisk {
                    multiline: true,
                    control_bytes: false,
                    closing_fence: false,
                },
            },
        )))
        .unwrap();
    until(cx, "the drop asks again", |_| pastes(&records).len() == 2);
    assert!(
        !returned_to_screen(&records),
        "a confirmation withdrawn unseen moved the view"
    );
}

fn returned_to_screen(records: &TestTerminalSessionRecords) -> bool {
    records
        .commands()
        .iter()
        .any(|call| call.command == RecordedCommand::ReturnToScreen)
}

/// A drop's paste held for confirmation returns the view to the screen once the confirmation
/// shows, as pasting does, and not before.
#[gpui::test]
fn a_drop_returns_the_view_when_its_confirmation_shows(cx: &mut TestAppContext) {
    let machine = Arc::new(Machine::default());
    let (answer, answers) = async_channel::unbounded();
    let (pane, cx, records) = remote_pane_with(cx, Some(&machine), |sessions| {
        sessions.with_pending_paste_response(answers)
    });
    let (_files, paths) = Dropped::new(&["a.txt"]);
    cx.update(|window, cx| {
        pane.update(cx, |pane, cx| {
            pane.upload_dropped_file_paths(&paths, window, cx)
        });
    });
    until(cx, "the drop asks to paste", |_| {
        !pastes(&records).is_empty()
    });
    assert!(!returned_to_screen(&records), "asking moves nothing");
    answer
        .try_send(Ok(PasteRequestOutcome::ConfirmationRequired(
            PasteConfirmation {
                id: crate::terminal::PasteConfirmationId::new(9),
                byte_len: 16,
                line_count: 2,
                risk: crate::terminal::PasteRisk {
                    multiline: true,
                    control_bytes: false,
                    closing_fence: false,
                },
            },
        )))
        .unwrap();
    cx.run_until_parked();
    assert!(pane.read_with(cx, |pane, _| pane.pending_paste.is_some()));
    assert!(returned_to_screen(&records));
}

/// A drop's confirmation handled while another Modal holds the window, before the Pane has read
/// its focus since, would wait unseen behind it, then be cancelled when that Modal takes focus. It is withdrawn instead, the view
/// stays where the person put it, and the drop asks again once the Pane has focus back.
#[gpui::test]
fn a_drop_whose_confirmation_meets_another_modal_waits_for_it(cx: &mut TestAppContext) {
    use spaceterm_ui::{Alert, ModalAction, ModalActionRole, ModalId};
    let machine = Arc::new(Machine::default());
    let (answer, answers) = async_channel::unbounded();
    let (pane, cx, records) = remote_pane_with(cx, Some(&machine), |sessions| {
        sessions.with_pending_paste_response(answers)
    });
    let (_files, paths) = Dropped::new(&["a.txt"]);
    cx.update(|window, cx| {
        pane.update(cx, |pane, cx| {
            pane.upload_dropped_file_paths(&paths, window, cx)
        });
    });
    until(cx, "the drop asks to paste", |_| {
        !pastes(&records).is_empty()
    });
    let confirmation = PasteConfirmation {
        id: crate::terminal::PasteConfirmationId::new(9),
        byte_len: 16,
        line_count: 2,
        risk: crate::terminal::PasteRisk {
            multiline: true,
            control_bytes: false,
            closing_fence: false,
        },
    };
    let before = pane.read_with(cx, |pane, _| {
        (
            pane.native_service_focus_epoch.get(),
            pane.native_service_hierarchy_generation,
        )
    });
    let other = cx.update(|window, cx| {
        pane.update(cx, |_, cx| {
            Alert::new(
                ModalId::new("other-modal"),
                "Other",
                "Other",
                "Another question.",
                vec![
                    ModalAction::new((), "OK", ModalActionRole::Affirmative, "other-modal-ok")
                        .default_action(true),
                ],
            )
            .present(window, cx, |_, _| {})
            .unwrap()
        })
    });
    cx.run_until_parked();
    // The reply is handled before the Pane reads its focus after the Modal opened: what it
    // last knew still says it holds Terminal Input Focus, so the request still looks current.
    pane.update(cx, |pane, _| {
        pane.terminal_input_focus = true;
        pane.native_service_focus_epoch.set(before.0);
        pane.native_service_hierarchy_generation = before.1;
    });
    answer
        .try_send(Ok(PasteRequestOutcome::ConfirmationRequired(confirmation)))
        .unwrap();
    cx.run_until_parked();
    assert!(pane.read_with(cx, |pane, _| pane.pending_paste.is_none()));
    assert!(
        records.commands().iter().any(|call| call.command
            == RecordedCommand::ResolvePaste(confirmation.id, PasteDecision::Cancel)),
        "the unseen confirmation is withdrawn"
    );
    assert!(!returned_to_screen(&records), "the view stays put");
    assert!(
        pane.read_with(cx, |pane, _| !pane.pending_upload_pastes.is_empty()),
        "the drop still waits to paste"
    );
    cx.update(|window, cx| other.dismiss(window, cx).unwrap());
    let _ = answer.try_send(Ok(PasteRequestOutcome::Written));
    until(cx, "the drop asks again", |_| pastes(&records).len() == 2);
}

/// A drop waiting behind an earlier paste never pastes into the shell while another Modal
/// holds the window, even when the earlier paste settles before the Pane reads its focus after
/// the Modal opened. It pastes once the Modal is gone.
#[gpui::test]
fn a_drop_never_pastes_while_another_modal_holds_the_window(cx: &mut TestAppContext) {
    use crate::terminal::native_services::paste::PasteRejection;
    use spaceterm_ui::{Alert, ModalAction, ModalActionRole, ModalId};

    let machine = Arc::new(Machine::default());
    let (answer, answers) = async_channel::unbounded();
    let (pane, cx, records) = remote_pane_with(cx, Some(&machine), |sessions| {
        sessions.with_pending_paste_response(answers)
    });
    records.hold_paste_settles();
    let (_files, paths) = Dropped::new(&["a.txt"]);
    cx.update(|window, cx| {
        pane.update(cx, |pane, cx| {
            pane.upload_dropped_file_paths(&paths, window, cx)
        });
    });
    until(cx, "the drop asks to paste", |_| {
        !pastes(&records).is_empty()
    });
    answer
        .try_send(Ok(PasteRequestOutcome::Rejected(
            PasteRejection::EarlierPasteUnsettled,
        )))
        .unwrap();
    cx.run_until_parked();
    let other = cx.update(|window, cx| {
        pane.update(cx, |_, cx| {
            Alert::new(
                ModalId::new("other-modal"),
                "Other",
                "Other",
                "Another question.",
                vec![
                    ModalAction::new((), "OK", ModalActionRole::Affirmative, "other-modal-ok")
                        .default_action(true),
                ],
            )
            .present(window, cx, |_, _| {})
            .unwrap()
        })
    });
    cx.run_until_parked();
    // The Pane has yet to read its focus since the Modal opened: what it last knew still says
    // it holds Terminal Input Focus.
    pane.update(cx, |pane, _| pane.terminal_input_focus = true);
    records.settle_pastes();
    cx.run_until_parked();
    assert_eq!(pastes(&records).len(), 1, "nothing pastes behind the Modal");
    cx.update(|window, cx| other.dismiss(window, cx).unwrap());
    until(cx, "the drop asks again", |_| pastes(&records).len() == 2);
}

/// A drop whose upload finishes while another Modal holds the window, before the Pane has read
/// its focus since, pastes nothing until the Modal is gone.
#[gpui::test]
fn a_drop_finishing_behind_another_modal_waits_for_it(cx: &mut TestAppContext) {
    use spaceterm_ui::{Alert, ModalAction, ModalActionRole, ModalId};

    let machine = Arc::new(Machine::default());
    machine.hold_commits();
    let (pane, cx, records) = remote_pane_with(cx, Some(&machine), |sessions| sessions);
    let (_files, paths) = Dropped::new(&["a.txt"]);
    cx.update(|window, cx| {
        pane.update(cx, |pane, cx| {
            pane.upload_dropped_file_paths(&paths, window, cx)
        });
    });
    until(cx, "the upload waits to commit", |_| machine.held() == 1);
    let other = cx.update(|window, cx| {
        pane.update(cx, |_, cx| {
            Alert::new(
                ModalId::new("other-modal"),
                "Other",
                "Other",
                "Another question.",
                vec![
                    ModalAction::new((), "OK", ModalActionRole::Affirmative, "other-modal-ok")
                        .default_action(true),
                ],
            )
            .present(window, cx, |_, _| {})
            .unwrap()
        })
    });
    cx.run_until_parked();
    // The Pane has yet to read its focus since the Modal opened.
    pane.update(cx, |pane, _| pane.terminal_input_focus = true);
    machine.release_commits();
    cx.run_until_parked();
    assert!(
        pastes(&records).is_empty(),
        "nothing pastes behind the Modal"
    );
    cx.update(|window, cx| other.dismiss(window, cx).unwrap());
    until(cx, "the drop pastes", |_| pastes(&records).len() == 1);
}

/// Focus restored by a route that settles it before the next redraw, such as closing Terminal
/// Find, still ends a drop's wait for it.
#[gpui::test]
fn a_drop_waiting_for_focus_pastes_however_focus_returns(cx: &mut TestAppContext) {
    use crate::terminal::native_services::paste::PasteRejection;

    let machine = Arc::new(Machine::default());
    let (answer, answers) = async_channel::unbounded();
    let (pane, cx, records) = remote_pane_with(cx, Some(&machine), |sessions| {
        sessions.with_pending_paste_response(answers)
    });
    let (_files, paths) = Dropped::new(&["a.txt"]);
    cx.update(|window, cx| {
        pane.update(cx, |pane, cx| {
            pane.upload_dropped_file_paths(&paths, window, cx)
        });
    });
    until(cx, "the drop asks to paste", |_| {
        !pastes(&records).is_empty()
    });
    // The Terminal Session saw focus leave before the Pane did.
    answer
        .try_send(Ok(PasteRequestOutcome::Rejected(
            PasteRejection::TerminalUnfocused,
        )))
        .unwrap();
    cx.run_until_parked();
    assert!(pane.read_with(cx, |pane, _| pane.upload_paste_blocked));
    cx.update(|window, cx| window.blur(cx));
    cx.run_until_parked();
    // Focus returns and is settled at once, before any redraw sees it change.
    cx.update(|window, cx| {
        pane.update(cx, |pane, cx| {
            pane.focus(window, cx);
            pane.synchronize_terminal_input_focus(window, cx);
        })
    });
    cx.update(|window, _| window.refresh());
    until(cx, "the drop asks again", |_| pastes(&records).len() == 2);
}

/// The server Terminal Session a remote Pane's connection draws first.
const REMOTE_SESSION: [u8; 32] = [7; 32];

/// Shows a screen of the server Terminal Session `session` names, as the connection draws it.
fn show_session(
    records: &TestTerminalSessionRecords,
    cx: &mut VisualTestContext,
    generation: u64,
    session: [u8; 32],
) {
    let mut screen = (*text_screen(generation, &["$"])).clone();
    screen.terminal_session = Some(session);
    records
        .last_event_sender()
        .unwrap()
        .try_send(TerminalSessionEvent::Screen(Arc::new(screen)))
        .unwrap();
    cx.run_until_parked();
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
}

/// A drop is for the shell on the Pane's screen. When the connection already attached to
/// another Terminal Session, by a reconnect or Start Session, but its screen has yet to reach
/// the Pane, the drop's paths never reach that other Session. Once its screen shows, a drop
/// pastes into it.
#[gpui::test]
fn a_drop_is_for_the_terminal_session_on_screen(cx: &mut TestAppContext) {
    let machine = Arc::new(Machine::default());
    let (pane, cx, records) = remote_pane(cx, Some(&machine));
    let handle = records.starts()[0].session_id;
    records.attach_terminal_session(handle, [1; 32]);
    show_session(&records, cx, 2, [1; 32]);
    // The connection attached to the next Session; its screen has not reached the Pane.
    records.attach_terminal_session(handle, [2; 32]);
    let (_first, first) = Dropped::new(&["a.txt"]);
    cx.update(|window, cx| {
        pane.update(cx, |pane, cx| {
            pane.upload_dropped_file_paths(&first, window, cx)
        });
    });
    until(cx, "the first drop is placed and dropped", |cx| {
        pane.read_with(cx, |pane, _| {
            pane.upload_transfers.is_empty() && pane.pending_upload_pastes.is_empty()
        })
    });
    cx.run_until_parked();
    assert!(
        pastes(&records).is_empty(),
        "the next Session got the old drop"
    );
    assert_eq!(
        pane.read_with(cx, |pane, _| pane.authoritative_status()),
        None
    );

    show_session(&records, cx, 3, [2; 32]);
    let (_second, second) = Dropped::new(&["b.txt"]);
    cx.update(|window, cx| {
        pane.update(cx, |pane, cx| {
            pane.upload_dropped_file_paths(&second, window, cx)
        });
    });
    until(cx, "the second drop pastes", |_| {
        !pastes(&records).is_empty()
    });
    assert_eq!(pastes(&records), ["'/staging/b.txt'"]);
}

/// A drop refused behind a confirmation held for another window or device hears nothing when
/// that confirmation ends, so it asks again after a while instead of waiting for local focus.
#[gpui::test]
fn a_drop_behind_a_confirmation_elsewhere_asks_again_after_a_while(cx: &mut TestAppContext) {
    use crate::terminal::native_services::paste::PasteRejection;

    let machine = Arc::new(Machine::default());
    let (answer, answers) = async_channel::unbounded();
    let (pane, cx, records) = remote_pane_with(cx, Some(&machine), |sessions| {
        sessions.with_pending_paste_response(answers)
    });
    let (_files, paths) = Dropped::new(&["a.txt"]);
    cx.update(|window, cx| {
        pane.update(cx, |pane, cx| {
            pane.upload_dropped_file_paths(&paths, window, cx)
        });
    });
    until(cx, "the drop asks to paste", |_| {
        !pastes(&records).is_empty()
    });
    answer
        .try_send(Ok(PasteRequestOutcome::Rejected(
            PasteRejection::ConfirmationPending,
        )))
        .unwrap();
    cx.run_until_parked();
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
    assert_eq!(pastes(&records).len(), 1, "it does not ask on every redraw");
    cx.executor().advance_clock(Duration::from_secs(3));
    until(cx, "the drop asks again", |_| pastes(&records).len() == 2);
}

/// A drop is for the frame the Pane drew. A newer Screen of another Terminal Session that the
/// Pane accepted but has not drawn, or failed to draw, does not make the drop that Session's.
#[gpui::test]
fn a_drop_is_for_the_frame_the_pane_drew(cx: &mut TestAppContext) {
    let machine = Arc::new(Machine::default());
    let (pane, cx, records) = remote_pane(cx, Some(&machine));
    let handle = records.starts()[0].session_id;
    // The connection attached to Session 2 and its first Screen arrives, not yet drawn.
    records.attach_terminal_session(handle, [2; 32]);
    let mut next = (*text_screen(5, &["$"])).clone();
    next.terminal_session = Some([2; 32]);
    let (_files, paths) = Dropped::new(&["a.txt"]);
    cx.update(|window, cx| {
        pane.update(cx, |pane, cx| {
            pane.handle_event(TerminalSessionEvent::Screen(Arc::new(next)), cx);
            pane.upload_dropped_file_paths(&paths, window, cx);
        });
    });
    until(cx, "the drop is placed and dropped", |cx| {
        pane.read_with(cx, |pane, _| {
            pane.upload_transfers.is_empty() && pane.pending_upload_pastes.is_empty()
        })
    });
    cx.run_until_parked();
    assert!(
        pastes(&records).is_empty(),
        "the undrawn Session got the drop"
    );
}
