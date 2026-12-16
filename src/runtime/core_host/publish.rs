//! Pushes each bound Pane's presentation and Pane events to the channel bound to each lease.
//!
//! A Terminal Session calls its subscription's notifier when it has something new: a screen,
//! an exit, a client effect, a line state or an accessibility model. The notifier asks each
//! connection with a channel bound to that session to publish, and that connection's I/O thread
//! lets [`super::dispatch::Served`] observe its channels' Panes under the `PaneService` lock. A
//! session no channel is bound to rings the host's wake instead, and the host's next tick
//! observes every bound channel. A screen is captured as an `Arc` and encoded later on the
//! connection's I/O thread by the channel's own [`ScreenEncoder`]. A semantic model the channel
//! demands is captured the same way and encoded there against the model the client acknowledged
//! ([`super::accessibility`]). Nothing here polls.
use super::screen_encoder::{ScreenCapture, ScreenEncoder};
use super::*;
use spaceterm_core::connection::outbox::{
    FrameTicket, Outbox, OutboxError, Presentation, Presented, Semantics,
};
use spaceterm_core::diagnostics::TerminalCounters;
use spaceterm_core::protocol::{Channel, Fatal, PaneEvent};
use std::sync::Mutex;

/// What a Pane holds for the channel bound to a lease.
pub enum Observed {
    Live(Observation),
    /// The lease no longer presents the Pane. `event` is the channel's last, after `last` and
    /// the channel's own Input serial that screen reflects.
    Gone {
        last: Option<(ScreenCapture, u32)>,
        event: PaneEvent,
    },
}

/// A live Pane's state, drained from its Terminal Session.
pub struct Observation {
    /// The current screen, and the channel's own Input serial it reflects.
    pub(crate) screen: Option<(ScreenCapture, u32)>,
    /// Client effects raised under the current focus generation, oldest first.
    pub(crate) effects: Vec<pane::effects::Request>,
    pub(crate) line: pane::LineState,
    /// The semantic model at a revision the channel was not handed yet, while it demands one.
    pub(crate) accessibility: Option<Arc<dyn Semantics>>,
    /// The channel's own Input serial the PTY accepted and the output it read. A change travels
    /// as a Pane event when no screen does.
    pub(crate) progress: crate::terminal::session::Progress,
}

/// A captured screen waiting for credit. It owns its snapshot and is encoded on the I/O thread.
struct ScreenPresentation {
    capture: ScreenCapture,
    /// The channel's own Input serial the screen reflects.
    input: u32,
    encoder: Arc<Mutex<ScreenEncoder>>,
    counters: Arc<TerminalCounters>,
}

impl Presentation for ScreenPresentation {
    fn encode(self: Box<Self>, ticket: FrameTicket) -> Option<Presented> {
        let update = self
            .encoder
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .encode(&self.capture, ticket.frame, ticket.base)?;
        self.counters.record_frame_published();
        Some(Presented {
            input: self.input,
            update,
        })
    }
}

/// One bound channel's presentation: its outbox, its encoder, and what it was last given.
pub(super) struct Publication {
    outbox: Outbox,
    channel: Channel,
    visible: bool,
    encoder: Arc<Mutex<ScreenEncoder>>,
    /// Counts each screen frame encoded for this channel.
    counters: Arc<TerminalCounters>,
    /// The wire screen generation last handed to the outbox while visible.
    presented: Option<u64>,
    /// The line state last sent. A new channel receives the current one first.
    line: Option<pane::LineState>,
    /// The progress last carried by a screen or a Pane event.
    progress: crate::terminal::session::Progress,
}

impl Publication {
    /// Opens `channel` on `outbox` for an attached claim. It starts hidden and owes a keyframe,
    /// so a Pane claimed while hidden receives no screen; the client's first `View` shows it.
    pub(super) fn bind(
        outbox: &Outbox,
        channel: Channel,
        counters: Arc<TerminalCounters>,
    ) -> Result<Self, OutboxError> {
        outbox.open(channel)?;
        outbox.view(channel, false);
        Ok(Self {
            outbox: outbox.clone(),
            channel,
            visible: false,
            encoder: Arc::new(Mutex::new(ScreenEncoder::new(
                spaceterm_core::protocol::version::spacer_heads(outbox.work()),
            ))),
            counters,
            presented: None,
            line: None,
            progress: Default::default(),
        })
    }

    /// Applies a client `View`, which the connection already applied to the outbox. A hidden
    /// channel's pending state is dropped there. Revealing presents the current screen again;
    /// the encoder compares it with the acknowledged frame, so an unchanged screen sends nothing.
    pub(super) fn view(&mut self, visible: bool) {
        self.visible = visible;
        if visible {
            self.presented = None;
        }
    }

