//! Pane selection, bindings, the Active Client, input and lifecycle for the server's Pane host.
//!
//! Every client of a Pane binds its own channel to the Pane's Terminal Session, and any of them
//! may write input. The client whose focus last landed on the Pane, or that last used it, is its
//! Active Client: the Terminal Session takes its size, and native effects and terminal semantics
//! go to it (ADR 0069).
use super::*;
use std::collections::VecDeque;

/// Pane-wide Input serials of one binding that wait for their bytes, each with the binding's own
/// serial. Every binding numbers its Input from 1, and the Terminal Session counts every
/// binding's Input in one Pane-wide sequence, so each channel's frames report its own serials.
#[derive(Default)]
pub(super) struct Serials {
    pending: VecDeque<(u32, u32)>,
    /// The highest own serial whose Pane-wide serial a screen or progress reached.
    written: u32,
}

/// Pending serials one binding keeps. A newer serial replaces the newest waiting one beyond
/// this bound, so the reported serial is late but never ahead of the PTY.
const MAX_PENDING_SERIALS: usize = 64;

impl Serials {
    fn note(&mut self, pane: u32, own: u32) {
        if self.pending.len() < MAX_PENDING_SERIALS {
            self.pending.push_back((pane, own));
        } else if let Some(newest) = self.pending.back_mut() {
            *newest = (pane, own);
        }
    }

    /// This binding's own serial once the PTY accepted Pane-wide serial `pane`.
    pub(super) fn own(&self, pane: u32) -> u32 {
        self.pending
            .iter()
            .take_while(|(serial, _)| *serial <= pane)
            .last()
            .map_or(self.written, |(_, own)| *own)
    }

    /// Forgets the serials a screen captured at Pane-wide serial `pane` already reports.
    pub(super) fn advance(&mut self, pane: u32) {
        while let Some(&(serial, own)) = self.pending.front()
            && serial <= pane
        {
            self.written = own;
            self.pending.pop_front();
        }
    }
}

