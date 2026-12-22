//! Account-wide server discovery is independent of launch environments and installation paths.
use std::path::{Path, PathBuf};

use crate::DirectoryError;

#[derive(Clone)]
pub struct CoreDirectories {
    pub data: PathBuf,
    /// Disposable state, such as Upload Staging. It sits in the desktop's own default state
    /// root, `~/.local/state/<identity>`, as its `core` child.
    pub state: PathBuf,
    pub runtime: PathBuf,
}

impl CoreDirectories {
    /// Use account-home XDG defaults for durable server state. Environment overrides remain
    /// client-specific: a service and desktop must resolve the same identity and endpoint.
    pub fn for_account(home: &Path, uid: u32, identity: &str) -> Result<Self, DirectoryError> {
        if !matches!(
            identity,
            "spaceterm" | "spaceterm-preflight" | "spaceterm-development"
        ) || !home.is_absolute()
        {
            return Err(DirectoryError::InvalidAppName);
        }
        #[cfg(target_os = "macos")]
        let temporary = Path::new("/private/tmp");
        #[cfg(not(target_os = "macos"))]
        let temporary = Path::new("/tmp");
        Ok(Self {
            data: home.join(".local/share").join(identity).join("core"),
            state: home.join(".local/state").join(identity).join("core"),
            runtime: temporary.join(format!("{identity}-core-{uid}")),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn isolates_accounts_and_build_identities_without_launch_environment() {
        let development =
            CoreDirectories::for_account(Path::new("/home/owner"), 501, "spaceterm-development")
                .unwrap();
        let release =
            CoreDirectories::for_account(Path::new("/home/owner"), 501, "spaceterm").unwrap();
        let other =
            CoreDirectories::for_account(Path::new("/home/other"), 502, "spaceterm-development")
                .unwrap();
        assert_eq!(
            development.data,
            Path::new("/home/owner/.local/share/spaceterm-development/core")
        );
        assert_eq!(
            release.data,
            Path::new("/home/owner/.local/share/spaceterm/core")
        );
        assert_eq!(
            other.data,
            Path::new("/home/other/.local/share/spaceterm-development/core")
        );
        assert_eq!(
            development.state,
            Path::new("/home/owner/.local/state/spaceterm-development/core")
        );
        #[cfg(target_os = "macos")]
        let runtime = "/private/tmp/spaceterm-development-core-501";
        #[cfg(not(target_os = "macos"))]
        let runtime = "/tmp/spaceterm-development-core-501";
        assert_eq!(development.runtime, Path::new(runtime));
        assert_ne!(development.data, other.data);
        assert_ne!(development.data, release.data);
        assert_ne!(development.runtime, release.runtime);
        assert_ne!(development.runtime, other.runtime);
    }
}
