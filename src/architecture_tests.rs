//! Structural regression gates for the shared application and UI boundary.

const TEST_MODULE: &str = "#[cfg(test)]\nmod tests {";

#[test]
fn application_directory_discovery_stays_in_its_platform_module() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let owner = root.join("platform/app_directories.rs");
    let mut files = Vec::new();
    collect_rust_sources(&root, &mut files);
    for path in files {
        if path == owner || path == root.join("architecture_tests.rs") || is_test_source(&path) {
            continue;
        }
        let source = std::fs::read_to_string(&path).unwrap();
        let production = source.split(TEST_MODULE).next().unwrap();
        for forbidden in [
            "XDG_CONFIG_HOME_ENVIRONMENT_VARIABLE",
            "XDG_DATA_HOME_ENVIRONMENT_VARIABLE",
            "XDG_STATE_HOME_ENVIRONMENT_VARIABLE",
            "XDG_CACHE_HOME_ENVIRONMENT_VARIABLE",
            "XDG_RUNTIME_DIR_ENVIRONMENT_VARIABLE",
            "Library/Application Support/spaceterm",
            "Library/Caches/spaceterm",
            "Library/Logs/spaceterm",
            "std::env::var_os(\"XDG_CONFIG_HOME\")",
            "std::env::var_os(\"XDG_DATA_HOME\")",
            "std::env::var_os(\"XDG_STATE_HOME\")",
            "std::env::var_os(\"XDG_CACHE_HOME\")",
            "std::env::var_os(\"XDG_RUNTIME_DIR\")",
            "spaceterm_directories::",
        ] {
            assert!(
                !production.contains(forbidden),
                "{} bypasses AppDirectories with {forbidden}",
                path.display()
            );
        }
    }
}

#[test]
fn appearance_policy_and_terminal_consumers_keep_their_injected_boundaries() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let groups: &[(&str, &[&str])] = &[
        (
            "src/appearance",
            &[
                "use gpui",
                "gpui::",
                "cocoa::",
                "objc::",
                "std::env::",
                "crate::ui::",
            ],
        ),
        (
            "src/settings",
            &["gpui::", "cocoa::", "objc::", "std::env::", "crate::ui::"],
        ),
        (
            "src/terminal",
            &[
                "crate::settings",
                "appearance_runtime",
                "InstalledAppearance",
                "InstalledChrome",
            ],
        ),
        (
            "crates/spaceterm-ui/src",
            &[
                "crate::appearance::Theme",
                "crate::settings",
                "spaceterm::",
                "ACTIVE_THEME",
            ],
        ),
    ];
    for (directory, forbidden) in groups {
        let mut files = Vec::new();
        collect_rust_sources(&root.join(directory), &mut files);
        for path in files {
            if is_test_source(&path) {
                continue;
            }
            let source = std::fs::read_to_string(&path).unwrap();
            for token in *forbidden {
                assert!(
                    !source.contains(token),
                    "{} crosses the appearance boundary with {token}",
                    path.display()
                );
            }
        }
    }
    let renderer = include_str!("ui/terminal_element.rs");
    for token in [
        "appearance_runtime",
        "InstalledAppearance",
        "InstalledChrome",
        "crate::settings",
    ] {
        assert!(
            !renderer.contains(token),
            "terminal rendering must receive resolved appearance, not discover {token}"
        );
    }
    for source in [include_str!("appearance.rs"), include_str!("settings.rs")] {
        for token in ["gpui::", "cocoa::", "objc::", "std::env::", "crate::ui::"] {
            assert!(
                !source.contains(token),
                "portable appearance policy imports {token}"
            );
        }
    }
}

