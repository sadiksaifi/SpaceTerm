//! The installed SpaceTerm desktop app and its removal. Settings > Uninstall SpaceTerm removes the
//! app it runs from. `spaceterm uninstall` removes the app it finds in an Applications folder.
//!
//! Removal deletes a whole directory, so only a layout that names SpaceTerm qualifies: the `.app`
//! bundle whose `Info.plist` carries this identity's bundle identifier. A bundle that is or
//! contains the home directory, the XDG data home or SpaceTerm Core's data root never qualifies,
//! whatever it holds.

#![cfg(target_os = "macos")]

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};

/// The names one build identity installs under.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AppIdentity {
    /// The bundle identifier, such as `com.peblon.spaceterm`.
    application_id: String,
    /// The bundle's file name, such as `SpaceTerm.app`.
    bundle: String,
}

impl AppIdentity {
    /// The names of the build identity `identity`, such as `spaceterm-preflight`.
    pub fn for_identity(identity: &str) -> Self {
        Self {
            application_id: format!("com.peblon.{identity}"),
            bundle: format!(
                "{}.app",
                spaceterm_core::service::control::display_name(identity)
            ),
        }
    }

    pub fn application_id(&self) -> &str {
        &self.application_id
    }
}

/// This account's directories that a removal never deletes, and where the app is installed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Account {
    home: PathBuf,
    data_home: PathBuf,
    core_data: PathBuf,
    /// The shared Applications folder.
    applications: PathBuf,
}

impl Account {
    /// This account's directories for the build identity `identity`, or `None` without an
    /// absolute HOME or a SpaceTerm Core data root, so nothing is removed.
    pub fn current(identity: &str) -> Option<Self> {
        let environment = crate::platform::app_directories::AppDirectoryEnvironment::capture();
        let data_home = environment.data_home()?;
        let home = absolute(environment.home)?;
        let core_data = spaceterm_core::core_data_root(identity).ok()?;
        Some(Self {
            home: real(&home),
            data_home: real(&data_home),
            core_data: real(&core_data),
            applications: PathBuf::from("/Applications"),
        })
    }

    /// Whether removing `directory` would delete one of the account's own directories.
    fn protects(&self, directory: &Path) -> bool {
        [&self.home, &self.data_home, &self.core_data]
            .into_iter()
            .any(|kept| kept.starts_with(directory))
    }
}

fn absolute(value: Option<OsString>) -> Option<PathBuf> {
    value.map(PathBuf::from).filter(|path| path.is_absolute())
}

/// `path` with its symbolic links resolved, or as given when it doesn't exist.
fn real(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// One installed SpaceTerm desktop app: its `<bundle>.app`, removed whole.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InstalledApp {
    bundle: PathBuf,
    identity: AppIdentity,
    account: Account,
}

impl InstalledApp {
    /// The installed app running `executable`, or `None` for a build that runs from elsewhere,
    /// such as a source checkout.
    pub fn running(executable: &Path, identity: &AppIdentity, account: &Account) -> Option<Self> {
        let executable = std::fs::canonicalize(executable).ok()?;
        let bundle = bundle_of(&executable, identity, account)?;
        Some(Self::new(bundle, identity, account))
    }

    /// The installed app of the build identity `identity` that runs this process, or `None`
    /// for a build that runs from elsewhere.
    pub fn current(identity: &str) -> Option<Self> {
        Self::running(
            &std::env::current_exe().ok()?,
            &AppIdentity::for_identity(identity),
            &Account::current(identity)?,
        )
    }

    /// The apps of `identity` installed in `/Applications` and `~/Applications`.
    pub fn installed(identity: &AppIdentity, account: &Account) -> Vec<Self> {
        installed_bundles(identity, account)
            .into_iter()
            .map(|bundle| Self::new(bundle, identity, account))
            .collect()
    }

    fn new(bundle: PathBuf, identity: &AppIdentity, account: &Account) -> Self {
        Self {
            bundle,
            identity: identity.clone(),
            account: account.clone(),
        }
    }

