//! Pushing this desktop's embedded SpaceTerm Core build to a Machine. The desktop embeds one
//! signed Core archive per platform in its Core artifact catalog, the same bytes Add Machine
//! uploads over SSH. It verifies each once, offers it to every Machine whose Core would install
//! it, and streams it over that Core's service lane. The Core verifies it again before it
//! installs it beside the running version, which ends nothing.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use spaceterm_core::service::lane::admin::{self, PushArchive};
use spaceterm_core::service::lane::client::{LaneError, Session};
use spaceterm_core::update::facts::{Platform, UpdateFacts, Version};
use spaceterm_core::update::ordering::{self, Candidate};

use super::machines::{ActionFailure, Bundled};

/// One embedded Core build, verified for this desktop's identity and its platform.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct EmbeddedCore {
    /// The version and Update Floor its signed build document names.
    pub(crate) candidate: Candidate,
    archive: PathBuf,
    signature: Vec<u8>,
    /// 64 lowercase hex digits.
    sha256: String,
    length: u64,
}

impl EmbeddedCore {
    /// Capture and recheck once before the lane starts; the push streams this held snapshot.
    fn capture_for_push(&self) -> Result<spaceterm_core::service::CandidateFiles, ActionFailure> {
        use sha2::{Digest, Sha256};
        let signature = self
            .archive
            .parent()
            .ok_or(ActionFailure::Failed)?
            .join("artifact.sig");
        let captured = spaceterm_core::service::CandidateFiles::read(&self.archive, &signature)
            .map_err(|_| ActionFailure::RelaunchRequired)?;
        if captured.signature() != self.signature
            || captured.archive().len() as u64 != self.length
            || format!("{:x}", Sha256::digest(captured.archive())) != self.sha256
        {
            return Err(ActionFailure::RelaunchRequired);
        }
        Ok(captured)
    }
}

/// The embedded builds of the catalog at `root`, verified on first use.
pub(crate) struct EmbeddedCores {
    root: Option<PathBuf>,
    identity: String,
    verified: Mutex<HashMap<Platform, Option<Arc<EmbeddedCore>>>>,
}

/// The Rust target a platform's Core archive is built for, which names its catalog directory.
fn target(platform: Platform) -> &'static str {
    match platform {
        Platform::MacosArm64 => "aarch64-apple-darwin",
        Platform::LinuxX86_64 => "x86_64-unknown-linux-gnu",
    }
}

impl EmbeddedCores {
    /// The catalog at `root`, as host composition finds it, for the build identity `identity`.
    pub(crate) fn new(root: Option<PathBuf>, identity: &str) -> Self {
        Self {
            root,
            identity: identity.to_owned(),
            verified: Mutex::default(),
        }
    }

    /// The embedded build for `platform`. None when the catalog has none or it does not verify.
    pub(crate) fn build(&self, platform: Platform) -> Option<Arc<EmbeddedCore>> {
        let mut verified = self.verified.lock().unwrap_or_else(|e| e.into_inner());
        verified
            .entry(platform)
            .or_insert_with(|| {
                self.root
                    .as_deref()
                    .and_then(|root| verify(&root.join(target(platform)), &self.identity, platform))
                    .map(Arc::new)
            })
            .clone()
    }

    /// The version "Update {Machine}" offers a Machine with `facts`: the embedded build for
    /// its platform, when its Core would install it. It is newer than every version the Core has,
    /// is not the skipped one, and its Update Floor admits the running version.
    pub(crate) fn offer(&self, facts: &UpdateFacts) -> Option<Version> {
        let build = self.build(facts.platform)?;
        ordering::admit(
            &build.candidate,
            &facts.running,
            facts.pending.as_ref().map(|pending| &pending.version),
            facts.skipped.as_ref(),
        )
        .ok()
        .map(|()| build.candidate.version().clone())
    }

    /// The embedded build when it is newer than every version a Machine with `facts` has and
    /// not the skipped one, whether or not its Update Floor admits the running version. Below
    /// the floor, the Core reaches it from its own feed through a Stepping Stone.
    pub(crate) fn newer(&self, facts: &UpdateFacts) -> Option<Bundled> {
        let build = self.build(facts.platform)?;
        let floor = match ordering::admit(
            &build.candidate,
            &facts.running,
            facts.pending.as_ref().map(|pending| &pending.version),
            facts.skipped.as_ref(),
        ) {
            Ok(()) => None,
            Err(ordering::Refusal::BelowFloor { floor }) => Some(floor),
            Err(ordering::Refusal::NotNewer | ordering::Refusal::Skipped) => return None,
        };
        Some(Bundled {
            version: build.candidate.version().clone(),
            floor,
        })
    }
}

