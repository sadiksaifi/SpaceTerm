//! System Permissions: the operating-system privacy grants that programs in this server's
//! Terminal Sessions inherit.
//!
//! macOS attributes a program's privacy checks to its responsible process. A LaunchAgent is its
//! own responsible process and its children inherit that, so the server, not a client, holds the
//! grants its Terminal Sessions use. The server reads, requests and resets its own grants, only for
//! a caller on its own machine: the service lane refuses a paired caller before it reaches
//! [`SystemPermissions`]. The client the person uses opens System Settings at [`settings_uri`],
//! because macOS brings an application forward only for the active one. Nothing here records audio, captures the
//! screen or sends input to test a grant. [ADR 0061](../../../docs/adr/0061-own-system-permissions-in-the-server-package.md)
//! records the decisions.
use std::sync::Arc;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
mod probe;
#[cfg(target_os = "macos")]
mod scope;

pub use spaceterm_protocol::permissions::*;

/// Content-free failures of a System Permission operation.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum PermissionError {
    /// This platform has no System Permissions.
    #[error("this platform has no System Permissions")]
    Unsupported,
    /// The operation could not start or did not answer.
    #[error("the permission operation is unavailable")]
    Unavailable,
    /// The system refused the operation.
    #[error("the system refused the permission operation")]
    Rejected,
}

impl PermissionError {
    /// The CLI output contract's code for this failure.
    pub const fn code(self) -> &'static str {
        match self {
            Self::Unsupported => "unsupported",
            Self::Unavailable | Self::Rejected => PERMISSION_FAILED,
        }
    }
}

/// The System Settings list that holds `permission` on macOS.
pub const fn settings_uri(permission: SystemPermission) -> &'static str {
    match permission {
        SystemPermission::Microphone => {
            "x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension?Privacy_Microphone"
        }
        SystemPermission::Camera => {
            "x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension?Privacy_Camera"
        }
        SystemPermission::ScreenRecording => {
            "x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension?Privacy_ScreenCapture"
        }
        SystemPermission::Accessibility => {
            "x-apple.systempreferences:com.apple.settings.PrivacySecurity.extension?Privacy_Accessibility"
        }
    }
}

