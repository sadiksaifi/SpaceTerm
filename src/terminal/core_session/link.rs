//! The Pane worker's server connection, request sending, event-driven loop and input.
use super::*;
use spaceterm_core::connection::link::{
    ChannelEvent, ChannelHandle, ChannelSink, CoreLink, LinkError, PendingReply,
};
use spaceterm_core::protocol::{
    self, Channel, ClaimReply, InputEvent, InputOutcome, Operation, PaneEvent, ReplyBody,
};

/// Tags input with the current epoch and focus generation, or discards it now.
pub(super) fn submit_input(
    state: &CorePaneState,
    sender: &mpsc::SyncSender<SubmittedInput>,
    input: Input,
) -> bool {
    let current_epoch = state.epoch.load(Ordering::Acquire);
    let epoch = match &input {
        Input::ResolvePaste(pending, ..) => pending.epoch,
        Input::Pointer(epoch, _) | Input::Wheel(epoch, _) => *epoch,
        _ => current_epoch,
    };
    let connected = state.status() == CorePaneStatus::Connected;
    let mut interaction = state.interaction.lock().unwrap_or_else(|e| e.into_inner());
    let eligible = input.eligible(interaction.target)
        && match &input {
            Input::ResolvePaste(pending, ..) => interaction.resolution_is_current(*pending),
            _ => true,
        };
    let available = connected
        && epoch == current_epoch
        && (interaction.interactive
            || matches!(
                input,
                Input::Resize(_)
                    | Input::Style(_)
                    | Input::ClearScreenAndScrollback
                    | Input::Activate
            ))
        && eligible;
    if !available {
        drop(interaction);
        discard_input(state, epoch, input);
        return false;
    }
    if let Input::Paste(_, bound, reply) = &input {
        // Read after the epoch: a claim records its Session before it advances the epoch, so a
        // paste tagged with the new epoch always sees the new Session.
        if bound.is_some_and(|session| {
            *state
                .attached_session_id
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                != Some(session)
        }) {
            let _ = reply.try_send(Ok(super::super::PasteRequestOutcome::Rejected(
                super::super::paste::PasteRejection::TerminalSessionChanged,
            )));
            return false;
        }
        if interaction
            .pending
            .is_some_and(|pending| std::time::Instant::now() >= pending.deadline)
        {
            interaction.pending = None;
        }
        if interaction.paste_request.is_some()
            || interaction.pending.is_some()
            || interaction.resolving.is_some()
        {
            let _ = reply.try_send(Ok(super::super::PasteRequestOutcome::Rejected(
                super::super::paste::PasteRejection::EarlierPasteUnsettled,
            )));
            return false;
        }
        interaction.paste_request = Some((epoch, interaction.focus_generation));
    }
    let focus_generation = match &input {
        Input::ResolvePaste(pending, ..) => pending.focus_generation,
        _ => interaction.focus_generation,
    };
    let (line, submitted_line) = if matches!(&input, Input::Key(key) if key.submits_line()) {
        let (line, receiver) = async_channel::bounded(1);
        (Some(line), Some(receiver))
    } else {
        (None, None)
    };
    let submitted = SubmittedInput {
        epoch,
        focus_generation,
        command: input,
        hidden: state.hidden_input.load(Ordering::Acquire),
        line,
    };
    let sent = sender.try_send(submitted);
    if sent.is_ok()
        && let Some(receiver) = submitted_line
    {
        *state
            .submitting_line
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(receiver);
    }
    drop(interaction);
    let accepted = sent.is_ok();
    if accepted {
        state.wake.notify();
    }
    if let Err(error) = sent {
        discard_input(
            state,
            epoch,
            match error {
                mpsc::TrySendError::Full(input) | mpsc::TrySendError::Disconnected(input) => {
                    input.command
                }
            },
        );
        state.invalidate();
    }
    accepted
}
fn discard_input(state: &CorePaneState, epoch: u64, input: Input) {
    match input {
        Input::Commit(_, reply) => {
            let _ = reply.try_send(InputMethodOutcome::Interrupted);
        }
        Input::Paste(_, _, reply) => {
            let mut interaction = state.interaction.lock().unwrap_or_else(|e| e.into_inner());
            if interaction
                .paste_request
                .is_some_and(|(submitted_epoch, _)| submitted_epoch == epoch)
            {
                interaction.paste_request = None;
            }
            let _ = reply.try_send(Ok(super::super::PasteRequestOutcome::Rejected(
                super::super::paste::PasteRejection::TerminalUnfocused,
            )));
        }
        Input::ResolvePaste(pending, _, reply) => {
            let mut interaction = state.interaction.lock().unwrap_or_else(|e| e.into_inner());
            if interaction.resolving.as_ref().is_some_and(|resolving| {
                resolving.pending.id == pending.id && resolving.pending.epoch == pending.epoch
            }) {
                interaction.resolving = None;
            }
            let _ = reply.try_send(Ok(super::super::PasteResolution::Stale));
        }
        _ => return,
    }
    state
        .interaction
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .settle();
}

/// The most queued commands a Pane worker sends before it checks the screen again, so typing
/// shows as it arrives. A key batch never holds more.
const INPUT_DRAIN: usize = pane::MAX_KEY_BATCH;
const _: () = assert!(INPUT_DRAIN > 0);

pub(super) struct ActiveInput {
    pub(super) epoch: u64,
    pub(super) lease: Lease,
    pub(super) focus_sent: Option<(u64, pane::FocusTarget)>,
}
impl ActiveInput {
    pub(super) fn sync_focus(
        &mut self,
        state: &CorePaneState,
        exchange: &mut impl FnMut(&Request) -> Result<Reply, CoreError>,
    ) -> Result<(), CoreError> {
        let focus = {
            let interaction = state.interaction.lock().unwrap_or_else(|e| e.into_inner());
            if !interaction.interactive {
                return Ok(());
            }
            interaction.wire_focus()
        };
        if self.focus_sent != Some(focus) {
            match exchange(&Request::Focus {
                lease: self.lease,
                generation: focus.0,
                target: focus.1,
            }) {
                Ok(Reply::Unchanged) => self.focus_sent = Some(focus),
                Err(error) => return Err(error),
                _ => return Err(CoreError::Protocol),
            }
        }
        Ok(())
    }
    /// Sends up to [`INPUT_DRAIN`] queued commands in order before the worker next checks the
    /// screen. Adjacent queued keys travel in one exchange, and any other command first sends
    /// the keys queued before it. It never waits for more.
    /// Returns whether it stopped at the bound, so more input may wait for the next turn.
    pub(super) fn drain(
        &mut self,
        state: &CorePaneState,
        input: &mpsc::Receiver<SubmittedInput>,
        exchange: &mut impl FnMut(&Request) -> Result<Reply, CoreError>,
        paste_unconfirmed: &mut bool,
    ) -> Result<bool, CoreError> {
        let mut keys = Vec::new();
        let mut bounded = true;
        for _ in 0..INPUT_DRAIN {
            let Ok(submitted) = input.try_recv() else {
                bounded = false;
                break;
            };
            if state.epoch.load(Ordering::Acquire) != self.epoch {
                discard_input(state, submitted.epoch, submitted.command);
                return Err(CoreError::Protocol);
            }
            if matches!(submitted.command, Input::Key(_)) {
                keys.push(submitted);
                continue;
            }
            if let Err(error) = self.send_keys(state, std::mem::take(&mut keys), exchange) {
                // The command taken from the queue behind the keys was never sent; its caller
                // hears so.
                retain_local_input(state, &submitted);
                discard_input(state, submitted.epoch, submitted.command);
                return Err(error);
            }
            self.process(state, submitted, exchange, paste_unconfirmed)?;
        }
        self.send_keys(state, keys, exchange)?;
        Ok(bounded)
    }
    /// Sends queued keys as one batch, keeping only those a single key exchange would send now:
    /// this lease's epoch, the current focus generation, and a target that takes them. The
    /// server checks the whole batch before it enters any key. A batch whose outcome is
    /// unknown invalidates the connection like a single key would, and is never sent again.
    fn send_keys(
        &mut self,
        state: &CorePaneState,
        submitted: Vec<SubmittedInput>,
        exchange: &mut impl FnMut(&Request) -> Result<Reply, CoreError>,
    ) -> Result<(), CoreError> {
        if submitted.is_empty() || state.epoch.load(Ordering::Acquire) != self.epoch {
            return Ok(());
        }
        if let Err(error) = self.sync_focus(state, exchange) {
            state.retaining_input.store(true, Ordering::Release);
            for submitted in &submitted {
                retain_local_input(state, submitted);
            }
            state.invalidate();
            return Err(error);
        }
        // Keep these receipts open until the whole batch is queued on the shared link.
        let mut lines = Vec::new();
        let (generation, keys, hidden) = {
            let interaction = state.interaction.lock().unwrap_or_else(|e| e.into_inner());
            if state.epoch.load(Ordering::Acquire) != self.epoch || !interaction.interactive {
                return Ok(());
            }
            let generation = interaction.focus_generation;
            let mut hidden = false;
            let keys: Vec<_> = submitted
                .into_iter()
                .filter(|submitted| {
                    submitted.epoch == self.epoch
                        && submitted.focus_generation == generation
                        && submitted.command.eligible(interaction.target)
                })
                .filter_map(|submitted| match submitted.command {
                    Input::Key(key) => {
                        hidden |= submitted.hidden;
                        lines.extend(submitted.line);
                        Some(encode_key(key))
                    }
                    _ => None,
                })
                .collect();
            (generation, keys, hidden)
        };
        if keys.is_empty() {
            return Ok(());
        }
        // The link records each Input serial this sends with the prompt it was typed at.
        state.sending_hidden.store(hidden, Ordering::Release);
        state.sending_retried.store(false, Ordering::Release);
        match exchange(&Request::Keys {
            lease: self.lease,
            generation,
            keys,
        }) {
            Ok(Reply::Unchanged) => Ok(()),
            Ok(_) => Err(CoreError::Protocol),
            // The server refused only this batch, such as a key it can't type.
            Err(CoreError::Unsupported) => Ok(()),
            Err(error) => {
                state.invalidate();
                Err(error)
            }
        }
    }
    /// One queue slot holds the complete bounded commit. Its UTF-8 chunks finish in order
    /// before the next command; a failed or stale chunk ends the commit without replay.
    fn write_input_method(
        &mut self,
        state: &CorePaneState,
        generation: u64,
        text: &str,
        exchange: &mut impl FnMut(&Request) -> Result<Reply, CoreError>,
        hidden: bool,
    ) -> Result<InputMethodOutcome, CoreError> {
        let mut remaining = text;
        while !remaining.is_empty() {
            {
                let interaction = state.interaction.lock().unwrap_or_else(|e| e.into_inner());
                if state.epoch.load(Ordering::Acquire) != self.epoch
                    || generation != interaction.focus_generation
                    || !interaction.interactive
                    || !matches!(
                        interaction.target,
                        pane::FocusTarget::Terminal | pane::FocusTarget::FocusedPane
                    )
                {
                    // New local focus retires the remaining input without turning a healthy
                    // transport into a connection failure or taking focus back.
                    return Ok(InputMethodOutcome::Interrupted);
                }
            }
            let mut end = remaining.len().min(pane::MAX_KEY_TEXT_BYTES);
            while !remaining.is_char_boundary(end) {
                end -= 1;
            }
            let result = exchange(&Request::Input {
                lease: self.lease,
                generation,
                input: pane::InteractiveInput::Key(encode_key(KeyInput::input_method_commit(
                    &remaining[..end],
                ))),
            });
            match result {
                Ok(Reply::Unchanged) => remaining = &remaining[end..],
                other => {
                    // The exchange retains the submitted chunk with its delivery classification.
                    // This loop keeps only the suffix it never submitted.
                    state.retaining_input.store(true, Ordering::Release);
                    if !remaining[end..].is_empty() {
                        state.keep_input(
                            unsent::Delivery::NotSent,
                            &[InputEvent::Paste {
                                text: remaining[end..].to_owned(),
                                last: true,
                            }],
                            hidden,
                        );
                    }
                    state.invalidate();
                    return Err(match other {
                        Err(error) => error,
                        _ => CoreError::Protocol,
                    });
                }
            }
        }
        Ok(InputMethodOutcome::Written)
    }