/// Reads and verifies one catalog entry: `artifact.tar.gz`, its raw `artifact.sig` and its
/// `artifact.sha256`.
fn verify(directory: &Path, identity: &str, platform: Platform) -> Option<EmbeddedCore> {
    let archive = directory.join("artifact.tar.gz");
    let captured =
        spaceterm_core::service::CandidateFiles::read(&archive, &directory.join("artifact.sig"))
            .ok()?;
    let bytes = captured.archive();
    let signature = captured.signature();
    let sha256 = if cfg!(spaceterm_packaged) {
        crate::core_resource_manifest::authorize(
            directory.parent()?,
            target(platform),
            bytes,
            signature,
        )
        .ok()?
    } else {
        spaceterm_core::service::candidate_digest(&directory.join("artifact.sha256")).ok()?
    };
    let metadata = spaceterm_core::service::verify_candidate_bytes(
        identity,
        bytes,
        signature,
        &sha256,
        target(platform),
        spaceterm_core::protocol::MAJOR,
    )
    .ok()?;
    Some(EmbeddedCore {
        candidate: metadata.candidate().ok()?,
        archive,
        signature: signature.to_vec(),
        sha256,
        length: bytes.len() as u64,
    })
}

/// Pushes `build` over `session` and returns the Core's facts after the install. `progress`
/// sees the bytes the Core acknowledged and the archive's length.
pub(crate) fn push(
    session: &mut Session,
    build: &EmbeddedCore,
    progress: &mut dyn FnMut(u64, u64),
) -> Result<UpdateFacts, ActionFailure> {
    let captured = build.capture_for_push()?;
    let mut file = std::io::Cursor::new(captured.archive());
    let length = build.length;
    admin::push(
        session,
        &PushArchive {
            candidate: &build.candidate,
            length,
            sha256: &build.sha256,
            signature: &build.signature,
        },
        &mut file,
        &mut |received| progress(received, length),
    )
    .map_err(|error| failure(&error))
}

