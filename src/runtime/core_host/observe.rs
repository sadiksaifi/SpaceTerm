//! Observer channels: any client may watch a Pane's running Terminal Session without binding.
//!
//! An observer receives frames, line state and output progress, and reads Scrollback. It never
//! binds, resizes, starts a shell, focuses, writes input, or receives effects or accessibility,
//! so it never becomes the Active Client. A visible observer only makes the Terminal Session
//! publish frames while no bound client shows it.
use super::publish::{Observation, Observed};
use super::*;
use spaceterm_core::protocol::{ObserveReply, PaneEvent, SessionState, screen::History};

impl OwnedPane {
    /// The Terminal Session publishes frames while a bound client or an observer shows it.
    pub(super) fn apply_presentable(&self) {
        self.runtime.set_presentable(
            self.observed || self.bindings.iter().any(|binding| binding.presentable),
        );
    }

    pub(super) fn set_observed(&mut self, observed: bool) {
        if self.observed != observed {
            self.observed = observed;
            self.apply_presentable();
        }
    }

    /// Drains the Terminal Session for an observer. Effects and accessibility stay with the
    /// Active Client's channel, and an observer writes no Input, so it reports no serial.
    fn observe_unbound(&mut self) -> Observation {
        self.drain();
        let mut progress = self.subscription.progress();
        progress.input = 0;
        Observation {
            screen: self.capture().map(|capture| (capture, 0)),
            effects: Vec::new(),
            line: self.subscription.line(),
            accessibility: None,
            progress,
        }
    }

    fn history(&self) -> History {
        self.screen
            .as_ref()
            .map(|screen| History {
                epoch: screen.history.epoch,
                oldest: screen.history.oldest,
                total: screen.history.total,
            })
            .unwrap_or_default()
    }

    fn running(&self) -> bool {
        !self.ended && !self.failed
    }
}

impl CorePaneHost {
    /// Starts an observation of this Pane's running Terminal Session. `fence` refuses another
    /// running Session as `Stale`. A Pane where nothing runs says why, fenced or not.
    pub(super) fn observe_start(
        &mut self,
        fence: Option<[u8; 32]>,
    ) -> Result<ObserveReply, Refusal> {
        if let Some(pane) = &mut self.pane {
            pane.drain();
        }
        let Some(pane) = self.pane.as_ref().filter(|pane| pane.running()) else {
            return Ok(ObserveReply::NoSession {
                state: match self.dormant {
                    Some(dormant) => SessionState::Ended(dormant.end),
                    None => SessionState::NotStarted,
                },
            });
        };
        if fence.is_some_and(|session| session != pane.target.session) {
            return Err(Refusal::Stale);
        }
        Ok(ObserveReply::Observing {
            session: pane.target.session,
            history: pane.history(),
        })
    }

    /// Whether `session` is still this Pane's running Terminal Session.
    pub(super) fn observer_live(&self, session: [u8; 32]) -> bool {
        self.pane
            .as_ref()
            .is_some_and(|pane| pane.target.session == session)
    }

    /// What the Pane holds for an observer of `session`. The observer never retires the Pane;
    /// a bound channel or the host's timed work does.
    pub(super) fn observe_session(&mut self, session: [u8; 32]) -> Observed {
        let Some(pane) = self
            .pane
            .as_mut()
            .filter(|pane| pane.target.session == session)
        else {
            return Observed::Gone {
                last: None,
                event: if self.dormant.is_some() {
                    PaneEvent::SessionEnded
                } else {
                    PaneEvent::Ended
                },
            };
        };
        let observation = pane.observe_unbound();
        if pane.failed || pane.directory_failed {
            return Observed::Gone {
                last: observation.screen,
                event: PaneEvent::Failed,
            };
        }
        if pane.ended {
            return Observed::Gone {
                last: observation.screen,
                event: match pane.end {
                    Some(_) => PaneEvent::SessionEnded,
                    None => PaneEvent::Ended,
                },
            };
        }
        Observed::Live(observation)
    }

    /// Reads a Scrollback page of `session` for an observer.
    pub(super) fn observer_scrollback_page(
        &mut self,
        session: [u8; 32],
        read: ScrollbackRead,
        reply: PageReply,
    ) -> Result<(), Refusal> {
        self.pane
            .as_mut()
            .filter(|pane| pane.target.session == session)
            .ok_or(Refusal::Stale)?
            .scrollback_page(read, reply)
    }

    /// Whether a visible observer shows `session`.
    pub(super) fn set_observed(&mut self, session: [u8; 32], observed: bool) {
        if let Some(pane) = self
            .pane
            .as_mut()
            .filter(|pane| pane.target.session == session)
        {
            pane.set_observed(observed);
        }
    }
}
