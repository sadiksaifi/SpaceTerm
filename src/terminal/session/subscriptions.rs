//! Bounded presentation delivery, independent of worker and PTY ownership.
use super::*;
use spaceterm_core::pane::{LineMode, LineState};

/// A stopped Terminal Session reads no mode: it hides no input and has no line editor.
fn stop(line: &mut LineState) {
    if line.mode != LineMode::UNKNOWN {
        *line = LineState {
            epoch: line.epoch + 1,
            mode: LineMode::UNKNOWN,
        };
    }
}

pub struct TerminalSubscription {
    pub events: async_channel::Receiver<TerminalSessionEvent>,
    pub accessibility: async_channel::Receiver<Arc<TerminalAccessibilityModel>>,
    pub clipboard: async_channel::Receiver<ClipboardRequest>,
    pub(super) state: TerminalEventPublisher,
}

impl TerminalSubscription {
    pub(crate) fn take_client_effects(&self) -> Vec<ClientEffectRequest> {
        self.state
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .client_effects
            .drain(..)
            .collect()
    }

    /// The retained PTY line state. Read it after receiving events to reconcile coalesced change
    /// notifications. A stopped runtime reports [`LineMode::UNKNOWN`], which hides no input.
    pub fn line(&self) -> LineState {
        self.state.line()
    }
}

/// Called after the session gives its subscription something to receive: an event, a client
/// effect, an accessibility model or a clipboard request. It must not block.
pub(crate) type SubscriptionNotifier = Arc<dyn Fn() + Send + Sync>;

#[derive(Clone)]
pub(super) struct TerminalEventPublisher(pub(super) Arc<Mutex<EventState>>);

pub(super) struct EventState {
    events: async_channel::Sender<TerminalSessionEvent>,
    notifier: Option<SubscriptionNotifier>,
    screen: Option<Arc<ScreenSnapshot>>,
    preview_pending: bool,
    finished: Option<Result<TerminalSessionExit, TerminalSessionFailure>>,
    /// How the session exited, apart from the rest, so a preview fence can keep it after the
    /// session's events are gone.
    exit: Arc<std::sync::OnceLock<TerminalSessionExit>>,
    /// The worker saw the PTY stop. It may still wait to classify the end, and publishes the
    /// last screen before the end.
    ending: bool,
    pub(super) stopped: bool,
    pub(super) line: LineState,
    client_effects: std::collections::VecDeque<ClientEffectRequest>,
    pub(super) progress: super::run::Progress,
    pub(super) run_observations: std::collections::VecDeque<spaceterm_core::pane::run::Observation>,
    pub(super) activity: super::activity::ActivityState,
}

impl From<async_channel::Sender<TerminalSessionEvent>> for TerminalEventPublisher {
    fn from(events: async_channel::Sender<TerminalSessionEvent>) -> Self {
        Self(Arc::new(Mutex::new(EventState {
            events,
            notifier: None,
            screen: None,
            preview_pending: false,
            finished: None,
            exit: Arc::default(),
            ending: false,
            stopped: false,
            line: LineState::default(),
            client_effects: std::collections::VecDeque::new(),
            progress: super::run::Progress::default(),
            run_observations: std::collections::VecDeque::new(),
            activity: super::activity::ActivityState::default(),
        })))
    }
}

impl TerminalEventPublisher {
    /// One preview request can wait for a Terminal Session's current grid at a time.
    pub(super) fn begin_preview(&self) -> bool {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        !std::mem::replace(&mut state.preview_pending, true)
    }

    pub(super) fn finish_preview(&self) {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        state.preview_pending = false;
    }

    pub(super) fn client_effect(&self, request: ClientEffectRequest) {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        state
            .client_effects
            .retain(|request| request.grant.current());
        if state.client_effects.len() < 8 {
            state.client_effects.push_back(request);
        }
        notify(state);
    }

    /// Tells the subscriber that something outside the event channel is ready to receive.
    pub(super) fn notify(&self) {
        notify(self.0.lock().unwrap_or_else(|e| e.into_inner()));
    }

