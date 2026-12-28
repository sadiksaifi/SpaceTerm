//! Performs what an update surface's click asks for, one command per action on every surface:
//! the desktop's own update, a Machine action, the confirmation before a restart ends Terminal
//! Sessions, or the alert of a failure the person opened. Only a click that a Machine refuses at
//! once opens an alert unasked, because the person is waiting on that click. Normal update
//! actions never open Settings.

use std::rc::Rc;

use gpui::{AnyWindowHandle, App, Context, SharedString, WeakEntity, Window};
use spaceterm_ui::{
    Alert, AlertIntent, AlertOutcome, ModalAction, ModalActionEmphasis, ModalActionIntent,
    ModalActionRole, ModalId,
};

use super::{UpdateControl, front_workspace_window, service, whats_new};
use crate::updates::breaking::{BreakingUpdate, NoOffer, Offer, Retried};
use crate::updates::confirm::{Confirmation, Explanation};
use crate::updates::copy::{dialogs, title_bar::WHATS_NEW};
use crate::updates::machines::store::{self, MachineUpdates, MachineUpdatesNotice, Surface};
use crate::updates::machines::{ActionFailure, MachineAction, MachineId};
use crate::updates::release_notes::release_url;
use crate::updates::state::{self, Command, DesktopAction, Target};

const OK: &str = "OK";
const CANCEL: &str = "Cancel";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Answer {
    Proceed,
    Cancel,
    WhatsNew,
}

/// Where a command's alert appears.
#[derive(Clone)]
pub(crate) enum Presenter {
    /// The front Workspace Window, for a notification or a refusal.
    Front,
    /// The window of the title-bar control that ran the command, which owns the alert.
    Control(AnyWindowHandle, WeakEntity<UpdateControl>),
}

/// Performs `command` after the current event, presenting any alert through `presenter`.
pub(crate) fn perform(command: Command, presenter: Presenter, cx: &mut App) {
    cx.defer(move |cx| perform_now(command, presenter, cx));
}

fn perform_now(command: Command, presenter: Presenter, cx: &mut App) {
    match command {
        // A breaking release installs only with its Machines, whatever a surface still offers.
        Command::Desktop(
            DesktopAction::Update | DesktopAction::Download | DesktopAction::UpdateTogether,
        ) if waits_for_cores(cx) => update_together(presenter, cx),
        Command::Desktop(DesktopAction::UpdateTogether) => {}
        Command::Desktop(DesktopAction::RetryTogether(machine)) => {
            let retried = BreakingUpdate::global(cx).map(|breaking| {
                breaking.update(cx, |breaking, cx| breaking.retry(machine, false, cx))
            });
            match retried {
                Some(Retried::Resumed) | None => {}
                Some(Retried::Asks(offer)) => from_window(
                    presenter,
                    move |presenter, cx| confirm_retry(machine, offer, presenter, cx),
                    cx,
                ),
                Some(Retried::Ended) => update_together(presenter, cx),
            }
        }
        Command::Desktop(DesktopAction::DismissTogether(machine)) => {
            if let Some(breaking) = BreakingUpdate::global(cx) {
                breaking.update(cx, |breaking, cx| breaking.dismiss(machine, cx));
            }
        }
        // Relaunch to Update: SpaceTerm relaunches at once and never asks.
        Command::Desktop(DesktopAction::Update) => {
            if let Some(updates) = service(cx) {
                updates.update(cx, |updates, cx| updates.relaunch(cx));
            }
        }
        // Download: downloads only. Relaunching stays a separate step.
        Command::Desktop(DesktopAction::Download) => {
            if let Some(updates) = service(cx) {
                updates.update(cx, |updates, cx| updates.download_now(cx));
            }
        }
        Command::Desktop(DesktopAction::WhatsNew) => whats_new::open_whats_new(cx),
        Command::Desktop(DesktopAction::Check) => {
            if let Some(updates) = service(cx) {
                updates.update(cx, |updates, cx| updates.check(true, cx));
            }
        }
        Command::Desktop(DesktopAction::DismissFailure) => {
            if let Some(updates) = service(cx) {
                updates.update(cx, |updates, cx| updates.dismiss_failure(cx));
            }
        }
        Command::Machine(machine, action @ (MachineAction::Restart | MachineAction::Stop)) => {
            request(vec![(machine, action)], false, presenter, cx);
        }
        Command::Machine(machine, action) => {
            if let Some(store) = MachineUpdates::global(cx) {
                store.update(cx, |store, cx| {
                    store.perform(machine, action, Surface::Window, cx)
                });
            }
        }
        Command::Explain(explanation) => explain(explanation, presenter, cx),
        // The title-bar pill opens its own list; no other surface offers this command.
        Command::ShowList => {}
    }
}