    /// Pushes what changed. Returns `false` once the channel ended or its connection can take
    /// no more; the caller then forgets the binding.
    pub(super) fn publish(&mut self, observed: Observed) -> bool {
        match observed {
            Observed::Live(observation) => self.live(observation),
            Observed::Gone { last, event } => {
                if let Some((last, input)) = &last {
                    let _ = self.screen(last, *input);
                }
                let _ = self.deliver(self.outbox.end(self.channel, event));
                false
            }
        }
    }

    fn live(&mut self, observation: Observation) -> bool {
        let Observation {
            screen,
            effects,
            line,
            accessibility,
            progress,
        } = observation;
        let mut open = true;
        for request in effects {
            open &= self.event(PaneEvent::Effect(request));
        }
        // The line state goes before the screen captured with it, so a client never judges a
        // prediction against a screen whose line state it has not received.
        if self.line != Some(line) {
            self.line = Some(line);
            open &= self.event(PaneEvent::Line(line));
        }
        let carried = match &screen {
            Some((screen, input)) => self.screen(screen, *input),
            None => Ok(false),
        };
        open &= carried.is_ok();
        if let Some(model) = accessibility {
            open &= self.deliver(self.outbox.semantics(self.channel, model));
        }
        // A screen can predate the worker's latest input acknowledgement, even when both
        // arrive in one observation. Send newer progress so delivery cannot wait on more output.
        let newer_input = screen
            .as_ref()
            .is_some_and(|(_, input)| *input < progress.input);
        if std::mem::replace(&mut self.progress, progress) != progress
            && (carried == Ok(false) || newer_input)
        {
            open &= self.event(PaneEvent::Progress {
                input: progress.input,
                output_bytes: progress.output_bytes,
            });
        }
        open
    }

    /// Presents `capture` if the channel is visible and has not been handed this screen.
    /// Returns whether it was presented, or `Err` when the connection can take no more.
    fn screen(&mut self, capture: &ScreenCapture, input: u32) -> Result<bool, ()> {
        if !self.visible || self.presented == Some(capture.generation) {
            return Ok(false);
        }
        self.presented = Some(capture.generation);
        let presentation = Box::new(ScreenPresentation {
            capture: capture.clone(),
            input,
            encoder: Arc::clone(&self.encoder),
            counters: Arc::clone(&self.counters),
        });
        if self.deliver(self.outbox.present(self.channel, presentation)) {
            Ok(true)
        } else {
            Err(())
        }
    }

    fn event(&self, event: PaneEvent) -> bool {
        self.deliver(self.outbox.pane(self.channel, event))
    }

    /// Whether the connection took the message. One this server cannot encode is dropped and
    /// the channel continues. A connection that broke a bound ends with a goodbye.
    fn deliver(&self, result: Result<(), OutboxError>) -> bool {
        match result {
            Ok(()) | Err(OutboxError::Encode(_)) => true,
            Err(OutboxError::Closed) => false,
            Err(error) => {
                let _ = self.outbox.goodbye(Fatal::from(error));
                false
            }
        }
    }
}

impl OwnedPane {
    /// The current screen, captured for a presentation that outlives the lock.
    pub(super) fn capture(&mut self) -> Option<ScreenCapture> {
        let screen = self.screen.as_ref()?;
        Some(ScreenCapture {
            screen: Arc::clone(screen),
            generation: self.screen_generation,
            accessibility_revision: self.accessibility.revision(),
        })
    }

    /// Drains the Terminal Session for the channel bound at `index`. Client effects and
    /// semantics go only to the Active Client's channel, and effects only under a focus
    /// generation its client sent.
    fn observe(&mut self, index: usize) -> Observation {
        // The Terminal Session drops demand it receives before its subscription, so each
        // observation asks again; a request the session already holds costs one lock.
        self.request_semantics();
        self.drain();
        let active = self.active == Some(self.bindings[index].lease.control);
        let mut effects = Vec::new();
        let generation = self.bindings[index].focus_generation;
        if active && generation != 0 {
            while let Some(request) = self.effects.next(generation) {
                effects.push(request);
            }
        }
        let accessibility = if active {
            self.accessibility.take_changed()
        } else {
            None
        };
        let screen = self.capture();
        let mut progress = self.subscription.progress();
        let serials = &mut self.bindings[index].serials;
        let screen = screen.map(|capture| {
            let input = serials.own(capture.screen.input_serial);
            serials.advance(capture.screen.input_serial);
            (capture, input)
        });
        progress.input = serials.own(progress.input);
        Observation {
            screen,
            effects,
            line: self.subscription.line(),
            accessibility,
            progress,
        }
    }