impl CorePaneHost {
    fn restored(&self) -> Result<Reply, Refusal> {
        let identity = self.identity.as_ref().ok_or(Refusal::Missing)?;
        Ok(Reply::Restored {
            fresh: false,
            session_ended: self.dormant.map(|dormant| dormant.end),
            recovery: Some(pane::directories::Target {
                boot: self.boot,
                pane: identity.pane,
                original: identity.startup_directory().to_owned(),
            }),
            directory_unavailable: self.directory_unavailable,
            core: self.boot,
            workspace: identity.workspace,
            tab: identity.tab,
            pane: identity.pane,
        })
    }
    /// Keeps the directory the owning shell confirmed, so the Pane's next Session starts there.
    pub(super) fn retain_directory(&mut self) {
        let confirmed = self
            .pane
            .as_ref()
            .and_then(|pane| pane.runtime.metadata_snapshot())
            .and_then(|metadata| {
                metadata
                    .confirmed_directory
                    .as_ref()
                    .map(|path| std::path::PathBuf::from(path.as_ref()))
            });
        if let (Some(directory), Some(identity)) = (confirmed, &mut self.identity)
            && identity.confirmed_directory.as_ref() != Some(&directory)
        {
            // Only owning-shell markers supply this candidate. Validate on the owning host
            // before retaining it, and again when a later runtime starts.
            if let Ok(directory) = local_filesystem().validate_directory(&directory) {
                identity.confirmed_directory = Some(directory.path().to_owned());
            }
        }
    }
    fn startup_directory(&mut self) -> Result<ValidatedLocalDirectory, Refusal> {
        local_filesystem()
            .validate_directory(
                self.identity
                    .as_ref()
                    .ok_or(Refusal::Missing)?
                    .startup_directory(),
            )
            .map_err(|_| {
                self.directory_unavailable = true;
                Refusal::DirectoryUnavailable
            })
    }
    /// Starts this Pane's Session in its startup directory, with `device` as its Active Client.
    /// A client without a size starts the Session at the server default and stays inactive.
    pub(super) fn start(
        &mut self,
        device: [u8; 32],
        connection: [u8; 32],
        size: Option<PaneSize>,
        style: Option<PresentationStyle>,
    ) -> Result<Lease, Refusal> {
        if let Some(size) = size {
            size.validate().map_err(|_| Refusal::Unsupported)?;
        }
        let directory = self.startup_directory()?;
        self.start_directory(device, connection, size, style, directory)
    }
    /// Starts this Pane's first Session in its startup directory and binds `device` without
    /// making it Active. A client without a size starts it at the server default.
    pub(super) fn start_unclaimed(
        &mut self,
        device: [u8; 32],
        connection: [u8; 32],
        size: Option<PaneSize>,
        style: Option<PresentationStyle>,
    ) -> Result<Lease, Refusal> {
        if let Some(size) = size {
            size.validate().map_err(|_| Refusal::Unsupported)?;
        }
        let directory = self.startup_directory()?;
        let pane = self.start_session(size.unwrap_or(DEFAULT_SIZE), style, directory)?;
        pane.bind(device, connection, size, None)
    }
    /// Starts a Session in `directory` with `device` as its Active Client, unless it has no size.
    pub(super) fn start_directory(
        &mut self,
        device: [u8; 32],
        connection: [u8; 32],
        size: Option<PaneSize>,
        style: Option<PresentationStyle>,
        directory: ValidatedLocalDirectory,
    ) -> Result<Lease, Refusal> {
        let grant = self.dormant.map(|dormant| {
            (
                dormant.device,
                dormant.attachment_generation,
                dormant.control_epoch,
            )
        });
        let pane = self.start_session(size.unwrap_or(DEFAULT_SIZE), style, directory)?;
        // A restarted Session keeps the ended Pane's grant, so its epoch only moves on.
        if let Some((device, attachment, epoch)) = grant {
            pane.device = device;
            pane.attachment_generation = attachment;
            pane.control_epoch = epoch;
        }
        let lease = pane.bind(device, connection, size, None)?;
        pane.activate(&lease)?;
        Ok(lease)
    }
    /// Starts a Session in `directory` that no client is bound to yet.
    fn start_session(
        &mut self,
        size: PaneSize,
        style: Option<PresentationStyle>,
        directory: ValidatedLocalDirectory,
    ) -> Result<&mut OwnedPane, Refusal> {
        self.directory_unavailable = false;
        self.failed_directory_session = None;
        let target = PaneTarget {
            core: self.boot,
            session: nonce().map_err(|_| Refusal::Failed)?,
        };
        let mut plan = LocalTerminalLaunchPlan::new(directory).without_client_effects();
        if let (Some(context), Some(identity)) = (&self.session_context, &self.identity) {
            plan = plan.in_session(crate::platform::shell_launch::SessionEnvironment {
                identity: context.identity.clone(),
                core: context.core,
                pane: identity.pane,
                session: target.session,
                cli: context.cli.clone(),
            });
        }
        let runtime = self
            .factory
            .start_runtime(
                geometry(size),
                plan,
                appearance(style, 1).map_err(|_| Refusal::Failed)?,
            )
            .map_err(|_| Refusal::Failed)?;
        let subscription = runtime.subscribe_notifying(
            self.notifier
                .as_ref()
                .map(|notifier| notifier(target.session)),
        );
        if self.close_activity_demand {
            runtime.set_close_activity_demand(true);
        }
        let ended_restart = self.dormant.map(|dormant| dormant.end);
        self.dormant = None;
        self.preview_cleared = None;
        Ok(self.pane.insert(OwnedPane {
            device: None,
            attachment_generation: None,
            control_epoch: 1,
            target,
            bindings: Vec::new(),
            active: None,
            input_owner: None,
            serial: 0,
            effect_authority: (false, false),
            runtime,
            subscription,
            screen: None,
            observed: false,
            ended: false,
            end: None,
            failed: false,
            directory_failed: false,
            ended_restart,
            appearance_generation: 1,
            screen_generation: 0,
            size,
            effects: NativeEffects::default(),
            accessibility: accessibility::Accessibility::new(Arc::clone(self.factory.counters())),
            metadata_revision: 0,
            last_close_activity: Default::default(),
        }))
    }
    /// Binds `device` to this Pane. An explicit selection makes it Active, and so does a passive
    /// one that `resume`s the Active Client it already is. Only an explicit selection starts the
    /// first Session.
    pub(super) fn select(
        &mut self,
        device: [u8; 32],
        connection: [u8; 32],
        explicit: bool,
        resume: bool,
        size: Option<PaneSize>,
        style: Option<PresentationStyle>,
    ) -> Result<Reply, Refusal> {
        if let Some(size) = size {
            size.validate().map_err(|_| Refusal::Unsupported)?;
        }
        self.reconcile_selection()?;
        if let Some(pane) = &mut self.pane {
            let lease = pane.bind(device, connection, size, style)?;
            if explicit || resume {
                pane.activate(&lease)?;
            }
            return Ok(Reply::Attached { lease });
        }
        if self.identity.is_none() {
            return Err(Refusal::Missing);
        }
        // Observing a restarted server never grants first-use intent, and a selection never
        // starts a Session that ended in this run, even one whose exit this selection noticed.
        if !explicit || self.dormant.is_some() {
            return self.restored();
        }
        self.start(device, connection, size, style)
            .map(|lease| Reply::Attached { lease })
    }