#[test]
fn local_filesystem_policy_cannot_reintroduce_native_identity_or_host_selection() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    for name in [
        "domain/workspace_collection.rs",
        "platform/local_filesystem.rs",
        "terminal/workspace_terminal_session_factory.rs",
        "terminal/native_services/hyperlink.rs",
        "terminal/native_services/file_preview.rs",
        "terminal/native_services.rs",
        "terminal/emulator.rs",
        "ui/workspace_manager.rs",
        "ui/tab_view.rs",
        "ui/tab_manager.rs",
    ] {
        let source =
            portable_verification_source(&std::fs::read_to_string(root.join(name)).unwrap());
        let source = source.split(TEST_MODULE).next().unwrap();
        for forbidden in [
            "std::os::unix",
            "MetadataExt",
            ".dev()",
            ".ino()",
            "raw_os_error",
            "libc::",
            "AsRawFd",
            "FromRawFd",
            "OpenOptionsExt",
            "PermissionsExt",
            "unix_local_identity",
            "target_os",
        ] {
            assert!(!source.contains(forbidden), "{name} contains {forbidden}");
        }
    }
    for name in [
        "domain/workspace_collection.rs",
        "terminal/native_services/hyperlink.rs",
        "terminal/native_services/file_preview.rs",
        "terminal/workspace_terminal_session_factory.rs",
        "ui/directory_picker/local_source.rs",
        "ui/workspace_manager.rs",
    ] {
        let source = std::fs::read_to_string(root.join(name)).unwrap();
        let source = source.split(TEST_MODULE).next().unwrap();
        for forbidden in [
            "same_file::",
            "fs::metadata(",
            "fs::read_dir(",
            ".canonicalize()",
            "LocalFilesystemAuthority::new(",
        ] {
            assert!(
                !source.contains(forbidden),
                "{name} bypasses Local Filesystem Authority with {forbidden}"
            );
        }
    }
}

/// Scan complete portable surfaces, including their test bodies and test-only helpers.
#[test]
fn portable_verification_cannot_select_native_adapters_or_host_mechanics() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = vec![
        root.join("main.rs"),
        root.join("application_modules.rs"),
        root.join("app.rs"),
        root.join("command_line_tool.rs"),
        root.join("desktop_profile.rs"),
        root.join("keybindings.rs"),
        root.join("desktop_profile/default_keymap.rs"),
        root.join("terminal/conformance.rs"),
        root.join("terminal/testing.rs"),
        root.join("terminal/key_input.rs"),
        root.join("terminal/emulator.rs"),
        root.join("terminal/metadata.rs"),
        root.join("terminal/native_services/testing.rs"),
        root.join("terminal/native_services/hyperlink.rs"),
        root.join("terminal/native_services/file_preview.rs"),
        root.join("terminal/workspace_terminal_session_factory.rs"),
        root.join("terminal/session.rs"),
        root.join("platform/native_pty.rs"),
        root.join("platform/testing.rs"),
        root.join("platform/local_filesystem.rs"),
        root.join("platform/shell_integration.rs"),
        root.join("platform/shell_launch.rs"),
        root.join("platform/app_paths.rs"),
    ];
    // Discover portable module trees rather than pinning individual UI implementations.
    for directory in [
        "ui",
        "desktop_profile",
        "keybindings",
        "repository_status",
        "ssh",
        "worktrees",
        "platform/local_filesystem",
        "terminal/session",
        "terminal/native_services",
    ] {
        collect_rust_sources(&root.join(directory), &mut files);
    }
    for name in [
        "terminal/attention_runtime.rs",
        "terminal/attention_notification.rs",
        "terminal/secure_input.rs",
        "terminal/wheel_phase.rs",
        "platform/window_visibility.rs",
    ] {
        files.push(root.join(name));
    }
    // Discover every shared owner of an isolated suite so new mounts cannot escape the gate.
    let mut sources = Vec::new();
    collect_rust_sources(&root, &mut sources);
    for path in sources {
        if path == root.join("architecture_tests.rs")
            || path == root.join("platform/mod.rs")
            || is_native_suite_source(&root, &path)
        {
            continue;
        }
        let source = std::fs::read_to_string(&path).unwrap();
        if NATIVE_SUITES
            .iter()
            .any(|suite| source.contains(&format!("{suite}/")))
        {
            files.push(path);
        }
    }
    files.sort();
    files.dedup();
    for path in files {
        let source = std::fs::read_to_string(&path).unwrap();
        if matches!(
            path.file_name().and_then(|name| name.to_str()),
            Some("conformance.rs" | "testing.rs")
        ) {
            assert!(
                !NATIVE_SUITES.iter().any(|suite| source.contains(suite)),
                "{} mounts native tests in shared facilities",
                path.display()
            );
        }
        let source = portable_verification_source(&source);
        if let Some(forbidden) = native_verification_dependency(&source) {
            panic!("{} contains {forbidden}", path.display());
        }
        let production = source.split(TEST_MODULE).next().unwrap();
        if path.starts_with(root.join("ssh")) {
            for forbidden in ["std::fs::", "getpeereid"] {
                assert!(
                    !production.contains(forbidden),
                    "{} contains {forbidden}",
                    path.display()
                );
            }
        }
        if path.starts_with(root.join("terminal/native_services")) {
            let policy = source.replace("crate::platform::local_filesystem::", "");
            assert!(
                !policy.contains("crate::platform::"),
                "{} selects a platform capability",
                path.display()
            );
        }
        // Shared test bodies must supply environment and resource facts explicitly.
        let test_body = if is_test_source(&path) {
            Some(source.as_str())
        } else {
            source.split(TEST_MODULE).nth(1)
        };
        if let Some(test_body) = test_body {
            for forbidden in [
                "std::env::var",
                "std::env::current_exe",
                "ShellEnvironment::capture(",
                "CARGO_MANIFEST_DIR",
                "user_shell(",
                "local_hostname(",
            ] {
                assert!(
                    !test_body.contains(forbidden),
                    "{} tests contain {forbidden}",
                    path.display()
                );
            }
        }
    }
}

