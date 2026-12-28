//! The confirmation and failure alerts, D1 to D8.
use gpui::SharedString;
use spaceterm_core::protocol::capability::Unavailable;
use spaceterm_core::update::facts::{CheckFailure, StartFailure};

use super::{list_and, this_ends};
use crate::updates::UpdateError;
use crate::updates::breaking::Offer;
use crate::updates::confirm::{Explanation, Previewed};
use crate::updates::machines::{
    ActionFailure, Checked, MachineAction, MachineId, ServiceOperation,
};
use crate::updates::state::{
    AppRow, AppStage, CheckFailed, Command, DesktopAction, DownloadCause, MachineRow, MachineStage,
    PUSH_FAILURE, STEPPING_STONE,
};

/// The alert Check for Updates shows once a release is downloaded: its accessibility label,
/// title and body for `version`. Its main button is [`super::title_bar::RELAUNCH_TO_UPDATE`].
pub(crate) fn downloaded(version: &str) -> (&'static str, String, &'static str) {
    (
        "Update downloaded",
        format!("SpaceTerm {version} Is Downloaded"),
        "Relaunching keeps Terminal Sessions running.",
    )
}

/// The one confirmation of a breaking update: its title, what restarts, and each computer it
/// moves or skips.
pub(crate) fn together(offer: &Offer) -> (SharedString, SharedString) {
    let restarts = if offer.ends_sessions {
        "SpaceTerm will restart, and all your running programs will stop."
    } else {
        "SpaceTerm will restart."
    };
    let moved = offer.names.iter().map(ToString::to_string);
    let skipped = offer
        .offline
        .iter()
        .map(|name| format!("{name} (offline, skipped)"));
    let computers: Vec<String> = moved.chain(skipped).collect();
    (
        format!("SpaceTerm {} is ready", offer.version).into(),
        format!("{restarts}\n\n{}", computers.join("\n")).into(),
    )
}

/// The buttons of [`together`]. What's New is [`super::title_bar::WHATS_NEW`].
pub(crate) const UPDATE_BUTTON: &str = "Update";
pub(crate) const LATER: &str = "Later";

/// A breaking update can't begin while SpaceTerm Core on this Mac doesn't answer.
pub(crate) fn together_unavailable() -> Explanation {
    Explanation::ok(
        "SpaceTerm Can\u{2019}t Update Yet",
        "SpaceTerm Core on This Mac isn\u{2019}t responding. Start it, then try again.",
    )
}

/// The destructive button of D1 and D2.
pub(crate) const RESTART_BUTTON: &str = "Restart Core";
pub(crate) const STOP_BUTTON: &str = "Stop";
/// D1's other button. It closes the alert and changes nothing.
pub(crate) const CANCEL: &str = "Cancel";
/// D1's other button at the Ask stage, where it hides that Machine's step for a day.
pub(crate) const REMIND_ME_TOMORROW: &str = "Remind Me Tomorrow";
pub(crate) const TRY_AGAIN: &str = "Try Again";
pub(crate) const CHECK_AGAIN: &str = "Check Again";
/// The follow-up of an action whose outcome is unconfirmed: it reads what happened.
pub(crate) const CHECK_STATUS: &str = "Check Status";

/// D1, or D2 for a same-version restart: one Machine per confirmation.
pub(crate) fn restart(described: &[Previewed]) -> (SharedString, SharedString, SharedString) {
    let title = match described {
        [one] => format!("Restart SpaceTerm Core on {}?", one.name),
        _ => "Restart SpaceTerm Core?".to_owned(),
    };
    let message = described
        .iter()
        .map(|one| {
            let mut text = match (&one.target, &one.running) {
                (Some(to), Some(running)) => {
                    format!("SpaceTerm Core restarts from {running} to {to}.")
                }
                (Some(to), None) => format!("SpaceTerm Core restarts into {to}."),
                (None, Some(running)) => {
                    format!("SpaceTerm Core {running} restarts without updating.")
                }
                (None, None) => "SpaceTerm Core restarts without updating.".to_owned(),
            };
            text.push(' ');
            text.push_str(&this_ends(one.sessions));
            text.push_str(" Workspaces, Tabs and Panes stay.");
            if one.breaking == Some(true) {
                text.push(' ');
                text.push_str(&stranded(&one.name, &one.stranded));
            }
            text
        })
        .collect::<Vec<_>>()
        .join(" ");
    (title.into(), message.into(), RESTART_BUTTON.into())
}