pub(super) fn waits_for_cores(cx: &App) -> bool {
    service(cx).is_some_and(|updates| updates.read(cx).waits_for_cores())
}

/// Confirms a breaking update once, for SpaceTerm and every connected Machine, then starts it.
/// Later changes nothing. A confirmation whose computers changed while it was open asks again.
fn update_together(presenter: Presenter, cx: &mut App) {
    from_window(presenter, confirm_together, cx);
}

/// Runs `ask` where `presenter` can show it. The menu bar extra and Settings ask from the
/// Workspace Window, which opens or comes forward first.
fn from_window(
    presenter: Presenter,
    ask: impl FnOnce(Presenter, &mut App) + 'static,
    cx: &mut App,
) {
    if matches!(presenter, Presenter::Front) {
        crate::app::activate_default_window(cx, move |cx| ask(presenter, cx));
        cx.activate(true);
    } else {
        ask(presenter, cx);
    }
}

fn confirm_together(presenter: Presenter, cx: &mut App) {
    let Some(breaking) = BreakingUpdate::global(cx) else {
        return;
    };
    let offer = match breaking.read(cx).offer(cx) {
        Ok(offer) => offer,
        Err(NoOffer::Nothing) => return,
        Err(NoOffer::CoreUnreachable) => {
            explain(dialogs::together_unavailable(), presenter, cx);
            return;
        }
    };
    let next = presenter.clone();
    present_in(
        presenter,
        together_alert(&offer),
        move |answer, cx| match answer {
            Answer::Proceed => {
                if breaking.read(cx).offer(cx).as_ref() == Ok(&offer) {
                    breaking.update(cx, |breaking, cx| breaking.start(offer, cx));
                } else {
                    confirm_together(next, cx);
                }
            }
            Answer::WhatsNew => cx.open_url(&release_url(&offer.version.to_string())),
            Answer::Cancel => super::put_off(cx),
        },
        cx,
    );
}

/// Asks again for the one Machine whose programs the first confirmation did not name.
fn confirm_retry(machine: MachineId, offer: Offer, presenter: Presenter, cx: &mut App) {
    let notes = release_url(&offer.version.to_string());
    present_in(
        presenter,
        together_alert(&offer),
        move |answer, cx| match (answer, BreakingUpdate::global(cx)) {
            (Answer::Proceed, Some(breaking)) => {
                breaking.update(cx, |breaking, cx| {
                    breaking.retry(machine, true, cx);
                });
            }
            (Answer::WhatsNew, _) => cx.open_url(&notes),
            _ => {}
        },
        cx,
    );
}

/// A program started after the confirmation. The window that is there asks at once, without
/// taking the focus from another app. With none, one opens to ask.
pub(super) fn ask_again(cx: &mut App) {
    if front_workspace_window(cx).is_some() {
        confirm_together(Presenter::Front, cx);
    } else {
        update_together(Presenter::Front, cx);
    }
}

