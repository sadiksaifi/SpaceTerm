//! The one result of `cp`: its `spaceterm.cli.v3` envelope, and in text mode one destination
//! path per placed item on stdout.
use crate::contract::*;
use crate::work::output::{Output, value};
use std::time::Duration;

/// How the copy ended, which the items alone don't say.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ended {
    /// Every item settled. A failed item fails the command.
    Settled,
    /// The transfer failed as a whole.
    Failed(Failure),
    /// `SIGINT` cancelled it. Settled items are confirmed.
    Interrupted,
    /// `SIGINT` arrived while SpaceTerm Core placed files, and no reply settled them in time.
    Unconfirmed,
    /// `--timeout` passed. The transfer was left to resume, not cancelled.
    TimedOut { elapsed: Duration },
}

pub fn output(machine: Option<MachineRef>, copied: Copied, ended: Ended) -> Output {
    let text: String = copied
        .items
        .iter()
        .filter(|item| item.status == CopyStatus::Placed)
        .map(|item| format!("{}\n", item.destination))
        .collect();
    let failure = match ended {
        Ended::Settled => worst(&copied.items).map(Failure::new),
        Ended::Failed(failure) => Some(failure),
        Ended::Interrupted => Some(Failure::new(Code::Interrupted)),
        Ended::Unconfirmed => Some(Failure::new(Code::OutcomeUnconfirmed)),
        Ended::TimedOut { elapsed } => Some(Failure::with(
            Code::Timeout,
            Details::Timeout(TimeoutDetails {
                elapsed_ms: u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX),
            }),
        )),
    };
    let envelope = match failure {
        None => Envelope::ok("cp", machine, value(copied)),
        Some(failure) => Envelope::error("cp", machine, failure, value(copied)),
    };
    Output {
        envelope,
        text,
        diagnostics: String::new(),
        notice: None,
    }
}

/// The failed item's code that decides the exit status, the first of the decisive class.
fn worst(items: &[CopiedItem]) -> Option<Code> {
    let failed = || items.iter().filter_map(|item| item.error);
    let class = decisive(failed().map(Code::class));
    failed().find(|code| code.class() == class)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::golden::assert_golden;

    fn machine(name: &str, route: &str) -> Option<MachineRef> {
        Some(MachineRef {
            name: name.into(),
            route: route.into(),
            id: "09".repeat(32),
        })
    }

    fn item(source: &str, destination: &str, kind: CopyKind, bytes: u64) -> CopiedItem {
        CopiedItem {
            source: source.into(),
            destination: destination.into(),
            kind,
            bytes,
            status: CopyStatus::Placed,
            error: None,
        }
    }

    fn with(mut item: CopiedItem, status: CopyStatus, error: Option<Code>) -> CopiedItem {
        item.status = status;
        item.error = error;
        item
    }

    fn upload(items: Vec<CopiedItem>, files: u64, bytes: u64) -> Copied {
        Copied {
            direction: CopyDirection::Upload,
            items,
            files,
            bytes,
        }
    }

    #[test]
    fn golden_cp_envelopes() {
        let penguin = || machine("penguin", &format!("id:{}", "0a".repeat(32)));
        let placed = output(
            penguin(),
            upload(
                vec![
                    item("a.png", "/home/me/assets/a.png", CopyKind::File, 1200),
                    item("site/", "/home/me/assets/site", CopyKind::Directory, 6000),
                    with(
                        item("b.png", "/home/me/assets/b.png", CopyKind::File, 0),
                        CopyStatus::Skipped,
                        None,
                    ),
                ],
                4,
                7200,
            ),
            Ended::Settled,
        );
        assert_eq!(placed.envelope.exit(), 0);
        assert_eq!(placed.text, "/home/me/assets/a.png\n/home/me/assets/site\n");
        assert_golden("cp_upload", &placed.envelope);

        let downloaded = output(
            machine("fixture", "local"),
            Copied {
                direction: CopyDirection::Download,
                items: vec![item(
                    "/var/log/app.log",
                    "/client/cwd/app.log",
                    CopyKind::File,
                    68_700_000,
                )],
                files: 1,
                bytes: 68_700_000,
            },
            Ended::Settled,
        );
        assert_golden("cp_download", &downloaded.envelope);

        let partial = output(
            penguin(),
            upload(
                vec![
                    item("a.png", "/srv/a.png", CopyKind::File, 1200),
                    with(
                        item("big.iso", "/srv/big.iso", CopyKind::File, 0),
                        CopyStatus::Failed,
                        Some(Code::InsufficientSpace),
                    ),
                    with(
                        item("c.png", "/srv/c.png", CopyKind::File, 0),
                        CopyStatus::Failed,
                        Some(Code::NotPermitted),
                    ),
                ],
                1,
                1200,
            ),
            Ended::Settled,
        );
        assert_eq!(partial.envelope.exit(), 1);
        assert_eq!(partial.text, "/srv/a.png\n");
        assert_golden("cp_partial_failure", &partial.envelope);

        let pending = |placed| {
            upload(
                vec![
                    item("a.png", "/srv/a.png", CopyKind::File, 1200),
                    with(
                        item("big.iso", "/srv/big.iso", CopyKind::File, 0),
                        CopyStatus::NotPlaced,
                        None,
                    ),
                ],
                placed,
                1200,
            )
        };
        let interrupted = output(penguin(), pending(1), Ended::Interrupted);
        assert_eq!(interrupted.envelope.exit(), 130);
        assert_golden("cp_interrupted", &interrupted.envelope);

        let timed_out = output(
            penguin(),
            pending(1),
            Ended::TimedOut {
                elapsed: Duration::from_millis(30_004),
            },
        );
        assert_eq!(timed_out.envelope.exit(), 6);
        assert_golden("cp_timeout", &timed_out.envelope);

        let unconfirmed = output(penguin(), pending(1), Ended::Unconfirmed);
        assert_eq!(unconfirmed.envelope.exit(), 7);

        let unsupported = Output::failed(
            "cp",
            penguin(),
            Failure::new(Code::Unsupported),
            serde_json::json!({}),
            String::new(),
        );
        assert_golden("cp_unsupported", &unsupported.envelope);
    }

    #[test]
    fn the_worst_failed_item_decides_the_exit() {
        let failed = |code| {
            with(
                item("x", "/srv/x", CopyKind::File, 0),
                CopyStatus::Failed,
                Some(code),
            )
        };
        for (codes, expected) in [
            (
                &[Code::NotPermitted, Code::UploadInProgress][..],
                Code::UploadInProgress,
            ),
            (
                &[Code::SourceChanged, Code::IntegrityFailed],
                Code::SourceChanged,
            ),
            (
                &[Code::IntegrityFailed, Code::ParentMissing],
                Code::ParentMissing,
            ),
        ] {
            let items = codes.iter().map(|&code| failed(code)).collect();
            let ended = output(None, upload(items, 0, 0), Ended::Settled);
            assert_eq!(ended.envelope.error.unwrap().code, expected, "{codes:?}");
        }
    }
}