fn collect_rust_sources(directory: &std::path::Path, files: &mut Vec<std::path::PathBuf>) {
    for entry in std::fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            collect_rust_sources(&path, files);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            files.push(path);
        }
    }
}

fn is_test_source(path: &std::path::Path) -> bool {
    path.file_stem()
        .and_then(|stem| stem.to_str())
        .is_some_and(|stem| stem == "tests" || stem.ends_with("_tests"))
        || path.components().any(|part| part.as_os_str() == "tests")
}

/// The isolated Adapter suites a shared owner can mount.
const NATIVE_SUITES: [&str; 2] = ["macos_adapter_tests", "unix_adapter_tests"];

fn is_native_suite_source(root: &std::path::Path, path: &std::path::Path) -> bool {
    NATIVE_SUITES
        .iter()
        .any(|suite| path.starts_with(root.join("platform").join(suite)))
}

pub(crate) fn portable_verification_source(source: &str) -> String {
    let lines: Vec<_> = source.lines().collect();
    let mut portable = Vec::new();
    let mut index = 0;
    while index < lines.len() {
        let mounted = source_attribute(&lines, index).and_then(|(attribute, length)| {
            if ![
                "#[cfg(all(test,feature=\"native-tests\"))]",
                "#[cfg(all(test,feature=\"desktop\",feature=\"native-tests\"))]",
            ]
            .contains(&attribute.as_str())
            {
                return None;
            }
            let end = index + length;
            NATIVE_SUITES
                .into_iter()
                .find_map(|suite| native_suite_mount(&lines[end..], suite))
                .map(|mount| length + mount)
        });
        if let Some(length) = mounted {
            index += length;
        } else {
            portable.push(lines[index]);
            index += 1;
        }
    }
    portable.join("\n")
}

/// The length of the `suite` mount `lines` starts with.
fn native_suite_mount(lines: &[&str], suite: &str) -> Option<usize> {
    let line = |index: usize| lines.get(index).map_or("", |line| line.trim());
    if native_suite_declaration(line(0), "#[path = \"", "\"]", suite)
        && [format!("mod {suite};"), format!("pub(crate) mod {suite};")]
            .iter()
            .any(|declaration| line(1) == declaration)
    {
        Some(2)
    } else if line(0) == format!("mod {suite} {{")
        && native_suite_declaration(line(1), "include!(\"", "\");", suite)
        && line(2) == "}"
    {
        Some(3)
    } else {
        None
    }
}

/// Read a complete source attribute without depending on rustfmt's line wrapping. Consumers
/// still accept only the exact approved attributes; others leave the source intact.
fn source_attribute(lines: &[&str], index: usize) -> Option<(String, usize)> {
    let first = lines.get(index)?.trim();
    if !first.starts_with("#[") {
        return None;
    }
    let length = lines[index..]
        .iter()
        .position(|line| line.trim_end().ends_with(']'))?
        + 1;
    let compact = lines[index..index + length]
        .concat()
        .chars()
        .filter(|character| !character.is_whitespace())
        .collect::<String>()
        .replace(",)", ")");
    Some((compact, length))
}

fn native_suite_declaration(line: &str, prefix: &str, suffix: &str, suite: &str) -> bool {
    let Some(path) = line
        .strip_prefix(prefix)
        .and_then(|value| value.strip_suffix(suffix))
    else {
        return false;
    };
    let Some((directory, file)) = path.split_once(&format!("{suite}/")) else {
        return false;
    };
    matches!(
        directory,
        "" | "../" | "platform/" | "../platform/" | "../../platform/"
    ) && file.ends_with(".rs")
        && file
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.'))
}