    pub(super) fn process(
        &mut self,
        state: &CorePaneState,
        submitted: SubmittedInput,
        exchange: &mut impl FnMut(&Request) -> Result<Reply, CoreError>,
        paste_unconfirmed: &mut bool,
    ) -> Result<(), CoreError> {
        let processed = self.process_input(state, submitted, exchange, paste_unconfirmed);
        // A paste or answer this settled frees the client for the next paste.
        state
            .interaction
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .settle();
        processed
    }
    fn process_input(
        &mut self,
        state: &CorePaneState,
        submitted: SubmittedInput,
        exchange: &mut impl FnMut(&Request) -> Result<Reply, CoreError>,
        paste_unconfirmed: &mut bool,
    ) -> Result<(), CoreError> {
        if submitted.epoch != self.epoch || state.epoch.load(Ordering::Acquire) != self.epoch {
            discard_input(state, submitted.epoch, submitted.command);
            return Ok(());
        }
        if let Err(error) = self.sync_focus(state, exchange) {
            state.retaining_input.store(true, Ordering::Release);
            retain_local_input(state, &submitted);
            state.invalidate();
            discard_input(state, submitted.epoch, submitted.command);
            return Err(error);
        }
        // The link records each Input serial this sends with the prompt it was typed at.
        state
            .sending_hidden
            .store(submitted.hidden, Ordering::Release);
        state.sending_retried.store(
            matches!(submitted.command, Input::Paste(_, Some(_), _)),
            Ordering::Release,
        );
        let valid = {
            let interaction = state.interaction.lock().unwrap_or_else(|e| e.into_inner());
            state.epoch.load(Ordering::Acquire) == self.epoch
                && (matches!(
                    submitted.command,
                    Input::Resize(_)
                        | Input::Style(_)
                        | Input::ClearScreenAndScrollback
                        | Input::Activate
                ) || (interaction.interactive
                    && (submitted.focus_generation == interaction.focus_generation
                        || matches!(&submitted.command, Input::ResolvePaste(pending, ..) if interaction.resolution_is_current(*pending)))
                    && submitted.command.eligible(interaction.target)))
        };
        if !valid {
            discard_input(state, submitted.epoch, submitted.command);
            return Ok(());
        }
        let generation = submitted.focus_generation;
        let input_request = |input| Request::Input {
            lease: self.lease,
            generation,
            input,
        };
        let (request, paste_reply) = match submitted.command {
            Input::Commit(text, reply) => {
                let result =
                    self.write_input_method(state, generation, &text, exchange, submitted.hidden);
                let _ = reply.try_send(match &result {
                    Ok(outcome) => *outcome,
                    Err(_) => InputMethodOutcome::Interrupted,
                });
                return result.map(|_| ());
            }
            Input::ClearScreenAndScrollback => (
                Request::ClearScreenAndScrollback { lease: self.lease },
                None,
            ),
            Input::CopyOrForward(modifiers) => (
                input_request(pane::InteractiveInput::CopyOrForward {
                    modifiers: encode_modifiers(modifiers),
                }),
                None,
            ),
            Input::Key(key) => (
                input_request(pane::InteractiveInput::Key(encode_key(key))),
                None,
            ),
            Input::Pointer(_, pointer) => (
                input_request(pane::InteractiveInput::Pointer(pointer)),
                None,
            ),
            Input::Wheel(_, wheel) => (input_request(pane::InteractiveInput::Wheel(wheel)), None),
            Input::Resize(size) => (
                Request::Resize {
                    lease: self.lease,
                    size,
                },
                None,
            ),
            Input::Style(style) => (
                Request::Style {
                    lease: self.lease,
                    style,
                },
                None,
            ),
            Input::Activate => (Request::Activate { lease: self.lease }, None),
            Input::Paste(text, bound, reply) => (
                input_request(pane::InteractiveInput::Paste { text }),
                Some(PasteReply::Request(reply, bound.is_some())),
            ),
            Input::ResolvePaste(pending, decision, reply) => {
                if pending.epoch != self.epoch
                    || pending.focus_generation != generation
                    || std::time::Instant::now() >= pending.deadline
                {
                    discard_input(
                        state,
                        self.epoch,
                        Input::ResolvePaste(pending, decision, reply),
                    );
                    return Ok(());
                }
                (
                    input_request(pane::InteractiveInput::ResolvePaste {
                        id: pending.wire_id,
                        confirm: decision == super::super::PasteDecision::Confirm,
                    }),
                    Some(PasteReply::Resolution(reply)),
                )
            }
        };
        state.unsent_request.store(false, Ordering::Release);
        let result = exchange(&request);
        if let Request::Input {
            input: pane::InteractiveInput::ResolvePaste { id, .. },
            ..
        } = &request
        {
            let mut interaction = state.interaction.lock().unwrap_or_else(|e| e.into_inner());
            if interaction.resolving.as_ref().is_some_and(|resolving| {
                resolving.pending.wire_id == *id && resolving.pending.epoch == self.epoch
            }) {
                interaction.resolving = None;
            }
        }
        let uncertain_write = matches!(
            request,
            Request::Input {
                input: pane::InteractiveInput::Paste { .. }
                    | pane::InteractiveInput::ResolvePaste { confirm: true, .. },
                ..
            }
        );
        let result = match result {
            // The server refused only this message, such as a pointer press with no button.
            Err(CoreError::Unsupported) if matches!(request, Request::Input { .. }) => {
                self.finish_paste_request(state, generation);
                if let Some(reply) = paste_reply {
                    reply.stale();
                }
                return Ok(());
            }
            Err(error) => {
                // A bound paste that never left this client is retried by its caller, so it
                // hears it was not sent rather than that it may have been.
                let refused = matches!(
                    error,
                    CoreError::StaleControl
                        | CoreError::SessionUnavailable
                        | CoreError::Unsupported
                ) || (matches!(paste_reply, Some(PasteReply::Request(_, true)))
                    && state.unsent_request.load(Ordering::Acquire));
                if uncertain_write && !refused {
                    *paste_unconfirmed = true;
                }
                // Native async readers must observe the lost epoch before their
                // outcome is published, even if the UI has not read the status yet.
                state.invalidate();
                self.finish_paste_request(state, generation);
                if let Some(reply) = paste_reply {
                    if uncertain_write && !refused {
                        reply.unconfirmed();
                    } else {
                        reply.stale();
                    }
                }
                return Err(error);
            }
            Ok(reply) => reply,
        };
        let Some(reply) = paste_reply else {
            return if matches!(result, Reply::Unchanged) {
                Ok(())
            } else {
                Err(CoreError::Protocol)
            };
        };
        let Reply::Paste(outcome) = result else {
            self.finish_paste_request(state, generation);
            if uncertain_write {
                *paste_unconfirmed = true;
                reply.unconfirmed();
            } else {
                reply.stale();
            }
            return Err(CoreError::Protocol);
        };
        // A bound paste returns the view to the screen only once its Session wrote it, so an
        // automatic attempt that is refused leaves the person's view and Selection alone. One
        // held for confirmation returns it when the Pane shows the confirmation. It changes after
        // the interaction lock is released.
        let returns_view = ReturnView {
            state,
            armed: std::cell::Cell::new(false),
        };
        let mut interaction = state.interaction.lock().unwrap_or_else(|e| e.into_inner());
        if interaction.paste_request == Some((self.epoch, generation)) {
            interaction.paste_request = None;
        }
        let current = state.epoch.load(Ordering::Acquire) == self.epoch
            && interaction.focus_generation == generation;
        match reply {
            PasteReply::Request(reply, bound) => {
                let outcome = match outcome {
                    pane::PasteOutcome::Written => {
                        returns_view.armed.set(bound);
                        super::super::PasteRequestOutcome::Written
                    }
                    pane::PasteOutcome::Rejected(rejection) => {
                        super::super::PasteRequestOutcome::Rejected(decode_paste_rejection(
                            rejection,
                        ))
                    }
                    pane::PasteOutcome::ConfirmationRequired(confirmation) => {
                        if !current || reply.is_closed() {
                            drop(interaction);
                            let _ =
                                exchange(&input_request(pane::InteractiveInput::ResolvePaste {
                                    id: confirmation.id,
                                    confirm: false,
                                }));
                            let _ =
                                reply.try_send(Ok(super::super::PasteRequestOutcome::Rejected(
                                    super::super::paste::PasteRejection::TerminalUnfocused,
                                )));
                            return Ok(());
                        }
                        interaction.next_paste = interaction.next_paste.saturating_add(1);
                        let id =
                            super::super::paste::PasteConfirmationId::new(interaction.next_paste);
                        interaction.pending = Some(PendingPaste {
                            id,
                            wire_id: confirmation.id,
                            epoch: self.epoch,
                            focus_generation: generation,
                            deadline: std::time::Instant::now() + Duration::from_secs(30),
                        });
                        super::super::PasteRequestOutcome::ConfirmationRequired(
                            super::super::paste::PasteConfirmation {
                                id,
                                byte_len: confirmation.byte_len as usize,
                                line_count: confirmation.line_count as usize,
                                risk: super::super::paste::PasteRisk {
                                    multiline: confirmation.multiline,
                                    control_bytes: confirmation.control_bytes,
                                    closing_fence: confirmation.closing_fence,
                                },
                            },
                        )
                    }
                    _ => {
                        drop(interaction);
                        *paste_unconfirmed = true;
                        let _ = reply.try_send(Ok(super::super::PasteRequestOutcome::Unconfirmed));
                        return Err(CoreError::Protocol);
                    }
                };
                if reply.try_send(Ok(outcome)).is_err()
                    && let Some(pending) = interaction.pending.take()
                {
                    drop(interaction);
                    let _ = exchange(&input_request(pane::InteractiveInput::ResolvePaste {
                        id: pending.wire_id,
                        confirm: false,
                    }));
                }
            }
            PasteReply::Resolution(reply) => {
                let resolution = match outcome {
                    pane::PasteOutcome::Written => super::super::PasteResolution::Written,
                    pane::PasteOutcome::Cancelled => super::super::PasteResolution::Cancelled,
                    pane::PasteOutcome::Stale => super::super::PasteResolution::Stale,
                    _ => {
                        if uncertain_write {
                            *paste_unconfirmed = true;
                            let _ = reply.try_send(Ok(super::super::PasteResolution::Unconfirmed));
                        } else {
                            let _ = reply.try_send(Ok(super::super::PasteResolution::Stale));
                        }
                        return Err(CoreError::Protocol);
                    }
                };
                let _ = reply.try_send(Ok(resolution));
            }
        }
        Ok(())
    }
    fn finish_paste_request(&self, state: &CorePaneState, generation: u64) {
        let mut interaction = state.interaction.lock().unwrap_or_else(|e| e.into_inner());
        if interaction.paste_request == Some((self.epoch, generation)) {
            interaction.paste_request = None;
        }
    }
}
enum PasteReply {
    /// The reply, and whether the paste was bound to a Terminal Session.
    Request(
        async_channel::Sender<Result<super::super::PasteRequestOutcome, String>>,
        bool,
    ),
    Resolution(async_channel::Sender<Result<super::super::PasteResolution, String>>),
}
impl PasteReply {
    fn stale(self) {
        match self {
            Self::Request(reply, _) => {
                let _ = reply.try_send(Ok(super::super::PasteRequestOutcome::Rejected(
                    super::super::paste::PasteRejection::TerminalUnfocused,
                )));
            }
            Self::Resolution(reply) => {
                let _ = reply.try_send(Ok(super::super::PasteResolution::Stale));
            }
        }
    }
    fn unconfirmed(self) {
        match self {
            Self::Request(reply, _) => {
                let _ = reply.try_send(Ok(super::super::PasteRequestOutcome::Unconfirmed));
            }
            Self::Resolution(reply) => {
                let _ = reply.try_send(Ok(super::super::PasteResolution::Unconfirmed));
            }
        }
    }
}
fn decode_paste_rejection(rejection: pane::PasteRejection) -> super::super::paste::PasteRejection {
    match rejection {
        pane::PasteRejection::Empty => super::super::paste::PasteRejection::Empty,
        pane::PasteRejection::TooLarge { limit } => super::super::paste::PasteRejection::TooLarge {
            limit: limit as usize,
        },
        pane::PasteRejection::ConfirmationPending => {
            super::super::paste::PasteRejection::ConfirmationPending
        }
        pane::PasteRejection::TerminalUnfocused => {
            super::super::paste::PasteRejection::TerminalUnfocused
        }
    }
}

/// How long a paste waits for the server to settle it.
const PASTE_SETTLES: Duration = Duration::from_secs(10);

/// The Pane worker's connection: its channel on the server's shared link. It maps the worker's
/// commands onto the channel: claims bind it, input is sent without waiting, pushed frames and
/// Pane events queue for the worker's loop, and Scrollback pages answer in the background. Discarded input is reported by the server and fails the next command,
/// as a refused exchange did.
pub(super) struct PaneLink {
    link: CoreLink,
    attachment: Option<spaceterm_core::attachments::AttachmentPermit>,
    channel: Option<(ChannelHandle, Lease)>,
    inbox: Arc<Inbox>,
    /// The bound channel's pushed frames and Pane events, waiting for the worker.
    pushed: Option<Arc<super::inbox::Inbox>>,
    notify: Arc<dyn Fn() + Send + Sync>,
    /// The highest Input serial sent on the bound channel.
    last_input: std::cell::Cell<u32>,
    /// Shared with [`CorePaneState::unsent`].
    unsent: Arc<Mutex<unsent::Unsent>>,
    /// Shared with [`CorePaneState::sending_hidden`].
    sending_hidden: Arc<AtomicBool>,
    /// Shared with [`CorePaneState::sending_retried`].
    sending_retried: Arc<AtomicBool>,
    /// Shared with [`CorePaneState::unsent_request`].
    unsent_request: Arc<AtomicBool>,
    /// The bound channel's Input serials typed at a hidden prompt, until the Core confirms them.
    hidden_serials: Arc<Mutex<unsent::HiddenSerials>>,
    /// An error or refusal ended the bound channel, so what the link still holds of its input
    /// is kept for the person. A dismissed presentation keeps nothing.
    failed: std::cell::Cell<bool>,
    bound_channel: Arc<std::sync::atomic::AtomicU32>,
    retaining_input: Arc<AtomicBool>,
}

#[derive(Default)]
struct Inbox {
    state: Mutex<Received>,
    ready: std::sync::Condvar,
}

#[derive(Default)]
struct Received {
    /// Settled pastes and paste resolutions, by the serial of their last Input message.
    settled: std::collections::BTreeMap<u32, InputOutcome>,
    /// Serials whose outcome a caller waits for.
    awaited: std::collections::BTreeSet<u32>,
    discarded: Option<pane::Refusal>,
    /// Serials of Input messages the server discarded, oldest first, for prediction.
    dropped: std::collections::VecDeque<u32>,
    closed: Option<CoreError>,
}

/// Discarded serials kept for the worker. Older ones are forgotten.
const MAX_DROPPED: usize = 64;

impl PaneLink {
    pub(super) fn new(
        link: CoreLink,
        attachment: Option<spaceterm_core::attachments::AttachmentPermit>,
        notify: Arc<dyn Fn() + Send + Sync>,
    ) -> Self {
        Self {
            link,
            attachment,
            channel: None,
            inbox: Arc::default(),
            pushed: None,
            notify,
            last_input: std::cell::Cell::new(0),
            unsent: Arc::default(),
            sending_hidden: Arc::default(),
            sending_retried: Arc::default(),
            unsent_request: Arc::default(),
            hidden_serials: Arc::default(),
            failed: std::cell::Cell::new(false),
            bound_channel: Arc::default(),
            retaining_input: Arc::default(),
        }
    }

    /// Keeps the text of `events`, which the Core refused or never confirmed. `hidden` says
    /// they were typed at a hidden prompt, so only the loss is kept.
    fn keep(&self, delivery: unsent::Delivery, events: &[InputEvent], hidden: bool) {
        // Its caller asks for a paste that was never sent again, so the person has nothing to
        // copy.
        if delivery == unsent::Delivery::NotSent && self.sending_retried.load(Ordering::Acquire) {
            return;
        }
        self.unsent
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .keep(delivery, events, hidden);
    }

