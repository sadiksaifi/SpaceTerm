//! The systemd user unit that runs SpaceTerm Core. Every release from 0.12.4 writes it byte for
//! byte as [`systemd_unit`] does. A helper of an earlier release writes the unit that a later
//! runtime checks, so its contents never change. Add Machine reproduces it to accept only the
//! unit SpaceTerm Core itself would accept.

/// The unit that runs SpaceTerm Core of `identity` from the absolute path `executable`.
pub fn systemd_unit(identity: &str, executable: &str) -> String {
    let quoted = quote(executable);
    // Only the main process gets SIGTERM. It closes admissions, drains started Git writes,
    // and shuts down its Terminal Sessions before exiting. No manager SIGKILL bypasses that.
    format!(
        "[Unit]\nDescription=SpaceTerm Core ({identity})\nStartLimitIntervalSec=60\nStartLimitBurst=3\n\n[Service]\nType=exec\nExecStart=\"{quoted}\" internal serve --service --identity {identity}\nRestart=on-failure\nRestartSec=2\nTimeoutStopSec=infinity\nKillMode=mixed\nSendSIGKILL=no\nUMask=0077\n\n[Install]\nWantedBy=default.target\n"
    )
}

/// `path` quoted for a unit file's `Exec` line, which has C escapes, percent specifiers and
/// dollar expansion.
pub(crate) fn quote(path: &str) -> String {
    let mut quoted = String::new();
    for byte in path.bytes() {
        match byte {
            b'%' => quoted.push_str("%%"),
            b'$' => quoted.push_str("$$"),
            b'\\' => quoted.push_str("\\\\"),
            b'"' => quoted.push_str("\\\""),
            0x20..=0x7e => quoted.push(char::from(byte)),
            value => {
                use std::fmt::Write;
                let _ = write!(quoted, "\\x{value:02x}");
            }
        }
    }
    quoted
}

#[cfg(test)]
mod tests {
    /// The bytes 0.12.4 through 0.13.1 wrote. A later runtime checks the unit an earlier
    /// helper wrote, so they never change.
    #[test]
    fn the_unit_keeps_the_bytes_every_release_writes() {
        assert_eq!(
            super::systemd_unit(
                "spaceterm",
                "/home/o w/.local/share/spaceterm/core/installations/ab/bin/spaceterm%$"
            ),
            "[Unit]\nDescription=SpaceTerm Core (spaceterm)\nStartLimitIntervalSec=60\nStartLimitBurst=3\n\n[Service]\nType=exec\nExecStart=\"/home/o w/.local/share/spaceterm/core/installations/ab/bin/spaceterm%%$$\" internal serve --service --identity spaceterm\nRestart=on-failure\nRestartSec=2\nTimeoutStopSec=infinity\nKillMode=mixed\nSendSIGKILL=no\nUMask=0077\n\n[Install]\nWantedBy=default.target\n"
        );
    }
}