/// The action failure of a lane error.
pub(crate) fn failure(error: &LaneError) -> ActionFailure {
    match error {
        LaneError::Code(code) => match code.as_str() {
            "service_busy" => ActionFailure::Busy,
            "disk_full" => ActionFailure::DiskFull,
            "escaped_processes" => ActionFailure::EscapedProcesses,
            "changed" | "not_newer" | "version_skipped" => ActionFailure::Changed,
            "unreachable" => ActionFailure::Unreachable,
            _ => ActionFailure::Failed,
        },
        // The Machine's facts changed since the offer, which admitted its running version.
        LaneError::BelowFloor(_) => ActionFailure::Changed,
        LaneError::Core(spaceterm_core::CoreError::Direct(
            spaceterm_core::direct::DirectError::Transport,
        )) => ActionFailure::Unreachable,
        LaneError::Core(_) | LaneError::Interrupted | LaneError::Deadline => ActionFailure::Failed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use spaceterm_core::update::facts::{PendingVersion, Protocols, UpdateCheck};

    fn version(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    fn facts(running: &str, pending: Option<&str>, skipped: Option<&str>) -> UpdateFacts {
        UpdateFacts {
            revision: 1,
            platform: Platform::LinuxX86_64,
            running: version(running),
            pending: pending.map(|pending| PendingVersion {
                version: version(pending),
                protocols: Protocols::CURRENT,
                breaking: false,
                installed_at: 1,
                overdue_since: None,
                stranded: Vec::new(),
            }),
            sessions: 0,
            operation: None,
            check: UpdateCheck::Never,
            skipped: skipped.map(version),
            last_failure: None,
        }
    }

    fn catalog(embedded: &str) -> EmbeddedCores {
        floored(embedded, "0.0.0")
    }

    /// A catalog whose embedded build names the Update Floor `floor`.
    fn floored(embedded: &str, floor: &str) -> EmbeddedCores {
        let floor = spaceterm_core::update::ordering::Floor::parse(floor).unwrap();
        let cores = EmbeddedCores::new(None, "spaceterm-development");
        cores.verified.lock().unwrap().insert(
            Platform::LinuxX86_64,
            Some(Arc::new(EmbeddedCore {
                candidate: Candidate::new(version(embedded), Some(floor)).unwrap(),
                archive: PathBuf::from("/nonexistent"),
                signature: vec![0; 64],
                sha256: "ab".repeat(32),
                length: 1,
            })),
        );
        cores
    }

    #[test]
    fn the_embedded_build_is_offered_only_to_a_core_that_would_install_it() {
        let cores = catalog("0.9.0");
        assert_eq!(
            cores.offer(&facts("0.8.0", None, None)),
            Some(version("0.9.0"))
        );
        assert_eq!(cores.offer(&facts("0.9.0", None, None)), None);
        assert_eq!(cores.offer(&facts("1.0.0", None, None)), None);
        assert_eq!(cores.offer(&facts("0.8.0", Some("0.9.0"), None)), None);
        assert_eq!(cores.offer(&facts("0.8.0", Some("0.9.1"), None)), None);
        assert_eq!(cores.offer(&facts("0.8.0", None, Some("0.9.0"))), None);
        let mut other = facts("0.8.0", None, None);
        other.platform = Platform::MacosArm64;
        assert_eq!(cores.offer(&other), None, "no build for that platform");
    }

    #[test]
    fn the_embedded_build_is_not_offered_to_a_core_below_its_floor() {
        let cores = floored("1.2.2", "1.1.0");
        assert_eq!(cores.offer(&facts("1.0.0", None, None)), None);
        assert_eq!(
            cores.offer(&facts("1.0.0", Some("1.1.0"), None)),
            None,
            "the Core restarts from its running version"
        );
        assert_eq!(
            cores.offer(&facts("1.1.0", None, None)),
            Some(version("1.2.2"))
        );
        assert_eq!(
            cores.newer(&facts("1.0.0", None, None)),
            Some(Bundled {
                version: version("1.2.2"),
                floor: Some(ordering::Floor::parse("1.1.0").unwrap()),
            }),
            "the Core below the floor is still older than the embedded build, and needs its floor"
        );
        assert_eq!(
            cores.newer(&facts("1.1.0", None, None)),
            Some(Bundled {
                version: version("1.2.2"),
                floor: None,
            }),
            "a Core at the floor takes the build itself"
        );
        assert_eq!(cores.newer(&facts("1.0.0", None, Some("1.2.2"))), None);
        assert_eq!(cores.newer(&facts("1.2.2", None, None)), None);
    }

    #[test]
    fn a_catalog_without_a_root_or_a_valid_entry_offers_nothing() {
        let cores = EmbeddedCores::new(None, "spaceterm-development");
        assert_eq!(cores.build(Platform::LinuxX86_64), None);
        let root = std::env::temp_dir().join(format!("spaceterm-push-{}", std::process::id()));
        let entry = root.join(target(Platform::LinuxX86_64));
        std::fs::create_dir_all(&entry).unwrap();
        std::fs::write(entry.join("artifact.tar.gz"), b"not an archive").unwrap();
        std::fs::write(entry.join("artifact.sig"), [0; 64]).unwrap();
        std::fs::write(entry.join("artifact.sha256"), "ab".repeat(32)).unwrap();
        let cores = EmbeddedCores::new(Some(root.clone()), "spaceterm-development");
        assert_eq!(cores.build(Platform::LinuxX86_64), None);
        assert_eq!(cores.build(Platform::MacosArm64), None);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_push_streams_one_captured_snapshot_and_refuses_a_replaced_cached_archive() {
        use sha2::{Digest, Sha256};
        use std::{ffi::CString, io::Read, os::unix::ffi::OsStrExt};
        let root =
            std::env::temp_dir().join(format!("spaceterm-push-snapshot-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let archive = root.join("artifact.tar.gz");
        let bytes = b"previously verified archive";
        std::fs::write(&archive, bytes).unwrap();
        std::fs::write(root.join("artifact.sig"), [8; 64]).unwrap();
        let build = EmbeddedCore {
            candidate: Candidate::new(
                version("0.9.0"),
                Some(spaceterm_core::update::ordering::Floor::parse("0.0.0").unwrap()),
            )
            .unwrap(),
            archive: archive.clone(),
            signature: vec![8; 64],
            sha256: format!("{:x}", Sha256::digest(bytes)),
            length: bytes.len() as u64,
        };
        let captured = build.capture_for_push().unwrap();
        std::fs::remove_file(&archive).unwrap();
        let name = CString::new(archive.as_os_str().as_bytes()).unwrap();
        // SAFETY: this terminated path belongs to the disposable fixture.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        let mut streamed = Vec::new();
        std::io::Cursor::new(captured.archive())
            .read_to_end(&mut streamed)
            .unwrap();
        assert_eq!(streamed, bytes);
        assert!(matches!(
            build.capture_for_push(),
            Err(ActionFailure::RelaunchRequired)
        ));
        std::fs::remove_file(&archive).unwrap();
        std::fs::write(&archive, vec![0; bytes.len()]).unwrap();
        assert!(matches!(
            build.capture_for_push(),
            Err(ActionFailure::RelaunchRequired)
        ));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn lane_failures_map_to_action_failures() {
        for (code, failure) in [
            ("service_busy", ActionFailure::Busy),
            ("not_newer", ActionFailure::Changed),
            ("version_skipped", ActionFailure::Changed),
            ("changed", ActionFailure::Changed),
            ("unreachable", ActionFailure::Unreachable),
            ("candidate_unverified", ActionFailure::Failed),
            ("disk_full", ActionFailure::DiskFull),
        ] {
            assert_eq!(
                super::failure(&LaneError::Code(code.into())),
                failure,
                "{code}"
            );
        }
        assert_eq!(
            super::failure(&LaneError::Core(spaceterm_core::CoreError::Direct(
                spaceterm_core::direct::DirectError::Transport
            ))),
            ActionFailure::Unreachable
        );
    }
}