    pub(super) fn retire_exited(&mut self) -> Result<(), Refusal> {
        let Some(pane) = &mut self.pane else {
            return Ok(());
        };
        pane.drain();
        if pane.directory_failed {
            pane.runtime
                .shutdown_and_wait(Duration::from_secs(5))
                .map_err(|_| Refusal::CleanupUnresolved)?;
            self.failed_directory_session = Some(pane.target);
            if let Some(end) = pane.ended_restart {
                self.dormant = Some(DormantPane {
                    device: pane.device,
                    attachment_generation: pane.attachment_generation,
                    control_epoch: pane.control_epoch,
                    end,
                    session: None,
                });
            }
            self.pane = None;
            self.directory_unavailable = true;
            return Ok(());
        }
        if pane.ended {
            pane.runtime
                .shutdown_and_wait(Duration::from_secs(5))
                .map_err(|_| Refusal::CleanupUnresolved)?;
            // An exit that keeps the Pane under ADR 0053 keeps its Active Client too, so every
            // client can say why the shell ended. Its output goes with the runtime.
            if let Some(end) = pane.end {
                self.dormant = Some(DormantPane {
                    device: pane.device,
                    attachment_generation: pane.attachment_generation,
                    control_epoch: pane.control_epoch,
                    end,
                    session: Some(pane.target),
                });
                self.pane = None;
                return Ok(());
            }
            // Any other exit closes the Pane even without a subscribed client. Keep its final
            // screen until its channels receive it, but never retain it across a restart.
            self.identity = None;
        }
        Ok(())
    }
    pub(super) fn discard_preview(&mut self, session: [u8; 32]) {
        if self
            .pane
            .as_ref()
            .is_some_and(|pane| pane.target.session == session)
            || self.dormant.is_some_and(|dormant| {
                dormant
                    .session
                    .is_some_and(|target| target.session == session)
            })
        {
            self.preview_cleared = Some(session);
        }
    }
    pub(super) fn end_session(&mut self, session: [u8; 32]) -> Result<(), Refusal> {
        let Some(pane) = self.pane.as_ref().filter(|p| p.target.session == session) else {
            return Ok(());
        };
        self.dormant = Some(DormantPane {
            device: pane.device,
            attachment_generation: pane.attachment_generation,
            control_epoch: pane.control_epoch,
            end: pane::SessionEnd::EndAllSessions,
            session: Some(pane.target),
        });
        // Use ordinary shutdown to end input and effects and wait for native cleanup, but keep
        // the Pane and its Active Client rather than retiring an ordinary exit.
        self.shutdown().map_err(|_| Refusal::CleanupUnresolved)
    }
    /// Start Session of an ended Pane: every client sees the same ended Pane, so any of them may
    /// start it, and a client with a size becomes its Active Client. The grant moves first, so a
    /// start the directory refuses still leaves this client Active on the ended Pane. A client
    /// without a size, such as the CLI, starts it and leaves the grant where it was.
    pub(super) fn start_ended(
        &mut self,
        device: [u8; 32],
        connection: [u8; 32],
        attachment_generation: Option<u64>,
        size: Option<PaneSize>,
        style: Option<PresentationStyle>,
    ) -> Result<Reply, Refusal> {
        if self.pane.is_some() {
            return Err(Refusal::Stale);
        }
        let dormant = self.dormant.as_mut().ok_or(Refusal::Stale)?;
        if size.is_some() {
            if dormant.device != Some(device) {
                dormant.control_epoch = dormant
                    .control_epoch
                    .checked_add(1)
                    .ok_or(Refusal::Capacity)?;
            }
            dormant.device = Some(device);
            dormant.attachment_generation = attachment_generation;
        }
        self.start(device, connection, size, style)
            .map(|lease| Reply::Attached { lease })
    }
    pub(super) fn reconcile_selection(&mut self) -> Result<(), Refusal> {
        self.retire_exited()?;
        let Some(pane) = &self.pane else {
            return Ok(());
        };
        if pane.ended {
            // The exit closed the Pane; its runtime stays until its channels see the end.
            if pane.end.is_none() && !pane.bindings.is_empty() {
                return Err(Refusal::Missing);
            }
            self.pane = None;
        } else if pane.failed {
            return Err(Refusal::Failed);
        }
        Ok(())
    }
}
impl OwnedPane {
    /// Binds a new channel of `device` over `connection`, replacing that connection's earlier
    /// binding. `size` is the client's size for the Pane; without one it never becomes Active.
    pub(super) fn bind(
        &mut self,
        device: [u8; 32],
        connection: [u8; 32],
        size: Option<PaneSize>,
        style: Option<PresentationStyle>,
    ) -> Result<Lease, Refusal> {
        let appearance = match style {
            Some(style) => Some(
                appearance(Some(style), self.appearance_generation + 1)
                    .map_err(|_| Refusal::Failed)?,
            ),
            None => None,
        };
        let replaced: Vec<_> = self
            .bindings
            .iter()
            .filter(|binding| binding.lease.connection == connection)
            .map(|binding| binding.lease.control)
            .collect();
        for control in replaced {
            self.unbind(control);
        }
        let lease = Lease {
            core: self.target.core,
            session: self.target.session,
            control: nonce().map_err(|_| Refusal::Failed)?,
            connection,
        };
        self.bindings.push(Binding {
            lease,
            device,
            attachment_generation: None,
            size,
            focus_generation: 0,
            focus: FocusTarget::Unfocused,
            pending_paste: None,
            presentable: true,
            semantics: false,
            serials: Serials::default(),
            graphics_transfer: None,
        });
        self.apply_presentable();
        if let Some(appearance) = appearance {
            self.appearance_generation += 1;
            self.runtime.update_appearance(appearance);
        }
        Ok(lease)
    }

    /// The index of the binding `device` holds under `lease` over `connection`.
    pub(super) fn binding(
        &self,
        device: [u8; 32],
        connection: [u8; 32],
        lease: &Lease,
    ) -> Result<usize, Refusal> {
        self.bindings
            .iter()
            .position(|binding| {
                binding.lease == *lease
                    && binding.device == device
                    && binding.lease.connection == connection
            })
            .ok_or(Refusal::Stale)
    }

    pub(super) fn bound(&self, lease: &Lease) -> Option<&Binding> {
        self.bindings.iter().find(|binding| binding.lease == *lease)
    }

    fn index(&self, lease: &Lease) -> Result<usize, Refusal> {
        self.bindings
            .iter()
            .position(|binding| binding.lease == *lease)
            .ok_or(Refusal::Stale)
    }

    fn is_active(&self, index: usize) -> bool {
        self.active == Some(self.bindings[index].lease.control)
    }

    fn owns_input(&self, index: usize) -> bool {
        self.input_owner == Some(self.bindings[index].lease.control)
    }

    /// Records the Workspace Attachment a binding was claimed under, which the Active Client
    /// grant carries while the binding is Active.
    pub(super) fn set_attachment(&mut self, lease: &Lease, generation: u64) {
        if let Ok(index) = self.index(lease) {
            self.bindings[index].attachment_generation = Some(generation);
            if self.is_active(index) {
                self.attachment_generation = Some(generation);
            }
        }
    }