fn native_verification_dependency(source: &str) -> Option<&'static str> {
    // These enum values are supplied desktop policy facts, not Adapter selection.
    let source = source
        .replace("ModalKeybindingProfile::MacOs", "ExplicitModalProfile")
        .replace("MenuKeybindingProfile::MacOs", "ExplicitMenuProfile")
        .replace(
            "CommandPaletteKeybindingProfile::MacOs",
            "ExplicitCommandPaletteProfile",
        )
        .replace(
            "ComboBoxKeybindingProfile::MacOs",
            "ExplicitComboBoxProfile",
        )
        .replace("TextInputKeybindingProfile::MacOs", "ExplicitTextProfile")
        // Remote server facts and their display names select no client adapter.
        .replace("Platform::MacosArm64", "ExplicitUpdatePlatform")
        .replace("Platform::LinuxX86_64", "ExplicitUpdatePlatform")
        .replace("SetupRefusal::ArmLinux", "ExplicitSetupRefusal")
        .replace("SetupRefusal::MacosTooOld", "ExplicitSetupRefusal")
        .replace("runs Linux on ARM", "runs a Remote Operating System on ARM")
        .replace("\"Linux\"", "\"Remote Operating System\"");
    let compact: String = source
        .chars()
        .filter(|character| !character.is_whitespace())
        .collect();
    [
        "macos_",
        "Macos",
        "MacOs",
        "MacOS",
        "linux_",
        "Linux",
        "platform::unix_",
        "std::os::unix",
        "std::os::linux",
        "libc::",
        "launch_host::",
        "current_exe()",
        "user_shell()",
        "UnixListener",
        "UnixStream",
        "PermissionsExt",
        "MetadataExt",
        "raw_os_error",
        "CommandExt",
        "AsRawFd",
        "FromRawFd",
        "std::process::Command",
        "std::process::{Command",
        "std::process::{Child",
        "std::process::Child",
        "target_os",
        "cocoa::",
        "objc::",
        "extern\"C\"",
        "/usr/bin/ssh",
        "/opt/homebrew/",
    ]
    .into_iter()
    .find(|forbidden| compact.contains(forbidden))
}

#[test]
fn portable_verification_guard_rejects_native_dependencies_and_allows_suite_wiring() {
    for source in [
        "use crate::platform::macos_pty::MacosNativePtyAdapterFactory;",
        "use std :: os :: unix :: fs::PermissionsExt;",
        "unsafe { libc :: kill(1, 0) };",
        "let shell = user_shell();",
        "let resources = crate::platform::launch_host::resource_root();",
        "std::process::Command::new(\"/bin/zsh\");",
        "std::env::current_exe();",
        "#[path = \"../platform/macos_adapter_tests/session.rs\"]\nmod native_evidence;",
        "mod native_evidence {\ninclude!(\"../platform/macos_adapter_tests/session.rs\");\n}",
        "include!(\"../platform/macos_adapter_tests/session.rs\"); use libc::kill;",
        "use crate::platform::linux_pty::LinuxPtyHost;",
        "use crate::platform::LinuxAdapter;",
        "use crate::platform::unix_pty::UnixNativePtyAdapterFactory;",
        "use std::os::linux::fs::MetadataExt;",
        "#[cfg(all(test, feature = \"native-tests\"))]\n#[path = \"../platform/macos_adapter_tests/session.rs\"]\nmod unix_adapter_tests;",
        "#[cfg(all(test, target_os = \"macos\", feature = \"native-tests\"))]\n#[path = \"../platform/macos_adapter_tests/session.rs\"]\nmod macos_adapter_tests;",
        "#[cfg_attr(target_os = \"macos\", allow(dead_code, reason = \"host\"))]\nstruct Host;",
    ] {
        assert!(
            native_verification_dependency(&portable_verification_source(source)).is_some(),
            "accepted {source}"
        );
    }
    for wiring in [
        "#[cfg(all(\n    test,\n    feature = \"native-tests\",\n))]\n#[path = \"../platform/unix_adapter_tests/session.rs\"]\nmod unix_adapter_tests;",
        "#[cfg(all(test, feature = \"native-tests\"))]\n#[path = \"../platform/macos_adapter_tests/session.rs\"]\nmod macos_adapter_tests;",
        "#[cfg(all(test, feature = \"native-tests\"))]\nmod macos_adapter_tests {\ninclude!(\"platform/macos_adapter_tests/traffic_lights.rs\");\n}",
        "#[cfg(all(test, feature = \"native-tests\"))]\nmod unix_adapter_tests {\ninclude!(\"../platform/unix_adapter_tests/session.rs\");\n}",
        "let platform = Platform::MacosArm64;",
        "let platform = Platform::LinuxX86_64;",
        r#"let facts = json!({"operating_system": "Linux"});"#,
        r#"match remote_os { "linux" => "Linux", _ => "Unknown" }"#,
        "let refusal = SetupRefusal::ArmLinux;",
        "let refusal = SetupRefusal::MacosTooOld { found: None };",
        r#"let sentence = format!("{n} runs Linux on ARM.");"#,
    ] {
        assert!(
            native_verification_dependency(&portable_verification_source(wiring)).is_none(),
            "rejected {wiring}"
        );
    }
    for wiring in [
        "#[cfg(test)]\n#[path = \"../platform/macos_adapter_tests/session.rs\"]\nmod macos_adapter_tests;",
        "#[cfg(feature = \"native-tests\")]\nmod macos_adapter_tests {\ninclude!(\"../platform/macos_adapter_tests/session.rs\");\n}",
        "#[cfg(any(test, feature = \"native-tests\"))]\nmod macos_adapter_tests {\ninclude!(\"../platform/macos_adapter_tests/session.rs\");\n}",
    ] {
        assert!(native_verification_dependency(&portable_verification_source(wiring)).is_some());
    }
}

