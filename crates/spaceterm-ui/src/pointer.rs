//! Which pointer presses are primary and secondary clicks.

use gpui::{Modifiers, MouseButton};

/// The secondary button, or Control with the primary button.
pub(crate) fn is_secondary(button: MouseButton, modifiers: Modifiers) -> bool {
    button == MouseButton::Right
        || (button == MouseButton::Left
            && modifiers.control
            && !modifiers.alt
            && !modifiers.platform)
}

/// The primary button without Control.
pub(crate) fn is_primary(button: MouseButton, modifiers: Modifiers) -> bool {
    button == MouseButton::Left && !modifiers.control
}