    /// Makes the client bound to `lease` the Active Client: the Terminal Session takes its size,
    /// and effects and semantics go to its channel. A binding without a size stays as it is.
    /// Returns whether the Terminal Session changed size.
    pub(super) fn activate(&mut self, lease: &Lease) -> Result<bool, Refusal> {
        let index = self.index(lease)?;
        let Some(size) = self.bindings[index].size else {
            return Ok(false);
        };
        if self.is_active(index) {
            return Ok(false);
        }
        let binding = &self.bindings[index];
        if self.device != Some(binding.device) {
            self.control_epoch = self.control_epoch.checked_add(1).ok_or(Refusal::Capacity)?;
            self.device = Some(binding.device);
        }
        self.attachment_generation = binding.attachment_generation;
        self.active = Some(binding.lease.control);
        self.effects.clear();
        self.accessibility.reset();
        self.runtime.release_core_accessibility();
        if binding.semantics {
            self.accessibility.start();
        }
        let focused = binding.focus == FocusTarget::Terminal;
        self.set_effect_focus(Some(focused));
        let resized = size != self.size;
        if resized {
            self.runtime.resize(geometry(size));
            self.size = size;
        }
        self.request_semantics();
        Ok(resized)
    }

    /// Sets the Terminal Session's input focus for the binding that owns input. It also moves
    /// the clipboard authority, which [`Self::sync_effect_focus`] restores.
    fn runtime_focus(&mut self, focused: bool) {
        self.runtime.focus(focused);
        self.effect_authority.1 = focused;
    }

    /// Sets the clipboard authority to `focus`, which cancels any pending clipboard request.
    fn set_effect_focus(&mut self, focus: Option<bool>) {
        self.runtime.client_effect_focus(focus);
        self.effect_authority = (focus.is_some(), focus == Some(true));
    }

    /// Native effects follow the Active Client's own Terminal Input Focus, never the focus of a
    /// binding that only owns input, such as the CLI's. Another client's focus change leaves an
    /// unchanged authority alone, so the Active Client's pending clipboard request survives it.
    fn sync_effect_focus(&mut self) {
        let focus = self
            .active
            .and_then(|active| self.bindings.iter().find(|b| b.lease.control == active))
            .map(|active| active.focus == FocusTarget::Terminal);
        if (focus.is_some(), focus == Some(true)) != self.effect_authority {
            self.set_effect_focus(focus);
        }
    }

    /// The binding at `index` focused the Pane or wrote input to it: the Terminal Session follows
    /// its focus, and its client becomes Active. Returns whether the Terminal Session changed
    /// size.
    fn interact(&mut self, index: usize) -> Result<bool, Refusal> {
        self.own_input(index);
        let lease = self.bindings[index].lease;
        self.activate(&lease)
    }

    /// Makes the Terminal Session follow the focus of the binding at `index`, which focused the
    /// Pane or wrote input to it. Another binding's pointer gesture and pending paste end.
    fn own_input(&mut self, index: usize) {
        if self.owns_input(index) {
            return;
        }
        if let Some(owner) = self.input_owner.and_then(|control| {
            self.bindings
                .iter_mut()
                .find(|b| b.lease.control == control)
        }) && let Some(id) = owner.pending_paste.take()
        {
            self.runtime
                .resolve_paste(PasteConfirmationId::new(id), PasteDecision::Cancel);
        }
        self.runtime.cancel_application_pointer();
        let (focused, control) = {
            let binding = &self.bindings[index];
            (
                binding.focus == FocusTarget::Terminal,
                binding.lease.control,
            )
        };
        self.runtime_focus(focused);
        self.input_owner = Some(control);
        self.sync_effect_focus();
    }

    /// Forgets the binding `control`. An Active Client that unbinds stays the Pane's grant
    /// holder, so no other client becomes Active until it focuses or uses the Pane.
    pub(super) fn unbind(&mut self, control: [u8; 32]) {
        let Some(index) = self
            .bindings
            .iter()
            .position(|binding| binding.lease.control == control)
        else {
            return;
        };
        let binding = self.bindings.remove(index);
        if let Some(id) = binding.pending_paste {
            self.runtime
                .resolve_paste(PasteConfirmationId::new(id), PasteDecision::Cancel);
        }
        if self.active == Some(control) {
            self.active = None;
            self.effects.clear();
            self.accessibility.end();
            self.runtime.release_core_accessibility();
            self.set_effect_focus(None);
        }
        if self.input_owner == Some(control) {
            self.runtime.cancel_application_pointer();
            let focus = self
                .active
                .and_then(|active| self.bindings.iter().find(|b| b.lease.control == active))
                .map(|active| (active.lease.control, active.focus));
            self.input_owner = focus.map(|(control, _)| control);
            self.runtime_focus(focus.is_some_and(|(_, focus)| focus == FocusTarget::Terminal));
            self.sync_effect_focus();
        }
        self.apply_presentable();
    }

    /// Forgets every binding of `connection`.
    pub(super) fn unbind_connection(&mut self, connection: [u8; 32]) {
        let controls: Vec<_> = self
            .bindings
            .iter()
            .filter(|binding| binding.lease.connection == connection)
            .map(|binding| binding.lease.control)
            .collect();
        for control in controls {
            self.unbind(control);
        }
    }

