//! The installed app's discovery and removal on a real file system, including the layouts whose
//! removal would delete the account's own directories.
use std::os::unix::fs::symlink;
use std::path::Path;

use super::*;

const ID: &str = "com.peblon.spaceterm";

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "spaceterm-installed-app-{}-{:x}",
            std::process::id(),
            rand_suffix()
        ));
        std::fs::create_dir_all(&path).unwrap();
        Self(std::fs::canonicalize(&path).unwrap())
    }

    /// An account whose home is `<scratch>/home`, with SpaceTerm Core's data root in place.
    fn account(&self) -> Account {
        self.account_at(self.0.join("home"))
    }

    fn account_at(&self, home: PathBuf) -> Account {
        let core_data = home.join(".local/share/spaceterm/core");
        std::fs::create_dir_all(&core_data).unwrap();
        touch(&core_data.join("data"));
        std::fs::create_dir_all(self.0.join("Applications")).unwrap();
        Account {
            data_home: home.join(".local/share"),
            home,
            core_data,
            applications: self.0.join("Applications"),
        }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn rand_suffix() -> u64 {
    use std::hash::{BuildHasher, RandomState};
    RandomState::new().hash_one(std::time::SystemTime::now())
}

fn touch(path: &Path) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, b"").unwrap();
}

fn release() -> AppIdentity {
    AppIdentity::for_identity("spaceterm")
}

fn write_plist(bundle: &Path, id: &str) {
    touch(&bundle.join("Contents/MacOS/SpaceTerm"));
    std::fs::write(
        bundle.join("Contents/Info.plist"),
        format!(
            "<?xml version=\"1.0\"?>\n<plist version=\"1.0\">\n<dict>\n\t<key>CFBundleIdentifier</key>\n\t<string>{id}</string>\n</dict>\n</plist>\n"
        ),
    )
    .unwrap();
}

#[cfg(feature = "desktop")]
#[test]
fn identity_names_follow_the_build_identity() {
    let preflight = AppIdentity::for_identity("spaceterm-preflight");
    assert_eq!(preflight.application_id(), "com.peblon.spaceterm-preflight");
    assert_eq!(preflight.bundle, "SpaceTerm Preflight.app");
    assert_eq!(release().bundle, "SpaceTerm.app");
    for identity in crate::application_identity::testing::all() {
        assert_eq!(
            AppIdentity::for_identity(identity.directory_name()).application_id(),
            identity.application_id()
        );
    }
}

#[test]
fn an_app_bundle_is_found_from_its_executable_and_removed_whole() {
    let scratch = Scratch::new();
    let account = scratch.account();
    let bundle = scratch.0.join("Applications/SpaceTerm.app");
    write_plist(&bundle, ID);
    touch(&bundle.join("Contents/Resources/icon.icns"));

    let location = bundle_of(
        &bundle.join("Contents/MacOS/SpaceTerm"),
        &release(),
        &account,
    );
    assert_eq!(location, Some(bundle.clone()));
    assert_eq!(
        installed_bundles(&release(), &account),
        vec![bundle.clone()]
    );
    InstalledApp::new(location.unwrap(), &release(), &account)
        .remove()
        .unwrap();

    assert!(!bundle.exists());
    assert!(scratch.0.join("Applications").is_dir());
    assert_eq!(
        bundle_of(
            &scratch.0.join("target/debug/spaceterm"),
            &release(),
            &account
        ),
        None
    );
}

#[test]
fn a_bundle_of_another_identity_or_without_a_bundle_identifier_is_not_found() {
    let scratch = Scratch::new();
    let account = scratch.account();
    let preflight = scratch.0.join("Applications/SpaceTerm.app");
    write_plist(&preflight, "com.peblon.spaceterm-preflight");
    let bare = account.home.join("Applications/SpaceTerm.app");
    touch(&bare.join("Contents/MacOS/SpaceTerm"));

    for bundle in [&preflight, &bare] {
        let executable = bundle.join("Contents/MacOS/SpaceTerm");
        assert_eq!(bundle_of(&executable, &release(), &account), None);
    }
    assert!(installed_bundles(&release(), &account).is_empty());
}

