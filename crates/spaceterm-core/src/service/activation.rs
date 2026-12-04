//! Exact, account-authorized runtime replacement and recovery of its original operation.
//!
//! The helper from the previous runtime stops the server, snapshots the retained state, moves
//! the service registration to the Pending Version and starts it. A Pending Version that does
//! not become ready before the readiness deadline is stopped; the snapshot is restored and the
//! previous version runs again. The update record then names the failure.
use super::*;
use crate::update::facts::StartFailure;

/// The snapshot of the retained state an activation may restore, beside the files it copies.
const SNAPSHOT: [(&std::ffi::CStr, &std::ffi::CStr); 3] = [
    (c"identity.json", c"activation-identity.json"),
    (c"organization.json", c"activation-organization.json"),
    (c"direct.json", c"activation-direct.json"),
];

/// The result a control surface can present without interpreting retained transition steps.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ActivationPhase {
    Activating,
    Completed {
        running: bool,
    },
    /// The Pending Version did not become ready. The retained state was restored and the
    /// previous version runs again unless the Core was stopped.
    Returned {
        failure: StartFailure,
        running: bool,
    },
    Uncertain,
}

/// The original exact-target operation, retained even after a caller loses its reply.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ActivationStatus {
    pub operation: [u8; 32],
    pub previous: RetainedInstallation,
    pub candidate: RetainedInstallation,
    pub stopped: bool,
    pub phase: ActivationPhase,
}