    /// Opens a subscription whose `notifier` is called whenever it has something to receive.
    /// A later subscription replaces the notifier.
    pub(super) fn subscribe(
        &self,
        notifier: Option<SubscriptionNotifier>,
    ) -> (
        async_channel::Receiver<TerminalSessionEvent>,
        async_channel::Sender<TerminalSessionEvent>,
    ) {
        let (events, receiver) = async_channel::bounded(2);
        let mut state = self.0.lock().unwrap_or_else(|error| error.into_inner());
        state.events.close();
        state.events = events.clone();
        state.notifier = notifier;
        if state.stopped || state.finished.is_some() {
            if let Some(screen) = &state.screen {
                let _ = events.try_send(TerminalSessionEvent::Screen(Arc::clone(screen)));
            }
            if let Some(finished) = &state.finished {
                let _ = events.try_send(match finished {
                    Ok(exit) => TerminalSessionEvent::Exited(exit.clone()),
                    Err(failure) => TerminalSessionEvent::Failed(failure.clone()),
                });
            }
            events.close();
            notify(state);
        }
        (receiver, events)
    }

    pub(super) fn is_closed(&self) -> bool {
        self.0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .events
            .is_closed()
    }

    /// Whether previews treat the session as ended: it ended, its worker stopped, or the worker
    /// saw its PTY stop and has yet to say so.
    pub(super) fn ended_for_previews(&self) -> bool {
        let state = self.0.lock().unwrap_or_else(|error| error.into_inner());
        state.ending || state.stopped || state.finished.is_some()
    }

    /// Lets the PTY reader tell previews the PTY stopped, without keeping the session's events
    /// alive.
    pub(super) fn pty_stop(&self) -> PtyStop {
        PtyStop(Arc::downgrade(&self.0))
    }

    /// The worker consumed the PTY's stop, so previews treat the session as ended from now on,
    /// and learn how once the worker classifies it with `end`: the `Exited` or `Failed` event
    /// it publishes after the last screen. Subscribers still receive the events in their order.
    pub(super) fn ending(&self, end: Option<&TerminalSessionEvent>) {
        let mut state = self.0.lock().unwrap_or_else(|error| error.into_inner());
        state.ending = true;
        if let Some(TerminalSessionEvent::Exited(exit)) = end {
            let _ = state.exit.set(exit.clone());
        }
    }

    /// How the session exits, once it said.
    pub(super) fn exit(&self) -> Arc<std::sync::OnceLock<TerminalSessionExit>> {
        Arc::clone(
            &self
                .0
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .exit,
        )
    }

    pub(super) fn close(&self) {
        let mut state = self.0.lock().unwrap_or_else(|error| error.into_inner());
        state.stopped = true;
        stop(&mut state.line);
        state.events.close();
        // The subscriber learns that the session stopped without waiting for another event.
        notify(state);
    }

    pub(super) fn line(&self) -> LineState {
        self.0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .line
    }

    /// Retains a changed line state and tells the subscriber. It queues no event, so a change
    /// never displaces a screen waiting in the bounded event queue.
    pub(super) fn set_line(&self, line: LineState) {
        let mut state = self.0.lock().unwrap_or_else(|error| error.into_inner());
        state.line = line;
        notify(state);
    }

    pub(super) fn try_send(
        &self,
        event: TerminalSessionEvent,
    ) -> Result<(), async_channel::TrySendError<TerminalSessionEvent>> {
        let mut state = self.0.lock().unwrap_or_else(|error| error.into_inner());
        state.retain(&event);
        let sent = state.events.try_send(event);
        if sent.is_ok() {
            notify(state);
        }
        sent
    }

    pub(super) fn force_send(
        &self,
        event: TerminalSessionEvent,
    ) -> Result<Option<TerminalSessionEvent>, async_channel::SendError<TerminalSessionEvent>> {
        let mut state = self.0.lock().unwrap_or_else(|error| error.into_inner());
        state.retain(&event);
        let sent = state.events.force_send(event);
        if sent.is_ok() {
            notify(state);
        }
        sent
    }

    pub(super) fn repeat_screen(&self) {
        let state = self.0.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(screen) = &state.screen {
            let _ = state
                .events
                .force_send(TerminalSessionEvent::Screen(Arc::clone(screen)));
            notify(state);
        }
    }
}

/// Calls the notifier after releasing the event state, so a notifier never runs under it.
pub(super) fn notify(state: std::sync::MutexGuard<'_, EventState>) {
    let notifier = state.notifier.clone();
    drop(state);
    if let Some(notifier) = notifier {
        notifier();
    }
}