    /// Whether another process of this account runs an executable in the bundle's
    /// `Contents/MacOS`, read afresh. A process list this account cannot read counts as no
    /// running app.
    pub fn is_running(&self) -> bool {
        let directory = self.bundle.join("Contents/MacOS");
        running_executables()
            .iter()
            .any(|executable| executable.parent() == Some(&directory))
    }

    /// Removes the app's bundle and nothing else. The layout is checked again first, so a
    /// directory that changed since it was found stays.
    pub fn remove(&self) -> io::Result<()> {
        if !is_bundle(&self.bundle, &self.identity, &self.account) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        remove_directory(&self.bundle)
    }
}

/// The bundle `<bundle>.app/Contents/MacOS/<executable>` names.
fn bundle_of(executable: &Path, identity: &AppIdentity, account: &Account) -> Option<PathBuf> {
    let macos = executable.parent()?;
    let contents = macos.parent()?;
    let bundle = contents.parent()?;
    (macos.file_name()? == "MacOS"
        && contents.file_name()? == "Contents"
        && is_bundle(bundle, identity, account))
    .then(|| bundle.to_path_buf())
}

fn is_bundle(bundle: &Path, identity: &AppIdentity, account: &Account) -> bool {
    bundle
        .extension()
        .is_some_and(|extension| extension == "app")
        && is_real_directory(bundle)
        && !account.protects(bundle)
        && std::fs::read_to_string(bundle.join("Contents/Info.plist"))
            .is_ok_and(|plist| bundle_identifier(&plist) == Some(identity.application_id.as_str()))
}

/// The `CFBundleIdentifier` of an XML property list.
fn bundle_identifier(plist: &str) -> Option<&str> {
    let (_, rest) = plist.split_once("<key>CFBundleIdentifier</key>")?;
    let rest = rest.trim_start().strip_prefix("<string>")?;
    let (value, _) = rest.split_once("</string>")?;
    Some(value.trim())
}

fn is_real_directory(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir())
}

fn installed_bundles(identity: &AppIdentity, account: &Account) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for directory in [&account.applications, &account.home.join("Applications")] {
        let bundle = real(directory).join(&identity.bundle);
        if is_bundle(&bundle, identity, account) && !found.contains(&bundle) {
            found.push(bundle);
        }
    }
    found
}

/// The executable of every other process this account can inspect.
fn running_executables() -> Vec<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    // SAFETY: a null buffer asks only for the number of processes.
    let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    let Ok(count) = usize::try_from(count) else {
        return Vec::new();
    };
    // Room for processes that start between the two calls.
    let mut processes = vec![0_i32; count + 64];
    let Ok(size) = i32::try_from(processes.len() * std::mem::size_of::<i32>()) else {
        return Vec::new();
    };
    // SAFETY: the buffer holds `size` bytes of process IDs.
    let listed = unsafe { libc::proc_listallpids(processes.as_mut_ptr().cast(), size) };
    let Ok(listed) = usize::try_from(listed) else {
        return Vec::new();
    };
    processes.truncate(listed.min(processes.len()));
    let this = i32::try_from(std::process::id()).unwrap_or(0);
    let mut buffer = vec![0_u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    processes
        .into_iter()
        .filter(|process| *process > 0 && *process != this)
        .filter_map(|process| {
            // SAFETY: the buffer holds PROC_PIDPATHINFO_MAXSIZE bytes.
            let length = unsafe {
                libc::proc_pidpath(process, buffer.as_mut_ptr().cast(), buffer.len() as u32)
            };
            let length = usize::try_from(length).ok().filter(|length| *length > 0)?;
            Some(PathBuf::from(std::ffi::OsStr::from_bytes(
                &buffer[..length],
            )))
        })
        .collect()
}

/// Removes a directory and everything in it, without following the symbolic links inside it. A
/// symbolic link in its place is refused.
pub fn remove_directory(path: &Path) -> io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => std::fs::remove_dir_all(path),
        Ok(_) => Err(io::ErrorKind::InvalidInput.into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
#[path = "installed_app_tests.rs"]
mod tests;