#[test]
fn every_native_suite_mount_requires_test_and_feature_gates() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    collect_rust_sources(&root, &mut files);
    for path in files {
        if path == root.join("architecture_tests.rs") || is_native_suite_source(&root, &path) {
            continue;
        }
        let source = std::fs::read_to_string(&path).unwrap();
        let portable = portable_verification_source(&source);
        for suite in NATIVE_SUITES {
            let mount = format!("{suite}/");
            assert!(
                !source.contains(&mount) || !portable.contains(&mount),
                "{} mounts native evidence without the complete gate",
                path.display()
            );
        }
    }
}

/// `source` without the top-level function that `signature` starts, through its closing brace.
fn without_function(source: &str, signature: &str) -> String {
    let start = source
        .find(signature)
        .unwrap_or_else(|| panic!("{signature} is missing"));
    let end = start
        + source[start..]
            .find("\n}\n")
            .unwrap_or_else(|| panic!("{signature} has no closing brace"))
        + 3;
    format!("{}{}", &source[..start], &source[end..])
}

fn workspace_presentation_violation(source: &str) -> Option<&'static str> {
    let source = source
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    [
        "⌘",
        "⇧",
        "⌥",
        "⌃",
        "cmd-",
        "Command-Period",
        "Finder",
        "Quick Look",
        "this Mac",
        "macOS",
        "Ctrl+",
        "Linux",
        "Menlo",
        ".SystemUIFont",
    ]
    .into_iter()
    .find(|forbidden| source.contains(forbidden))
}

#[test]
fn workspace_ui_and_failure_presentation_contain_no_host_shortcuts_or_wording() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    collect_rust_sources(&root.join("ui"), &mut files);
    files.push(root.join("terminal/failure.rs"));
    files.push(root.join("appearance/resolution.rs"));
    files.push(root.join("../crates/spaceterm-ui/src/appearance.rs"));
    for path in files {
        if is_test_source(&path) {
            continue;
        }
        let source = std::fs::read_to_string(&path).unwrap();
        let production = source.split(TEST_MODULE).next().unwrap();
        // Server cards and Add Machine's refusals name the remote operating system
        // independently of the client's host.
        let production = if path == root.join("ui/settings_window/machine_card.rs") {
            production
                .replace("\"macOS\"", "\"\"")
                .replace("\"Linux\"", "\"\"")
        } else if path == root.join("ui/ssh_setup.rs") {
            without_function(production, "fn refusal_sentence(")
        } else {
            production.to_owned()
        };
        if let Some(forbidden) = workspace_presentation_violation(&production) {
            panic!("{} contains host presentation {forbidden}", path.display());
        }
    }

    let reusable =
        std::fs::read_to_string(root.join("../crates/spaceterm-ui/src/command_palette.rs"))
            .unwrap();
    let production = reusable.split(TEST_MODULE).next().unwrap();
    let profile_start = production
        .find("/// A platform-selected complete Command Palette keybinding set")
        .unwrap();
    let portable_start = production.find("pub(crate) fn init").unwrap();
    let portable = format!(
        "{}{}",
        &production[..profile_start],
        &production[portable_start..]
    );
    if let Some(forbidden) = workspace_presentation_violation(&portable) {
        panic!("reusable Command Palette contains host presentation {forbidden}");
    }
}

