//! Which applications this process may control, from macOS 27.3.
//!
//! macOS offers no list of them. It answers for one bundle identifier at a time, and says yes only
//! for an application it allows at any time: one it asks about first reads like one the person
//! never chose. So this asks about each installed application.
use std::collections::HashSet;
use std::path::{Path, PathBuf};

use objc2::rc::autoreleasepool;
use objc2_foundation::{NSBundle, NSFileManager, NSHomeDirectory, NSString};

use super::macos::{CFTypeRef, accessibility_check};
use super::{AccessibilityScope, AllowedApp};

/// The directories that hold installed applications, and how many levels of folders below each may
/// hold more. Finder and other system applications lie in CoreServices.
const DIRECTORIES: [(&str, usize); 3] = [
    ("/Applications", 2),
    ("/System/Applications", 2),
    ("/System/Library/CoreServices", 1),
];
/// The most applications asked about. A Mac holds a few hundred, and 200 take a quarter second.
const MAX_CANDIDATES: usize = 2000;
/// The most allowed applications reported, and the bytes their fields may take together, so a
/// report stays well inside a lane frame.
const MAX_ALLOWED: usize = 256;
const MAX_ALLOWED_BYTES: usize = 32 * 1024;

/// The constants macOS 27.3 added, looked up at run time because earlier systems and SDKs lack
/// them.
struct TargetCheck {
    option: CFTypeRef,
    every_application: CFTypeRef,
}

impl TargetCheck {
    fn load() -> Option<Self> {
        let constant = |name: &std::ffi::CStr| {
            // SAFETY: The name is NUL-terminated. ApplicationServices is linked, and each symbol
            // is an immutable CFStringRef it exports for the life of the process.
            unsafe {
                let symbol = libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()).cast::<CFTypeRef>();
                (!symbol.is_null())
                    .then(|| *symbol)
                    .filter(|value| !value.is_null())
            }
        };
        Some(Self {
            option: constant(c"kAXTrustedCheckOptionTargetBundleIdentifier")?,
            every_application: constant(c"kAXTrustedCheckTargetAllApplications")?,
        })
    }

    fn reaches(&self, target: CFTypeRef) -> bool {
        // SAFETY: Both are live Core Foundation strings for the call.
        unsafe { accessibility_check(self.option, target) }.unwrap_or(false)
    }
}

/// Reads this process's own scope, which a person has granted for at least one application. When
/// macOS cannot say, it reads as the smaller one, so nothing claims access the person never gave.
/// Only `apps` lists the applications, because that asks about each installed one.
pub(super) fn in_process_scope(apps: bool) -> AccessibilityScope {
    let Some(check) = TargetCheck::load() else {
        return AccessibilityScope::ChosenApps {
            always: apps.then(Vec::new),
        };
    };
    if check.reaches(check.every_application) {
        return AccessibilityScope::AllApps;
    }
    AccessibilityScope::ChosenApps {
        always: apps.then(|| {
            allowed(installed(), |identifier| {
                let identifier = NSString::from_str(identifier);
                check.reaches((&raw const *identifier).cast())
            })
        }),
    }
}

/// The applications among `candidates` that `reaches` accepts, each identifier once.
fn allowed(
    candidates: impl IntoIterator<Item = PathBuf>,
    reaches: impl Fn(&str) -> bool,
) -> Vec<AllowedApp> {
    let mut asked = HashSet::new();
    let mut bytes = 0;
    let mut allowed = Vec::new();
    for path in candidates {
        let app = autoreleasepool(|_| {
            let identifier = bundle_identifier(&path)?;
            (asked.insert(identifier.clone()) && reaches(&identifier)).then(|| AllowedApp {
                name: display_name(&path),
                identifier,
                path,
            })
        });
        let Some(app) = app else { continue };
        bytes += app.identifier.len() + app.name.len() + app.path.as_os_str().len();
        if allowed.len() == MAX_ALLOWED || bytes > MAX_ALLOWED_BYTES {
            break;
        }
        allowed.push(app);
    }
    allowed
}

fn installed() -> Vec<PathBuf> {
    let own = PathBuf::from(NSHomeDirectory().to_string()).join("Applications");
    let mut found = Vec::new();
    collect(&own, 2, &mut found);
    for (directory, depth) in DIRECTORIES {
        collect(Path::new(directory), depth, &mut found);
    }
    found
}

/// Adds the application bundles in `directory` and up to `depth` levels of folders below it. It
/// never looks inside a bundle or follows a linked folder.
fn collect(directory: &Path, depth: usize, found: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        if found.len() == MAX_CANDIDATES {
            return;
        }
        let path = entry.path();
        if path.extension().is_some_and(|extension| extension == "app") {
            found.push(path);
        } else if depth > 0 && entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            collect(&path, depth - 1, found);
        }
    }
}

fn bundle_identifier(path: &Path) -> Option<String> {
    let bundle = NSBundle::bundleWithPath(&NSString::from_str(path.to_str()?))?;
    Some(bundle.bundleIdentifier()?.to_string())
}

/// The application's name as Finder shows it, without the extension a person may have turned on.
fn display_name(path: &Path) -> String {
    let name = NSFileManager::defaultManager()
        .displayNameAtPath(&NSString::from_str(&path.to_string_lossy()))
        .to_string();
    name.strip_suffix(".app").unwrap_or(&name).to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Finder is an installed application outside the Applications folders, and each application
    /// is asked about once however many copies exist.
    #[test]
    fn installed_applications_are_asked_about_once_and_named() {
        let finder = PathBuf::from("/System/Library/CoreServices/Finder.app");
        let candidates = installed();
        assert!(candidates.contains(&finder));

        let asked = std::cell::RefCell::new(Vec::new());
        let found = allowed(
            [finder.clone(), finder.clone(), "/nonexistent.app".into()],
            |identifier| {
                asked.borrow_mut().push(identifier.to_owned());
                true
            },
        );
        assert_eq!(*asked.borrow(), ["com.apple.finder"]);
        assert_eq!(
            found,
            [AllowedApp {
                identifier: "com.apple.finder".into(),
                name: "Finder".into(),
                path: finder,
            }]
        );
        assert!(allowed(candidates, |_| false).is_empty());
    }
}