    /// Whether any input the link still holds for the bound channel was typed at a hidden
    /// prompt.
    fn holds_hidden(&self) -> bool {
        self.hidden_serials
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .any()
    }

    /// The highest Input serial sent on the bound channel, or 0 before any.
    pub(super) fn last_input(&self) -> u32 {
        self.last_input.get()
    }

    /// Takes the serials of Input messages the server discarded since the last call.
    pub(super) fn take_dropped(&self) -> Vec<u32> {
        let mut received = self.inbox.state.lock().unwrap_or_else(|e| e.into_inner());
        received.dropped.drain(..).collect()
    }

    /// When the oldest pushed event held by a Development push delay becomes due.
    pub(super) fn pushed_due(&self) -> Option<std::time::Instant> {
        self.pushed.as_ref().and_then(|pushed| pushed.due())
    }

    /// Hands input to the link through `send`. Whether it was typed at a hidden prompt is
    /// recorded before the link holds it, so a failure or refusal on the link's thread before
    /// its serial is known never keeps its text.
    fn hand_off(&self, send: impl FnOnce() -> Result<u32, LinkError>) -> Result<u32, LinkError> {
        let hidden = self.sending_hidden.load(Ordering::Acquire);
        self.hidden_serials
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .sending(hidden);
        let result = send();
        self.hidden_serials
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .sent(result.as_ref().ok().copied());
        if let Ok(serial) = result {
            self.last_input.set(self.last_input.get().max(serial));
        }
        result
    }

    /// Input outcomes and the link's end settle here. Frames and every other Pane event queue in
    /// `pushed` for the worker's loop.
    fn sink(&self, pushed: Arc<super::inbox::Inbox>) -> Arc<dyn ChannelSink> {
        let inbox = Arc::clone(&self.inbox);
        let returned = self.link.clone();
        let unsent = Arc::clone(&self.unsent);
        let hidden_serials = Arc::clone(&self.hidden_serials);
        let bound_channel = Arc::clone(&self.bound_channel);
        let retaining_input = Arc::clone(&self.retaining_input);
        let sending_retried = Arc::clone(&self.sending_retried);
        let notify = Arc::clone(&self.notify);
        Arc::new(move |event: ChannelEvent| {
            {
                let mut received = inbox.state.lock().unwrap_or_else(|e| e.into_inner());
                match event {
                    ChannelEvent::Pane(PaneEvent::InputRestarting { channel, serial }) => {
                        retaining_input.store(true, Ordering::Release);
                        let events = returned
                            .take_unaccepted_input(channel, serial)
                            .unwrap_or_default();
                        let hidden = hidden_serials
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .hidden(serial);
                        unsent
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .refused_by_restart(&events, hidden);
                        if received.dropped.len() == MAX_DROPPED {
                            received.dropped.pop_front();
                        }
                        received.dropped.push_back(serial);
                        if received.awaited.contains(&serial) {
                            received.settled.insert(
                                serial,
                                InputOutcome::Discarded(pane::Refusal::ServiceBusy),
                            );
                        }
                        received.discarded.get_or_insert(pane::Refusal::ServiceBusy);
                    }
                    ChannelEvent::Pane(PaneEvent::Input { serial, outcome }) => {
                        if matches!(outcome, InputOutcome::Discarded(_)) {
                            if received.dropped.len() == MAX_DROPPED {
                                received.dropped.pop_front();
                            }
                            received.dropped.push_back(serial);
                        }
                        if received.awaited.contains(&serial) {
                            received.settled.insert(serial, outcome);
                        } else if let InputOutcome::Discarded(refusal) = outcome
                            && refusal != pane::Refusal::Unsupported
                        {
                            // `Unsupported` refuses only that message, such as text no key
                            // types. Any other discard means the lease or focus moved on, as a
                            // refused exchange did.
                            received.discarded.get_or_insert(refusal);
                        }
                    }
                    ChannelEvent::Closed(error) => {
                        retaining_input.store(true, Ordering::Release);
                        let channel = Channel(bound_channel.load(Ordering::Acquire));
                        let hidden = hidden_serials
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .any();
                        let mut kept = unsent.lock().unwrap_or_else(|e| e.into_inner());
                        kept.keep(
                            unsent::Delivery::Unknown,
                            &returned.take_unconfirmed_input(channel),
                            hidden,
                        );
                        let never_sent = returned.take_unsent_input(channel);
                        // As in `PaneLink::keep`: a paste its caller asks for again leaves the
                        // person nothing to copy, whichever of this and the worker takes it.
                        if !sending_retried.load(Ordering::Acquire) {
                            kept.keep(unsent::Delivery::NotSent, &never_sent, hidden);
                        }
                        drop(kept);
                        received.closed.get_or_insert(error.into());
                    }
                    event @ (ChannelEvent::Frame(_)
                    | ChannelEvent::Pane(_)
                    | ChannelEvent::Accessibility(_)) => {
                        // A frame or progress names the last Input the Core applied.
                        let applied = match &event {
                            ChannelEvent::Frame(frame) => Some(frame.input),
                            ChannelEvent::Pane(PaneEvent::Progress { input, .. }) => Some(*input),
                            _ => None,
                        };
                        if let Some(applied) = applied {
                            hidden_serials
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .confirmed(applied);
                        }
                        if matches!(&event, ChannelEvent::Pane(event) if event.last()) {
                            retaining_input.store(true, Ordering::Release);
                            let channel = Channel(bound_channel.load(Ordering::Acquire));
                            let hidden = hidden_serials
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .any();
                            unsent.lock().unwrap_or_else(|e| e.into_inner()).keep(
                                unsent::Delivery::Unknown,
                                &returned.take_unconfirmed_input(channel),
                                hidden,
                            );
                        }
                        drop(received);
                        // The inbox wakes the worker.
                        pushed.deliver(event);
                        return;
                    }
                }
            }
            inbox.ready.notify_all();
            notify();
        })
    }

    fn bound(&self, lease: Lease) -> Result<&ChannelHandle, CoreError> {
        match &self.channel {
            Some((channel, bound)) if *bound == lease => Ok(channel),
            _ => Err(CoreError::StaleControl),
        }
    }

    /// A failure the server reported since the last command.
    /// The link's end or the server's refusal, once. Either one ends the bound channel, so what
    /// the link still holds of its input is kept when the channel retires.
    fn reported(&self) -> Result<(), CoreError> {
        let mut received = self.inbox.state.lock().unwrap_or_else(|e| e.into_inner());
        let result = if let Some(error) = received.closed {
            Err(error)
        } else {
            match received.discarded.take() {
                Some(refusal) => Err(refusal.into()),
                None => Ok(()),
            }
        };
        if result.is_err() {
            self.failed.set(true);
        }
        result
    }

    fn wait(pending: PendingReply) -> Result<ReplyBody, CoreError> {
        pending.wait().map_err(CoreError::from)
    }

    fn request(&self, operation: Operation) -> Result<ReplyBody, CoreError> {
        Self::wait(self.link.request(operation)?)
    }

    fn input(
        &self,
        lease: Lease,
        generation: u64,
        events: Vec<InputEvent>,
    ) -> Result<u32, CoreError> {
        let channel = self.bound(lease)?;
        Ok(self.hand_off(|| channel.input(generation, events))?)
    }