    /// Forgets every binding and the Active Client grant of `device`.
    pub(super) fn release_device(&mut self, device: [u8; 32]) {
        let controls: Vec<_> = self
            .bindings
            .iter()
            .filter(|binding| binding.device == device)
            .map(|binding| binding.lease.control)
            .collect();
        for control in controls {
            self.unbind(control);
        }
        if self.device == Some(device) {
            self.device = None;
            self.attachment_generation = None;
        }
    }

    /// Forgets the bindings `device` claimed under Workspace Attachment `generation` or earlier,
    /// and its Active Client grant from that Attachment.
    pub(super) fn release_attachment(&mut self, device: [u8; 32], generation: u64) {
        let controls: Vec<_> = self
            .bindings
            .iter()
            .filter(|binding| {
                binding.device == device
                    && binding
                        .attachment_generation
                        .is_some_and(|claimed| claimed <= generation)
            })
            .map(|binding| binding.lease.control)
            .collect();
        for control in controls {
            self.unbind(control);
        }
        if self.device == Some(device)
            && self
                .attachment_generation
                .is_some_and(|claimed| claimed <= generation)
        {
            self.device = None;
            self.attachment_generation = None;
        }
    }

    /// Ends every binding's input when the Terminal Session exits or fails.
    pub(super) fn end_input(&mut self) {
        for binding in &mut self.bindings {
            binding.focus = FocusTarget::Unfocused;
            binding.pending_paste = None;
            binding.presentable = false;
            binding.graphics_transfer = None;
        }
        self.apply_presentable();
        self.accessibility.end();
        self.runtime.release_core_accessibility();
        self.set_effect_focus(None);
        self.effects.clear();
        self.runtime_focus(false);
    }

    /// Ends the input state of the binding at `index` after its Input failed in the Terminal
    /// Session, as a disconnect of that binding would.
    pub(super) fn fail_input(&mut self, index: usize) {
        let binding = &mut self.bindings[index];
        binding.focus = FocusTarget::Unfocused;
        binding.focus_generation = 0;
        if let Some(id) = binding.pending_paste.take() {
            self.runtime
                .resolve_paste(PasteConfirmationId::new(id), PasteDecision::Cancel);
        }
        if self.owns_input(index) {
            self.runtime.cancel_application_pointer();
            self.runtime_focus(false);
        }
        if self.is_active(index) {
            self.effects.clear();
        }
        self.sync_effect_focus();
    }

    /// Notes that the binding at `lease` enqueued every byte of its Input `serial`.
    pub(super) fn input_written(&mut self, lease: &Lease, serial: u32) {
        let Ok(index) = self.index(lease) else {
            return;
        };
        self.serial = self.serial.saturating_add(1);
        self.runtime.note_input_serial(self.serial);
        self.bindings[index].serials.note(self.serial, serial);
    }

    pub(super) fn focus(
        &mut self,
        index: usize,
        generation: u64,
        target: FocusTarget,
    ) -> Result<Reply, Refusal> {
        if self.ended || self.failed {
            return Err(Refusal::Missing);
        }
        let binding = &self.bindings[index];
        if generation == 0 || generation < binding.focus_generation {
            return Err(Refusal::Stale);
        }
        if generation == binding.focus_generation && target == binding.focus {
            return Ok(Reply::Unchanged);
        }
        // Validate the whole transition before it changes anything another client shares.
        if let FocusTarget::PasteConfirmation { id } = target {
            if binding.pending_paste != Some(id)
                || generation != binding.focus_generation
                || binding.focus != FocusTarget::Terminal
                || !self.owns_input(index)
            {
                return Err(Refusal::Stale);
            }
        } else if generation <= binding.focus_generation {
            return Err(Refusal::Stale);
        }
        // Focus landing on a Pane makes its client Active.
        if target != FocusTarget::Unfocused {
            self.interact(index)?;
        }
        let owner = self.owns_input(index);
        if let FocusTarget::PasteConfirmation { id } = target {
            self.runtime
                .focus_paste_confirmation(PasteConfirmationId::new(id));
            self.effect_authority.1 = false;
        } else {
            // Even a new Terminal generation cancels approvals from a preceding local focus.
            if let Some(id) = self.bindings[index].pending_paste.take() {
                self.runtime
                    .resolve_paste(PasteConfirmationId::new(id), PasteDecision::Cancel);
            }
            if owner {
                self.runtime.cancel_application_pointer();
                self.runtime_focus(target == FocusTarget::Terminal);
            }
        }
        let binding = &mut self.bindings[index];
        binding.focus_generation = generation;
        binding.focus = target;
        // The Active Client's own focus change cancels its pending effects, as any new focus
        // generation does; another client's change leaves them alone.
        if self.is_active(index) {
            self.effects.clear();
            self.set_effect_focus(Some(target == FocusTarget::Terminal));
        } else {
            self.sync_effect_focus();
        }
        Ok(Reply::Unchanged)
    }

    fn require_key_focus(&self, index: usize, key: &KeyInput) -> Result<(), Refusal> {
        let focus = self.bindings[index].focus;
        if focus == FocusTarget::Terminal
            || focus == FocusTarget::FocusedPane && key.is_input_method_commit()
        {
            Ok(())
        } else {
            Err(Refusal::Stale)
        }
    }

    pub(super) fn require_terminal_focus(&self, index: usize) -> Result<(), Refusal> {
        if self.bindings[index].focus == FocusTarget::Terminal {
            Ok(())
        } else {
            Err(Refusal::Stale)
        }
    }

    fn check_generation(&self, index: usize, generation: u64) -> Result<(), Refusal> {
        if self.ended || self.failed {
            return Err(Refusal::Missing);
        }
        if generation == 0 || generation != self.bindings[index].focus_generation {
            return Err(Refusal::Stale);
        }
        Ok(())
    }