/// One approval binds the selected service, artifact, boot and observed installation/run policy.
pub struct ActivationApproval {
    service: Service,
    state: State,
    boot: String,
    core: [u8; 32],
    running: bool,
    previous: RetainedInstallation,
    candidate: RetainedInstallation,
}
impl ActivationApproval {
    /// Nonsecret exact-observation digest for confirmation across separate CLI invocations.
    pub fn confirmation_token(&self) -> Result<String, CoreError> {
        confirmation_token(&(
            &self.service.identity,
            &self.state,
            &self.boot,
            self.core,
            self.running,
            Build::from_installation(&self.previous)?,
            Build::from_installation(&self.candidate)?,
        ))
    }
    pub fn candidate(&self) -> &RetainedInstallation {
        &self.candidate
    }
    pub fn previous(&self) -> &RetainedInstallation {
        &self.previous
    }
    pub fn running(&self) -> bool {
        self.running
    }
    pub fn stopped(&self) -> bool {
        self.state.stopped
    }
    pub fn identity(&self) -> &str {
        &self.service.identity
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Step {
    Admitted,
    StopDispatched,
    Quiescent,
    RegistrationReplaced,
    Approved,
    StartDispatched,
    Completed,
    /// The candidate's start failed or missed the readiness deadline.
    StartFailed,
    ReturnStopDispatched,
    /// The retained state is restored and the registration names the previous version again.
    ReturnApproved,
    ReturnStartDispatched,
    Returned,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Build {
    digest: String,
    version: String,
    commit: String,
}
impl Build {
    fn from_installation(value: &RetainedInstallation) -> Result<Self, CoreError> {
        let digest = value
            .directory
            .file_name()
            .and_then(|v| v.to_str())
            .filter(|v| runtime::digest_valid(v))
            .ok_or(CoreError::RuntimeUnavailable)?;
        Ok(Self {
            digest: digest.into(),
            version: value.version.clone(),
            commit: value.commit.clone(),
        })
    }
    fn installation(&self, service: &Service) -> RetainedInstallation {
        RetainedInstallation {
            directory: service.paths.data.join("installations").join(&self.digest),
            version: self.version.clone(),
            commit: self.commit.clone(),
        }
    }
    fn valid(&self) -> bool {
        let version = self.version.strip_prefix("dev.").is_some_and(|suffix| {
            // Signed runtime admission owns identity policy; this record checks syntax.
            let revision = suffix.strip_suffix(".dirty").unwrap_or(suffix);
            revision.len() == 12 && self.commit.get(..12) == Some(revision)
        }) || (self.version.split('.').count() == 3
            && self.version.split('.').all(|part| {
                !part.is_empty()
                    && (part == "0" || !part.starts_with('0'))
                    && part.bytes().all(|v| v.is_ascii_digit())
            }));
        runtime::digest_valid(&self.digest)
            && self.version.len() <= 64
            && version
            && self.commit.len() == 40
            && self
                .commit
                .bytes()
                .all(|v| v.is_ascii_hexdigit() && !v.is_ascii_uppercase())
    }
}

/// Safety intent shares the strict service record so older strict readers cannot erase it.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Operation {
    schema: u32,
    id: [u8; 32],
    previous: Build,
    candidate: Build,
    stopped: bool,
    original_run: Option<Run>,
    candidate_run: Option<Run>,
    step: Step,
    /// The digest of the retained-state snapshot taken once the server was quiescent.
    saved: Option<[u8; 32]>,
    /// Unix seconds when the last Start was dispatched. Every runtime an update moves between
    /// reads this record, so its fields stay as they are. The readiness deadline does not read
    /// this time: the process that watches a Start keeps it in [`watches`].
    started_at: Option<u64>,
    ready: bool,
    failed: bool,
    /// Why the candidate did not become ready, once the return began.
    failure: Option<StartFailure>,
}
/// A Start this process dispatched, or took over watching from a process that ended.
struct Watch {
    /// When the readiness window began, on the monotonic clock that stops while the computer
    /// sleeps and ignores clock changes.
    since: Instant,
    /// A reboot, logout or crash ended the process that dispatched the Start, so its readiness
    /// was never measured. A miss then says nothing about the version.
    resumed: bool,
}

/// The Starts this process watches, by activation and step.
type Watches = std::collections::HashMap<([u8; 32], Step), Watch>;

/// [`Watches`] of this process. They stay out of the journal: the previous and the next
/// runtime of an update both read it, so its shape never changes, and no other process can
/// read this process's clock.
fn watches() -> std::sync::MutexGuard<'static, Watches> {
    static WATCHES: std::sync::OnceLock<std::sync::Mutex<Watches>> = std::sync::OnceLock::new();
    WATCHES
        .get_or_init(std::sync::Mutex::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// This process dispatched the Start that moved activation `id` to `step` now.
fn dispatched(id: [u8; 32], step: Step) {
    watches().insert(
        (id, step),
        Watch {
            since: Instant::now(),
            resumed: false,
        },
    );
}

/// How an activation ended, as the update record must name it.
pub(super) enum Outcome<'a> {
    /// The candidate became ready and runs now.
    Completed { candidate: &'a str },
    /// The candidate did not become ready, and the Core returned to the previous version.
    Returned {
        activation: [u8; 32],
        candidate: &'a str,
        version: &'a str,
        failure: StartFailure,
    },
}

impl Operation {
    /// The directory of the version this activation started from.
    pub(super) fn previous_installation(&self, service: &Service) -> PathBuf {
        self.previous.installation(service).directory
    }
    /// The outcome this journal proves, once the activation is past its last change to the
    /// update record.
    pub(super) fn outcome(&self) -> Option<Outcome<'_>> {
        match (self.step, self.failure) {
            (Step::Completed, _) if self.ready => Some(Outcome::Completed {
                candidate: &self.candidate.digest,
            }),
            (
                Step::ReturnApproved | Step::ReturnStartDispatched | Step::Returned,
                Some(failure),
            ) => Some(Outcome::Returned {
                activation: self.id,
                candidate: &self.candidate.digest,
                version: &self.candidate.version,
                failure,
            }),
            _ => None,
        }
    }
    pub(super) fn pending(&self) -> bool {
        !matches!(self.step, Step::Completed | Step::Returned)
    }
    /// The digests of the installations the activation moves between: the previous one, then
    /// the candidate.
    pub(super) fn installations(&self) -> [&str; 2] {
        [&self.previous.digest, &self.candidate.digest]
    }
    /// Whether the activation may still return to its previous installation, which therefore
    /// stays on disk.
    pub(super) fn retains_previous(&self) -> bool {
        self.pending() || (self.step == Step::Completed && !self.ready)
    }
    pub(super) fn settled(&self) -> bool {
        matches!(self.step, Step::Returned) || (!self.pending() && !self.failed)
    }
    pub(super) fn permits_start(&self) -> bool {
        matches!(
            self.step,
            Step::StartDispatched | Step::Completed | Step::ReturnStartDispatched | Step::Returned
        )
    }
    /// A later Start of a stopped update's candidate failed before it was ready, so the Core
    /// returns to the previous version. That Start ended the Stop, which is now `stopped`.
    /// Returns whether the return begins.
    pub(super) fn startup_failed(&mut self, stopped: bool) -> bool {
        let returning = self.step == Step::Completed && !self.ready;
        if returning {
            self.step = Step::StartFailed;
            self.stopped = stopped;
            // The caller ran that Start and watched it fail, so the failure measured the
            // version.
            dispatched(self.id, Step::StartDispatched);
        }
        returning
    }
    pub(super) fn validate(&self, state: &State) -> Result<(), CoreError> {
        let expected = if matches!(
            self.step,
            Step::Admitted
                | Step::StopDispatched
                | Step::Quiescent
                | Step::RegistrationReplaced
                | Step::ReturnApproved
                | Step::ReturnStartDispatched
                | Step::Returned
        ) {
            &self.previous.digest
        } else {
            &self.candidate.digest
        };
        if self.schema != 1
            || self.id == [0; 32]
            || !self.previous.valid()
            || !self.candidate.valid()
            || self.previous.digest == self.candidate.digest
            || &state.installation != expected
            || (self.ready && !matches!(self.step, Step::Completed))
            || (self.pending()
                && (!state.installed || state.removing || state.stopped != self.stopped))
            || (!matches!(self.step, Step::Admitted | Step::StopDispatched) && self.saved.is_none())
            || (matches!(
                self.step,
                Step::ReturnApproved | Step::ReturnStartDispatched | Step::Returned
            ) && self.failure.is_none())
            || (matches!(
                self.step,
                Step::Quiescent | Step::RegistrationReplaced | Step::Approved
            ) && (state.run.is_some() || self.candidate_run.is_some()))
            || (self.step == Step::ReturnApproved && state.run.is_some())
            || (self.step == Step::StartDispatched
                && state
                    .run
                    .as_ref()
                    .is_some_and(|run| Some(run) != self.candidate_run.as_ref()))
        {
            return Err(CoreError::UnsafeStorage);
        }
        Ok(())
    }
}

impl Service {
    /// A dead helper cannot dispatch Stop from StopDispatched. Keep both ownership locks
    /// through release so neither a live helper nor recovery can cross that decision.
    pub(crate) fn release_idle_grant_if_safe(
        &self,
        release: impl FnOnce(),
    ) -> Result<bool, CoreError> {
        let data = Directory::open(&self.paths.data, false)?;
        let Some(_helper) = data.try_observation_lock(super::operations::HELPER_LOCK)? else {
            return Ok(false);
        };
        let Some(_operation) = data.try_observation_lock("service.lock")? else {
            return Ok(false);
        };
        data.verify_path(&self.paths.data)?;
        let state: super::State = data
            .observe_json("service.json")?
            .ok_or(CoreError::NotInstalled)?;
        Self::validate_state(&state)?;
        if state
            .activation
            .as_ref()
            .is_some_and(|operation| operation.pending() && operation.step != Step::StopDispatched)
        {
            return Ok(false);
        }
        release();
        Ok(true)
    }

    /// Read-only approval preparation. Staging alone grants no runtime authority.
    pub fn prepare_activation(
        &self,
        candidate: &RetainedInstallation,
    ) -> Result<Option<ActivationApproval>, CoreError> {
        self.prepare_activation_with(candidate, super::Contention::Wait)
    }

    /// [`Self::prepare_activation`], taking the service lock as `contention` says.
    pub(crate) fn prepare_activation_with(
        &self,
        candidate: &RetainedInstallation,
        contention: super::Contention,
    ) -> Result<Option<ActivationApproval>, CoreError> {
        let (data, _) = self.read()?.ok_or(CoreError::NotInstalled)?;
        let _operation = contention.operation_lock(&data)?;
        let _intent = data.lock("service-intent.lock", false)?;
        data.verify_path(&self.paths.data)?;
        let state = Self::state(&data)?.ok_or(CoreError::NotInstalled)?;
        if state.activation.as_ref().is_some_and(Operation::pending) {
            return Err(CoreError::ActivationUnresolved);
        }
        if !state.installed {
            return Err(CoreError::NotInstalled);
        }
        let status = self.snapshot(&state)?;
        let installations = owned_directory(&self.paths.data.join("installations"))?;
        let _installations = lock_directory(&installations)?;
        self.verify_choice(candidate)?;
        runtime::verify(&candidate.directory, &self.identity)?;
        let previous = self.describe_approved(&state)?;
        if previous.directory == candidate.directory {
            return Ok(None);
        }
        if is_released_downgrade(&candidate.version, &previous.version) {
            return Err(CoreError::RuntimeUnavailable);
        }
        let core = data.read()?.core;
        Ok(Some(ActivationApproval {
            service: self.clone(),
            state,
            boot: boot()?,
            core,
            running: status.running,
            previous,
            candidate: candidate.clone(),
        }))
    }

    /// Admit this approval once, then resolve only its durably retained original operation.
    pub fn activate(&self, approval: ActivationApproval) -> Result<ActivationStatus, CoreError> {
        self.activate_prepared(approval, || Ok(()), None::<fn() -> Result<(), CoreError>>)
    }

    /// Automatic updates bind a native freeze before journaling. The existing dispatch
    /// marker then makes recovery unable to Stop; only this helper can verify and dispatch.
    pub(crate) fn activate_after_grant(
        &self,
        approval: ActivationApproval,
        grant: impl FnOnce() -> Result<(), CoreError>,
        before_stop: impl FnOnce() -> Result<(), CoreError>,
    ) -> Result<ActivationStatus, CoreError> {
        self.activate_prepared(approval, grant, Some(before_stop))
    }
    fn activate_prepared<G, V>(
        &self,
        approval: ActivationApproval,
        grant: G,
        before_stop: Option<V>,
    ) -> Result<ActivationStatus, CoreError>
    where
        G: FnOnce() -> Result<(), CoreError>,
        V: FnOnce() -> Result<(), CoreError>,
    {
        self.same_service(&approval.service)?;
        let (data, _) = self.read()?.ok_or(CoreError::NotInstalled)?;
        let _operation = data.lock("service.lock", false)?;
        let activation_id = crate::protocol::random()?;
        {
            let _intent = data.lock("service-intent.lock", false)?;
            data.verify_path(&self.paths.data)?;
            let mut state = Self::state(&data)?.ok_or(CoreError::NotInstalled)?;
            if state != approval.state
                || boot()? != approval.boot
                || data.read()?.core != approval.core
                || self.snapshot(&state)?.running != approval.running
            {
                return Err(CoreError::Changed);
            }
            let installations = owned_directory(&self.paths.data.join("installations"))?;
            let _installations = lock_directory(&installations)?;
            self.verify_choice(&approval.previous)?;
            self.verify_choice(&approval.candidate)?;
            runtime::verify(&approval.candidate.directory, &self.identity)?;
            // A confirmed update starts again only once the service is empty. A process its
            // confirmation doesn't cover refuses it now, while nothing stopped.
            if before_stop.is_none() && !state.stopped {
                self.refuse_uncovered()?;
            }
            let arm = before_stop.is_some() && self.supervisor.arms_before_stop();
            if before_stop.is_some() {
                self.supervisor.check(&self.runtime(&state), false)?;
            }
            if arm {
                // The dispatch marker below lets only this helper Stop. Should it end after
                // that Stop, the boot entry finishes the activation.
                self.supervisor.arm_recovery(&approval.previous.directory)?;
            }
            if let Err(error) = grant() {
                if arm {
                    let _ = self.supervisor.disarm_recovery();
                }
                return Err(error);
            }
            state.activation = Some(Operation {
                schema: 1,
                id: activation_id,
                previous: Build::from_installation(&approval.previous)?,
                candidate: Build::from_installation(&approval.candidate)?,
                stopped: state.stopped,
                original_run: state.run.clone(),
                candidate_run: None,
                step: if before_stop.is_some() {
                    Step::StopDispatched
                } else {
                    Step::Admitted
                },
                saved: None,
                started_at: None,
                ready: false,
                failed: false,
                failure: None,
            });
            data.write_json(c"service.json", &state)?;
        }
        // Read before the final grant, which then precedes Stop as closely as it can.
        let silent_server = before_stop
            .as_ref()
            .and_then(|_| self.supervisor.server_process());
        if let Some(verify) = before_stop {
            if let Err(error) = self
                .supervisor
                .check(&self.runtime(&approval.state), false)
                .and_then(|()| verify())
            {
                // No native Stop was attempted. Remove only this exact dispatch marker.
                // If this write fails, recovery still cannot dispatch Stop from that marker.
                let _intent = data.lock("service-intent.lock", false)?;
                let mut state = Self::state(&data)?.ok_or(CoreError::NotInstalled)?;
                if !state.activation.as_ref().is_some_and(|operation| {
                    operation.id == activation_id && operation.step == Step::StopDispatched
                }) {
                    return Err(CoreError::ActivationUnresolved);
                }
                state.activation = None;
                data.write_json(c"service.json", &state)
                    .map_err(|_| CoreError::ActivationUnresolved)?;
                let _ = self.supervisor.disarm_recovery();
                return Err(error);
            }
            if !approval.state.stopped {
                if let Err(error) = self
                    .supervisor
                    .stop()
                    .and_then(|()| self.wait_running(false))
                {
                    self.change(&data, activation_id, |operation| operation.failed = true)?;
                    return Err(error);
                }
                self.end_leftovers(silent_server, super::Cover::Own);
            }
        }
        self.resume_activation_with(&data, true, true)?;
        self.activation_status_locked(&data)?
            .ok_or(CoreError::ActivationUnresolved)
    }

    /// Observe the original operation without dispatching or granting any authority.
    pub fn activation_status(&self) -> Result<Option<ActivationStatus>, CoreError> {
        self.activation_status_with(super::Contention::Wait)
    }

    /// Observes activation with the caller's service-lock contention policy.
    pub(crate) fn activation_status_with(
        &self,
        contention: super::Contention,
    ) -> Result<Option<ActivationStatus>, CoreError> {
        let Some((data, _)) = self.read()? else {
            return Ok(None);
        };
        let _operation = contention.operation_lock(&data)?;
        self.activation_status_locked(&data)
    }

    /// Finish an admitted exact target. Never resend destructive Stop or candidate Start dispatch.
    pub fn recover_activation(&self) -> Result<Option<ActivationStatus>, CoreError> {
        self.recover_activation_with(super::Contention::Wait)
    }

    /// Finishes an activation whose helper ended, only once its Stop was dispatched. An
    /// activation still at Admitted never stopped the server, and the Core that admitted it
    /// may have let new Terminal Sessions start since, so it is left to its owner.
    /// Only the activation into `candidate`, the one that helper ran, is resumed.
    pub(crate) fn recover_dispatched_activation(
        &self,
        candidate: &[u8; 32],
    ) -> Result<Option<ActivationStatus>, CoreError> {
        let Some((data, state)) = self.read()? else {
            return Ok(None);
        };
        if state.activation.is_none() {
            return Ok(None);
        }
        let _operation = data.lock("service.lock", false)?;
        let hex: String = candidate.iter().map(|v| format!("{v:02x}")).collect();
        let resumable = Self::state(&data)?
            .and_then(|state| state.activation)
            .is_some_and(|operation| {
                operation.step != Step::Admitted && operation.candidate.digest == hex
            });
        if resumable {
            self.resume_activation(&data)?;
        }
        self.activation_status_locked(&data)
    }

    /// [`Self::recover_activation`], taking the service lock as `contention` says.
    pub(crate) fn recover_activation_with(
        &self,
        contention: super::Contention,
    ) -> Result<Option<ActivationStatus>, CoreError> {
        let Some((data, state)) = self.read()? else {
            return Ok(None);
        };
        if state.activation.is_none() {
            return Ok(None);
        }
        let _operation = contention.operation_lock(&data)?;
        self.resume_activation(&data)?;
        self.activation_status_locked(&data)
    }

    /// Starts the approved Core once the activation settled, as an ordinary start that never
    /// reverses Stop. A power loss after the candidate became ready, before its automatic
    /// startup came back, leaves only the boot entry to run at the next boot, which restores
    /// startup but starts nothing by itself. With `boot`, only automatic startup asks for it.
    pub(crate) fn start_settled(&self, boot: bool) -> Result<(), CoreError> {
        let Some((data, _)) = self.read()? else {
            return Ok(());
        };
        let _operation = data.lock("service.lock", false)?;
        let mut state = Self::state(&data)?.ok_or(CoreError::NotInstalled)?;
        if state
            .activation
            .as_ref()
            .is_some_and(|operation| operation.pending() || operation.retains_previous())
            || !state.installed
            || state.stopped
            || (boot && !state.automatic_start)
            || self.supervisor.running()?
        {
            return Ok(());
        }
        self.start_observed_locked(&data, &mut state, false, None)
    }

    /// Restores automatic startup before the boot recovery entry goes. Stop turned it off, and a
    /// helper that ended between the Start and restoring it would otherwise leave the Machine
    /// with neither entry at its next boot. Only an armed entry needs it, so settled
    /// activations that every status reads cost nothing.
    fn settle_startup(&self, state: &State) -> Result<(), CoreError> {
        if self.supervisor.recovery_armed() {
            self.supervisor
                .set_automatic_start(state.automatic_start && !state.stopped)?;
        }
        Ok(())
    }

    /// Removes the boot recovery entry once no activation may still need it. An entry armed for
    /// an activation that was refused before its journal recorded it is left with nothing to
    /// finish.
    pub(crate) fn disarm_settled_recovery(&self) -> Result<(), CoreError> {
        let Some((data, _)) = self.read()? else {
            return Ok(());
        };
        let _operation = data.lock("service.lock", false)?;
        let state = Self::state(&data)?.ok_or(CoreError::NotInstalled)?;
        if state
            .activation
            .as_ref()
            .is_none_or(|operation| !operation.retains_previous())
        {
            // The entry stays until automatic startup is back, or the next boot starts nothing.
            self.settle_startup(&state)?;
            self.supervisor.disarm_recovery()?;
        }
        Ok(())
    }

    fn same_service(&self, other: &Self) -> Result<(), CoreError> {
        if self.identity != other.identity
            || self.paths.data != other.paths.data
            || self.paths.runtime != other.paths.runtime
        {
            Err(CoreError::AuthenticationRefused)
        } else {
            Ok(())
        }
    }
    fn verify_choice(&self, choice: &RetainedInstallation) -> Result<(), CoreError> {
        let build = Build::from_installation(choice)?;
        if build.installation(self) != *choice
            || runtime::describe(&choice.directory, &self.identity)?
                != (choice.version.clone(), choice.commit.clone())
        {
            return Err(CoreError::RuntimeUnavailable);
        }
        Ok(())
    }
    pub(super) fn describe_approved(
        &self,
        state: &State,
    ) -> Result<RetainedInstallation, CoreError> {
        let directory = self.runtime(state);
        let (version, commit) = runtime::describe(&directory, &self.identity)?;
        Ok(RetainedInstallation {
            directory,
            version,
            commit,
        })
    }
    pub(super) fn activation_status_locked(
        &self,
        data: &Directory,
    ) -> Result<Option<ActivationStatus>, CoreError> {
        let state = Self::state(data)?.ok_or(CoreError::NotInstalled)?;
        let Some(operation) = &state.activation else {
            return Ok(None);
        };
        let running = || self.snapshot(&state).map(|s| s.running);
        let phase = match (operation.step, operation.failure) {
            (Step::Completed, _) => running()
                .map(|running| ActivationPhase::Completed { running })
                .unwrap_or(ActivationPhase::Uncertain),
            (Step::Returned, Some(failure)) => {
                // The journal names an interruption as a failure every runtime knows; the
                // update record keeps what it was.
                let failure = if runtime::updates::interrupted(data, operation.id) {
                    StartFailure::Interrupted
                } else {
                    failure
                };
                running()
                    .map(|running| ActivationPhase::Returned { failure, running })
                    .unwrap_or(ActivationPhase::Uncertain)
            }
            _ if operation.failed => ActivationPhase::Uncertain,
            _ => ActivationPhase::Activating,
        };
        Ok(Some(ActivationStatus {
            operation: operation.id,
            previous: operation.previous.installation(self),
            candidate: operation.candidate.installation(self),
            stopped: state.stopped,
            phase,
        }))
    }

    /// Called only under service.lock. A failed write may already be durable, so each next
    /// entrypoint rereads the record instead of continuing an in-memory transition.
    pub(super) fn resume_activation(&self, data: &Directory) -> Result<(), CoreError> {
        self.resume_activation_with(data, true, false)
    }

    /// Recovery at boot while automatic startup is off: it settles what it can, and leaves the
    /// next Start to the person's own start, which resumes from the same step.
    pub(crate) fn recover_activation_at_boot(&self) -> Result<(), CoreError> {
        let Some((data, state)) = self.read()? else {
            return Ok(());
        };
        if state.activation.is_none() {
            return Ok(());
        }
        let _operation = data.lock("service.lock", false)?;
        let start = Self::state(&data)?.is_some_and(|state| state.automatic_start);
        self.resume_activation_with(&data, start, false)
    }

    /// `fresh` only for the call that admitted the activation, which holds the consent its
    /// Stop needs.
    fn resume_activation_with(
        &self,
        data: &Directory,
        start: bool,
        fresh: bool,
    ) -> Result<(), CoreError> {
        let result = self.resume_steps(data, start, fresh);
        if result.is_err() {
            let _intent = data.lock("service-intent.lock", false)?;
            let Some(mut state) = Self::state(data)? else {
                return Ok(());
            };
            if let Some(operation) = state.activation.as_mut()
                && operation.pending()
            {
                operation.failed = true;
                data.write_json(c"service.json", &state)?;
            }
        }
        result
    }

    fn resume_steps(&self, data: &Directory, start: bool, fresh: bool) -> Result<(), CoreError> {
        // A failed change to automatic startup fails no start. It is reported once the
        // activation settles, and a later start or Stop sets the policy again.
        let mut policy = Ok(());
        loop {
            let Some(mut state) = Self::state(data)? else {
                return Ok(());
            };
            let Some(operation) = state.activation.clone() else {
                return Ok(());
            };
            data.verify_path(&self.paths.data)?;
            let previous = operation.previous.installation(self);
            let candidate = operation.candidate.installation(self);
            match operation.step {
                // An activation whose helper ended before it dispatched Stop holds no consent
                // for a server that still runs: new Terminal Sessions may have started since.
                // Nothing native happened, so it is abandoned and the update stays pending.
                Step::Admitted if !fresh && !state.stopped && self.supervisor.running()? => {
                    let _intent = data.lock("service-intent.lock", false)?;
                    let mut state = Self::state(data)?.ok_or(CoreError::NotInstalled)?;
                    if state
                        .activation
                        .as_ref()
                        .is_some_and(|current| current.id == operation.id)
                    {
                        state.activation = None;
                        data.write_json(c"service.json", &state)?;
                    }
                    let _ = self.supervisor.disarm_recovery();
                    return policy;
                }
                Step::Admitted => {
                    self.verify_choice(&previous)?;
                    self.verify_choice(&candidate)?;
                    self.supervisor.check(&self.runtime(&state), false)?;
                    // On Linux the boot entry is armed before Stop, so a helper that ends or a
                    // reboot anywhere between Stop and the candidate's start still finishes.
                    if self.supervisor.arms_before_stop() {
                        self.supervisor.arm_recovery(&previous.directory)?;
                    }
                    // Durable dispatch marker precedes the native call. Interruption in this
                    // gap requires intervention if the old process remains live; never resend.
                    self.set_step(data, operation.id, Step::StopDispatched)?;
                    if !state.stopped {
                        let server = self.supervisor.server_process();
                        self.supervisor.stop()?;
                        self.wait_running(false)?;
                        // A person confirmed this update, which refused while any process
                        // was outside its Terminal Sessions, so what remains is theirs.
                        self.end_leftovers(server, super::Cover::Checked);
                    }
                }
                Step::StopDispatched => {
                    self.supervisor.check(&self.runtime(&state), false)?;
                    self.wait_quiescent(data, &operation, operation.original_run.as_ref(), false)?;
                    let _intent = data.lock("service-intent.lock", false)?;
                    state = Self::state(data)?.ok_or(CoreError::NotInstalled)?;
                    let _writes = data
                        .lock("worktree.lock", true)
                        .map_err(|_| CoreError::CleanupUnresolved)?;
                    let _setup = data.lock("setup.lock", false)?;
                    let saved = take_snapshot(data)?;
                    let current = state
                        .activation
                        .as_mut()
                        .ok_or(CoreError::ActivationUnresolved)?;
                    current.saved = Some(saved);
                    current.step = Step::Quiescent;
                    state.run = None;
                    data.write_json(c"service.json", &state)?;
                }
                Step::Quiescent => {
                    self.require_quiescent(&state)?;
                    self.verify_choice(&previous)?;
                    self.verify_choice(&candidate)?;
                    // From here until the activation settles, the registration may name a
                    // candidate that never starts. A power loss is then recovered at the next
                    // boot by the previous runtime, through its own boot entry.
                    self.supervisor.arm_recovery(&previous.directory)?;
                    self.supervisor
                        .replace(&previous.directory, &candidate.directory)?;
                    self.set_step(data, operation.id, Step::RegistrationReplaced)?;
                }
                Step::RegistrationReplaced => {
                    self.require_quiescent(&state)?;
                    self.supervisor.check(&candidate.directory, false)?;
                    let _intent = data.lock("service-intent.lock", false)?;
                    state = Self::state(data)?.ok_or(CoreError::NotInstalled)?;
                    state.installation = operation.candidate.digest.clone();
                    state
                        .activation
                        .as_mut()
                        .ok_or(CoreError::ActivationUnresolved)?
                        .step = Step::Approved;
                    data.write_json(c"service.json", &state)?;
                }
                Step::Approved => {
                    // A launcher failure never stops the candidate; clients read it as Outdated.
                    self.repoint_cli_locked(&self.runtime(&state));
                    self.require_quiescent(&state)?;
                    self.verify_choice(&candidate)?;
                    if state.stopped {
                        self.set_step(data, operation.id, Step::Completed)?;
                        continue;
                    }
                    if !start {
                        return policy;
                    }
                    self.supervisor.check(&self.runtime(&state), false)?;
                    self.supervisor.prepare_start()?;
                    // systemd refuses to start the unit while processes remain in it. Nothing
                    // records a dispatch that cannot start; recovery resumes here once they end.
                    self.require_startable()?;
                    self.change(data, operation.id, |operation| {
                        operation.step = Step::StartDispatched;
                        operation.started_at = Some(unix_now());
                    })?;
                    dispatched(operation.id, Step::StartDispatched);
                    if self.supervisor.start().is_err() {
                        // The candidate may have become ready before its Start reported failure.
                        self.transition(
                            data,
                            operation.id,
                            Step::StartDispatched,
                            Step::StartFailed,
                        )?;
                        continue;
                    }
                    if let Err(error) = self.supervisor.set_automatic_start(state.automatic_start) {
                        policy = Err(error);
                    }
                }
                Step::StartDispatched => {
                    // The candidate marks readiness durably before it publishes its endpoint.
                    // Neither a timeout nor an absent process permits another native Start.
                    if !self.await_step(data, &operation, Step::StartDispatched)? {
                        // Readiness may commit after the wait read the step for the last time.
                        self.transition(
                            data,
                            operation.id,
                            Step::StartDispatched,
                            Step::StartFailed,
                        )?;
                    }
                }
                Step::Completed if operation.ready || state.stopped => {
                    self.repoint_cli_locked(&self.runtime(&state));
                    if operation.ready {
                        runtime::updates::record_completed(data, &operation.candidate.digest)?;
                        remove_snapshot(data)?;
                        self.settle_startup(&state)?;
                        self.supervisor.disarm_recovery()?;
                        // No return is left, so the previous installation goes.
                        let _ = runtime::updates::retire_obsolete(self);
                    }
                    return policy;
                }
                Step::Completed => {
                    // Ready is recorded by the candidate's own run. A running candidate that
                    // is not ready yet stays Activating until its deadline passes.
                    return policy;
                }
                Step::StartFailed => {
                    // Durable dispatch marker precedes the Stop of the candidate.
                    self.set_step(data, operation.id, Step::ReturnStopDispatched)?;
                    if self.supervisor.running()? {
                        self.supervisor.stop()?;
                        self.wait_running(false)?;
                    }
                }
                Step::ReturnStopDispatched => {
                    self.wait_quiescent(data, &operation, operation.candidate_run.as_ref(), true)?;
                    // Only a Start this process watched to its end measured the version. A
                    // helper that resumes the return after a reboot, logout or crash finds no
                    // watch, so the version stays pending.
                    let resumed = watches()
                        .get(&(operation.id, Step::StartDispatched))
                        .is_none_or(|watch| watch.resumed);
                    let failure = self.classify(resumed);
                    let _intent = data.lock("service-intent.lock", false)?;
                    state = Self::state(data)?.ok_or(CoreError::NotInstalled)?;
                    let _writes = data
                        .lock("worktree.lock", true)
                        .map_err(|_| CoreError::CleanupUnresolved)?;
                    let _setup = data.lock("setup.lock", false)?;
                    restore_snapshot(data, operation.saved.ok_or(CoreError::UnsafeStorage)?)?;
                    // A candidate that migrated the data left the backup it took first. This
                    // runtime's own generation comes back from it. Data it still can't read
                    // refuses at its start.
                    match crate::migration::core_data::run_locked(&self.paths.data, true) {
                        Ok(_)
                        | Err(CoreError::IncompatibleState | CoreError::DataResetRequired) => {}
                        Err(error) => return Err(error),
                    }
                    self.verify_choice(&previous)?;
                    self.supervisor
                        .replace(&candidate.directory, &previous.directory)?;
                    state.installation = operation.previous.digest.clone();
                    state.run = None;
                    let current = state
                        .activation
                        .as_mut()
                        .ok_or(CoreError::ActivationUnresolved)?;
                    current.step = Step::ReturnApproved;
                    // The runtime this returns to reads the journal and the update record, and
                    // one of 0.11.2 or earlier knows no `Interrupted`. The update record keeps
                    // the interruption where only this runtime reads it, before the journal
                    // names a transient failure every runtime knows, so whichever runtime
                    // applies the journal's outcome finds it already recorded.
                    if failure == StartFailure::Interrupted {
                        runtime::updates::record_start_failure(
                            data,
                            operation.id,
                            &operation.candidate.digest,
                            &operation.candidate.version,
                            failure,
                        )?;
                    }
                    current.failure = Some(match failure {
                        StartFailure::Interrupted => StartFailure::PortInUse,
                        failure => failure,
                    });
                    data.write_json(c"service.json", &state)?;
                    runtime::updates::record_start_failure(
                        data,
                        operation.id,
                        &operation.candidate.digest,
                        &operation.candidate.version,
                        failure,
                    )?;
                }
                Step::ReturnApproved => {
                    self.repoint_cli_locked(&self.runtime(&state));
                    self.require_quiescent(&state)?;
                    if state.stopped {
                        self.set_step(data, operation.id, Step::Returned)?;
                        continue;
                    }
                    if !start {
                        return policy;
                    }
                    self.supervisor.check(&self.runtime(&state), false)?;
                    self.supervisor.prepare_start()?;
                    self.require_startable()?;
                    self.change(data, operation.id, |operation| {
                        operation.step = Step::ReturnStartDispatched;
                        operation.started_at = Some(unix_now());
                    })?;
                    dispatched(operation.id, Step::ReturnStartDispatched);
                    self.supervisor.start()?;
                    if let Err(error) = self.supervisor.set_automatic_start(state.automatic_start) {
                        policy = Err(error);
                    }
                }
                Step::ReturnStartDispatched => {
                    // The previous version's own run records Returned once it is ready. One
                    // that misses the deadline leaves the outcome unresolved.
                    if !self.await_step(data, &operation, Step::ReturnStartDispatched)? {
                        return Err(CoreError::ActivationUnresolved);
                    }
                }
                Step::Returned => {
                    self.repoint_cli_locked(&self.runtime(&state));
                    remove_snapshot(data)?;
                    self.settle_startup(&state)?;
                    self.supervisor.disarm_recovery()?;
                    // A skipped candidate goes; one that stays pending stays.
                    let _ = runtime::updates::retire_obsolete(self);
                    return policy;
                }
            }
        }
    }
    /// Waits until the started server's own run moves `operation` on from `step`, or until the
    /// readiness deadline from its dispatch. Returns whether it moved on.
    ///
    /// The deadline runs on this process's monotonic clock. A Start that another process watched
    /// was interrupted by a reboot, logout or crash, so its window starts again now, and a miss
    /// counts as [`StartFailure::Interrupted`], never as a version that is not ready.
    fn await_step(
        &self,
        data: &Directory,
        operation: &Operation,
        step: Step,
    ) -> Result<bool, CoreError> {
        let deadline = watches()
            .entry((operation.id, step))
            .or_insert_with(|| Watch {
                since: Instant::now(),
                resumed: true,
            })
            .since
            + self.supervisor.ready_deadline();
        loop {
            let current = Self::state(data)?
                .and_then(|state| state.activation)
                .filter(|current| current.id == operation.id)
                .map(|current| current.step);
            if current != Some(step) {
                return Ok(true);
            }
            if Instant::now() >= deadline {
                return Ok(false);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    /// Waits for the stopped server's cleanup, refusing a run other than `expected`.
    ///
    /// A candidate that never became ready published no endpoint and admitted no client, so it
    /// started no Terminal Session. With `unready_candidate`, its own run counts as ended once
    /// the service manager stopped it and its instance lock and endpoint prove it gone, even
    /// when it failed or crashed during startup without recording its end.
    fn wait_quiescent(
        &self,
        data: &Directory,
        operation: &Operation,
        expected: Option<&Run>,
        unready_candidate: bool,
    ) -> Result<(), CoreError> {
        // A Stop already dispatched may still be draining the server, as when the helper that
        // dispatched it ended. Watch it finish, within the service manager's timeout, and never
        // send it again.
        let stopping = Instant::now() + self.supervisor.stop_timeout();
        while self.supervisor.running()? {
            // The Stop may finish between the two reads, so a server that no longer runs is
            // read once more before recovery gives up.
            if !self.supervisor.stopping()? && self.supervisor.running()? {
                return Err(CoreError::ActivationUnresolved);
            }
            if Instant::now() >= stopping {
                return Err(CoreError::ActivationUnresolved);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let state = Self::state(data)?.ok_or(CoreError::NotInstalled)?;
            if state.run.as_ref().is_some_and(|run| Some(run) != expected) {
                return Err(CoreError::ActivationUnresolved);
            }
            let ended = unready_candidate
                && !operation.ready
                && expected.is_some()
                && state.run.as_ref() == expected;
            let cleanup = if ended { Ok(()) } else { check_cleanup(&state) };
            match cleanup.and_then(|()| self.prove_quiescent()) {
                Ok(()) => return Ok(()),
                Err(CoreError::CleanupUnresolved)
                    if Instant::now() < deadline && !operation.failed =>
                {
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(error) => return Err(error),
            }
        }
    }
    /// Why the candidate did not become ready. Disk full, a network port another program holds
    /// and a `resumed` watch are transient: they say nothing about the version.
    fn classify(&self, resumed: bool) -> StartFailure {
        if runtime::updates::storage_full(&self.paths.data, 64 * 1024 * 1024) {
            return StartFailure::DiskFull;
        }
        if let Ok((Some(policy), true, _)) = crate::direct::observe(&self.paths)
            && std::net::UdpSocket::bind(policy.bind)
                .is_err_and(|error| error.kind() == std::io::ErrorKind::AddrInUse)
        {
            return StartFailure::PortInUse;
        }
        if resumed {
            return StartFailure::Interrupted;
        }
        StartFailure::NotReady
    }
    fn require_quiescent(&self, state: &State) -> Result<(), CoreError> {
        if self.supervisor.running()? {
            return Err(CoreError::ActivationUnresolved);
        }
        check_cleanup(state)?;
        self.prove_quiescent()
    }
    /// Moves the activation from `from` to `to` only if it is still at `from`, in one hold of
    /// the intent lock that the started server's readiness also takes.
    fn transition(
        &self,
        data: &Directory,
        id: [u8; 32],
        from: Step,
        to: Step,
    ) -> Result<(), CoreError> {
        let _intent = data.lock("service-intent.lock", false)?;
        let mut state = Self::state(data)?.ok_or(CoreError::NotInstalled)?;
        let operation = state
            .activation
            .as_mut()
            .ok_or(CoreError::ActivationUnresolved)?;
        if operation.id != id {
            return Err(CoreError::Changed);
        }
        if operation.step != from {
            return Ok(());
        }
        operation.step = to;
        operation.failed = false;
        data.write_json(c"service.json", &state)
    }
    fn set_step(&self, data: &Directory, id: [u8; 32], step: Step) -> Result<(), CoreError> {
        self.change(data, id, |operation| operation.step = step)
    }
    fn change(
        &self,
        data: &Directory,
        id: [u8; 32],
        edit: impl FnOnce(&mut Operation),
    ) -> Result<(), CoreError> {
        let _intent = data.lock("service-intent.lock", false)?;
        let mut state = Self::state(data)?.ok_or(CoreError::NotInstalled)?;
        let operation = state
            .activation
            .as_mut()
            .ok_or(CoreError::ActivationUnresolved)?;
        if operation.id != id {
            return Err(CoreError::Changed);
        }
        edit(operation);
        operation.failed = false;
        data.write_json(c"service.json", &state)
    }
}

/// Copies the retained state beside itself and returns the copy's digest.
fn take_snapshot(data: &Directory) -> Result<[u8; 32], CoreError> {
    for (live, copy) in SNAPSHOT {
        data.copy_record(live, copy)?;
    }
    snapshot_digest(data, 1)
}

/// Restores the retained state from the snapshot whose digest is `saved`.
fn restore_snapshot(data: &Directory, saved: [u8; 32]) -> Result<(), CoreError> {
    if snapshot_digest(data, 1)? != saved {
        return Err(CoreError::UnsafeStorage);
    }
    for (live, copy) in SNAPSHOT {
        data.copy_record(copy, live)?;
    }
    Ok(())
}

fn remove_snapshot(data: &Directory) -> Result<(), CoreError> {
    for (_, copy) in SNAPSHOT {
        data.remove_record(copy)?;
    }
    Ok(())
}

/// The digest of the retained-state files at `side` of [`SNAPSHOT`]: 0 live, 1 the copy.
/// Presence is distinct from a JSON null document.
fn snapshot_digest(data: &Directory, side: usize) -> Result<[u8; 32], CoreError> {
    let mut digest = ring::digest::Context::new(&ring::digest::SHA256);
    digest.update(b"spaceterm-core-retained-state-1\0");
    for pair in SNAPSHOT {
        let name = [pair.0, pair.1][side]
            .to_str()
            .map_err(|_| CoreError::UnsafeStorage)?;
        digest.update(pair.0.to_bytes_with_nul());
        match data.read_json::<serde_json::Value>(name)? {
            None => digest.update(b"absent\0"),
            Some(value) => {
                let bytes = zeroize::Zeroizing::new(
                    serde_json::to_vec(&value).map_err(|_| CoreError::StorageUnavailable)?,
                );
                digest.update(b"present\0");
                digest.update(&(bytes.len() as u64).to_be_bytes());
                digest.update(&bytes);
            }
        }
    }
    digest
        .finish()
        .as_ref()
        .try_into()
        .map_err(|_| CoreError::StorageUnavailable)
}

pub(super) fn confirmation_token(value: &impl Serialize) -> Result<String, CoreError> {
    let bytes = serde_json::to_vec(value).map_err(|_| CoreError::StorageUnavailable)?;
    Ok(ring::digest::digest(&ring::digest::SHA256, &bytes)
        .as_ref()
        .iter()
        .map(|v| format!("{v:02x}"))
        .collect())
}

/// Whether two verified release versions identify an ordinary update as a downgrade.
/// Development commits have no inferred ordering. This says nothing about protocol compatibility.
pub fn is_released_downgrade(candidate: &str, approved: &str) -> bool {
    let candidate: Vec<_> = candidate.split('.').collect();
    let approved: Vec<_> = approved.split('.').collect();
    if candidate.len() != 3
        || approved.len() != 3
        || candidate
            .iter()
            .chain(&approved)
            .any(|part| part.is_empty() || !part.bytes().all(|v| v.is_ascii_digit()))
    {
        return false;
    }
    candidate
        .iter()
        .map(|v| (v.len(), *v))
        .cmp(approved.iter().map(|v| (v.len(), *v)))
        .is_lt()
}

/// Mark readiness durably before publishing an endpoint or admitting any client work.
pub(crate) fn ready(paths: &Paths) -> Result<(), CoreError> {
    let data = Directory::open(&paths.data, false)?;
    let _intent = data.lock("service-intent.lock", false)?;
    let Some(mut state) = Service::state(&data)? else {
        return Ok(());
    };
    let Some(operation) = state.activation.as_mut() else {
        return Ok(());
    };
    if operation.step == Step::ReturnStartDispatched && !state.stopped {
        operation.step = Step::Returned;
        data.write_json(c"service.json", &state)?;
    } else if matches!(operation.step, Step::StartDispatched | Step::Completed)
        && !operation.ready
        && !state.stopped
    {
        if operation.candidate_run.is_none() || operation.candidate_run != state.run {
            return Err(CoreError::ActivationUnresolved);
        }
        operation.ready = true;
        operation.failed = false;
        operation.step = Step::Completed;
        data.write_json(c"service.json", &state)?;
    } else if operation.pending() {
        return Err(CoreError::ActivationUnresolved);
    }
    Ok(())
}

pub(super) fn admit_run(state: &mut State, run: &Run) -> Result<(), CoreError> {
    // The previous version starting again after a return is no candidate run.
    if state
        .activation
        .as_ref()
        .is_some_and(|operation| operation.step == Step::ReturnStartDispatched)
    {
        return Ok(());
    }
    if let Some(operation) = state.activation.as_mut()
        && (operation.pending() || (operation.step == Step::Completed && !operation.ready))
    {
        if !matches!(operation.step, Step::StartDispatched | Step::Completed)
            || operation.candidate_run.is_some()
        {
            return Err(CoreError::ActivationUnresolved);
        }
        operation.candidate_run = Some(run.clone());
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests;

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}
