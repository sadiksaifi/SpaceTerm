//! The confirmation before App control changes between chosen apps and all apps.

use spaceterm_ui::{
    Alert, ModalAction, ModalActionEmphasis, ModalActionIntent, ModalActionRole, ModalId,
};

use super::AppAccess;

/// The confirmation's decisions.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SwitchDecision {
    Switch,
    Cancel,
}

/// Asks before the access is replaced. System Settings cannot change it in place, so SpaceTerm
/// removes it first, which ends what programs can do until the person finishes the steps.
pub(crate) fn switch_alert(access: AppAccess) -> Alert<SwitchDecision> {
    let (title, message, detail, confirm, intent) = match access {
        AppAccess::All => (
            "Allow all apps?",
            "Every program in your terminals could read, change and delete your data, see what you type, and use websites as you.",
            "SpaceTerm removes the access you gave to chosen apps, then guides you through System Settings. Until you finish, programs can\u{2019}t use other apps.",
            "Use All Apps",
            ModalActionIntent::Destructive,
        ),
        AppAccess::Selected => (
            "Choose apps instead?",
            "Programs in your terminals could then read only the apps you add and press their buttons. Typing, shortcuts, scrolling and pointer clicks may not get through.",
            "SpaceTerm removes the access to all apps, then guides you through System Settings. Until you finish, programs can\u{2019}t use other apps.",
            "Choose Apps",
            ModalActionIntent::Ordinary,
        ),
    };
    Alert::new(
        ModalId::new("app-control-switch"),
        title,
        title,
        message,
        vec![
            ModalAction::new(
                SwitchDecision::Switch,
                confirm,
                ModalActionRole::Affirmative,
                "app-control-switch-confirm",
            )
            .with_intent(intent)
            .with_emphasis(ModalActionEmphasis::Prominent),
            ModalAction::new(
                SwitchDecision::Cancel,
                "Cancel",
                ModalActionRole::Cancel,
                "app-control-switch-cancel",
            ),
        ],
    )
    .detail(detail)
}
