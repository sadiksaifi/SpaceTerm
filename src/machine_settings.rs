//! Facts reported by the owning Machine.
use spaceterm_core::machine::{MachineFacts, MachineFactsUnavailable};

pub(crate) fn machine_facts() -> Result<MachineFacts, MachineFactsUnavailable> {
    let mut hostname = [0u8; 256];
    // SAFETY: hostname is initialized writable storage of exactly the supplied length.
    if unsafe { libc::gethostname(hostname.as_mut_ptr().cast(), hostname.len()) } != 0 {
        return Err(MachineFactsUnavailable);
    }
    let end = hostname
        .iter()
        .position(|byte| *byte == 0)
        .ok_or(MachineFactsUnavailable)?;
    let machine = std::str::from_utf8(&hostname[..end]).map_err(|_| MachineFactsUnavailable)?;
    let operating_system = match std::env::consts::OS {
        "macos" => "macOS",
        "linux" => "Linux",
        other => other,
    };
    // This crate is compiled into the owning server. A client or a pairing pin supplies none
    // of these facts, including the release version selected by this crate's build script.
    MachineFacts::new(machine, operating_system, env!("SPACETERM_VERSION"))
}