/// The confirming button. It is destructive once programs stop, and Return confirms it only when
/// nothing does.
pub(super) fn together_button(ends_sessions: bool) -> ModalAction<Answer> {
    let update = button(
        Answer::Proceed,
        dialogs::UPDATE_BUTTON,
        ModalActionRole::Affirmative,
        "update-together-proceed",
    );
    if ends_sessions {
        update.with_intent(ModalActionIntent::Destructive)
    } else {
        update
            .with_emphasis(ModalActionEmphasis::Prominent)
            .default_action(true)
    }
}

pub(super) fn together_alert(offer: &Offer) -> Alert<Answer> {
    let (title, message) = dialogs::together(offer);
    Alert::new(
        ModalId::new("update-together"),
        title.clone(),
        title,
        message,
        vec![
            together_button(offer.ends_sessions),
            button(
                Answer::WhatsNew,
                WHATS_NEW,
                ModalActionRole::Auxiliary,
                "update-together-whats-new",
            ),
            button(
                Answer::Cancel,
                dialogs::LATER,
                ModalActionRole::Cancel,
                "update-together-later",
            ),
        ],
    )
}

/// Presents `alert` through `presenter`, and passes the answer to `answered`.
fn present_in(
    presenter: Presenter,
    alert: Alert<Answer>,
    answered: impl FnOnce(Answer, &mut App) + 'static,
    cx: &mut App,
) {
    match presenter {
        Presenter::Control(window, control) => {
            let _ = window.update(cx, |_, window, cx| {
                let _ = control.update(cx, |_, cx| present_alert(alert, window, cx, answered));
            });
        }
        Presenter::Front => {
            if let Some(handle) = front_workspace_window(cx) {
                let _ = handle.update(cx, |_, window, cx| {
                    present_alert(alert, window, cx, answered);
                });
            }
        }
    }
}

fn button(
    answer: Answer,
    label: impl Into<SharedString>,
    role: ModalActionRole,
    selector: &'static str,
) -> ModalAction<Answer> {
    ModalAction::new(answer, label, role, selector)
}

fn present_alert<T: 'static>(
    alert: Alert<Answer>,
    window: &Window,
    cx: &mut Context<T>,
    answered: impl FnOnce(Answer, &mut App) + 'static,
) {
    let result = alert.present(window, cx, move |outcome, cx| {
        answered(
            match outcome {
                AlertOutcome::Activated { action_id, .. } => action_id,
                AlertOutcome::Dismissed { .. } => Answer::Cancel,
            },
            cx,
        );
    });
    if result.is_err() {
        eprintln!("failed to present an update alert");
    }
}

/// D1 and D2: the destructive button performs every action. Return never confirms it: Cancel
/// is the safe answer, and Cancel and Escape change nothing.
pub(super) fn confirmation_alert(confirmation: &Confirmation) -> Alert<Answer> {
    Alert::new(
        ModalId::new("update-confirm"),
        confirmation.title.clone(),
        confirmation.title.clone(),
        confirmation.message.clone(),
        vec![
            button(
                Answer::Proceed,
                confirmation.button.clone(),
                ModalActionRole::Affirmative,
                "update-confirm-proceed",
            )
            .with_intent(ModalActionIntent::Destructive),
            button(
                Answer::Cancel,
                confirmation.cancel.clone(),
                ModalActionRole::Cancel,
                "update-confirm-cancel",
            ),
        ],
    )
    .intent(AlertIntent::Critical)
}

/// Restarts or stops on the Cores' own previews, confirming through `presenter`. The store
/// records Cancel's deferral for the Ask stage itself.
fn request(
    actions: Vec<(MachineId, MachineAction)>,
    always: bool,
    presenter: Presenter,
    cx: &mut App,
) {
    let ask: store::Ask = Rc::new(move |confirmation: Confirmation, answered, cx| {
        let alert = confirmation_alert(&confirmation);
        present_in(
            presenter.clone(),
            alert,
            move |answer, cx| answered(answer == Answer::Proceed, cx),
            cx,
        );
    });
    store::request(actions, always, Surface::Window, ask, cx);
}