/// The sentence a breaking restart adds about Paired Devices on an older SpaceTerm.
pub(crate) fn stranded(machine: &str, devices: &[String]) -> String {
    match devices {
        [] => {
            format!(
                "Devices with an older SpaceTerm can\u{2019}t connect to {machine} until they update."
            )
        }
        [_] => format!(
            "SpaceTerm on {} can\u{2019}t connect to {machine} until it updates.",
            list_and(devices)
        ),
        _ => format!(
            "SpaceTerm on {} can\u{2019}t connect to {machine} until they update.",
            list_and(devices)
        ),
    }
}

/// Stop SpaceTerm Core, from Settings or the menu bar extra.
pub(crate) fn stop(described: &[Previewed]) -> (SharedString, SharedString, SharedString) {
    let name = described
        .first()
        .map_or_else(SharedString::default, |one| one.name.clone());
    let sessions = described.iter().map(|one| one.sessions).sum();
    (
        format!("Stop SpaceTerm Core on {name}?").into(),
        format!(
            "{} SpaceTerm Core stays stopped until you start it again or open SpaceTerm.",
            this_ends(sessions)
        )
        .into(),
        STOP_BUTTON.into(),
    )
}

/// The alert `Update Failed` opens for SpaceTerm's own failure: D6, D7 or D8.
pub(crate) fn app_failure(app: &AppRow) -> Option<Explanation> {
    let dismiss = Some(Box::new(Command::Desktop(DesktopAction::DismissFailure)));
    let release = |version: &Option<SharedString>| {
        version
            .as_ref()
            .map_or_else(|| "SpaceTerm".to_owned(), |v| format!("SpaceTerm {v}"))
    };
    Some(match &app.stage {
        AppStage::DownloadFailed { version, error, .. } => Explanation {
            title: format!("Couldn\u{2019}t Download {}", release(version)).into(),
            message: match error {
                UpdateError::Verification => {
                    "The download didn\u{2019}t pass verification. Try again."
                }
                _ => "Check your network, then try again.",
            }
            .into(),
            then: Some(Box::new(Command::Desktop(DesktopAction::Download))),
            proceed: Some(TRY_AGAIN.into()),
            dismiss,
        },
        AppStage::RelaunchFailed { version, error, .. } => {
            relaunch_failure(version.as_deref(), *error == UpdateError::SettingsUnsaved)
        }
        AppStage::CantReplace => Explanation {
            title: CANT_REPLACE_TITLE.into(),
            message: CANT_REPLACE_MESSAGE.into(),
            then: None,
            proceed: None,
            dismiss,
        },
        _ => return None,
    })
}

/// D7: the relaunch of `version` failed, or failed because Settings couldn't be saved when
/// `unsaved`. Try Again relaunches, and Cancel dismisses the failure's title-bar step.
pub(crate) fn relaunch_failure(version: Option<&str>, unsaved: bool) -> Explanation {
    let release = version.map_or_else(|| "SpaceTerm".to_owned(), |v| format!("SpaceTerm {v}"));
    Explanation {
        title: "Couldn\u{2019}t Relaunch SpaceTerm".into(),
        message: if unsaved {
            "SpaceTerm couldn\u{2019}t save Settings, so it didn\u{2019}t relaunch. Terminal Sessions keep running.".to_owned()
        } else {
            format!("{release} is downloaded. Terminal Sessions keep running.")
        }
        .into(),
        then: Some(Box::new(Command::Desktop(DesktopAction::Update))),
        proceed: Some(TRY_AGAIN.into()),
        dismiss: Some(Box::new(Command::Desktop(DesktopAction::DismissFailure))),
    }
}

/// D8's title.
pub(crate) const CANT_REPLACE_TITLE: &str = "Move SpaceTerm to Applications to Update";

/// D8's body.
pub(crate) const CANT_REPLACE_MESSAGE: &str = "SpaceTerm can\u{2019}t replace itself where it is.";