#[test]
fn local_interaction_policy_cannot_discover_the_host_or_embed_desktop_branding() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    for name in [
        "local_path.rs",
        "directory_selection.rs",
        "platform/local_filesystem.rs",
        "platform/shell_integration.rs",
        "platform/shell_launch.rs",
        "ssh/startup_environment.rs",
        "terminal/metadata.rs",
        "terminal/emulator.rs",
        "terminal/native_services.rs",
        "terminal/native_services/file_insertion.rs",
        "terminal/native_services/hyperlink.rs",
        "terminal/native_services/file_preview.rs",
        "ui/terminal_context_menu.rs",
    ] {
        let source = std::fs::read_to_string(root.join(name)).unwrap();
        let source = portable_verification_source(&source);
        for forbidden in [
            "std::env::var",
            "std::env::current_exe",
            "std::env::current_dir",
            "env::split_paths",
            "env::join_paths",
            "target_os",
            "Finder",
            "finder",
            "QuickLook",
            "Quick Look",
            "quick_look",
        ] {
            assert!(!source.contains(forbidden), "{name} contains {forbidden}");
        }
    }
    for name in [
        "platform/shell_integration.rs",
        "platform/shell_launch.rs",
        "ssh/startup_environment.rs",
    ] {
        let source = std::fs::read_to_string(root.join(name)).unwrap();
        let production = source.split(TEST_MODULE).next().unwrap();
        // Test-only launch construction precedes the test module and supplies a fixture path.
        for forbidden in [
            "/usr/bin",
            "/usr/local",
            "/usr/share",
            "/bin/zsh",
            "/bin/bash",
        ] {
            assert!(
                !production.contains(forbidden),
                "{name} contains fixed host path {forbidden}"
            );
        }
    }
    for name in [
        "terminal/metadata.rs",
        "terminal/emulator.rs",
        "ui/terminal_pane.rs",
    ] {
        let source = std::fs::read_to_string(root.join(name)).unwrap();
        assert!(
            !source.contains(".is_absolute()"),
            "{name} uses ambient path semantics"
        );
    }
    let pasteboard = std::fs::read_to_string(root.join("platform/macos_pasteboard.rs")).unwrap();
    let production = pasteboard
        .split("#[cfg(all(test, feature = \"native-tests\"))]")
        .next()
        .unwrap();
    assert!(!production.contains("LocalPathSemantics::Posix"));
}

#[test]
fn native_sources_do_not_fabricate_main_thread_authority() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    for directory in ["src", "crates", "tests"] {
        collect_rust_sources(&root.join(directory), &mut files);
    }
    let forbidden = ["MainThreadMarker::new", "_unchecked"].concat();
    for path in files {
        let source = std::fs::read_to_string(&path).unwrap();
        assert!(
            !source.contains(&forbidden),
            "{} fabricates main-thread authority",
            path.display()
        );
    }
}

#[test]
fn main_thread_runner_lists_every_native_platform_fixture() {
    // The runner has no test attribute discovery, so an unlisted fixture would never run.
    let platform = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/platform");
    let runner = std::fs::read_to_string(platform.join("native_main_thread_tests.rs")).unwrap();
    let runner: String = runner.split_whitespace().collect();
    let mut files = Vec::new();
    collect_rust_sources(&platform, &mut files);
    let mut fixture_count = 0;
    for path in files {
        let module = path.file_stem().unwrap().to_str().unwrap();
        // The runner owns the AppKit main thread.
        if !module.starts_with("macos_") {
            continue;
        }
        let source = std::fs::read_to_string(&path).unwrap();
        let Some((_, fixtures)) =
            source.split_once("#[cfg(all(test, feature = \"native-tests\"))]")
        else {
            continue;
        };
        for line in fixtures.lines() {
            let Some(name) = line
                .trim_start()
                .strip_prefix("pub(in crate::platform) fn ")
                .and_then(|rest| rest.split(['(', '<']).next())
            else {
                continue;
            };
            fixture_count += 1;
            assert!(
                runner.contains(&format!("{module}::tests::{name})")),
                "{module}::tests::{name} is not run by native_main_thread_tests.rs"
            );
        }
    }
    assert!(
        fixture_count > 0,
        "no native main-thread fixtures were found"
    );
}