/// D3 to D8: a failure's alert, with its follow-up and Cancel, or OK alone.
pub(super) fn explanation_alert(explanation: &Explanation) -> Alert<Answer> {
    let actions = match explanation.follow_up() {
        Some(label) => vec![
            button(
                Answer::Proceed,
                label,
                ModalActionRole::Affirmative,
                "update-explain-proceed",
            )
            .with_emphasis(ModalActionEmphasis::Prominent)
            .default_action(true),
            button(
                Answer::Cancel,
                CANCEL,
                ModalActionRole::Cancel,
                "update-explain-cancel",
            ),
        ],
        None => vec![
            button(
                Answer::Proceed,
                OK,
                ModalActionRole::Affirmative,
                "update-explain-ok",
            )
            .with_emphasis(ModalActionEmphasis::Prominent)
            .default_action(true),
        ],
    };
    Alert::new(
        ModalId::new("update-explain"),
        explanation.title.clone(),
        explanation.title.clone(),
        explanation.message.clone(),
        actions,
    )
    .intent(AlertIntent::Warning)
}

/// The follow-up runs on its button. OK and Cancel dismiss the failure's title-bar step.
fn explain(explanation: Explanation, presenter: Presenter, cx: &mut App) {
    let alert = explanation_alert(&explanation);
    let next = presenter.clone();
    present_in(
        presenter,
        alert,
        move |answer, cx| {
            if let Some(command) = explanation.answer(answer == Answer::Proceed) {
                perform(command, next, cx);
            }
        },
        cx,
    );
}

/// D5: the alert for a restart a Machine refused at its preview, while the person waits on the
/// click. An action that already ran reports through the title bar's failure or not-confirmed
/// step instead, whatever its outcome.
pub(super) fn refusal(notice: &MachineUpdatesNotice) -> Option<Explanation> {
    if !matches!(
        notice.action,
        MachineAction::Restart | MachineAction::Stop | MachineAction::CheckStatus(..)
    ) {
        return None;
    }
    notice.unasked_alert()
}

/// Answers a Machine action a window performed that did not succeed. A confirmation that went
/// stale asks again with the current facts.
pub(super) fn receive_failure(notice: &MachineUpdatesNotice, cx: &mut App) {
    let (Surface::Window, Err(failure)) = (notice.surface, notice.outcome) else {
        return;
    };
    // The Core starts nothing that is off in Login Items, so Start opens that list, where the
    // person turns it on. Nothing starts by itself: the window offers Start again.
    if failure == ActionFailure::LoginItemOff {
        crate::local_startup::open_login_items();
        return;
    }
    // The Core refused its preview: the sessions or the Pending Version changed since. The
    // window previews again and always asks, so nothing runs again by itself.
    if failure == ActionFailure::Changed {
        if matches!(notice.action, MachineAction::Restart | MachineAction::Stop) {
            request(
                vec![(notice.machine, notice.action.clone())],
                true,
                Presenter::Front,
                cx,
            );
        }
        return;
    }
    if let Some(explanation) = refusal(notice) {
        perform(Command::Explain(explanation), Presenter::Front, cx);
    }
}

/// The person clicked the reminder about `key`: bring a Workspace Window forward and perform the
/// step. SpaceTerm relaunches; a Core opens its confirmation.
pub(super) fn reminder_clicked(key: Target, cx: &mut App) {
    crate::app::activate_default_window(cx, move |cx| {
        let view = state::current(cx);
        let row = match key {
            Target::App => Some(view.app_row()),
            Target::Machine(machine) => view.machine_row(machine),
        };
        if let Some(action) = row.and_then(|row| row.action) {
            perform(action.command, Presenter::Front, cx);
        }
    });
    cx.activate(true);
}