/// The alert `Update Failed` opens for a Machine's failure: D3a to D3f.
pub(crate) fn machine_failure(row: &MachineRow) -> Option<Explanation> {
    let name = &row.name;
    let id = row.id;
    let running = row
        .running
        .as_ref()
        .map_or_else(String::new, ToString::to_string);
    let dismiss = |failure| {
        Some(Box::new(Command::Machine(
            id,
            MachineAction::DismissFailure(failure),
        )))
    };
    let restart_title = format!("Couldn\u{2019}t Restart SpaceTerm Core on {name}");
    Some(match &row.stage {
        MachineStage::StartFailed { version, cause, id: failure, .. } => {
            let (message, retry) = match cause {
                StartFailure::NotReady => (format!("SpaceTerm Core {version} didn\u{2019}t start, so it went back to {running}. The Terminal Sessions that ended don\u{2019}t come back. SpaceTerm waits for the next update."), false),
                StartFailure::PortInUse => (format!("SpaceTerm Core {version} couldn\u{2019}t start because another app is using {name}\u{2019}s Network Access port, so it went back to {running}. Close that app or change the port, then try again."), true),
                StartFailure::DiskFull => (format!("SpaceTerm Core {version} couldn\u{2019}t start because {name} is out of disk space, so it went back to {running}. Free some space, then try again."), true),
                StartFailure::Interrupted => (format!("The restart into SpaceTerm Core {version} was interrupted, so it went back to {running}."), true),
            };
            Explanation {
                title: restart_title.into(),
                message: message.into(),
                then: retry.then(|| Box::new(Command::Machine(id, MachineAction::Restart))),
                proceed: retry.then(|| TRY_AGAIN.into()),
                dismiss: dismiss(*failure),
            }
        }
        MachineStage::DownloadFailed { version, cause, retries: false, .. } => {
            let title = format!("Couldn\u{2019}t Download SpaceTerm Core {version} to {name}");
            if *cause == DownloadCause::RelaunchRequired {
                return Some(Explanation {
                    title: title.into(),
                    message: "SpaceTerm was replaced on disk while it was running. Relaunch SpaceTerm, then try again.".into(),
                    then: None,
                    proceed: None,
                    dismiss: dismiss(PUSH_FAILURE),
                });
            }
            let first = match cause {
                DownloadCause::DiskFull => format!("{name} is out of disk space. "),
                DownloadCause::Unreachable => format!("{name} stopped answering. "),
                DownloadCause::Busy => format!("SpaceTerm Core on {name} is busy with another operation. "),
                DownloadCause::RelaunchRequired | DownloadCause::Failed => String::new(),
            };
            Explanation {
                title: title.into(),
                message: format!("{first}Its Terminal Sessions keep running.").into(),
                then: Some(Box::new(Command::Machine(id, MachineAction::Install))),
                proceed: Some(TRY_AGAIN.into()),
                dismiss: dismiss(PUSH_FAILURE),
            }
        }
        MachineStage::NeedsFloor { version, floor, .. } => Explanation {
            title: format!("Couldn\u{2019}t Download SpaceTerm Core {version} to {name}").into(),
            message: format!("{name} needs SpaceTerm Core {floor} first and couldn\u{2019}t get it. Its Terminal Sessions keep running.").into(),
            then: Some(Box::new(Command::Machine(id, MachineAction::Install))),
            proceed: Some(TRY_AGAIN.into()),
            dismiss: dismiss(PUSH_FAILURE),
        },
        MachineStage::SteppingStoneSkipped => how_to_update(row),
        MachineStage::TogetherFailed { version } => Explanation {
            title: format!("Couldn\u{2019}t Update SpaceTerm Core on {name}").into(),
            message: format!("SpaceTerm Core on {name} couldn\u{2019}t update to {version}.").into(),
            then: Some(Box::new(Command::Desktop(DesktopAction::RetryTogether(id)))),
            proceed: Some(TRY_AGAIN.into()),
            dismiss: Some(Box::new(Command::Desktop(DesktopAction::DismissTogether(id)))),
        },
        _ => return None,
    })
}

