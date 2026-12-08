//! Uploads to a remote Pane's Upload Staging: what a file drop on the Pane starts.
//!
//! A drop on a Pane whose Terminal Session runs on another Machine cannot paste local paths:
//! they mean nothing there. It uploads the dropped files and folders to the Pane's Upload
//! Staging on that Machine instead (ADR 0070), and the Pane pastes the staged paths once every
//! item is placed. Local paths are read only by the transfer the drop itself started, and a
//! staged path that comes back is text for the remote shell, never a local file.
use super::pane_upload_view::UploadFailure;
use spaceterm_client::transfer::{
    Destination, EntryStatus, Error, FsUploadSource, MachinePath, Owner, ResumePolicy, Transfer,
    TransferError, TransferSummary, Transfers, UploadRoot,
};
use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Duration;

/// How long a drop upload keeps reconnecting after its connection ends, such as while the
/// computer sleeps.
pub(crate) const RECONNECT_FOR: Duration = Duration::from_secs(600);

/// How a drop upload resumes.
pub(crate) fn policy() -> ResumePolicy {
    ResumePolicy {
        reconnect_for: RECONNECT_FOR,
        ..ResumePolicy::default()
    }
}

/// One remote Pane's way to upload into its Upload Staging.
#[derive(Clone)]
pub(crate) struct RemoteUploads {
    transfers: Transfers,
    pane: spaceterm_core::hierarchy::Id,
}

impl RemoteUploads {
    pub(crate) fn new(transfers: Transfers, pane: spaceterm_core::hierarchy::Id) -> Self {
        Self { transfers, pane }
    }

    /// Uploads `paths`, whose names all differ, as one transfer. Every file is read on the
    /// transfer's own threads.
    pub(crate) fn start(&self, paths: &[PathBuf]) -> Transfer<MachinePath> {
        let roots = paths
            .iter()
            .map(|path| UploadRoot {
                path: path.clone(),
                name: path.file_name().unwrap_or_default().to_owned(),
            })
            .collect();
        self.transfers.upload(
            Box::new(FsUploadSource::new(roots, true)),
            Destination::Staging {
                owner: Owner::Pane(self.pane),
            },
        )
    }
}

/// Splits dropped paths into the fewest groups whose names all differ, in drop order. One
/// transfer stages its items side by side, so two items of one name need two transfers.
pub(crate) fn batches(paths: &[PathBuf]) -> Vec<Vec<PathBuf>> {
    let mut batches: Vec<(HashSet<std::ffi::OsString>, Vec<PathBuf>)> = Vec::new();
    for path in paths {
        let name = path.file_name().unwrap_or_default().to_owned();
        match batches.iter_mut().find(|(names, _)| !names.contains(&name)) {
            Some((names, batch)) => {
                names.insert(name);
                batch.push(path.clone());
            }
            None => batches.push((HashSet::from([name]), vec![path.clone()])),
        }
    }
    batches.into_iter().map(|(_, batch)| batch).collect()
}

/// A dropped item's name as the capsule shows it.
pub(crate) fn display_name(path: &std::path::Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn refused(error: Error) -> UploadFailure {
    match error {
        Error::InsufficientSpace => UploadFailure::InsufficientSpace,
        Error::NotPermitted => UploadFailure::NotPermitted,
        Error::UploadInProgress => UploadFailure::InUse,
        Error::IntegrityFailed => UploadFailure::Damaged,
        Error::SourceChanged => UploadFailure::SourceUnreadable,
        Error::Unsupported => UploadFailure::Unsupported,
        _ => UploadFailure::Failed,
    }
}

/// Why a transfer stopped, as far as the person can act on it. `None` when the person
/// cancelled it.
pub(crate) fn failure(error: TransferError) -> Option<UploadFailure> {
    Some(match error {
        TransferError::Cancelled => return None,
        TransferError::Core(error) => refused(error),
        TransferError::Source(_) => UploadFailure::SourceUnreadable,
        TransferError::Sink(_) => UploadFailure::Failed,
        TransferError::Unsupported => UploadFailure::Unsupported,
        TransferError::Disconnected | TransferError::Route(_) => UploadFailure::ConnectionLost,
    })
}

/// The first entry SpaceTerm Core could not place, if any.
pub(crate) fn entry_failure(summary: &TransferSummary) -> Option<UploadFailure> {
    summary.entries.iter().find_map(|entry| match entry.status {
        EntryStatus::Failed(error) => Some(refused(error)),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dropped_items_of_one_name_go_to_separate_transfers_in_drop_order() {
        let paths = [
            "/a/notes.txt",
            "/b/notes.txt",
            "/a/photo.png",
            "/c/notes.txt",
        ]
        .map(PathBuf::from)
        .to_vec();
        assert_eq!(
            batches(&paths),
            [
                vec![PathBuf::from("/a/notes.txt"), PathBuf::from("/a/photo.png")],
                vec![PathBuf::from("/b/notes.txt")],
                vec![PathBuf::from("/c/notes.txt")],
            ]
        );
        assert!(batches(&[]).is_empty());
    }

    #[test]
    fn a_failure_names_what_the_person_can_act_on_and_a_cancel_names_nothing() {
        assert_eq!(failure(TransferError::Cancelled), None);
        for (error, expected) in [
            (
                TransferError::Core(Error::InsufficientSpace),
                UploadFailure::InsufficientSpace,
            ),
            (
                TransferError::Core(Error::UploadInProgress),
                UploadFailure::InUse,
            ),
            (
                TransferError::Source(Error::NotFound),
                UploadFailure::SourceUnreadable,
            ),
            (TransferError::Disconnected, UploadFailure::ConnectionLost),
            (TransferError::Unsupported, UploadFailure::Unsupported),
            (TransferError::Core(Error::Capacity), UploadFailure::Failed),
        ] {
            assert_eq!(failure(error), Some(expected), "{error:?}");
        }
    }
}