    /// Sends pointer or wheel input. While the link's urgent queue is full the event is dropped:
    /// later motion replaces it, and a stall must not end the Pane's connection.
    fn pointer(&self, lease: Lease, generation: u64, event: InputEvent) -> Result<(), CoreError> {
        let channel = self.bound(lease)?;
        match self.hand_off(|| channel.input(generation, vec![event])) {
            Ok(_) => Ok(()),
            Err(LinkError::Busy) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    /// Waits until the server settles the paste or resolution that ended with `serial`.
    fn settled(&self, serial: u32) -> Result<pane::PasteOutcome, CoreError> {
        let deadline = std::time::Instant::now() + PASTE_SETTLES;
        let mut received = self.inbox.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(outcome) = received.settled.remove(&serial) {
                received.awaited.remove(&serial);
                return match outcome {
                    InputOutcome::Paste(outcome) => Ok(outcome),
                    InputOutcome::Discarded(refusal) => Err(refusal.into()),
                };
            }
            if let Some(error) = received.closed {
                return Err(error);
            }
            let now = std::time::Instant::now();
            if now >= deadline {
                received.awaited.remove(&serial);
                return Err(CoreError::Protocol);
            }
            received = self
                .inbox
                .ready
                .wait_timeout(received, deadline - now)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    /// Sends input whose outcome the caller needs: a paste or a paste resolution.
    fn settle(
        &self,
        lease: Lease,
        send: impl FnOnce(&ChannelHandle) -> Result<u32, LinkError>,
    ) -> Result<Reply, CoreError> {
        let channel = self.bound(lease)?;
        let mut received = self.inbox.state.lock().unwrap_or_else(|e| e.into_inner());
        let serial = self.hand_off(|| send(channel))?;
        // The sink waits for this lock, so the outcome cannot arrive before its registration.
        received.awaited.insert(serial);
        drop(received);
        self.settled(serial).map(Reply::Paste)
    }

    fn claim(&mut self, claim: spaceterm_core::attachments::PaneClaim) -> Result<Reply, CoreError> {
        self.retire_channel(true);
        self.pushed = None;
        // A new channel numbers its Input from 1.
        self.last_input.set(0);
        self.inbox
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .dropped
            .clear();
        let pushed = super::inbox::Inbox::new(Arc::clone(&self.notify));
        let channel = self.link.open_channel(self.sink(Arc::clone(&pushed)))?;
        let claim = channel.claim(
            claim.attachment,
            claim.pane,
            claim.claim,
            claim.size,
            claim.style,
        )?;
        self.bound_channel
            .store(channel.channel()?.0, Ordering::Release);
        let reply = Self::wait(claim);
        if let Ok(ReplyBody::Claim(ClaimReply::Attached { lease })) = reply {
            self.channel = Some((channel, lease));
            self.pushed = Some(pushed);
            return Ok(Reply::Attached { lease });
        }
        // The server already closed a channel its claim did not bind, so it needs no Release.
        channel.detach();
        Ok(match reply? {
            ReplyBody::Claim(ClaimReply::Restored(restored)) => {
                let protocol::Restored {
                    fresh,
                    session_ended,
                    recovery,
                    directory_unavailable,
                    core,
                    workspace,
                    tab,
                    pane,
                } = *restored;
                Reply::Restored {
                    fresh,
                    session_ended,
                    recovery,
                    directory_unavailable,
                    core,
                    workspace,
                    tab,
                    pane,
                }
            }
            _ => return Err(CoreError::Protocol),
        })
    }

    /// Runs one worker command.
    pub(super) fn exchange(&mut self, request: &Request) -> Result<Reply, CoreError> {
        let sending_hidden = self.sending_hidden.load(Ordering::Acquire);
        if let Err(error) = self.reported() {
            self.failed.set(true);
            self.retaining_input.store(true, Ordering::Release);
            self.unsent_request.store(true, Ordering::Release);
            self.keep(
                unsent::Delivery::NotSent,
                &request_input(request),
                sending_hidden,
            );
            return Err(error);
        }
        let before = self.last_input();
        let result = self.command(request);
        if result.is_err() {
            self.failed.set(true);
            self.retaining_input.store(true, Ordering::Release);
            let channel = Channel(self.bound_channel.load(Ordering::Acquire));
            let local = self.link.take_unsent_input(channel);
            let captured = !local.is_empty();
            self.keep(
                unsent::Delivery::NotSent,
                &local,
                sending_hidden || self.holds_hidden(),
            );
            // No Input serial was taken, so the request never left this client, whether the
            // link kept its text, as a paste it refused to queue, or not.
            let unsent = self.last_input() == before;
            self.unsent_request.store(unsent, Ordering::Release);
            if !captured && unsent {
                self.keep(
                    unsent::Delivery::NotSent,
                    &request_input(request),
                    sending_hidden,
                );
            }
        }
        // The Terminal Session is gone, so the channel is released and the server frees its slot.
        if matches!(result, Err(CoreError::SessionUnavailable)) {
            self.release();
        }
        result
    }

    /// Asks for a Scrollback page of the bound channel. `then` receives the page, or `None` when
    /// the server refused it or the link ended, on the link's I/O thread. Returns `false`, without
    /// calling `then`, when the link already carries as many requests as it allows.
    pub(super) fn scrollback_page(
        &self,
        lease: Lease,
        request: super::scrollback::PageRequest,
        then: impl FnOnce(Option<protocol::Page>) + Send + 'static,
    ) -> Result<bool, CoreError> {
        let channel = self.bound(lease)?.channel()?;
        let sent = self.link.request_then(
            Operation::ScrollbackPage {
                channel,
                epoch: request.epoch,
                start: request.start,
                rows: request.rows,
            },
            move |reply| {
                then(match reply {
                    Ok(ReplyBody::Page(page)) => Some(page),
                    _ => None,
                })
            },
        );
        match sent {
            Ok(_) => Ok(true),
            Err(LinkError::Busy) => Ok(false),
            Err(error) => Err(error.into()),
        }
    }

    /// Releases the channel after its last event or once its Terminal Session is gone.
    pub(super) fn release(&mut self) {
        self.retire_channel(false);
        self.pushed = None;
    }

    /// Drops or detaches the bound channel. When an error or refusal ended it, keeps the text
    /// of input the link still held for it: refused input as not sent, the rest as delivery
    /// unknown. A presentation the person dismissed keeps nothing: the link already carries its
    /// input ahead of the detach, so the Core applies it. Nothing is ever sent again.
    fn retire_channel(&mut self, detach: bool) {
        let Some((handle, _)) = self.channel.take() else {
            return;
        };
        let channel = handle.channel().ok();
        if detach {
            handle.detach();
        } else {
            drop(handle);
        }
        let ended = self.failed.replace(false) || {
            let received = self.inbox.state.lock().unwrap_or_else(|e| e.into_inner());
            received.closed.is_some() || received.discarded.is_some()
        };
        if let Some(channel) = channel {
            let unconfirmed = self.link.take_unconfirmed_input(channel);
            let unsent = self.link.take_unsent_input(channel);
            if ended {
                let hidden = self.holds_hidden();
                self.keep(unsent::Delivery::Unknown, &unconfirmed, hidden);
                self.keep(unsent::Delivery::NotSent, &unsent, hidden);
            }
        }
        self.hidden_serials
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    /// Applies every pushed event in order: each frame is applied, then acknowledged, each
    /// semantic revision is acknowledged once its tail applies it, and `deliver` receives the
    /// newest visible screen once per drain and every Pane event.
    pub(super) fn drain<A>(
        &self,
        applier: &mut A,
        deliver: impl FnMut(super::inbox::Delivery<A::Screen>),
    ) -> Result<super::inbox::Flow, CoreError>
    where
        A: super::inbox::Apply<Error = CoreError>,
    {
        self.reported()?;
        let (Some((channel, _)), Some(pushed)) = (&self.channel, &self.pushed) else {
            return Ok(super::inbox::Flow::Open);
        };
        pushed.drain(
            applier,
            |ack| {
                match ack {
                    super::inbox::Ack::Frame(frame) => channel.acknowledge(frame),
                    super::inbox::Ack::Semantics {
                        demand_generation,
                        revision,
                    } => channel.acknowledge_accessibility(demand_generation, revision),
                }
                .map_err(CoreError::from)
            },
            deliver,
        )
    }

    fn command(&mut self, request: &Request) -> Result<Reply, CoreError> {
        if let Some(permit) = &self.attachment
            && let Some(claim) = permit.claim(&self.link, request)?
        {
            return self.claim(claim);
        }
        let channel =
            |lease: Lease| -> Result<Channel, CoreError> { Ok(self.bound(lease)?.channel()?) };
        match request.clone() {
            Request::View {
                lease,
                visible,
                max_hz,
            } => {
                self.bound(lease)?.view(visible, max_hz)?;
                Ok(Reply::Unchanged)
            }
            Request::Focus {
                lease,
                generation,
                target,
            } => {
                self.input(lease, generation, vec![InputEvent::Focus(target)])?;
                Ok(Reply::Unchanged)
            }
            Request::Keys {
                lease,
                generation,
                keys,
            } => {
                let mut batches = key_batches(keys).into_iter();
                while let Some(batch) = batches.next() {
                    if let Err(error) = self.input(lease, generation, batch) {
                        let rest: Vec<InputEvent> = batches.flatten().collect();
                        let hidden = self.sending_hidden.load(Ordering::Acquire);
                        self.keep(unsent::Delivery::NotSent, &rest, hidden);
                        return Err(error);
                    }
                }
                Ok(Reply::Unchanged)
            }
            Request::Input {
                lease,
                generation,
                input,
            } => match input {
                pane::InteractiveInput::Paste { text } => {
                    self.settle(lease, |channel| channel.paste(generation, &text))
                }
                pane::InteractiveInput::ResolvePaste { id, confirm } => {
                    self.settle(lease, |channel| {
                        channel.input(generation, vec![InputEvent::ResolvePaste { id, confirm }])
                    })
                }
                pane::InteractiveInput::Pointer(pointer) => {
                    self.pointer(lease, generation, InputEvent::Pointer(pointer))?;
                    Ok(Reply::Unchanged)
                }
                pane::InteractiveInput::Wheel(wheel) => {
                    self.pointer(lease, generation, InputEvent::Wheel(wheel))?;
                    Ok(Reply::Unchanged)
                }
                input => {
                    let event = match input {
                        pane::InteractiveInput::Key(key) => InputEvent::Key(key),
                        pane::InteractiveInput::CopyOrForward { modifiers } => {
                            InputEvent::CopyOrForward { modifiers }
                        }
                        pane::InteractiveInput::Paste { .. }
                        | pane::InteractiveInput::ResolvePaste { .. }
                        | pane::InteractiveInput::Pointer(_)
                        | pane::InteractiveInput::Wheel(_) => unreachable!(),
                    };
                    self.input(lease, generation, vec![event])?;
                    Ok(Reply::Unchanged)
                }
            },
            // Resize is never fenced by focus, so its generation is unused.
            Request::Resize { lease, size } => {
                self.input(lease, 0, vec![InputEvent::Resize(size)])?;
                Ok(Reply::Unchanged)
            }
            Request::CompleteClipboard {
                lease,
                generation,
                id,
                completion,
            } => {
                self.bound(lease)?.effect_done(generation, id, completion)?;
                Ok(Reply::Unchanged)
            }
            Request::Style { lease, style } => self
                .request(Operation::Style {
                    channel: channel(lease)?,
                    style,
                })
                .map(|_| Reply::Unchanged),
            Request::Activate { lease } => self
                .request(Operation::Activate {
                    channel: channel(lease)?,
                })
                .map(|_| Reply::Unchanged),
            Request::ClearScreenAndScrollback { lease } => self
                .request(Operation::ClearScrollback {
                    channel: channel(lease)?,
                })
                .map(|_| Reply::Unchanged),
            Request::GraphicsChunk {
                lease,
                image,
                offset,
            } => match self.request(Operation::Graphics {
                channel: channel(lease)?,
                image,
                offset: offset as u64,
            })? {
                ReplyBody::Graphics(chunk) => Ok(Reply::GraphicsChunk(chunk)),
                _ => Err(CoreError::Protocol),
            },
            Request::AccessibilitySelection {
                lease,
                focus_generation,
                selection,
            } => {
                let body = self.request(Operation::AccessibilitySelection {
                    channel: channel(lease)?,
                    focus_generation,
                    selection,
                })?;
                match body {
                    ReplyBody::Done => Ok(Reply::Unchanged),
                    _ => Err(CoreError::Protocol),
                }
            }
            Request::AccessibilityDemand { lease, demand } => {
                let channel = channel(lease)?;
                // The inbox admits the demand's messages before the server can send one.
                if let Some(pushed) = &self.pushed {
                    pushed.demand(match demand {
                        pane::accessibility::Demand::Start { generation } => Some(generation),
                        pane::accessibility::Demand::End => None,
                    });
                }
                match self.request(Operation::AccessibilityDemand { channel, demand })? {
                    ReplyBody::Done => Ok(Reply::Unchanged),
                    _ => Err(CoreError::Protocol),
                }
            }
            Request::Release { lease } => {
                self.bound(lease)?;
                // Dropping the handle sends `Release` in order behind earlier input.
                self.retire_channel(false);
                Ok(Reply::Unchanged)
            }
            Request::Close { lease } => {
                self.request(Operation::Close {
                    channel: channel(lease)?,
                })?;
                if let Some((channel, _)) = self.channel.take() {
                    channel.detach();
                }
                Ok(Reply::Closed)
            }
            Request::Mutate { sequence, mutation } => {
                mutation_reply(self.request(Operation::Mutate { sequence, mutation })?)
            }
            // The Workspace client reads pushed inventory and resolves by dispatching.
            Request::Inventory | Request::Resolve { .. } => Err(CoreError::Unsupported),
            Request::Acknowledge { sequence } => {
                self.link.acknowledge(sequence)?;
                Ok(Reply::Unchanged)
            }
            Request::ReleaseAttachment { attachment } => self
                .request(Operation::ReleaseAttachment { attachment })
                .map(|_| Reply::Unchanged),
            Request::Shutdown => self.request(Operation::Shutdown).map(|_| Reply::Closed),
            // Claims need this Pane's attachment permit.
            Request::SelectPane { .. }
            | Request::StartRestored { .. }
            | Request::PrepareRestored { .. }
            | Request::RepairDirectory { .. }
            | Request::ClaimPane { .. } => Err(CoreError::Unsupported),
        }
    }
}

impl Drop for PaneLink {
    /// A dismissed presentation keeps its Pane's binding and Active Client, so the channel is
    /// detached, not released. What the link still held of its input is kept only when an error or refusal
    /// ended the channel; a dismissal keeps nothing.
    fn drop(&mut self) {
        self.retire_channel(true);
    }
}

/// Splits keys into Input messages within the protocol's event and byte bounds, in order.
fn key_batches(keys: Vec<pane::Key>) -> Vec<Vec<InputEvent>> {
    // Room for each key's fixed fields and the message envelope.
    const KEY_OVERHEAD: usize = 64;
    let budget = protocol::limits::MAX_INPUT_BYTES - 1024;
    let mut batches: Vec<Vec<InputEvent>> = Vec::new();
    let mut bytes = 0;
    for key in keys {
        let size = KEY_OVERHEAD + key.logical.len() + key.text.as_ref().map_or(0, String::len);
        let full = batches.last().is_none_or(|batch| {
            batch.len() >= protocol::limits::MAX_INPUT_EVENTS || bytes + size > budget
        });
        if full {
            batches.push(Vec::new());
            bytes = 0;
        }
        bytes += size;
        if let Some(batch) = batches.last_mut() {
            batch.push(InputEvent::Key(key));
        }
    }
    batches
}

/// The worker's reply to a shared edit: its validated outcome.
fn mutation_reply(body: ReplyBody) -> Result<Reply, CoreError> {
    match body {
        ReplyBody::Outcome(outcome) => Ok(Reply::Outcome(outcome)),
        _ => Err(CoreError::Protocol),
    }
}

impl TerminalSessionFactory for CoreSessionFactory {
    fn allows_local_file_insertion(&self) -> bool {
        self.local_files.is_some()
    }
    fn local_file_authority(
        &self,
    ) -> Option<&crate::platform::local_filesystem::LocalFilesystemAuthority> {
        self.local_files.as_ref()
    }
    fn fallback_title(&self) -> String {
        "Terminal".into()
    }
    fn accepts_uploads(&self) -> bool {
        self.local_files.is_none()
            && self
                .core
                .capabilities()
                .check(spaceterm_core::protocol::capability::Capability::Transfers)
                .is_ok()
    }
    fn remote_uploads(&self) -> Option<crate::terminal::pane_upload::RemoteUploads> {
        self.accepts_uploads().then(|| {
            crate::terminal::pane_upload::RemoteUploads::new(
                self.core.transfers(crate::terminal::pane_upload::policy()),
                self.pane_id,
            )
        })
    }
    fn start(
        &self,
        geometry: TerminalGeometry,
        appearance: TerminalAppearanceUpdate,
    ) -> Result<StartedTerminalSession, TerminalSessionError> {
        let (input, receiver) = mpsc::sync_channel(512);
        let (events, output) = async_channel::bounded(2);
        let (accessibility_sender, accessibility) = async_channel::bounded(1);
        let (effects, clipboard) = ClientEffects::new({
            let state = Arc::clone(&self.state);
            Arc::new(move || state.wake.notify())
        });
        let alive = Arc::new(AtomicBool::new(true));
        let measured_size = Arc::new(Mutex::new(pane_size(geometry)));
        let appearance = Arc::new(Mutex::new(appearance));
        let handle = PresentationHandle {
            input,
            state: Arc::clone(&self.state),
            alive: Arc::clone(&alive),
            size: Arc::clone(&measured_size),
            appearance: Arc::clone(&appearance),
            geometry: Mutex::new(geometry),
        };
        let factory = self.clone();
        // The worker cannot read the displays off the main thread.
        let max_hz = crate::platform::display_refresh::frame_rate();
        // Ownership follows creation order, however late each worker first runs.
        let reservation = self.control.reserve();
        std::thread::Builder::new()
            .name("spaceterm-pane-connection".into())
            .spawn(move || {
                present(
                    factory,
                    (reservation, alive),
                    receiver,
                    (events, accessibility_sender),
                    measured_size,
                    appearance,
                    (effects, max_hz),
                );
            })
            .map_err(TerminalSessionError::from)?;
        Ok(StartedTerminalSession {
            handle: Box::new(handle),
            events: output,
            accessibility,
            clipboard,
        })
    }
}

/// Sends in this worker's turn. A retired or dismissed presentation sends nothing.
fn send(
    presenter: &control::Presenter,
    alive: &AtomicBool,
    connection: &mut PaneLink,
    request: &Request,
) -> Result<Reply, CoreError> {
    let mut entered = false;
    let result = presenter.send(request, |request| {
        if alive.load(Ordering::Acquire) {
            entered = true;
            connection.exchange(request)
        } else {
            Err(CoreError::NotRunning)
        }
    });
    if result.is_err() && !entered {
        connection.retaining_input.store(true, Ordering::Release);
        connection.unsent_request.store(true, Ordering::Release);
        let hidden = connection.sending_hidden.load(Ordering::Acquire);
        connection.keep(unsent::Delivery::NotSent, &request_input(request), hidden);
    }
    result
}

pub(super) fn expect_unchanged(reply: Reply) -> Result<(), CoreError> {
    if matches!(reply, Reply::Unchanged) {
        Ok(())
    } else {
        Err(CoreError::Protocol)
    }
}

/// Keep paired transport losses distinct from protocol violations before recovery records an
/// operation's outcome. Local IPC retains its existing error classification.
fn connection_failure(
    core: &MachineConnection,
    link: Option<&CoreLink>,
    error: CoreError,
) -> CoreError {
    if error == CoreError::Protocol
        && !core.is_account_local()
        && link.is_some_and(|link| {
            matches!(
                link.health(),
                spaceterm_core::connection::link::Health::Closed(
                    LinkError::Closed | LinkError::Unresponsive | LinkError::Stalled
                )
            )
        })
    {
        CoreError::Direct(DirectError::Transport)
    } else {
        error
    }
}

pub(super) fn present(
    factory: CoreSessionFactory,
    (reservation, alive): (control::Reservation, Arc<AtomicBool>),
    input: mpsc::Receiver<SubmittedInput>,
    (events, semantics): (
        async_channel::Sender<TerminalSessionEvent>,
        async_channel::Sender<Arc<super::super::accessibility::TerminalAccessibilityModel>>,
    ),
    size: Arc<Mutex<PaneSize>>,
    appearance: Arc<Mutex<TerminalAppearanceUpdate>>,
    (mut effects, max_hz): (ClientEffects, u8),
) {
    let CoreSessionFactory {
        core,
        local_files,
        remote_metadata,
        pane_id,
        attachment,
        control: _,
        state,
        counters,
    } = factory;
    let presenter = reservation.activate(&alive);
    let _retired = RetiredInput {
        state: &state,
        input: &input,
    };
    let _control =
        claim::ControlWatch::start(&core, Arc::clone(&state), pane_id, attachment.as_ref());
    let mut attached_session = false;
    let mut generation = PresentationGeneration::default();
    let mut paste_unconfirmed = false;
    while alive.load(Ordering::Acquire) {
        if attachment.as_ref().is_some_and(|permit| !permit.active()) {
            return;
        }
        state.retry.store(false, Ordering::Release);
        let mut connected_link = None;
        state.begin_restart_wait();
        let connected = (|| {
            let link = if core.is_account_local() {
                core.link_cancellable(&|| {
                    !alive.load(Ordering::Acquire) || state.restart_expired()
                })?
            } else {
                // The saved route owns paired dials and their backoff. A Pane neither dials
                // nor queues behind the owner, and can close while its probe is in flight.
                core.live_link()
                    .ok_or(CoreError::Direct(DirectError::Transport))?
            };
            connected_link = Some(link.clone());
            let mut connection = PaneLink::new(link, attachment.clone(), {
                let state = Arc::clone(&state);
                Arc::new(move || state.wake.notify())
            });
            connection.unsent = Arc::clone(&state.unsent);
            connection.sending_hidden = Arc::clone(&state.sending_hidden);
            connection.sending_retried = Arc::clone(&state.sending_retried);
            connection.unsent_request = Arc::clone(&state.unsent_request);
            connection.retaining_input = Arc::clone(&state.retaining_input);
            let Some(claim::Granted {
                lease,
                size: grant_size,
                appearance: grant_appearance,
            }) = (claim::ClaimWorker {
                state: &state,
                pane_id,
                alive: &alive,
                attachment: &attachment,
                size: &size,
                appearance: &appearance,
                attached_session: &mut attached_session,
                paste_unconfirmed: &mut paste_unconfirmed,
            })
            .run(
                |request| {
                    presenter.send(request, |request| {
                        if !alive.load(Ordering::Acquire) {
                            return Err(CoreError::NotRunning);
                        }
                        // Complete recovery bookkeeping before another presentation can send.
                        // No Recovery lock is held while exchanging with the server.
                        claim::exchange(&state, pane_id, request, |request| {
                            connection.exchange(request).map_err(|error| {
                                connection_failure(&core, connected_link.as_ref(), error)
                            })
                        })
                    })
                },
                || {
                    drain_input(&state, &input);
                    clear_presentation(&events, &mut generation, &appearance);
                },
            )?
            else {
                return Ok(());
            };
            state.set_session_end(None);
            attached_session = true;
            // Authenticate and receive the authoritative screen before enabling input.
            let epoch = state.attach(&presenter)?;
            // Health is judged by time when the connection fails, so a hidden or idle Pane
            // whose worker never turns still renews recovery.
            state
                .connection_recovery
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .connected(std::time::Instant::now());
            drain_input(&state, &input);
            state.retaining_input.store(false, Ordering::Release);
            state.attached_session();
            let mut active_input = ActiveInput {
                epoch,
                lease,
                focus_sent: None,
            };
            let mut active_size = grant_size;
            let mut ready = false;
            let mut graphics = graphics::Graphics::default();
            // Channels are never reused on a connection, so each claim numbers its own demand
            // generations from 1.
            let mut semantic = accessibility::Semantics::new(Arc::clone(&counters));
            let mut latest_screen = None;
            let mut shown = None;
            let mut screens = ScreenReceiver::new(
                local_files.as_ref(),
                remote_metadata.as_ref(),
                Arc::clone(&counters),
            );
            let mut predictor = prediction::Predictor::default();
            // Cached rows survive a reconnect to the same Terminal Session.
            state
                .reading
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .attach(lease.session);
            let mut demand = inbox::Demand::new(state.presentable.load(Ordering::Acquire), max_hz);
            // A shell this client just started streams its output from the start. Its name stays
            // quiet until the Session shows its first prompt, names itself or takes the person's
            // input, or until the limit, so a shell without prompt markers is still named.
            let mut quiet = state
                .shell_starting
                .load(Ordering::Acquire)
                .then(|| std::time::Instant::now() + STARTUP_QUIET_LIMIT);
            state.set_startup_quiet(quiet.is_some());
            // Only the person's own input ends the quiet. This worker's focus report and
            // pointer, wheel and resize requests take Input serials too, but say nothing about
            // whether the person started working in the Pane.
            let mut typed = false;
            let attached = (|| loop {
                if !alive.load(Ordering::Acquire) {
                    return Ok(());
                }
                if attachment.as_ref().is_some_and(|permit| !permit.active()) {
                    return Ok(());
                }
                if state.epoch.load(Ordering::Acquire) != epoch {
                    return Err(CoreError::Protocol);
                }
                // Queued input is sent before pushed output is applied. Input beyond the bound
                // goes on in the next turn without waiting.
                let more_input = active_input.drain(
                    &state,
                    &input,
                    &mut |request| {
                        // A send can wait for a reply, such as a settled paste, so the round trip
                        // starts before it. Only input that took a new serial is timed.
                        let (before, sent_at) =
                            (connection.last_input(), std::time::Instant::now());
                        let reply = send(&presenter, &alive, &mut connection, request)?;
                        typed |= persons_input(request);
                        let serial =
                            Some(connection.last_input()).filter(|serial| *serial > before);
                        predictor.sent(request, serial, sent_at);
                        if let Request::Resize { size, .. } = request {
                            active_size = *size;
                        }
                        Ok(reply)
                    },
                    &mut paste_unconfirmed,
                )?;
                for serial in connection.take_dropped() {
                    predictor.discarded(serial);
                }
                demand.set_visible(state.presentable.load(Ordering::Acquire));
                demand.set_preparation(state.preparation.load(Ordering::Acquire));
                if let Some((visible, max_hz)) = demand.take_view() {
                    expect_unchanged(send(
                        &presenter,
                        &alive,
                        &mut connection,
                        &Request::View {
                            lease,
                            visible,
                            max_hz,
                        },
                    )?)?;
                }
                // Frames are applied and acknowledged as they arrive; the view hears of the
                // newest visible screen once.
                let mut delivered = Vec::new();
                let flow = connection.drain(
                    &mut screen::Frames {
                        state: &state,
                        screens: &mut screens,
                        epoch,
                        generation: &mut generation,
                        active_size,
                        graphics: &mut graphics,
                        appearance: &appearance,
                        semantic: &mut semantic,
                        shown: &mut shown,
                        predictor: &mut predictor,
                    },
                    |delivery| delivered.push(delivery),
                )?;
                let mut presented = false;
                let mut ended = false;
                for delivery in delivered {
                    // A frame that arrived after a successor claimed the Pane is not published.
                    if !presenter.current() {
                        return Err(CoreError::NotRunning);
                    }
                    if state.epoch.load(Ordering::Acquire) != epoch {
                        return Err(CoreError::Protocol);
                    }
                    let (screen, mapping) = match delivery {
                        inbox::Delivery::Screen(screen) => screen,
                        inbox::Delivery::Pane(event) => {
                            match event {
                                PaneEvent::Effect(request) => effects.request(
                                    &state,
                                    active_input.focus_sent.map(|(generation, _)| generation),
                                    &events,
                                    request,
                                )?,
                                PaneEvent::Line(line) => effects.line(&state, &events, line)?,
                                // The drain ends with it. Semantics publish first.
                                PaneEvent::Ended => ended = true,
                                // The Session ended and its Pane stays; a new claim says why.
                                PaneEvent::SessionEnded => {
                                    return Err(CoreError::StaleControl);
                                }
                                PaneEvent::DirectoryUnavailable => {
                                    return Err(CoreError::DirectoryUnavailable);
                                }
                                PaneEvent::Failed => return Err(CoreError::StartupFailed),
                                // The link settles input outcomes before they reach the inbox.
                                // Progress and run receipts are for CLI channels only.
                                PaneEvent::InputRestarting { .. }
                                | PaneEvent::Input { .. }
                                | PaneEvent::Progress { .. }
                                | PaneEvent::RunFinished(_) => {}
                            }
                            continue;
                        }
                    };
                    presented = true;
                    if !ready {
                        // Claims apply their measured size and appearance once.
                        // Reconcile changes made while attachment was in flight.
                        let current_size = *size.lock().unwrap_or_else(|e| e.into_inner());
                        let update = appearance.lock().unwrap_or_else(|e| e.into_inner()).clone();
                        if current_size != grant_size {
                            expect_unchanged(send(
                                &presenter,
                                &alive,
                                &mut connection,
                                &Request::Resize {
                                    lease,
                                    size: current_size,
                                },
                            )?)?;
                            active_size = current_size;
                        }
                        if grant_appearance != Some(update.generation) {
                            expect_unchanged(send(
                                &presenter,
                                &alive,
                                &mut connection,
                                &Request::Style {
                                    lease,
                                    style: encode_style(&update),
                                },
                            )?)?;
                        }
                        {
                            let mut interaction =
                                state.interaction.lock().unwrap_or_else(|e| e.into_inner());
                            interaction.interactive = true;
                            interaction.reading = true;
                        }
                        // Publish the authorized screen first. Input stays queued until this
                        // worker's focus barrier is acknowledged.
                        ready = true;
                    }
                    state
                        .reading
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .predict(predictor.overlay());
                    let mapping = show(
                        &state,
                        (&events, &semantics),
                        &mut semantic,
                        Some(Arc::clone(&screen)),
                        (epoch, generation, mapping),
                        paste_unconfirmed,
                    )?;
                    latest_screen = Some((screen, mapping));
                    if paste_unconfirmed {
                        paste_unconfirmed = false;
                        let _ = events.force_send(TerminalSessionEvent::PasteUnconfirmed);
                    }
                }
                // A revision whose tail this drain applied after the last screen it presented,
                // including one that arrived before the channel's end, publishes bound to the
                // current presentation and view.
                if let Some(model) = semantic.publish(&state.accessibility, generation) {
                    if !presenter.current() {
                        return Err(CoreError::NotRunning);
                    }
                    let _ = semantics.force_send(model);
                }
                if ended {
                    connection.release();
                    state.set(CorePaneStatus::Ended);
                    let _ = events
                        .force_send(TerminalSessionEvent::Exited(TerminalSessionExit::Success));
                    return Ok(());
                }
                if flow == inbox::Flow::Ended {
                    return Err(CoreError::Protocol);
                }
                if ready {
                    active_input.sync_focus(&state, &mut |request| {
                        send(&presenter, &alive, &mut connection, request)
                    })?;
                    effects.complete(&state, lease, &mut |request| {
                        send(&presenter, &alive, &mut connection, request)
                    })?;
                }
                // The quiet ends on the Session's own evidence, the Terminal Metadata SpaceTerm
                // Core publishes for exactly this Session, so a reading the view coalesces never
                // skips it.
                if let Some(until) = quiet {
                    let answered = state.session_ready(pane_id, lease.session);
                    if typed || answered || std::time::Instant::now() >= until {
                        quiet = None;
                        state.set_startup_quiet(false);
                    }
                }
                // Graphics transfers continue one chunk per turn without waiting.
                let mut busy = more_input;
                // The published metadata is read again shortly while the quiet lasts.
                let mut deadline =
                    quiet.map(|until| until.min(std::time::Instant::now() + STARTUP_QUIET_POLL));
                if ready && let Some((_, mapping)) = &mut latest_screen {
                    // Pages decode outside the reading lock, which the main thread takes for
                    // every key, pointer and wheel event; the lock is held only to add the rows.
                    let pages = state
                        .reading
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .take_pages();
                    if !pages.is_empty() {
                        let decoded = reading::decode_pages(
                            pages,
                            mapping.size.columns,
                            local_files.as_ref(),
                        );
                        state
                            .reading
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .settle_pages(decoded);
                    }
                    let now = std::time::Instant::now();
                    predictor.expire(now);
                    let (turn, predicted) = {
                        let mut reading = state.reading.lock().unwrap_or_else(|e| e.into_inner());
                        (reading.turn(now), reading.predict(predictor.overlay()))
                    };
                    if turn.copy_ready {
                        let _ = events.force_send(TerminalSessionEvent::SelectionCopyReady);
                    }
                    // A changed prediction shows without waiting for a frame.
                    if turn.present || predicted {
                        generation = generation.next();
                        *mapping = show(
                            &state,
                            (&events, &semantics),
                            &mut semantic,
                            None,
                            (epoch, generation, *mapping),
                            paste_unconfirmed,
                        )?;
                    }
                    // The quiet keeps reading the published metadata and ends at its limit even
                    // while nothing else is due.
                    deadline = [deadline, turn.deadline].into_iter().flatten().min();
                    let requests = state
                        .reading
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .scrollback
                        .requests();
                    for (index, request) in requests.iter().copied().enumerate() {
                        let replies = Arc::clone(&state);
                        let sent = connection.scrollback_page(lease, request, move |page| {
                            replies
                                .reading
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .page(request, page);
                            replies.wake.notify();
                        });
                        if !matches!(sent, Ok(true)) {
                            // Requests the link did not take leave the in-flight count, and their
                            // rows may be asked for again.
                            state
                                .reading
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .unsent(&requests[index..]);
                            // A busy link takes them on a later turn.
                            sent?;
                            let retry = std::time::Instant::now() + reading::PAGE_RETRY;
                            deadline = Some(deadline.map_or(retry, |due| due.min(retry)));
                            break;
                        }
                    }
                }
                // A hidden Pane transfers no images. Every image the manifest names is fetched,
                // one chunk per turn, whether or not a newer frame arrives.
                if ready && demand.visible() && (presented || graphics.wants()) {
                    let result = graphics.poll(lease, &mut |request| {
                        send(&presenter, &alive, &mut connection, request)
                    })?;
                    if state.epoch.load(Ordering::Acquire) != epoch {
                        return Err(CoreError::Protocol);
                    }
                    let completed = matches!(result, Ok(true));
                    let changed = match result {
                        Ok(changed) => changed,
                        Err(error) => graphics.failure(error),
                    };
                    let recovered = graphics.recovered();
                    if (changed || recovered)
                        && let Some((screen, mapping)) = &mut latest_screen
                    {
                        generation = generation.next();
                        let next = Arc::make_mut(screen);
                        next.generation = generation;
                        next.graphics = graphics.snapshot();
                        *mapping = show(
                            &state,
                            (&events, &semantics),
                            &mut semantic,
                            Some(Arc::clone(screen)),
                            (epoch, generation, *mapping),
                            paste_unconfirmed,
                        )?;
                    }
                    // A failed image waits for the next turn; a finished one goes on at once.
                    busy |= graphics.transferring() || (completed && graphics.wants());
                }
                // Semantic demand follows assistive technology's request, even while hidden. The
                // server pushes revisions for as long as it stands, so nothing is fetched here.
                if ready {
                    semantic.follow(
                        state.accessibility_demand.load(Ordering::Acquire),
                        |demand| {
                            expect_unchanged(send(
                                &presenter,
                                &alive,
                                &mut connection,
                                &Request::AccessibilityDemand { lease, demand },
                            )?)
                        },
                    )?;
                }
                // The worker waits for pushed events, input, a view change or a Scrollback page.
                // A selection drag past an edge, an unechoed prediction and a Development push
                // delay have deadlines.
                let deadline = [deadline, predictor.deadline(), connection.pushed_due()]
                    .into_iter()
                    .flatten()
                    .min();
                if !busy {
                    state.wake.wait(deadline);
                }
            })();
            // Whatever ended the attachment, the next one shows what it receives.
            state.set_startup_quiet(false);
            if alive.load(Ordering::Acquire) {
                return attached;
            }
            // Dismissal, even mid-exchange, unfocuses the Pane in order; its control remains. The
            // detached channel keeps no semantic store.
            if semantic.demanded() {
                let _ = connection.exchange(&Request::AccessibilityDemand {
                    lease,
                    demand: pane::accessibility::Demand::End,
                });
            }
            presenter.retire(lease, |request| connection.exchange(request));
            Ok(())
        })();
        match connected {
            Ok(()) => return,
            // A successor owns this Pane's state now; leave it untouched.
            Err(_) if !alive.load(Ordering::Acquire) || !presenter.current() => return,
            Err(error) => {
                let error = connection_failure(&core, connected_link.as_ref(), error);
                // A missing old Session does not mean its retained Pane was removed. Reconcile
                // by Pane identity before deciding, even after several End All operations.
                let error = if error == CoreError::SessionUnavailable
                    && std::mem::take(&mut attached_session)
                {
                    CoreError::StaleControl
                } else if error == CoreError::SessionUnavailable && state.listed(pane_id) {
                    // A Pane the route's live inventory still lists was not removed. A Core
                    // that is being replaced can answer this way, so the worker reconnects
                    // within its bounded recovery.
                    CoreError::Protocol
                } else {
                    error
                };
                if error == CoreError::SessionUnavailable {
                    state.set(CorePaneStatus::Ended);
                    let _ = events
                        .force_send(TerminalSessionEvent::Exited(TerminalSessionExit::Success));
                    return;
                }
                state.invalidate();
                drain_input(&state, &input);
                // The frozen screen shows only what the server confirmed.
                let withdrawn = state
                    .reading
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .withdraw(generation.next());
                if let Some(screen) = withdrawn {
                    generation = generation.next();
                    let _ = events.force_send(TerminalSessionEvent::Screen(screen));
                }
                if error == CoreError::StaleControl {
                    paste_unconfirmed = false;
                    clear_presentation(&events, &mut generation, &appearance);
                }
                let retryable = state.connection_failed(error);
                // Retry waits for its backoff, or wakes for Retry or dismissal. A
                // failure that needs the person waits for them alone.
                let backoff = std::time::Instant::now() + Duration::from_secs(1);
                while alive.load(Ordering::Acquire) && !state.retry.swap(false, Ordering::AcqRel) {
                    if retryable && std::time::Instant::now() >= backoff {
                        break;
                    }
                    state.wake.wait(retryable.then_some(backoff));
                }
            }
        }
    }
}

/// How long a shell this client started may stay quiet without reaching its first prompt,
/// naming itself or taking input.
pub(super) const STARTUP_QUIET_LIMIT: Duration = Duration::from_secs(8);

/// How often a quiet shell's published Terminal Metadata is read again.
const STARTUP_QUIET_POLL: Duration = Duration::from_millis(100);

/// Presents this client's view as `generation`, of `frame` when one arrived, then publishes the
/// semantic document bound to that presentation and view. Returns the frame's mapping.
pub(super) fn show(
    state: &CorePaneState,
    (events, semantics): (
        &async_channel::Sender<TerminalSessionEvent>,
        &async_channel::Sender<Arc<super::super::accessibility::TerminalAccessibilityModel>>,
    ),
    semantic: &mut accessibility::Semantics,
    frame: Option<Arc<ScreenSnapshot>>,
    presentation: (u64, PresentationGeneration, ScreenMapping),
    paste_unconfirmed: bool,
) -> Result<ScreenMapping, CoreError> {
    let mapping = reading::show(state, events, frame, presentation, paste_unconfirmed)?;
    if let Some(model) = semantic.publish(&state.accessibility, presentation.1) {
        let _ = semantics.force_send(model);
    }
    Ok(mapping)
}

/// Keeps `submitted`, which never left this client, with the prompt it was typed at.
fn retain_local_input(state: &CorePaneState, submitted: &SubmittedInput) {
    let event = match &submitted.command {
        // Its caller asks for it again, so the person has nothing to copy.
        Input::Paste(_, Some(_), _) => return,
        Input::Key(key) => InputEvent::Key(encode_key(key.clone())),
        Input::Commit(text, _) | Input::Paste(text, _, _) => InputEvent::Paste {
            text: text.clone(),
            last: true,
        },
        Input::Pointer(_, pointer) => InputEvent::Pointer(*pointer),
        Input::Wheel(_, wheel) => InputEvent::Wheel(*wheel),
        Input::CopyOrForward(modifiers) => InputEvent::CopyOrForward {
            modifiers: encode_modifiers(*modifiers),
        },
        _ => return,
    };
    state.keep_input(unsent::Delivery::NotSent, &[event], submitted.hidden);
}
fn request_input(request: &Request) -> Vec<InputEvent> {
    match request {
        Request::Keys { keys, .. } => keys.iter().cloned().map(InputEvent::Key).collect(),
        Request::Input { input, .. } => match input {
            pane::InteractiveInput::Key(key) => vec![InputEvent::Key(key.clone())],
            pane::InteractiveInput::Paste { text } => vec![InputEvent::Paste {
                text: text.clone(),
                last: true,
            }],
            pane::InteractiveInput::Pointer(pointer) => vec![InputEvent::Pointer(*pointer)],
            pane::InteractiveInput::Wheel(wheel) => vec![InputEvent::Wheel(*wheel)],
            pane::InteractiveInput::CopyOrForward { modifiers } => {
                vec![InputEvent::CopyOrForward {
                    modifiers: *modifiers,
                }]
            }
            _ => Vec::new(),
        },
        _ => Vec::new(),
    }
}

/// Returns the view to the screen and clears the Selection when armed, once dropped, which is
/// after the interaction lock it is declared before.
struct ReturnView<'a> {
    state: &'a CorePaneState,
    armed: std::cell::Cell<bool>,
}
impl Drop for ReturnView<'_> {
    fn drop(&mut self) {
        if self.armed.get() {
            let mut reading = self.state.reading.lock().unwrap_or_else(|e| e.into_inner());
            let changed = reading.scrollback.input();
            reading.mark_changed(changed);
        }
    }
}

/// Input still queued when a worker retires was never sent. Each caller hears so, rather than
/// a closed reply, so a paste its caller retries, such as a dropped file's paths, waits for the
/// next presentation of the same Terminal Session instead of being lost.
struct RetiredInput<'a> {
    state: &'a CorePaneState,
    input: &'a mpsc::Receiver<SubmittedInput>,
}
impl Drop for RetiredInput<'_> {
    fn drop(&mut self) {
        while let Ok(submitted) = self.input.try_recv() {
            discard_input(self.state, submitted.epoch, submitted.command);
        }
    }
}