/// A home directory that ends in `.app` holds `Contents/MacOS` and an `Info.plist` that names
/// SpaceTerm, and still stays.
#[test]
fn a_bundle_that_is_the_home_directory_stays() {
    let scratch = Scratch::new();
    let home = scratch.0.join("SpaceTerm.app");
    let account = scratch.account_at(home.clone());
    write_plist(&home, ID);

    let executable = home.join("Contents/MacOS/SpaceTerm");
    assert_eq!(bundle_of(&executable, &release(), &account), None);
    assert!(
        InstalledApp::new(home.clone(), &release(), &account)
            .remove()
            .is_err()
    );
    assert!(executable.exists());
    assert!(account.core_data.join("data").exists());
}

#[test]
fn a_symbolic_link_in_place_of_the_bundle_is_refused() {
    let scratch = Scratch::new();
    let account = scratch.account();
    let target = scratch.0.join("elsewhere/SpaceTerm.app");
    write_plist(&target, ID);
    let bundle = scratch.0.join("Applications/SpaceTerm.app");
    symlink(&target, &bundle).unwrap();

    assert!(installed_bundles(&release(), &account).is_empty());
    assert!(
        InstalledApp::new(bundle, &release(), &account)
            .remove()
            .is_err()
    );
    assert!(target.join("Contents/Info.plist").exists());
}

/// Removal deletes the links inside the bundle, never what they point at.
#[test]
fn symbolic_links_inside_the_bundle_are_removed_without_their_targets() {
    let scratch = Scratch::new();
    let account = scratch.account();
    let bundle = scratch.0.join("Applications/SpaceTerm.app");
    write_plist(&bundle, ID);
    touch(&account.home.join("Documents/kept"));
    symlink(account.home.join("Documents"), bundle.join("documents")).unwrap();
    symlink(&account.home, bundle.join("home")).unwrap();

    InstalledApp::new(bundle.clone(), &release(), &account)
        .remove()
        .unwrap();

    assert!(!bundle.exists());
    assert!(account.home.join("Documents/kept").exists());
    assert!(account.core_data.join("data").exists());
}

/// A fixture program that runs until dropped.
struct Running(std::process::Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Builds a program at `executable` that waits until it is killed, then runs it and returns once
/// the process list shows it. `spawn` can return before the child has executed the program.
fn run_as(executable: &Path) -> Running {
    use std::io::Write;

    std::fs::create_dir_all(executable.parent().unwrap()).unwrap();
    let _ = std::fs::remove_file(executable);
    let mut compiler = std::process::Command::new("cc")
        .args(["-x", "c", "-", "-o"])
        .arg(executable)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .expect("the C compiler builds the waiting fixture");
    compiler
        .stdin
        .take()
        .unwrap()
        .write_all(b"#include <unistd.h>\nint main(void) { for (;;) pause(); }\n")
        .unwrap();
    assert!(
        compiler.wait().unwrap().success(),
        "the fixture did not build"
    );
    let running = Running(spawn(executable));
    let executable = std::fs::canonicalize(executable).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !super::running_executables().contains(&executable) {
        assert!(
            std::time::Instant::now() < deadline,
            "the fixture never ran"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    running
}

fn spawn(executable: &Path) -> std::process::Child {
    // Another test's fork can briefly hold the fresh program open for writing.
    for _ in 0..50 {
        match std::process::Command::new(executable).spawn() {
            Err(error) if error.raw_os_error() == Some(libc::ETXTBSY) => {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            result => return result.unwrap(),
        }
    }
    panic!("the fixture stayed busy");
}

#[test]
fn a_bundle_runs_while_its_executable_does() {
    let scratch = Scratch::new();
    let account = scratch.account();
    let bundle = scratch.0.join("Applications/SpaceTerm.app");
    write_plist(&bundle, ID);
    let app = InstalledApp::new(bundle.clone(), &release(), &account);
    assert!(!app.is_running());

    let child = run_as(&bundle.join("Contents/MacOS/SpaceTerm"));
    assert!(app.is_running());
    drop(child);
    assert!(!app.is_running());

    let elsewhere = run_as(
        &scratch
            .0
            .join("Other/SpaceTerm.app/Contents/MacOS/SpaceTerm"),
    );
    assert!(!app.is_running());
    drop(elsewhere);
}