    pub(super) fn keys(
        &mut self,
        index: usize,
        generation: u64,
        keys: Vec<Key>,
    ) -> Result<Reply, Refusal> {
        self.check_generation(index, generation)?;
        // Collect only after validating the entire batch. No malformed or ineligible
        // later event may leave an accepted prefix, including a focused-Pane IME commit.
        let keys = keys
            .into_iter()
            .map(|key| {
                let key = decode_key(key).ok_or(Refusal::Unsupported)?;
                self.require_key_focus(index, &key)?;
                Ok(key)
            })
            .collect::<Result<Vec<_>, Refusal>>()?;
        self.interact(index)?;
        for key in keys {
            self.runtime.key(key);
        }
        Ok(Reply::Unchanged)
    }

    pub(super) fn input(
        &mut self,
        index: usize,
        generation: u64,
        input: InteractiveInput,
    ) -> Result<Reply, Refusal> {
        self.check_generation(index, generation)?;
        match input {
            InteractiveInput::CopyOrForward { modifiers } => {
                self.require_terminal_focus(index)?;
                if modifiers > 1023 {
                    return Err(Refusal::Unsupported);
                }
                self.interact(index)?;
                self.runtime
                    .forward_copy_shortcut(decode_modifiers(modifiers));
                Ok(Reply::Unchanged)
            }
            InteractiveInput::Key(key) => {
                let key = decode_key(key).ok_or(Refusal::Unsupported)?;
                self.require_key_focus(index, &key)?;
                self.interact(index)?;
                self.runtime.key(key);
                Ok(Reply::Unchanged)
            }
            InteractiveInput::Pointer(input) => {
                self.require_terminal_focus(index)?;
                // A pointer event measured on another client's size only makes this client
                // Active; the program never receives it at the wrong cell.
                if self.interact(index)? {
                    self.runtime.cancel_application_pointer();
                    return Ok(Reply::Unchanged);
                }
                let generation = self.pointer_generation(
                    self.screen_generation,
                    input.x,
                    input.y,
                    input.modifiers,
                );
                let generation = match generation {
                    Ok(generation) => generation,
                    Err(reason) => {
                        if !matches!(input.phase, pane::PointerPhase::Press) {
                            self.runtime.cancel_application_pointer();
                        }
                        return Err(reason);
                    }
                };
                if !matches!(input.phase, pane::PointerPhase::Motion) && input.button.is_none() {
                    if matches!(input.phase, pane::PointerPhase::Release) {
                        self.runtime.cancel_application_pointer();
                    }
                    return Err(Refusal::Unsupported);
                }
                self.runtime.application_pointer(
                    PointerInput {
                        generation,
                        phase: match input.phase {
                            pane::PointerPhase::Press => {
                                crate::terminal::pointer_input::PointerPhase::Press
                            }
                            pane::PointerPhase::Motion => {
                                crate::terminal::pointer_input::PointerPhase::Motion
                            }
                            pane::PointerPhase::Release => {
                                crate::terminal::pointer_input::PointerPhase::Release
                            }
                        },
                        button: input.button.map(|button| match button {
                            pane::PointerButton::Left => {
                                crate::terminal::pointer_input::PointerButton::Left
                            }
                            pane::PointerButton::Middle => {
                                crate::terminal::pointer_input::PointerButton::Middle
                            }
                            pane::PointerButton::Right => {
                                crate::terminal::pointer_input::PointerButton::Right
                            }
                        }),
                        position: SurfacePosition {
                            x: input.x,
                            y: input.y,
                        },
                        modifiers: decode_modifiers(input.modifiers),
                        shift_selection: ShiftSelectionPolicy::from_selection_override(
                            input.shift_selection,
                        ),
                    },
                    input.screen_generation,
                    self.screen_generation,
                );
                Ok(Reply::Unchanged)
            }
            InteractiveInput::Wheel(input) => {
                self.require_terminal_focus(index)?;
                if self.interact(index)? {
                    return Ok(Reply::Unchanged);
                }
                if input.screen_generation != self.screen_generation {
                    return Ok(Reply::Unchanged);
                }
                let generation = self.pointer_generation(
                    input.screen_generation,
                    input.x,
                    input.y,
                    input.modifiers,
                )?;
                if input.horizontal_steps.unsigned_abs() > 100
                    || input.vertical_steps.unsigned_abs() > 100
                {
                    return Err(Refusal::Unsupported);
                }
                self.runtime.application_wheel(WheelInput {
                    generation,
                    horizontal_steps: input.horizontal_steps,
                    vertical_steps: input.vertical_steps,
                    phase: match input.phase {
                        pane::WheelPhase::GestureStarted => {
                            crate::terminal::pointer_input::WheelPhase::GestureStarted
                        }
                        pane::WheelPhase::GestureChanged => {
                            crate::terminal::pointer_input::WheelPhase::GestureChanged
                        }
                        pane::WheelPhase::GestureEnded => {
                            crate::terminal::pointer_input::WheelPhase::GestureEnded
                        }
                        pane::WheelPhase::GestureCancelled => {
                            crate::terminal::pointer_input::WheelPhase::GestureCancelled
                        }
                        pane::WheelPhase::MomentumStarted => {
                            crate::terminal::pointer_input::WheelPhase::MomentumStarted
                        }
                        pane::WheelPhase::MomentumChanged => {
                            crate::terminal::pointer_input::WheelPhase::MomentumChanged
                        }
                        pane::WheelPhase::MomentumEnded => {
                            crate::terminal::pointer_input::WheelPhase::MomentumEnded
                        }
                        pane::WheelPhase::MomentumCancelled => {
                            crate::terminal::pointer_input::WheelPhase::MomentumCancelled
                        }
                    },
                    position: SurfacePosition {
                        x: input.x,
                        y: input.y,
                    },
                    modifiers: decode_modifiers(input.modifiers),
                    shift_selection: ShiftSelectionPolicy::from_selection_override(
                        input.shift_selection,
                    ),
                });
                Ok(Reply::Unchanged)
            }
            InteractiveInput::Paste { text } => {
                self.require_terminal_focus(index)?;
                self.interact(index)?;
                let result = self.runtime.request_paste(PastePayload::from(text));
                let result = runtime_reply(result)?;
                let outcome = match result {
                    PasteRequestOutcome::Unconfirmed => return Err(Refusal::Failed),
                    PasteRequestOutcome::Written => PasteOutcome::Written,
                    PasteRequestOutcome::ConfirmationRequired(confirmation) => {
                        let id = confirmation.id.value();
                        self.bindings[index].pending_paste = Some(id);
                        PasteOutcome::ConfirmationRequired(pane::PasteConfirmation {
                            id,
                            byte_len: confirmation.byte_len as u32,
                            line_count: confirmation.line_count as u32,
                            multiline: confirmation.risk.multiline,
                            control_bytes: confirmation.risk.control_bytes,
                            closing_fence: confirmation.risk.closing_fence,
                        })
                    }
                    PasteRequestOutcome::Rejected(reason) => PasteOutcome::Rejected(match reason {
                        crate::terminal::native_services::paste::PasteRejection::Empty => pane::PasteRejection::Empty,
                        crate::terminal::native_services::paste::PasteRejection::TooLarge { limit } => {
                            pane::PasteRejection::TooLarge {
                                limit: limit as u32,
                            }
                        }
                        // Only a client's link refuses a paste behind its own; a Core's Session waits
                        // on one confirmation at a time.
                        crate::terminal::native_services::paste::PasteRejection::ConfirmationPending
                        | crate::terminal::native_services::paste::PasteRejection::EarlierPasteUnsettled => {
                            pane::PasteRejection::ConfirmationPending
                        }
                        crate::terminal::native_services::paste::PasteRejection::TerminalUnfocused => {
                            pane::PasteRejection::TerminalUnfocused
                        }
                        // Only a client binds a paste to the Terminal Session it presents.
                        crate::terminal::native_services::paste::PasteRejection::TerminalSessionChanged => {
                            pane::PasteRejection::TerminalUnfocused
                        }
                    }),
                };
                Ok(Reply::Paste(outcome))
            }
            InteractiveInput::ResolvePaste { id, confirm } => {
                let binding = &self.bindings[index];
                if binding.pending_paste != Some(id)
                    || !self.owns_input(index)
                    || !(binding.focus == FocusTarget::Terminal
                        || binding.focus == (FocusTarget::PasteConfirmation { id }))
                {
                    return Ok(Reply::Paste(PasteOutcome::Stale));
                }
                self.bindings[index].pending_paste = None;
                // Writing the confirmed paste is input, so its client becomes Active first.
                if confirm {
                    self.interact(index)?;
                }
                let result = runtime_reply(self.runtime.resolve_paste(
                    PasteConfirmationId::new(id),
                    if confirm {
                        PasteDecision::Confirm
                    } else {
                        PasteDecision::Cancel
                    },
                ))?;
                Ok(Reply::Paste(match result {
                    PasteResolution::Unconfirmed => return Err(Refusal::Failed),
                    PasteResolution::Written => PasteOutcome::Written,
                    PasteResolution::Cancelled => PasteOutcome::Cancelled,
                    PasteResolution::Stale => PasteOutcome::Stale,
                }))
            }
        }
    }
    pub(super) fn pointer_generation(
        &self,
        generation: u64,
        x: f32,
        y: f32,
        modifiers: u16,
    ) -> Result<PresentationGeneration, Refusal> {
        if modifiers > 1023
            || !x.is_finite()
            || !y.is_finite()
            || x < 0.0
            || y < 0.0
            || x >= f32::from(self.size.columns) * f32::from(self.size.cell_width)
            || y >= f32::from(self.size.rows) * f32::from(self.size.cell_height)
        {
            return Err(Refusal::Unsupported);
        }
        if generation == 0 || generation != self.screen_generation {
            return Err(Refusal::Stale);
        }
        self.screen
            .as_ref()
            .map(|screen| screen.generation)
            .ok_or(Refusal::Stale)
    }
    pub(super) fn drain(&mut self) {
        self.effects.drain_clipboard(&self.subscription.clipboard);
        for request in self.subscription.take_client_effects() {
            self.effects.push(request);
        }
        while let Ok(event) = self.subscription.events.try_recv() {
            match event {
                TerminalSessionEvent::Screen(screen) => {
                    for binding in &mut self.bindings {
                        if binding
                            .graphics_transfer
                            .as_ref()
                            .is_some_and(|(active, image)| {
                                *active != screen.active_screen
                                    || !screen.graphics.images.iter().any(|current| {
                                        current.key.image_id == image.key.image_id
                                            && current.width == image.width
                                            && current.height == image.height
                                    })
                            })
                        {
                            binding.graphics_transfer = None;
                        }
                    }
                    self.advance_screen_generation(&screen);
                    self.screen = Some(screen);
                }
                TerminalSessionEvent::ClientEffect(_) => {}
                TerminalSessionEvent::Exited(exit) => {
                    self.end_input();
                    self.ended = true;
                    self.end = kept_exit(&exit);
                }
                TerminalSessionEvent::Failed(ref failure) => {
                    self.directory_failed = matches!(
                        failure,
                        TerminalSessionFailure::Startup {
                            stage: TerminalSessionStartupStage::Directory,
                            ..
                        }
                    );
                    self.end_input();
                    self.failed = true;
                }
                _ => {}
            }
        }
        if let Some(screen) = &self.screen {
            self.accessibility.bind_reset_screen(screen.generation);
        }
        while let Ok(model) = self.subscription.accessibility.try_recv() {
            self.accessibility.update(model);
        }
    }
}
/// Why a shell's exit keeps its Pane under ADR 0053, or `None` when the exit closes it. A
/// shutdown the server asked for belongs to whatever asked for it.
pub(super) fn kept_exit(
    exit: &crate::terminal::session::TerminalSessionExit,
) -> Option<pane::SessionEnd> {
    use crate::terminal::session::TerminalSessionExit;
    match exit {
        TerminalSessionExit::ExitCode(code) if *code != 0 => {
            Some(pane::SessionEnd::Exited { code: *code })
        }
        TerminalSessionExit::Signal(_) => Some(pane::SessionEnd::Signaled),
        TerminalSessionExit::Success
        | TerminalSessionExit::ExitCode(_)
        | TerminalSessionExit::ExitCodeAfterPrompt(_)
        | TerminalSessionExit::GracefulShutdown
        | TerminalSessionExit::ForcedShutdown => None,
    }
}
fn runtime_reply<T>(reply: async_channel::Receiver<Result<T, String>>) -> Result<T, Refusal> {
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        match reply.try_recv() {
            Ok(result) => return result.map_err(|_| Refusal::Failed),
            Err(async_channel::TryRecvError::Closed) => return Err(Refusal::Failed),
            Err(async_channel::TryRecvError::Empty) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(1));
            }
            Err(_) => return Err(Refusal::Failed),
        }
    }
}
pub(crate) fn geometry(size: PaneSize) -> TerminalGeometry {
    TerminalGeometry::from_viewport(
        LogicalSize::new(
            f32::from(size.columns) * f32::from(size.cell_width),
            f32::from(size.rows) * f32::from(size.cell_height),
        ),
        LogicalCellSize::new(f32::from(size.cell_width), f32::from(size.cell_height)),
        BackingScale::ONE,
        CellGridSize::new(2, 2),
    )
}
pub(super) fn decode_modifiers(bits: u16) -> InputModifiers {
    InputModifiers {
        shift: bits & 1 != 0,
        alt: bits & 2 != 0,
        control: bits & 4 != 0,
        platform: bits & 8 != 0,
        caps_lock: bits & 16 != 0,
        num_lock: bits & 32 != 0,
        shift_right: bits & 64 != 0,
        alt_right: bits & 128 != 0,
        control_right: bits & 256 != 0,
        platform_right: bits & 512 != 0,
    }
}
pub(super) fn decode_key(key: Key) -> Option<KeyInput> {
    if key.logical.len() > 128
        || key
            .text
            .as_ref()
            .is_some_and(|t| t.len() > pane::MAX_KEY_TEXT_BYTES)
        || key.modifiers > 1023
        || key.consumed > 1023
    {
        return None;
    }
    let input = KeyInput {
        action: match key.action {
            0 => KeyAction::Press,
            1 => KeyAction::Repeat,
            2 => KeyAction::Release,
            _ => return None,
        },
        physical_key: PhysicalKey::try_from(i32::try_from(key.physical).ok()?).ok()?,
        native_key_code: None,
        logical_key: key.logical,
        text: key.text,
        unshifted_codepoint: key.unshifted,
        modifiers: decode_modifiers(key.modifiers),
        consumed_modifiers: decode_modifiers(key.consumed),
        option_as_alt: if key.option_as_alt {
            OptionAsAltPolicy::Both
        } else {
            OptionAsAltPolicy::None
        },
    };
    input.validate().ok()?;
    // Text input made of control characters reaches the PTY as the keys that type it. Text with
    // a control character no key produces is refused here, before the Terminal Session sees it.
    if input.is_text_input() || input.is_input_method_commit() {
        input.typed_keys().ok()?;
    }
    Some(input)
}

#[cfg(test)]
mod serial_tests {
    use super::Serials;

    /// Two bindings write interleaved Input, numbered in one Pane-wide sequence. Each binding's
    /// frames report only its own serials, and never one whose bytes the PTY has not accepted.
    #[test]
    fn each_binding_reports_its_own_serials_from_the_pane_wide_sequence() {
        let (mut desk, mut cli) = (Serials::default(), Serials::default());
        // Pane-wide serials 1..=4: desk 1, cli 1, desk 2, cli 2.
        desk.note(1, 1);
        cli.note(2, 1);
        desk.note(3, 2);
        cli.note(4, 2);
        assert_eq!((desk.own(0), cli.own(0)), (0, 0), "nothing written yet");
        assert_eq!((desk.own(2), cli.own(2)), (1, 1));
        assert_eq!((desk.own(3), cli.own(3)), (2, 1));
        desk.advance(3);
        cli.advance(3);
        assert_eq!(
            (desk.own(3), cli.own(3)),
            (2, 1),
            "an older screen keeps what it reported"
        );
        assert_eq!((desk.own(4), cli.own(4)), (2, 2));
    }
}