fn drain_input(state: &CorePaneState, input: &mpsc::Receiver<SubmittedInput>) {
    while let Ok(submitted) = input.try_recv() {
        if state.retaining_input.load(Ordering::Acquire) {
            retain_local_input(state, &submitted);
        }
        discard_input(state, submitted.epoch, submitted.command);
    }
}

pub(super) fn encode_modifiers(m: InputModifiers) -> u16 {
    u16::from(m.shift)
        | (u16::from(m.alt) << 1)
        | (u16::from(m.control) << 2)
        | (u16::from(m.platform) << 3)
        | (u16::from(m.caps_lock) << 4)
        | (u16::from(m.num_lock) << 5)
        | (u16::from(m.shift_right) << 6)
        | (u16::from(m.alt_right) << 7)
        | (u16::from(m.control_right) << 8)
        | (u16::from(m.platform_right) << 9)
}
pub(super) fn encode_key(k: KeyInput) -> pane::Key {
    pane::Key {
        physical: k.physical_key as u32,
        action: match k.action {
            KeyAction::Press => 0,
            KeyAction::Repeat => 1,
            KeyAction::Release => 2,
        },
        logical: k.logical_key,
        text: k.text,
        unshifted: k.unshifted_codepoint,
        modifiers: encode_modifiers(k.modifiers),
        consumed: encode_modifiers(k.consumed_modifiers),
        option_as_alt: k.option_as_alt == OptionAsAltPolicy::Both,
    }
}