/// The details of a check that failed: why, and what still waits. Check Again checks once more;
/// closing the alert changes nothing. `machine` is None for SpaceTerm's own check. `failed` is
/// that check's own outcome, so a request the Core refused never reads as an earlier check's
/// failure.
pub(crate) fn check_failed(
    machine: Option<&str>,
    failed: CheckFailed,
    waiting: Option<String>,
    check: Command,
) -> Explanation {
    let title = match machine {
        Some(name) => format!("Couldn\u{2019}t Check for Updates on {name}"),
        None => "Couldn\u{2019}t Check for SpaceTerm Updates".to_owned(),
    };
    let why = match failed {
        CheckFailed::Completed(reason) => completed_check_failure(machine, reason),
        CheckFailed::Refused(failure) => machine
            .and_then(|name| action_failure(name, &MachineAction::CheckAgain, failure))
            .map(|(_, message)| message.to_string())
            .unwrap_or_else(|| "The check didn\u{2019}t run. Try again.".to_owned()),
        CheckFailed::Unconnected => match machine {
            Some(name) => {
                format!("SpaceTerm couldn\u{2019}t reach {name} to check for updates.")
            }
            None => "The check didn\u{2019}t run. Try again.".to_owned(),
        },
    };
    let message = match waiting {
        Some(waiting) => format!("{why} {waiting}"),
        None => why,
    };
    Explanation {
        then: Some(Box::new(check)),
        proceed: Some(CHECK_AGAIN.into()),
        ..Explanation::ok(title, message)
    }
}

/// Why a check that ran and completed failed, from that check's own facts.
fn completed_check_failure(machine: Option<&str>, reason: Option<CheckFailure>) -> String {
    match reason {
        Some(CheckFailure::Network) => "The release feed can\u{2019}t be reached.".to_owned(),
        Some(CheckFailure::Proxy) => "The update proxy doesn\u{2019}t answer.".to_owned(),
        Some(CheckFailure::Verification) => "The release feed doesn\u{2019}t verify.".to_owned(),
        Some(CheckFailure::SystemTooOld) => format!(
            "{} runs a system too old for the newest release.",
            machine.unwrap_or("This computer")
        ),
        Some(CheckFailure::ClockBehind) => match machine {
            Some(name) => format!(
                "{name}\u{2019}s clock is behind. Set the correct date and time on {name}, then try again."
            ),
            None => "This computer\u{2019}s clock is behind. Set the correct date and time, then try again.".to_owned(),
        },
        Some(CheckFailure::SteppingStoneSkipped) => {
            "A required update couldn\u{2019}t start.".to_owned()
        }
        None => "The check didn\u{2019}t finish. Check your network, then try again.".to_owned(),
    }
}

/// The details of Connect and Check that reached no route. Try Again connects and checks again.
pub(crate) fn connect_failed(name: &str, machine: MachineId) -> Explanation {
    Explanation {
        then: Some(Box::new(Command::Machine(
            machine,
            MachineAction::ConnectAndCheck,
        ))),
        proceed: Some(TRY_AGAIN.into()),
        ..Explanation::ok(
            format!("Couldn\u{2019}t Connect to {name}"),
            format!("SpaceTerm couldn\u{2019}t reach {name} to check for updates."),
        )
    }
}

/// The details of a download that failed and is tried again by itself: SpaceTerm's own when
/// `machine` is None, otherwise that Machine's SpaceTerm Core.
pub(crate) fn retried_download(machine: Option<&str>, version: Option<&str>) -> Explanation {
    match machine {
        None => Explanation::ok(
            match version {
                Some(version) => format!("Couldn\u{2019}t Download SpaceTerm {version}"),
                None => "Couldn\u{2019}t Download the SpaceTerm Update".to_owned(),
            },
            "SpaceTerm tries again later. Terminal Sessions keep running.",
        ),
        Some(name) => Explanation::ok(
            match version {
                Some(version) => {
                    format!("Couldn\u{2019}t Download SpaceTerm Core {version} to {name}")
                }
                None => format!("Couldn\u{2019}t Download SpaceTerm Core to {name}"),
            },
            "SpaceTerm Core tries again later. Its Terminal Sessions keep running.",
        ),
    }
}