/// Whether this computer runs macOS 27.3 or later, which replaced the Accessibility list with
/// System & App Protection Override. A client on the server's own machine reads it before the
/// server reports its [`AccessibilityNaming`].
pub fn has_protection_override() -> bool {
    #[cfg(target_os = "macos")]
    {
        macos::has_protection_override()
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

/// The contract code of a System Permission operation the system did not complete.
pub const PERMISSION_FAILED: &str = "permission_failed";

/// The server's own System Permissions. Each operation acts on this server's grant alone.
pub trait SystemPermissions: Send + Sync {
    /// Reads every permission as a program started now receives it.
    fn read(&self) -> Result<PermissionsReport, PermissionError>;

    /// Reads every permission with how far the Accessibility permission reaches. `apps` also lists
    /// the applications macOS allows at any time, which asks about each installed one.
    fn read_detailed(&self, _apps: bool) -> Result<DetailedPermissions, PermissionError> {
        self.read().map(|report| DetailedPermissions {
            report,
            accessibility_scope: None,
        })
    }

    /// Asks the system for `permission`: a prompt for one that [`SystemPermission::prompts`],
    /// otherwise an entry in System Settings that the person turns on.
    fn request(&self, permission: SystemPermission) -> Result<RequestOutcome, PermissionError>;

    /// Prepares System Settings for a Permission Setup when programs do not receive the
    /// permission. The server's own bundle has its earlier entry removed. Before macOS 27.3 the
    /// person then drags the bundle into the list, where it arrives turned on. From macOS 27.3 the
    /// list takes no drag, so the server requests the permission and System Settings offers it. An
    /// application that holds the grants is asked for the permission too. A permission that
    /// [`SystemPermission::prompts`] is only asked for, before anyone decided. `cancelled` is read again
    /// immediately before each reset and the request, and a cancelled setup takes no further one.
    fn prepare_setup(
        &self,
        permission: SystemPermission,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<SetupReadiness, PermissionError>;

    /// Forgets the system's decision for `permission` and this server alone.
    fn reset(&self, permission: SystemPermission) -> Result<(), PermissionError>;
}

/// A platform without System Permissions.
pub struct Unsupported;

impl SystemPermissions for Unsupported {
    fn read(&self) -> Result<PermissionsReport, PermissionError> {
        Err(PermissionError::Unsupported)
    }
    fn request(&self, _: SystemPermission) -> Result<RequestOutcome, PermissionError> {
        Err(PermissionError::Unsupported)
    }
    fn prepare_setup(
        &self,
        _: SystemPermission,
        _: &dyn Fn() -> bool,
    ) -> Result<SetupReadiness, PermissionError> {
        Err(PermissionError::Unsupported)
    }
    fn reset(&self, _: SystemPermission) -> Result<(), PermissionError> {
        Err(PermissionError::Unsupported)
    }
}

/// This platform's System Permissions for the server of `identity`.
pub fn native(identity: &str) -> Arc<dyn SystemPermissions> {
    #[cfg(target_os = "macos")]
    {
        Arc::new(macos::MacosSystemPermissions::new(identity))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = identity;
        Arc::new(Unsupported)
    }
}

/// The probe role: this process's own authorization, which a child of the server reads the way a
/// program started now in a Terminal Session does. `apps` also lists the applications macOS allows
/// at any time, which asks about each installed one. `None` on a platform without System
/// Permissions.
pub fn probe_report(apps: bool) -> Option<String> {
    #[cfg(target_os = "macos")]
    {
        Some(probe::Probe::read_in_process(apps).encode())
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = apps;
        None
    }
}

/// The request role: asks the system for `permission` from this process, a child of the server
/// whose responsibility it inherits. `None` on a platform without System Permissions.
pub fn request_in_process(permission: SystemPermission) -> Option<Result<(), PermissionError>> {
    #[cfg(target_os = "macos")]
    {
        Some(macos::request_in_process(permission))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = permission;
        None
    }
}

#[cfg(test)]
pub(crate) mod testing {
    use super::*;
    use std::sync::Mutex;

    /// System Permissions whose report and failures a test controls, recording each call.
    pub(crate) struct ScriptedPermissions {
        pub(crate) report: Mutex<Result<PermissionsReport, PermissionError>>,
        pub(crate) calls: Mutex<Vec<(&'static str, SystemPermission)>>,
    }

    impl ScriptedPermissions {
        pub(crate) fn granting(state: PermissionState) -> Arc<Self> {
            Arc::new(Self {
                report: Mutex::new(Ok(PermissionsReport {
                    permissions: SystemPermission::ALL
                        .map(|permission| PermissionReading { permission, state })
                        .to_vec(),
                    accessibility_naming: AccessibilityNaming::DeviceControl,
                    holder: PermissionHolder::Core {
                        name: "SpaceTerm Development".into(),
                        bundle: None,
                    },
                    resettable: true,
                })),
                calls: Mutex::default(),
            })
        }

        fn record(&self, call: &'static str, permission: SystemPermission) {
            self.calls.lock().unwrap().push((call, permission));
        }
    }

    impl SystemPermissions for ScriptedPermissions {
        fn read(&self) -> Result<PermissionsReport, PermissionError> {
            self.report.lock().unwrap().clone()
        }
        fn request(&self, permission: SystemPermission) -> Result<RequestOutcome, PermissionError> {
            self.record("request", permission);
            Ok(RequestOutcome::Requested)
        }
        fn prepare_setup(
            &self,
            permission: SystemPermission,
            cancelled: &dyn Fn() -> bool,
        ) -> Result<SetupReadiness, PermissionError> {
            self.record("prepare_setup", permission);
            if cancelled() {
                return Ok(SetupReadiness::Cancelled { cleared: false });
            }
            Ok(SetupReadiness::Ready { cleared: true })
        }
        fn reset(&self, permission: SystemPermission) -> Result<(), PermissionError> {
            self.record("reset", permission);
            Ok(())
        }
    }
}