/// Whether `request` carries the person's own input to the Session: keys, text they paste or
/// copy-or-forward. A focus report, pointer, wheel and resize requests do not.
pub(super) fn persons_input(request: &Request) -> bool {
    match request {
        Request::Keys { keys, .. } => !keys.is_empty(),
        Request::Input { input, .. } => matches!(
            input,
            pane::InteractiveInput::Key(_)
                | pane::InteractiveInput::Paste { .. }
                | pane::InteractiveInput::CopyOrForward { .. }
                | pane::InteractiveInput::ResolvePaste { confirm: true, .. }
        ),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::Adapter;
    use super::*;

    /// A typed character: its press carries the text and its release carries none.
    fn typed(text: &str) -> [KeyInput; 2] {
        let press = KeyInput {
            action: KeyAction::Press,
            physical_key: PhysicalKey::A,
            native_key_code: Some(0),
            logical_key: "a".to_owned(),
            text: Some(text.to_owned()),
            unshifted_codepoint: Some('a'),
            modifiers: InputModifiers::default(),
            consumed_modifiers: InputModifiers::default(),
            option_as_alt: OptionAsAltPolicy::None,
        };
        let release = KeyInput {
            action: KeyAction::Release,
            text: None,
            ..press.clone()
        };
        [press, release]
    }

    /// What reached the server: each key exchange as the keys it carried, in order.
    #[derive(Debug, PartialEq)]
    enum Sent {
        Batch(Vec<(u8, Option<String>, String)>),
        Key(u8, Option<String>),
        Resize,
    }

    fn record(sent: &mut Vec<Sent>, request: &Request) -> Result<Reply, CoreError> {
        match request {
            Request::Keys { keys, .. } => sent.push(Sent::Batch(
                keys.iter()
                    .map(|key| (key.action, key.text.clone(), key.logical.clone()))
                    .collect(),
            )),
            Request::Input {
                input: pane::InteractiveInput::Key(key),
                ..
            } => sent.push(Sent::Key(key.action, key.text.clone())),
            Request::Resize { .. } => sent.push(Sent::Resize),
            _ => {}
        }
        Ok(Reply::Unchanged)
    }

    /// The link fails right after it takes the first key typed at a hidden prompt, before the
    /// worker learns its serial. The password is never kept; the loss still is.
    #[test]
    fn a_link_that_fails_during_a_hidden_send_keeps_no_text() {
        use spaceterm_core::connection::link::{LinkError, LinkEvent};
        let now = std::time::Instant::now();
        let link = CoreLink::new(Arc::new(|_: LinkEvent| {}), Arc::new(|| {}), now);
        let notify: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
        let client = PaneLink::new(link.clone(), None, Arc::clone(&notify));
        let channel = link
            .open_channel(client.sink(super::super::inbox::Inbox::new(notify)))
            .unwrap();
        let _claim = channel
            .claim(
                spaceterm_core::attachments::Attachment {
                    workspace: [1; 32],
                    generation: 1,
                },
                [2; 32],
                pane::AttachmentClaim::Select { explicit: true },
                pane::PaneSize {
                    columns: 80,
                    rows: 24,
                    cell_width: 8,
                    cell_height: 16,
                },
                None,
            )
            .unwrap();
        client
            .bound_channel
            .store(channel.channel().unwrap().0, Ordering::Release);
        client.sending_hidden.store(true, Ordering::Release);
        let _ = client.hand_off(|| {
            let serial = channel.input(
                1,
                vec![InputEvent::Paste {
                    text: "hunter2".into(),
                    last: true,
                }],
            );
            link.fail(LinkError::Closed);
            serial
        });
        assert_eq!(
            client.unsent.lock().unwrap().input(),
            Some(unsent::UnsentInput {
                delivery: unsent::Delivery::Unknown,
                text: String::new(),
            })
        );
    }

    /// The link's end takes a paste it refused to queue before the worker can. A paste its
    /// caller asks for again is still not kept for the person to copy, whichever takes it.
    #[test]
    fn a_link_that_ends_keeps_no_retried_paste() {
        use spaceterm_core::connection::link::{LinkError, LinkEvent};
        for retried in [true, false] {
            let now = std::time::Instant::now();
            let link = CoreLink::new(Arc::new(|_: LinkEvent| {}), Arc::new(|| {}), now);
            let notify: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
            let client = PaneLink::new(link.clone(), None, Arc::clone(&notify));
            let channel = link
                .open_channel(client.sink(super::super::inbox::Inbox::new(notify)))
                .unwrap();
            let _claim = channel
                .claim(
                    spaceterm_core::attachments::Attachment {
                        workspace: [1; 32],
                        generation: 1,
                    },
                    [2; 32],
                    pane::AttachmentClaim::Select { explicit: true },
                    pane::PaneSize {
                        columns: 80,
                        rows: 24,
                        cell_width: 8,
                        cell_height: 16,
                    },
                    None,
                )
                .unwrap();
            client
                .bound_channel
                .store(channel.channel().unwrap().0, Ordering::Release);
            client.sending_retried.store(retried, Ordering::Release);
            // The worker holds the reply inbox as the link ends, so the link's end waits for it.
            let held = client.inbox.state.lock().unwrap();
            let ending = std::thread::spawn({
                let link = link.clone();
                move || link.fail(LinkError::Closed)
            });
            let probe: Arc<dyn ChannelSink> = Arc::new(|_: ChannelEvent| {});
            while link.open_channel(Arc::clone(&probe)).is_ok() {
                std::thread::yield_now();
            }
            // Refused, so the link keeps the paste's text, which its end then takes.
            assert!(channel.paste(1, "'/staging/a.txt'").is_err());
            drop(held);
            ending.join().unwrap();
            let kept = client
                .unsent
                .lock()
                .unwrap()
                .input()
                .is_some_and(|input| input.text.contains("staging"));
            assert_eq!(kept, !retried);
        }
    }

    /// A lost connection keeps only the input the Core never confirmed, as delivery unknown.
    /// Input it confirmed is never offered again.
    #[test]
    fn a_lost_connection_keeps_only_the_input_the_core_never_confirmed() {
        use protocol::{
            CoreMessage, PaneMessage,
            frame::{RawFrame, encode_core},
        };
        use spaceterm_core::connection::link::{LinkError, LinkEvent};
        let now = std::time::Instant::now();
        let link = CoreLink::new(Arc::new(|_: LinkEvent| {}), Arc::new(|| {}), now);
        let notify: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
        let client = PaneLink::new(link.clone(), None, Arc::clone(&notify));
        let channel = link
            .open_channel(client.sink(super::super::inbox::Inbox::new(notify)))
            .unwrap();
        let _claim = channel
            .claim(
                spaceterm_core::attachments::Attachment {
                    workspace: [1; 32],
                    generation: 1,
                },
                [2; 32],
                pane::AttachmentClaim::Select { explicit: true },
                pane::PaneSize {
                    columns: 80,
                    rows: 24,
                    cell_width: 8,
                    cell_height: 16,
                },
                None,
            )
            .unwrap();
        let id = channel.channel().unwrap();
        client.bound_channel.store(id.0, Ordering::Release);
        let paste = |text: &str| {
            vec![InputEvent::Paste {
                text: text.into(),
                last: true,
            }]
        };
        let confirmed = channel.input(1, paste("ran ")).unwrap();
        channel.input(1, paste("kept")).unwrap();
        while link.next_frame().is_some() {}
        let wire = encode_core(&CoreMessage::Pane(PaneMessage {
            channel: id,
            event: PaneEvent::Progress {
                input: confirmed,
                output_bytes: 0,
            },
        }))
        .unwrap();
        for bytes in &wire.frames {
            link.receive(RawFrame::parse(bytes).unwrap(), now).unwrap();
        }
        link.fail(LinkError::Closed);
        assert_eq!(
            client.unsent.lock().unwrap().input(),
            Some(unsent::UnsentInput {
                delivery: unsent::Delivery::Unknown,
                text: "kept".into(),
            })
        );
        assert!(link.next_frame().is_none(), "kept input is never replayed");
    }

    /// A refusal keeps the text as not sent; a channel end keeps it as delivery unknown. Neither
    /// sends it again.
    #[test]
    fn an_encoded_restart_refusal_or_channel_end_keeps_the_typed_text_for_the_person() {
        use protocol::{
            CoreMessage, PaneMessage,
            frame::{RawFrame, encode_core},
        };
        use spaceterm_core::connection::link::LinkEvent;
        for ended in [false, true] {
            let now = std::time::Instant::now();
            let link = CoreLink::new(Arc::new(|_: LinkEvent| {}), Arc::new(|| {}), now);
            let notify: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
            let client = PaneLink::new(link.clone(), None, Arc::clone(&notify));
            let channel = link
                .open_channel(client.sink(super::super::inbox::Inbox::new(notify)))
                .unwrap();
            let _claim = channel
                .claim(
                    spaceterm_core::attachments::Attachment {
                        workspace: [1; 32],
                        generation: 1,
                    },
                    [2; 32],
                    pane::AttachmentClaim::Select { explicit: true },
                    pane::PaneSize {
                        columns: 80,
                        rows: 24,
                        cell_width: 8,
                        cell_height: 16,
                    },
                    None,
                )
                .unwrap();
            let id = channel.channel().unwrap();
            client.bound_channel.store(id.0, Ordering::Release);
            let serial = channel
                .input(
                    1,
                    vec![InputEvent::Paste {
                        text: "kept".into(),
                        last: true,
                    }],
                )
                .unwrap();
            while link.next_frame().is_some() {}
            let event = if ended {
                PaneEvent::Ended
            } else {
                PaneEvent::InputRestarting {
                    channel: id,
                    serial,
                }
            };
            let wire = encode_core(&CoreMessage::Pane(PaneMessage { channel: id, event })).unwrap();
            for bytes in &wire.frames {
                link.receive(RawFrame::parse(bytes).unwrap(), now).unwrap();
            }
            let kept = client.unsent.lock().unwrap().input();
            assert_eq!(
                kept,
                Some(unsent::UnsentInput {
                    delivery: if ended {
                        unsent::Delivery::Unknown
                    } else {
                        unsent::Delivery::NotSent
                    },
                    text: "kept".into(),
                })
            );
            assert!(client.retaining_input.load(Ordering::Acquire));
            assert!(
                link.next_frame().is_none(),
                "retained bytes are never replayed"
            );
        }
    }

    /// A paste its caller asks for again, such as a dropped file's paths, is never kept for the
    /// person to copy when the connection fails before sending it: they would paste it twice.
    /// An ordinary paste still is.
    #[test]
    fn a_retried_paste_that_was_never_sent_is_not_kept_to_copy() {
        for (bound, kept) in [(true, None), (false, Some("paths"))] {
            let Adapter {
                handle,
                input,
                mut active,
                ..
            } = Adapter::new();
            handle.state.attached_to(active.lease.session);
            active.focus_sent = None;
            let payload = super::super::super::PastePayload::from("paths".to_owned());
            let reply = if bound {
                handle.request_paste_into(payload, active.lease.session)
            } else {
                handle.request_paste(payload)
            };
            let result = active.drain(
                &handle.state,
                &input,
                &mut |_| Err(CoreError::ServiceBusy),
                &mut false,
            );
            assert_eq!(result, Err(CoreError::ServiceBusy));
            drain_input(&handle.state, &input);
            assert_eq!(
                handle.state.unsent_input().map(|input| input.text),
                kept.map(str::to_owned)
            );
            assert_eq!(
                reply.try_recv().unwrap().unwrap(),
                super::super::super::PasteRequestOutcome::Rejected(
                    super::super::super::paste::PasteRejection::TerminalUnfocused
                ),
                "the caller hears it was not sent"
            );
        }
    }

    /// A paste taken from the queue behind keys that failed to send was never sent either. Its
    /// caller hears so, rather than a closed reply, and a bound paste is not kept to copy.
    #[test]
    fn a_paste_behind_failed_keys_hears_it_was_not_sent() {
        let Adapter {
            handle,
            input,
            mut active,
            ..
        } = Adapter::new();
        handle.state.attached_to(active.lease.session);
        active.focus_sent = Some((
            handle.state.interaction.lock().unwrap().focus_generation,
            pane::FocusTarget::Terminal,
        ));
        for key in typed("ls") {
            handle.key(key);
        }
        let reply = handle.request_paste_into(
            super::super::super::PastePayload::from("paths".to_owned()),
            active.lease.session,
        );
        let result = active.drain(
            &handle.state,
            &input,
            &mut |request| match request {
                Request::Keys { .. } => Err(CoreError::ServiceBusy),
                _ => Ok(Reply::Unchanged),
            },
            &mut false,
        );
        assert_eq!(result, Err(CoreError::ServiceBusy));
        assert_eq!(
            reply.try_recv().unwrap().unwrap(),
            super::super::super::PasteRequestOutcome::Rejected(
                super::super::super::paste::PasteRejection::TerminalUnfocused
            )
        );
        assert!(
            handle
                .state
                .unsent_input()
                .is_none_or(|input| !input.text.contains("paths")),
            "the retried paste is not kept to copy"
        );
    }

    /// A bound paste the connection refused before it left this client, such as behind a full
    /// queue, hears it was not sent, so its caller retries it. An ordinary paste still hears it
    /// may have been sent.
    #[test]
    fn a_bound_paste_that_never_left_hears_it_was_not_sent() {
        for (bound, expected) in [
            (
                true,
                super::super::super::PasteRequestOutcome::Rejected(
                    super::super::super::paste::PasteRejection::TerminalUnfocused,
                ),
            ),
            (false, super::super::super::PasteRequestOutcome::Unconfirmed),
        ] {
            let Adapter {
                handle,
                input,
                mut active,
                ..
            } = Adapter::new();
            handle.state.attached_to(active.lease.session);
            let payload = super::super::super::PastePayload::from("paths".to_owned());
            let reply = if bound {
                handle.request_paste_into(payload, active.lease.session)
            } else {
                handle.request_paste(payload)
            };
            let state = Arc::clone(&handle.state);
            let _ = active.drain(
                &handle.state,
                &input,
                &mut |request| match request {
                    Request::Input {
                        input: pane::InteractiveInput::Paste { .. },
                        ..
                    } => {
                        // The link refused it before queueing any of it.
                        state.unsent_request.store(true, Ordering::Release);
                        Err(CoreError::Protocol)
                    }
                    _ => Ok(Reply::Unchanged),
                },
                &mut false,
            );
            assert_eq!(reply.try_recv().unwrap().unwrap(), expected);
        }
    }

    /// A paste still queued when its worker retires hears that it was never sent, rather than
    /// a closed reply, so a caller that retries it can ask the next presentation.
    #[test]
    fn a_retiring_worker_answers_the_paste_it_never_sent() {
        let Adapter {
            handle,
            input,
            active,
            ..
        } = Adapter::new();
        handle.state.attached_to(active.lease.session);
        let reply = handle.request_paste_into(
            super::super::super::PastePayload::from("paths".to_owned()),
            active.lease.session,
        );
        drop(RetiredInput {
            state: &handle.state,
            input: &input,
        });
        assert_eq!(
            reply.try_recv().unwrap().unwrap(),
            super::super::super::PasteRequestOutcome::Rejected(
                super::super::super::paste::PasteRejection::TerminalUnfocused
            )
        );
    }

    #[test]
    fn a_restarting_refusal_keeps_keys_and_the_remaining_queue_unsent() {
        let Adapter {
            handle,
            input,
            mut active,
            ..
        } = Adapter::new();
        active.focus_sent = None;
        for key in typed("kept") {
            handle.key(key);
        }
        let mut unconfirmed = false;
        let result = active.drain(
            &handle.state,
            &input,
            &mut |_| Err(CoreError::ServiceBusy),
            &mut unconfirmed,
        );
        assert_eq!(result, Err(CoreError::ServiceBusy));
        drain_input(&handle.state, &input);
        assert_eq!(
            handle.state.unsent_input(),
            Some(unsent::UnsentInput {
                delivery: unsent::Delivery::NotSent,
                text: "kept".into(),
            })
        );
        assert!(handle.state.connection_failed(CoreError::ServiceBusy));
        assert_eq!(
            *handle.state.status.lock().unwrap(),
            CorePaneStatus::Reconnecting
        );
    }

    /// Input queued while the worker was blocked can exceed one turn's bound. Each drain that
    /// stops at the bound says so, and the worker turns again without waiting, so the rest is
    /// sent even if the program shows nothing, as at a password prompt.
    #[test]
    fn a_drain_stopped_at_its_bound_reports_the_input_left_for_the_next_turn() {
        let adapter = Adapter::new();
        let Adapter {
            handle,
            input,
            mut active,
            ..
        } = adapter;
        for index in 0..40 {
            for key in typed(&format!("{}", index % 10)) {
                handle.key(key);
            }
        }
        let mut sent = Vec::new();
        let mut unconfirmed = false;
        let mut turns = Vec::new();
        loop {
            let more = active
                .drain(
                    &handle.state,
                    &input,
                    &mut |request| record(&mut sent, request),
                    &mut unconfirmed,
                )
                .unwrap();
            turns.push(more);
            if !more {
                break;
            }
        }

        assert_eq!(turns, [true, true, false], "80 events in bounds of 32");
        let keys: usize = sent
            .iter()
            .map(|sent| match sent {
                Sent::Batch(keys) => keys.len(),
                _ => 1,
            })
            .sum();
        assert_eq!(keys, 80);
    }

    /// Typing 53 characters queues 106 key events. They reach the server in at most four
    /// exchanges, every press and release in order.
    #[test]
    fn queued_keys_travel_in_bounded_batches() {
        let mut adapter = Adapter::new();
        let typed_text: Vec<String> = (0..53).map(|index| format!("{}", index % 10)).collect();
        for text in &typed_text {
            for key in typed(text) {
                adapter.handle.key(key);
            }
        }
        let mut sent = Vec::new();
        adapter
            .drain_rounds(8, |request| record(&mut sent, request))
            .unwrap();

        let flat: Vec<(u8, Option<String>)> = sent
            .iter()
            .flat_map(|sent| match sent {
                Sent::Batch(keys) => keys
                    .iter()
                    .map(|(action, text, _)| (*action, text.clone()))
                    .collect(),
                Sent::Key(action, text) => vec![(*action, text.clone())],
                Sent::Resize => Vec::new(),
            })
            .collect();
        let expected: Vec<(u8, Option<String>)> = typed_text
            .iter()
            .flat_map(|text| [(0, Some(text.clone())), (2, None)])
            .collect();
        assert_eq!(flat, expected, "every press and release, in order");
        assert_eq!(sent.len(), 4, "106 events in at most four exchanges");
        assert!(sent.iter().all(|sent| matches!(
            sent,
            Sent::Batch(keys) if (1..=pane::MAX_KEY_BATCH).contains(&keys.len())
        )));
    }

    /// A batch holds only keys queued next to each other: any other command first sends the
    /// keys before it. Input method text keeps its own payload inside a batch.
    #[test]
    fn a_key_batch_ends_at_any_other_command_and_keeps_input_method_text() {
        use super::super::super::geometry::{BackingScale, CellGridSize, LogicalCellSize};
        let mut adapter = Adapter::new();
        let [press, release] = typed("a");
        adapter.handle.key(press);
        adapter.handle.key(KeyInput::input_method_commit("日本"));
        adapter.handle.key(release);
        adapter.handle.resize(TerminalGeometry::from_grid(
            CellGridSize::new(30, 8),
            LogicalCellSize::new(10.0, 20.0),
            BackingScale::ONE,
        ));
        adapter.handle.key(typed("b")[0].clone());
        let mut sent = Vec::new();
        adapter
            .drain_rounds(1, |request| record(&mut sent, request))
            .unwrap();
        assert_eq!(
            sent,
            vec![
                Sent::Batch(vec![
                    (0, Some("a".into()), "a".into()),
                    (0, Some("日本".into()), "input-method-commit".into()),
                    (2, None, "a".into()),
                ]),
                Sent::Resize,
                Sent::Batch(vec![(0, Some("b".into()), "a".into())]),
            ]
        );
    }

    #[test]
    fn a_large_input_method_commit_reaches_the_real_core_pty_once_in_order() {
        use crate::runtime::HostCommands as _;
        use sha2::{Digest, Sha256};
        let mut host = crate::runtime::directory_testing::terminal_host();
        let size = PaneSize {
            columns: 80,
            rows: 24,
            cell_width: 8,
            cell_height: 16,
        };
        let lease = crate::runtime::directory_testing::started_pane(&mut host, size);
        let text = "界🙂".repeat(2200) + "尾";
        let expected = text.clone() + "!";
        let command = format!(
            r#"stty raw -echo; python3 -c 'import sys,hashlib; sys.stdout.write("READY\r\n"); sys.stdout.flush(); b=sys.stdin.buffer.read({}); sys.stdout.write(hashlib.sha256(b).hexdigest()+"\r\n"); sys.stdout.flush()'"#,
            expected.len()
        );
        let send = |host: &mut crate::runtime::WorkspaceHost, key| {
            crate::runtime::directory_testing::type_keys(host, lease, vec![encode_key(key)])
        };
        let wait = |host: &mut crate::runtime::WorkspaceHost, marker: Option<&str>| {
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            loop {
                if crate::terminal::core_session::screen_decoder::observed_lines(host, lease)
                    .iter()
                    .any(|line| {
                        marker.map_or(!line.trim().is_empty(), |marker| line.trim_end() == marker)
                    })
                {
                    break;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "fixture PTY did not reach {marker:?}"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        // Wait for the shell to finish its initial terminal setup before sending typeahead.
        wait(&mut host, None);
        assert!(matches!(
            send(&mut host, KeyInput::text_input(command)),
            Reply::Unchanged
        ));
        let mut enter = KeyInput::text_input("");
        enter.physical_key = PhysicalKey::Enter;
        enter.logical_key = "enter".into();
        enter.text = None;
        assert!(matches!(send(&mut host, enter), Reply::Unchanged));
        wait(&mut host, Some("READY"));
        let mut adapter = Adapter::new();
        adapter.active.lease = lease;
        let outcome = adapter.handle.commit_input_method(&text).unwrap();
        adapter.handle.key(KeyInput::text_input("!"));
        let mut chunks = 0;
        adapter
            .drain_rounds(2, |request| {
                if let Request::Input {
                    input: pane::InteractiveInput::Key(key),
                    ..
                } = request
                {
                    chunks += 1;
                    assert!(key.text.as_ref().unwrap().len() <= pane::MAX_KEY_TEXT_BYTES);
                }
                match host.request([1; 32], [1; 32], request.clone()) {
                    Reply::Refused(refusal) => Err(refusal.into()),
                    reply => Ok(reply),
                }
            })
            .unwrap();
        assert!(chunks >= 4);
        assert_eq!(outcome.try_recv().unwrap(), InputMethodOutcome::Written);
        let digest = format!("{:x}", Sha256::digest(expected.as_bytes()));
        wait(&mut host, Some(&digest));
        host.shutdown().unwrap();
    }

    /// A dropped file's paste that the link refuses before queueing any of it, because its
    /// retained input is full, hears it was not sent, so its upload retries it; and it is not
    /// kept for the person to copy.
    #[test]
    fn a_bound_paste_the_link_cannot_queue_hears_it_was_not_sent() {
        use spaceterm_core::connection::link::LinkEvent;
        let mut adapter = Adapter::new();
        let state = Arc::clone(&adapter.handle.state);
        state.attached_to(adapter.active.lease.session);
        let link = CoreLink::new(
            Arc::new(|_: LinkEvent| {}),
            Arc::new(|| {}),
            std::time::Instant::now(),
        );
        let notify: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
        let mut connection = PaneLink::new(link.clone(), None, Arc::clone(&notify));
        connection.unsent = Arc::clone(&state.unsent);
        connection.retaining_input = Arc::clone(&state.retaining_input);
        connection.sending_retried = Arc::clone(&state.sending_retried);
        connection.unsent_request = Arc::clone(&state.unsent_request);
        let channel = link
            .open_channel(connection.sink(super::super::inbox::Inbox::new(notify)))
            .unwrap();
        let _claim = channel
            .claim(
                spaceterm_core::attachments::Attachment {
                    workspace: [1; 32],
                    generation: 1,
                },
                [2; 32],
                pane::AttachmentClaim::Select { explicit: true },
                *adapter.handle.size.lock().unwrap(),
                None,
            )
            .unwrap();
        connection
            .bound_channel
            .store(channel.channel().unwrap().0, Ordering::Release);
        // Earlier pastes the Core has yet to acknowledge fill the link's retained input.
        let full = "x".repeat(spaceterm_core::protocol::limits::MAX_PASTE_BYTES);
        connection.channel = Some((channel, adapter.active.lease));
        adapter
            .active
            .sync_focus(&state, &mut |request| connection.exchange(request))
            .unwrap();
        let bound = &connection.channel.as_ref().unwrap().0;
        while bound.paste(1, &full).is_ok() {}
        while bound.paste(1, "'/staging/a.txt'").is_ok() {}
        let reply = adapter.handle.request_paste_into(
            super::super::super::PastePayload::from("'/staging/a.txt'".to_owned()),
            adapter.active.lease.session,
        );
        let result = adapter.drain_rounds(1, |request| connection.exchange(request));
        assert!(result.is_err());
        assert_eq!(
            reply.try_recv().unwrap().unwrap(),
            super::super::super::PasteRequestOutcome::Rejected(
                super::super::super::paste::PasteRejection::TerminalUnfocused
            )
        );
        assert!(
            state
                .unsent_input()
                .is_none_or(|input| !input.text.contains("staging")),
            "the retried paste is not kept to copy"
        );
    }

    #[test]
    fn an_interrupted_commit_is_kept_once_by_the_pane_worker_and_link() {
        use spaceterm_core::connection::link::LinkEvent;
        for (text, close_during_send) in [
            ("日本".to_owned(), false),
            ("界🙂".repeat(2500), false),
            ("界🙂".repeat(2500), true),
        ] {
            let mut adapter = Adapter::new();
            let state = Arc::clone(&adapter.handle.state);
            let close_on_send = Arc::new(AtomicBool::new(false));
            let waking_link = Arc::new(Mutex::new(None::<CoreLink>));
            let link = CoreLink::new(
                Arc::new(|_: LinkEvent| {}),
                Arc::new({
                    let close_on_send = Arc::clone(&close_on_send);
                    let waking_link = Arc::clone(&waking_link);
                    move || {
                        if close_on_send.swap(false, Ordering::AcqRel) {
                            let link = waking_link.lock().unwrap().clone().unwrap();
                            link.fail(LinkError::Closed);
                        }
                    }
                }),
                std::time::Instant::now(),
            );
            *waking_link.lock().unwrap() = Some(link.clone());
            let notify: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
            let mut connection = PaneLink::new(link.clone(), None, Arc::clone(&notify));
            connection.unsent = Arc::clone(&state.unsent);
            connection.retaining_input = Arc::clone(&state.retaining_input);
            let channel = link
                .open_channel(connection.sink(super::super::inbox::Inbox::new(notify)))
                .unwrap();
            let _claim = channel
                .claim(
                    spaceterm_core::attachments::Attachment {
                        workspace: [1; 32],
                        generation: 1,
                    },
                    [2; 32],
                    pane::AttachmentClaim::Select { explicit: true },
                    *adapter.handle.size.lock().unwrap(),
                    None,
                )
                .unwrap();
            connection
                .bound_channel
                .store(channel.channel().unwrap().0, Ordering::Release);
            connection.channel = Some((channel, adapter.active.lease));
            adapter
                .active
                .sync_focus(&state, &mut |request| connection.exchange(request))
                .unwrap();
            let outcome = adapter.handle.commit_input_method(&text).unwrap();
            if close_during_send {
                // The first chunk reaches the link, which closes before returning its serial.
                // That chunk is delivery-unknown; the next chunk and suffix never leave.
                close_on_send.store(true, Ordering::Release);
            } else {
                link.fail(LinkError::Closed);
            }
            let result = adapter.drain_rounds(1, |request| connection.exchange(request));
            waking_link.lock().unwrap().take();
            assert!(result.is_err());
            assert_eq!(outcome.try_recv().unwrap(), InputMethodOutcome::Interrupted);
            connection.release();
            assert_eq!(
                state.unsent_input(),
                Some(unsent::UnsentInput {
                    delivery: if close_during_send {
                        unsent::Delivery::Unknown
                    } else {
                        unsent::Delivery::NotSent
                    },
                    text: text.clone(),
                })
            );
            state.attached_session();
            let notice = adapter.handle.take_unsent_input().notice.unwrap();
            assert_eq!(notice.input.text.as_bytes(), text.as_bytes());
            assert_eq!(notice.input.delivery, unsent::Delivery::Unknown);
            assert!(link.next_frame().is_none(), "kept input is never replayed");
        }
    }

    #[test]
    fn an_interrupted_multibyte_commit_never_replays_a_chunk_or_its_suffix() {
        for lost_chunk in [1, 2] {
            let mut adapter = Adapter::new();
            let outcome = adapter
                .handle
                .commit_input_method(&"界🙂".repeat(2500))
                .unwrap();
            adapter.handle.key(KeyInput::text_input("later"));
            let mut chunks = Vec::new();
            let result = adapter.drain_rounds(1, |request| {
                if let Request::Input {
                    input: pane::InteractiveInput::Key(key),
                    ..
                } = request
                {
                    chunks.push(key.text.clone().unwrap());
                    if chunks.len() == lost_chunk {
                        // The server could have accepted this chunk before its reply was lost.
                        return Err(CoreError::NotRunning);
                    }
                }
                Ok(Reply::Unchanged)
            });
            assert_eq!(result, Err(CoreError::NotRunning));
            assert_eq!(outcome.try_recv().unwrap(), InputMethodOutcome::Interrupted);
            let _ = adapter.drain_rounds(2, |_| panic!("an uncertain commit must never replay"));
            assert_eq!(chunks.len(), lost_chunk);
        }
    }

    #[test]
    fn focus_moving_during_a_commit_drops_its_suffix_without_reconnecting() {
        let mut adapter = Adapter::new();
        let outcome = adapter
            .handle
            .commit_input_method(&"界🙂".repeat(2500))
            .unwrap();
        let epoch = adapter.active.epoch;
        let state = Arc::clone(&adapter.handle.state);
        let mut chunks = 0;
        adapter
            .drain_rounds(1, |request| {
                if matches!(
                    request,
                    Request::Input {
                        input: pane::InteractiveInput::Key(_),
                        ..
                    }
                ) {
                    chunks += 1;
                    state
                        .interaction
                        .lock()
                        .unwrap()
                        .focus(pane::FocusTarget::Unfocused);
                }
                Ok(Reply::Unchanged)
            })
            .unwrap();
        assert_eq!(chunks, 1);
        assert_eq!(outcome.try_recv().unwrap(), InputMethodOutcome::Interrupted);
        assert_eq!(adapter.handle.state.epoch.load(Ordering::Acquire), epoch);
        assert_eq!(adapter.handle.state.status(), CorePaneStatus::Connected);
    }

    #[test]
    fn input_method_commit_admission_is_whole_and_bounded() {
        let adapter = Adapter::new();
        assert!(matches!(
            adapter
                .handle
                .commit_input_method(&"a".repeat(MAX_INPUT_METHOD_BYTES + 1)),
            Err(InputMethodRefusal::TooLarge)
        ));
        assert!(adapter.input.try_recv().is_err());
        for _ in 0..512 {
            adapter.handle.key(KeyInput::text_input("queued"));
        }
        assert!(matches!(
            adapter.handle.commit_input_method("界"),
            Err(InputMethodRefusal::Unavailable)
        ));
        assert_eq!(
            adapter.input.try_iter().count(),
            512,
            "no prefix of the refused commit is queued"
        );
    }

    /// Keys queued before focus moved are dropped from a batch exactly as single keys would be.
    #[test]
    fn a_key_batch_carries_only_keys_of_the_current_focus() {
        let mut adapter = Adapter::new();
        adapter.handle.key(typed("stale")[0].clone());
        adapter.handle.interactive_focus(false, false);
        adapter.handle.interactive_focus(true, true);
        adapter.handle.key(typed("current")[0].clone());
        let mut sent = Vec::new();
        adapter
            .drain_rounds(1, |request| record(&mut sent, request))
            .unwrap();
        assert_eq!(
            sent,
            vec![Sent::Batch(vec![(0, Some("current".into()), "a".into())])]
        );
    }

    /// A batch whose outcome is unknown ends the connection's input like a single key does, and
    /// neither it nor the keys queued after it are sent again.
    #[test]
    fn an_uncertain_key_batch_is_never_sent_again() {
        let mut adapter = Adapter::new();
        for text in ["a", "b"] {
            for key in typed(text) {
                adapter.handle.key(key);
            }
        }
        let epoch = adapter.active.epoch;
        let mut batches = 0;
        let failed = adapter.drain_rounds(1, |request| {
            if matches!(request, Request::Keys { .. }) {
                batches += 1;
                return Err(CoreError::NotRunning);
            }
            Ok(Reply::Unchanged)
        });
        assert_eq!(failed, Err(CoreError::NotRunning));
        assert_ne!(
            adapter.handle.state.epoch.load(Ordering::Acquire),
            epoch,
            "the connection's input is invalidated"
        );
        for key in typed("c") {
            adapter.handle.key(key);
        }
        let _ = adapter.drain_rounds(2, |request| {
            if matches!(request, Request::Keys { .. }) {
                batches += 1;
            }
            Ok(Reply::Unchanged)
        });
        assert_eq!(batches, 1, "nothing is replayed");
    }
}