/// The details of a restart into `version` that failed while the version stays downloaded.
/// Try Again restarts, asking first wherever the Core says something ends.
pub(crate) fn restart_kept(name: &str, machine: MachineId, version: &str) -> Explanation {
    Explanation {
        then: Some(Box::new(Command::Machine(machine, MachineAction::Restart))),
        proceed: Some(TRY_AGAIN.into()),
        ..Explanation::ok(
            format!("Couldn\u{2019}t Restart SpaceTerm Core on {name}"),
            format!("SpaceTerm Core {version} didn\u{2019}t start. It stays downloaded."),
        )
    }
}

/// D3f, from the pill's `Update Failed` and the row's `How to Update…` alike. OK dismisses the
/// title-bar step; the row keeps the failure.
pub(crate) fn how_to_update(row: &MachineRow) -> Explanation {
    let name = &row.name;
    Explanation {
        dismiss: Some(Box::new(Command::Machine(
            row.id,
            MachineAction::DismissFailure(STEPPING_STONE),
        ))),
        ..Explanation::ok(
            format!("SpaceTerm Core on {name} Can\u{2019}t Update by Itself"),
            format!(
                "On {name}, install a newer compatible SpaceTerm Core archive with spaceterm update --archive, or wait for a newer release."
            ),
        )
    }
}

/// D4: a restart started here got no answer.
pub(crate) fn not_confirmed(row: &MachineRow) -> Explanation {
    let name = &row.name;
    let version = match &row.stage {
        MachineStage::NotConfirmed { version, .. } => version.to_string(),
        _ => String::new(),
    };
    Explanation {
        title: format!("SpaceTerm Can\u{2019}t Confirm the Restart on {name}").into(),
        message: format!(
            "{name} stopped responding while SpaceTerm Core restarted into {version}."
        )
        .into(),
        // Check Status reads the restart's own receipt, and never restarts again. Without its
        // operation, it asks the Machine to answer again.
        then: Some(Box::new(Command::Machine(
            row.id,
            match &row.stage {
                MachineStage::NotConfirmed {
                    operation: Some(operation),
                    ..
                } => MachineAction::CheckStatus(Checked::Restart, operation.clone()),
                _ => MachineAction::CheckAgain,
            },
        ))),
        proceed: Some(CHECK_STATUS.into()),
        dismiss: None,
    }
}

/// D5 and its siblings: the alert for an action a Core refused at once. `Changed` asks again
/// instead and `LoginItemOff` opens Login Items, so neither has an alert.
pub(crate) fn action_failure(
    name: &str,
    action: &MachineAction,
    failure: ActionFailure,
) -> Option<(SharedString, SharedString)> {
    let title = match action {
        MachineAction::Install | MachineAction::Fetch => {
            format!("Couldn\u{2019}t Download SpaceTerm Core to {name}")
        }
        MachineAction::Restart => format!("Couldn\u{2019}t Restart SpaceTerm Core on {name}"),
        MachineAction::CheckAgain | MachineAction::ConnectAndCheck => {
            format!("Couldn\u{2019}t Check for Updates on {name}")
        }
        MachineAction::Start => format!("Couldn\u{2019}t Start SpaceTerm Core on {name}"),
        MachineAction::Stop | MachineAction::CheckStatus(Checked::Stop, _) => {
            format!("Couldn\u{2019}t Stop SpaceTerm Core on {name}")
        }
        MachineAction::CheckStatus(Checked::Restart, _) => {
            format!("Couldn\u{2019}t Restart SpaceTerm Core on {name}")
        }
        MachineAction::DismissFailure(_) => return None,
    };
    let message = match failure {
        ActionFailure::Changed | ActionFailure::LoginItemOff => return None,
        ActionFailure::Unconfirmed => return Some(unconfirmed(name, action)),
        ActionFailure::Unavailable(Unavailable::CoreTooOld) => {
            format!("SpaceTerm Core on {name} is too old for this SpaceTerm.")
        }
        ActionFailure::Unavailable(Unavailable::ClientTooOld) => {
            format!("This SpaceTerm is too old for SpaceTerm Core on {name}.")
        }
        ActionFailure::Unavailable(Unavailable::NotConnected) | ActionFailure::Unreachable => {
            format!("SpaceTerm can\u{2019}t reach {name}. Try again when it\u{2019}s connected.")
        }
        ActionFailure::Busy => format!(
            "SpaceTerm Core on {name} is busy with another operation. Try again when it finishes."
        ),
        ActionFailure::DiskFull => format!("{name} is out of disk space. Free some space, then try again."),
        ActionFailure::EscapedProcesses => format!("Processes that left their Terminal Sessions on {name} would keep SpaceTerm Core from starting again, so nothing stopped. End them or restart {name}, then try again."),
        ActionFailure::RelaunchRequired => "SpaceTerm was replaced on disk while it was running. Relaunch SpaceTerm, then try again.".to_owned(),
        ActionFailure::ClockBehind => format!("{name}\u{2019}s clock is more than five minutes behind. Set the correct date and time on {name}, then try again."),
        ActionFailure::SteppingStoneSkipped(_) => format!("On {name}, install a newer compatible SpaceTerm Core archive with spaceterm update --archive, or wait for a newer release."),
        ActionFailure::NeedsFloor(floor) => format!("{name} needs SpaceTerm Core {floor} first and couldn\u{2019}t get it."),
        ActionFailure::Failed => format!("SpaceTerm Core on {name} didn\u{2019}t finish. Try again."),
    };
    Some((title.into(), message.into()))
}

