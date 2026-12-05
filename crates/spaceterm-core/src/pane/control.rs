//! The Client Name a client supplies at admission.
pub use spaceterm_protocol::pane::control::*;

/// This computer's bounded display name, using the native computer-name adapter.
#[cfg(feature = "client")]
pub fn this_computer() -> ClientName {
    use crate::computer_name::{ComputerName, SystemComputerName};
    ClientName::for_computer(SystemComputerName.computer_name().as_deref(), None)
}