impl EventState {
    fn retain(&mut self, event: &TerminalSessionEvent) {
        match event {
            TerminalSessionEvent::Screen(screen) => self.screen = Some(Arc::clone(screen)),
            TerminalSessionEvent::Exited(exit) => {
                stop(&mut self.line);
                let _ = self.exit.set(exit.clone());
                self.finished = Some(Ok(exit.clone()));
            }
            TerminalSessionEvent::Failed(failure) => {
                stop(&mut self.line);
                self.finished = Some(Err(failure.clone()));
            }
            _ => {}
        }
    }
}

/// The PTY reader's handle for marking the session ended for previews when the PTY stops.
#[derive(Default)]
pub(super) struct PtyStop(std::sync::Weak<Mutex<EventState>>);

impl PtyStop {
    pub(super) fn mark(&self) {
        if let Some(events) = self.0.upgrade() {
            TerminalEventPublisher(events).ending(None);
        }
    }
}

pub(super) struct WorkerEventLifetime(pub(super) TerminalEventPublisher);

impl Drop for WorkerEventLifetime {
    fn drop(&mut self) {
        self.0.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replacement_replays_completion_before_worker_teardown_closes_the_publisher() {
        let (events, _receiver) = async_channel::bounded(2);
        let publisher = TerminalEventPublisher::from(events);
        let screen = ScreenSnapshot::empty(crate::local_path::LocalPathSemantics::Posix);
        publisher
            .force_send(TerminalSessionEvent::Screen(Arc::clone(&screen)))
            .unwrap();
        publisher
            .try_send(TerminalSessionEvent::Exited(TerminalSessionExit::Success))
            .unwrap();

        // A subscriber can replace its channel after final publication but before worker teardown.
        let (replacement, _) = publisher.subscribe(None);
        publisher.close();

        assert!(
            matches!(replacement.try_recv(), Ok(TerminalSessionEvent::Screen(actual)) if Arc::ptr_eq(&actual, &screen))
        );
        assert!(matches!(
            replacement.try_recv(),
            Ok(TerminalSessionEvent::Exited(TerminalSessionExit::Success))
        ));
        assert!(replacement.try_recv().is_err());
    }

    #[test]
    fn a_line_state_change_notifies_without_displacing_a_queued_screen() {
        let (events, _receiver) = async_channel::bounded(2);
        let publisher = TerminalEventPublisher::from(events);
        let notified = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = Arc::clone(&notified);
        let (receiver, _) = publisher.subscribe(Some(Arc::new(move || {
            counter.fetch_add(1, Ordering::Relaxed);
        })));
        let screen = ScreenSnapshot::empty(crate::local_path::LocalPathSemantics::Posix);
        publisher
            .force_send(TerminalSessionEvent::Screen(Arc::clone(&screen)))
            .unwrap();

        for epoch in 1..=3 {
            publisher.set_line(LineState {
                epoch,
                mode: LineMode::UNKNOWN,
            });
        }

        assert_eq!(publisher.line().epoch, 3);
        assert_eq!(notified.load(Ordering::Relaxed), 4);
        assert!(
            matches!(receiver.try_recv(), Ok(TerminalSessionEvent::Screen(actual)) if Arc::ptr_eq(&actual, &screen))
        );
        assert!(receiver.try_recv().is_err());
    }

    #[test]
    fn the_subscriber_is_notified_of_each_delivery_and_only_by_its_own_subscription() {
        let (events, _receiver) = async_channel::bounded(2);
        let publisher = TerminalEventPublisher::from(events);
        let notified = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = Arc::clone(&notified);
        let (receiver, _) = publisher.subscribe(Some(Arc::new(move || {
            counter.fetch_add(1, Ordering::Relaxed);
        })));

        let screen = ScreenSnapshot::empty(crate::local_path::LocalPathSemantics::Posix);
        publisher
            .force_send(TerminalSessionEvent::Screen(screen))
            .unwrap();
        publisher.notify();
        assert_eq!(notified.load(Ordering::Relaxed), 2);
        assert!(receiver.try_recv().is_ok());

        let (_replacement, _) = publisher.subscribe(None);
        publisher.repeat_screen();
        assert_eq!(notified.load(Ordering::Relaxed), 2);
    }
}
