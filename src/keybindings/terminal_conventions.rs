#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TerminalConvention {
    TextInput,
    ControlCharacter,
    Meta,
    ControlNavigation,
}

/// The terminal convention that keeps a resolved Shortcut for programs in the terminal, if one
/// does. Command owns application Shortcuts; Control and Option chords reach the terminal.
pub(crate) fn terminal_reservation(shortcut: &super::Shortcut) -> Option<TerminalConvention> {
    let modifiers = shortcut.modifiers();
    let key = shortcut.key();
    if modifiers.platform {
        return None;
    }
    if modifiers.alt {
        return Some(TerminalConvention::Meta);
    }
    if !modifiers.control {
        return Some(TerminalConvention::TextInput);
    }
    if (key.len() == 1 && key.as_bytes()[0].is_ascii_alphabetic())
        || matches!(
            key,
            "@" | "[" | "{" | "\\" | "|" | "]" | "}" | "^" | "_" | "/" | "?" | "space"
        )
    {
        return Some(TerminalConvention::ControlCharacter);
    }
    if is_navigation_key(key) {
        return Some(TerminalConvention::ControlNavigation);
    }
    None
}

fn is_navigation_key(key: &str) -> bool {
    matches!(
        key,
        "left"
            | "right"
            | "up"
            | "down"
            | "home"
            | "end"
            | "pageup"
            | "pagedown"
            | "backspace"
            | "delete"
    ) || (key.starts_with('f') && key.len() > 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keybindings::Shortcut;

    fn reservation(source: &str) -> Option<TerminalConvention> {
        terminal_reservation(&Shortcut::parse(source).unwrap())
    }

    #[test]
    fn terminal_reserved_table_covers_each_convention_and_shift_variant() {
        let cases: &[(TerminalConvention, &[&str])] = &[
            (
                TerminalConvention::TextInput,
                &["k", "shift-k", "f5", "shift-f20", "left", "shift-enter"],
            ),
            (
                TerminalConvention::ControlCharacter,
                &[
                    "ctrl-c",
                    "ctrl-d",
                    "ctrl-shift-c",
                    "ctrl-z",
                    "ctrl-r",
                    "ctrl-a",
                    "ctrl-e",
                    "ctrl-l",
                    "ctrl-u",
                    "ctrl-k",
                    "ctrl-w",
                    "ctrl-@",
                    "ctrl-[",
                    "ctrl-\\",
                    "ctrl-]",
                    "ctrl-^",
                    "ctrl-_",
                    "ctrl-/",
                    "ctrl-?",
                    "ctrl-space",
                ],
            ),
            (
                TerminalConvention::Meta,
                &[
                    "alt-b",
                    "alt-shift-f",
                    "ctrl-alt-c",
                    "alt-.",
                    "alt-backspace",
                    "alt-f5",
                    "alt-shift-ctrl-tab",
                ],
            ),
            (
                TerminalConvention::ControlNavigation,
                &[
                    "ctrl-left",
                    "ctrl-right",
                    "ctrl-up",
                    "ctrl-down",
                    "ctrl-home",
                    "ctrl-end",
                    "ctrl-pageup",
                    "ctrl-pagedown",
                    "ctrl-backspace",
                    "ctrl-delete",
                    "ctrl-f1",
                    "ctrl-f20",
                ],
            ),
        ];
        for &(convention, keys) in cases {
            for source in keys {
                for source in [(*source).to_owned(), format!("shift-{source}")] {
                    assert_eq!(reservation(&source), Some(convention), "{source}");
                    assert_eq!(reservation(&format!("cmd-{source}")), None, "{source}");
                }
            }
        }
    }

    #[test]
    fn control_shortcuts_explicitly_allowed_by_policy_remain_assignable() {
        for key in [
            "0", "1", "2", "3", "4", "5", "6", "7", "8", "9", ",", ".", ";", "'", "=", "-", "`",
            "tab", "enter",
        ] {
            for modifier in ["ctrl", "ctrl-shift"] {
                let source = format!("{modifier}-{key}");
                assert_eq!(reservation(&source), None, "{source}");
            }
        }
    }
}
