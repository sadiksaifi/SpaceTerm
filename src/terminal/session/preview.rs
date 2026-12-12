//! Read-only requests for the visible grid, ordered with that worker's PTY output.

use super::*;
use crate::terminal::emulator::{PreviewExtent, PreviewGrid};
use spaceterm_core::protocol::Refusal;

/// An active synchronized transaction can keep the screen held indefinitely. Preview callers
/// get a bounded wait for a complete screen without ending the transaction.
const MAX_PREVIEW_WAIT: Duration = Duration::from_secs(1);

pub(crate) enum PreviewCapture {
    /// `None` when the screen stayed held past the read's deadline.
    Live(Option<Box<PreviewGrid>>),
    Ended,
}

pub(super) struct PreviewRead {
    pub(super) events: TerminalEventPublisher,
    pub(super) extent: PreviewExtent,
    pub(super) answer: Option<Box<dyn FnOnce(PreviewCapture) + Send>>,
    pub(super) deadline: Instant,
}

/// Tells whether and how a Terminal Session has ended. A preview reply still waiting on other
/// Panes, or to be written, checks it before it sends a screen it captured, because an ended
/// session's output is never sent (ADR 0053). It holds the session's events weakly, so a waiting
/// reply never keeps an ended session's last screen alive. A session whose events are gone has
/// ended.
#[derive(Clone)]
pub(crate) struct PreviewFence {
    events: std::sync::Weak<Mutex<subscriptions::EventState>>,
    /// How the session exited, which outlives its events.
    exit: Arc<std::sync::OnceLock<TerminalSessionExit>>,
}

impl PreviewFence {
    pub(super) fn of(events: &TerminalEventPublisher) -> Self {
        Self {
            events: Arc::downgrade(&events.0),
            exit: events.exit(),
        }
    }

    pub(crate) fn ended(&self) -> bool {
        self.events
            .upgrade()
            .is_none_or(|events| TerminalEventPublisher(events).ended_for_previews())
    }

    /// How the session exited, once it said, even after its events are gone.
    pub(crate) fn exit(&self) -> Option<&TerminalSessionExit> {
        self.exit.get()
    }
}

#[cfg(test)]
impl PreviewFence {
    /// A fence over a session whose PTY stopped, and the way to report how it exited.
    pub(crate) fn stopped_for_test() -> (Self, impl Fn(TerminalSessionExit)) {
        let (events, _) = async_channel::bounded(1);
        let publisher = TerminalEventPublisher::from(events);
        publisher.ending(None);
        let fence = Self::of(&publisher);
        let exit = move |exit| {
            let _ = publisher.try_send(TerminalSessionEvent::Exited(exit));
        };
        (fence, exit)
    }
}

impl TerminalRuntime {
    pub(crate) fn preview_fence(&self) -> PreviewFence {
        PreviewFence::of(&self.event_publisher)
    }

    /// Reads up to `extent` of the active grid. `Capacity` when another read of this Terminal
    /// Session is still waiting.
    pub(crate) fn read_preview(
        &self,
        extent: PreviewExtent,
        answer: impl FnOnce(PreviewCapture) + Send + 'static,
    ) -> Result<(), Refusal> {
        if !self.event_publisher.begin_preview() {
            return Err(Refusal::Capacity);
        }
        let read = PreviewRead {
            events: self.event_publisher.clone(),
            extent,
            answer: Some(Box::new(answer)),
            deadline: Instant::now() + MAX_PREVIEW_WAIT,
        };
        if let Some(commands) = &self.commands {
            // A worker that stops before reading drops this request and returns its status.
            let _ = commands.send(Command::ReadPreview(read));
        }
        Ok(())
    }
}

impl TerminalWorker {
    /// A read past its deadline gets no screen, even one synchronized output released on this
    /// turn, whether it waited in the command queue or in the schedule.
    pub(super) fn read_preview(&mut self, read: PreviewRead) -> bool {
        if Instant::now() >= read.deadline {
            read.finish(None);
            return true;
        }
        match self.emulator.preview_grid(read.extent) {
            Ok(None) => self.schedules.preview = Some(read),
            grid => read.finish(grid.ok().flatten()),
        }
        true
    }

    pub(super) fn preview_deadline(&self) -> Option<Instant> {
        self.schedules.preview.as_ref().map(|read| read.deadline)
    }

    /// A held grid is not a complete preview. The current grid becomes readable when the
    /// transaction or prompt redraw ends, including when the Pane has no display channel.
    pub(super) fn settle_preview(&mut self, now: Instant) {
        if self.preview_deadline().is_some_and(|deadline| {
            now >= deadline || self.emulator.synchronized_output_deadline().is_none()
        }) && let Some(read) = self.schedules.preview.take()
        {
            self.read_preview(read);
        }
    }
}

impl PreviewRead {
    fn finish(mut self, grid: Option<PreviewGrid>) {
        if let Some(answer) = self.answer.take() {
            self.events.finish_preview();
            answer(PreviewCapture::Live(grid.map(Box::new)));
        }
    }
}

impl Drop for PreviewRead {
    fn drop(&mut self) {
        if let Some(answer) = self.answer.take() {
            self.events.finish_preview();
            answer(PreviewCapture::Ended);
        }
    }
}