    /// Applies a client `View` from the binding at `index`: the Terminal Session publishes while
    /// any client shows it, at the declared frame rate. It builds semantic models only while
    /// visible and demanded.
    fn view(&mut self, index: usize, visible: bool, max_hz: u8) {
        let presentable = self.bindings.iter().any(|binding| binding.presentable);
        self.bindings[index].presentable = visible;
        self.apply_presentable();
        let now = self.bindings.iter().any(|binding| binding.presentable);
        if presentable != now {
            if now {
                self.request_semantics();
            } else {
                self.runtime.end_core_accessibility_demand();
            }
        }
        self.runtime.set_frame_rate(max_hz);
    }

    /// Asks the Terminal Session for semantic models, while the visible channel demands them.
    pub(super) fn request_semantics(&self) {
        if self.bindings.iter().any(|binding| binding.presentable)
            && self.accessibility.demanded()
            && let Some(demand) = self.runtime.accessibility_demand_sender()
        {
            demand.request();
        }
    }
}

impl CorePaneHost {
    /// What the Pane holds for the channel bound to `lease`, which `device` claimed. A shell that
    /// exited with code zero, or after its own prompt, yields its final screen once, then the Pane
    /// retires. Any other exit keeps the Pane, which presents Session Ended instead of that screen.
    pub(super) fn observe(&mut self, device: [u8; 32], lease: &Lease) -> Observed {
        let Some(pane) = &mut self.pane else {
            let event = if self.failed_directory_session == Some((*lease).into()) {
                PaneEvent::DirectoryUnavailable
            } else if self.dormant.is_some() {
                PaneEvent::SessionEnded
            } else {
                PaneEvent::Ended
            };
            return Observed::Gone { last: None, event };
        };
        let Some(index) = pane
            .bindings
            .iter()
            .position(|binding| binding.lease == *lease && binding.device == device)
        else {
            // The binding was released or its client detached the Workspace.
            return Observed::Gone {
                last: None,
                event: PaneEvent::Failed,
            };
        };
        let observation = pane.observe(index);
        if pane.directory_failed {
            return Observed::Gone {
                last: None,
                event: match self.retire_exited() {
                    Ok(()) => PaneEvent::DirectoryUnavailable,
                    Err(_) => PaneEvent::Failed,
                },
            };
        }
        if pane.failed {
            return Observed::Gone {
                last: observation.screen,
                event: PaneEvent::Failed,
            };
        }
        if pane.ended {
            let event = match self.retire_exited() {
                // The kept Pane presents Session Ended, so the ended shell's output stays here.
                Ok(()) if self.dormant.is_some() => PaneEvent::SessionEnded,
                Ok(()) => PaneEvent::Ended,
                Err(_) => PaneEvent::Failed,
            };
            // An exit that closes the Pane under ADR 0053. Each bound channel receives its final
            // screen once, so the ended runtime stays until the last of them has observed it.
            match &mut self.pane {
                Some(pane) if matches!(event, PaneEvent::Ended) => {
                    pane.unbind(lease.control);
                    if pane.bindings.is_empty() {
                        self.pane = None;
                    }
                }
                _ => self.pane = None,
            }
            return Observed::Gone {
                last: observation
                    .screen
                    .filter(|_| matches!(event, PaneEvent::Ended)),
                event,
            };
        }
        Observed::Live(observation)
    }

    /// Whether a presented Terminal Session changed any of its inventory facts since the last
    /// call. The presenting connection observes the change and rings the Workspace host.
    pub(super) fn presentation_changed(&mut self) -> bool {
        let Some(pane) = &mut self.pane else {
            return false;
        };
        let revision = pane
            .runtime
            .metadata_snapshot()
            .map_or(0, |metadata| metadata.revision);
        let metadata_changed = std::mem::replace(&mut pane.metadata_revision, revision) != revision;
        let activity = pane.runtime.close_activity();
        let activity_changed =
            std::mem::replace(&mut pane.last_close_activity, activity) != activity;
        metadata_changed || activity_changed
    }

    /// Applies a client `View` to the binding `lease`.
    pub(super) fn view(&mut self, lease: &Lease, visible: bool, max_hz: u8) {
        if let Some(pane) = &mut self.pane
            && let Some(index) = pane.bindings.iter().position(|b| b.lease == *lease)
        {
            pane.view(index, visible, max_hz);
        }
    }

    /// Marks the end of Input `serial` of the binding `lease`.
    pub(super) fn input_written(&mut self, lease: &Lease, serial: u32) {
        if let Some(pane) = &mut self.pane {
            pane.input_written(lease, serial);
        }
    }
}

#[cfg(test)]
#[path = "publish_tests.rs"]
mod tests;