/// The title and message for an action SpaceTerm Core admitted whose outcome nothing confirms.
fn unconfirmed(name: &str, action: &MachineAction) -> (SharedString, SharedString) {
    let (what, did) = match action {
        MachineAction::Stop | MachineAction::CheckStatus(Checked::Stop, _) => ("Stop", "stopped"),
        MachineAction::Start => ("Start", "started"),
        _ => ("Restart", "restarted"),
    };
    (
        format!("SpaceTerm Can\u{2019}t Confirm the {what} on {name}").into(),
        format!(
            "SpaceTerm lost touch with SpaceTerm Core on {name} before it confirmed that it {did}. \
             Check Status reads what happened."
        )
        .into(),
    )
}

/// [`action_failure`] as an alert with its follow-up. An unconfirmed outcome offers Check
/// Status, which reads what happened and never repeats the action. A Start, Stop or Restart
/// that failed or was refused before it ran offers Try Again, which asks first again wherever
/// something ends.
pub(crate) fn action_failure_alert(
    name: &str,
    machine: MachineId,
    action: &MachineAction,
    failure: ActionFailure,
    operation: Option<&ServiceOperation>,
) -> Option<Explanation> {
    let (title, message) = action_failure(name, action, failure)?;
    // Check Status follows the original operation; Try Again asks for the action again.
    let checked = match action {
        MachineAction::Stop => Some(Checked::Stop),
        MachineAction::Restart => Some(Checked::Restart),
        MachineAction::CheckStatus(checked, _) => Some(*checked),
        _ => None,
    };
    let (then, proceed) = match (failure, action, checked.zip(operation)) {
        (ActionFailure::Unconfirmed, _, Some((checked, operation))) => (
            Some(Command::Machine(
                machine,
                MachineAction::CheckStatus(checked, operation.clone()),
            )),
            Some(CHECK_STATUS),
        ),
        (ActionFailure::Unconfirmed, _, None) => (
            Some(Command::Machine(machine, MachineAction::CheckAgain)),
            Some(CHECK_STATUS),
        ),
        (
            ActionFailure::Busy
            | ActionFailure::Unreachable
            | ActionFailure::DiskFull
            | ActionFailure::EscapedProcesses
            | ActionFailure::Failed,
            MachineAction::Start | MachineAction::Stop | MachineAction::Restart,
            _,
        ) => (
            Some(Command::Machine(machine, action.clone())),
            Some(TRY_AGAIN),
        ),
        (
            ActionFailure::Busy
            | ActionFailure::Unreachable
            | ActionFailure::DiskFull
            | ActionFailure::EscapedProcesses
            | ActionFailure::Failed,
            MachineAction::CheckStatus(checked, _),
            _,
        ) => (
            Some(Command::Machine(machine, checked.action())),
            Some(TRY_AGAIN),
        ),
        _ => (None, None),
    };
    Some(Explanation {
        then: then.map(Box::new),
        proceed: proceed.map(SharedString::new_static),
        ..Explanation::ok(title, message)
    })
}
