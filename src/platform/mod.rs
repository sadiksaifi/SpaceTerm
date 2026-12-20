#[cfg_attr(
    not(feature = "desktop"),
    allow(
        dead_code,
        unused_imports,
        reason = "desktop composition owns this host capability"
    )
)]
pub(crate) mod app_directories;
#[cfg_attr(
    not(feature = "desktop"),
    allow(
        dead_code,
        unused_imports,
        reason = "desktop composition owns this host capability"
    )
)]
pub(crate) mod app_paths;
#[cfg(feature = "desktop")]
pub(crate) mod appearance;
#[cfg(feature = "desktop")]
pub(crate) mod application_activity;
#[cfg(feature = "desktop")]
pub(crate) mod application_menu;
#[cfg(any(target_os = "macos", test))]
#[cfg(feature = "desktop")]
pub(crate) mod application_menu_model;
#[cfg(feature = "desktop")]
pub(crate) mod application_quit;
#[cfg(feature = "desktop")]
pub(crate) mod capture_access;
#[cfg(feature = "desktop")]
pub(crate) mod desktop_events;
#[cfg(feature = "desktop")]
pub(crate) mod display_refresh;
#[cfg(feature = "desktop")]
pub(crate) mod https_transport;
#[cfg(feature = "desktop")]
pub(crate) mod keyboard_layout;
#[cfg(target_os = "macos")]
pub(crate) mod kqueue_watch;
#[cfg(target_os = "macos")]
#[cfg(feature = "desktop")]
mod macos_appearance;
#[cfg(target_os = "macos")]
#[cfg(feature = "desktop")]
#[cfg_attr(
    all(not(spaceterm_sparkle), not(test)),
    expect(dead_code, reason = "only the Sparkle adapter observes the clock")
)]
pub(crate) mod macos_clock_changes;
#[cfg(target_os = "macos")]
#[cfg(feature = "desktop")]
mod macos_keyboard_layout;
#[cfg(target_os = "macos")]
#[cfg(feature = "desktop")]
mod macos_launch_alerts;
#[cfg(target_os = "macos")]
#[cfg(feature = "desktop")]
pub(crate) mod macos_presence;
#[cfg(target_os = "macos")]
#[cfg(feature = "desktop")]
mod macos_quick_look_window;
#[cfg(target_os = "macos")]
#[cfg(feature = "desktop")]
mod macos_text_input_focus;
#[cfg(target_os = "macos")]
#[cfg(feature = "desktop")]
pub(crate) mod macos_updates;
#[cfg(feature = "desktop")]
pub(crate) mod notification_access;
#[cfg_attr(
    not(feature = "desktop"),
    allow(
        dead_code,
        unused_imports,
        reason = "desktop composition owns this host capability"
    )
)]
pub(crate) mod permission_access;
#[cfg(feature = "desktop")]
pub(crate) mod quit_policy;
/// A Linux server's Git facts watch, through `notify`.
#[cfg(target_os = "linux")]
pub(crate) mod repository_watch;
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) mod unix_desktop_channel;
#[cfg(all(unix, feature = "desktop"))]
pub(crate) mod unix_quit_signal;

/// Whether the operating system opened SpaceTerm at login rather than the person opening it.
/// Only macOS reports how it opened an application, so this is always false on Linux.
#[cfg(feature = "desktop")]
pub(crate) fn launched_at_login() -> bool {
    #[cfg(target_os = "macos")]
    {
        macos_application::launched_at_login()
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

/// Identifies a directory for watch replacement only. A watch follows the original
/// directory even after another one takes its path.
#[derive(PartialEq, Eq)]
pub(crate) struct WatchedDirectoryId(u64, u64);

pub(crate) fn watched_directory_id(path: &std::path::Path) -> Option<WatchedDirectoryId> {
    use std::os::unix::fs::MetadataExt;
    let metadata = path.metadata().ok()?;
    metadata
        .is_dir()
        .then(|| WatchedDirectoryId(metadata.dev(), metadata.ino()))
}

/// The watch sets a server's Git facts reader uses: kqueue on macOS, which needs no FSEvents, and
/// inotify through `notify` on Linux.
pub(crate) fn core_watch_sets() -> std::sync::Arc<dyn crate::repository_status::WatchSets> {
    #[cfg(target_os = "macos")]
    return std::sync::Arc::new(kqueue_watch::KqueueWatchSets);
    #[cfg(target_os = "linux")]
    std::sync::Arc::new(repository_watch::NotifyRepositoryWatcher::new())
}
#[cfg(feature = "desktop")]
mod account_launcher_files;
#[cfg(target_os = "linux")]
#[cfg(feature = "desktop")]
mod linux_file_viewer;
#[cfg(target_os = "macos")]
#[cfg(feature = "desktop")]
mod macos_file_viewer;
#[cfg_attr(
    not(feature = "desktop"),
    allow(
        dead_code,
        unused_imports,
        reason = "desktop composition owns this host capability"
    )
)]
pub(crate) mod secure_filesystem;
#[cfg(feature = "desktop")]
pub(crate) mod selected_file;
#[cfg(feature = "desktop")]
pub(crate) mod settings_file;
#[cfg(feature = "desktop")]
pub(crate) mod setup_guide_host;
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[cfg(feature = "desktop")]
mod unix_selected_file;
#[cfg(feature = "desktop")]
pub(crate) mod window_chrome;
#[cfg(feature = "desktop")]
pub(crate) mod window_frame;
#[cfg(feature = "desktop")]
pub(crate) mod window_visibility;

#[cfg_attr(
    not(target_os = "linux"),
    allow(
        dead_code,
        reason = "selected by Linux composition and portable accessibility tests"
    )
)]
#[cfg(feature = "desktop")]
pub(crate) mod accesskit_terminal_accessibility;
pub(crate) mod local_filesystem;
pub(crate) mod native_pty;
#[cfg(feature = "desktop")]
pub(crate) mod terminal_accessibility;

#[cfg(all(target_os = "macos", not(test)))]
#[cfg(feature = "desktop")]
mod macos_attention;
#[cfg(all(target_os = "macos", test))]
#[cfg(feature = "desktop")]
pub(crate) mod macos_attention;

#[cfg(all(target_os = "macos", not(test)))]
#[cfg(feature = "desktop")]
mod macos_application;
#[cfg(all(target_os = "macos", test))]
#[cfg(feature = "desktop")]
pub(crate) mod macos_application;

#[cfg(all(target_os = "macos", not(test)))]
#[cfg(feature = "desktop")]
mod macos_application_menu;
#[cfg(all(target_os = "macos", test))]
#[cfg(feature = "desktop")]
pub(crate) mod macos_application_menu;

#[cfg(target_os = "macos")]
#[cfg(feature = "desktop")]
mod macos_alert;

#[cfg(all(target_os = "macos", not(test)))]
#[cfg(feature = "desktop")]
mod macos_application_quit;
#[cfg(all(target_os = "macos", test))]
#[cfg(feature = "desktop")]
pub(crate) mod macos_application_quit;

#[cfg(target_os = "macos")]
#[cfg(feature = "desktop")]
mod macos_setup_guide_host;

#[cfg(all(target_os = "macos", not(test)))]
#[cfg(feature = "desktop")]
mod macos_accessibility;
#[cfg(all(target_os = "macos", test))]
#[cfg(feature = "desktop")]
pub(crate) mod macos_accessibility;

#[cfg(all(target_os = "macos", not(test)))]
#[cfg(feature = "desktop")]
mod macos_keyboard;
#[cfg(all(target_os = "macos", test))]
#[cfg(feature = "desktop")]
pub(crate) mod macos_keyboard;

#[cfg(all(target_os = "macos", not(test)))]
#[cfg(feature = "desktop")]
mod macos_locale;
#[cfg(all(target_os = "macos", test))]
#[cfg(feature = "desktop")]
pub(crate) mod macos_locale;

#[cfg(all(target_os = "macos", not(test)))]
#[cfg(feature = "desktop")]
mod macos_notification;
#[cfg(all(target_os = "macos", test))]
#[cfg(feature = "desktop")]
pub(crate) mod macos_notification;

#[cfg(all(target_os = "macos", not(test)))]
#[cfg(feature = "desktop")]
mod macos_pasteboard;
#[cfg(all(target_os = "macos", test))]
#[cfg(feature = "desktop")]
pub(crate) mod macos_pasteboard;

#[cfg(all(target_os = "macos", not(test)))]
#[cfg(feature = "desktop")]
mod macos_quick_look;
#[cfg(all(target_os = "macos", test))]
#[cfg(feature = "desktop")]
pub(crate) mod macos_quick_look;

#[cfg(all(target_os = "macos", not(test)))]
#[cfg(feature = "desktop")]
mod macos_render_lifecycle;
#[cfg(all(target_os = "macos", test))]
#[cfg(feature = "desktop")]
pub(crate) mod macos_render_lifecycle;

#[cfg(all(target_os = "macos", not(test)))]
#[cfg(feature = "desktop")]
mod macos_secure_input;
#[cfg(all(target_os = "macos", test))]
#[cfg(feature = "desktop")]
pub(crate) mod macos_secure_input;

#[cfg(all(target_os = "macos", not(test)))]
#[cfg(feature = "desktop")]
mod macos_scroll;
#[cfg(all(target_os = "macos", test))]
#[cfg(feature = "desktop")]
pub(crate) mod macos_scroll;

#[cfg(all(target_os = "macos", not(test)))]
#[cfg(feature = "desktop")]
mod macos_services;
#[cfg(all(target_os = "macos", test))]
#[cfg(feature = "desktop")]
pub(crate) mod macos_services;

#[cfg(target_os = "macos")]
#[cfg(feature = "desktop")]
pub(crate) mod core_permission_access;
#[cfg(target_os = "macos")]
#[cfg(feature = "desktop")]
pub(crate) mod macos_app_location;
#[cfg(target_os = "macos")]
#[cfg(feature = "desktop")]
pub(crate) mod macos_login_items;
#[cfg(target_os = "macos")]
#[cfg(feature = "desktop")]
pub(crate) mod macos_system_settings;

#[cfg(all(target_os = "macos", not(test)))]
#[cfg(feature = "desktop")]
mod macos_window_drag;
#[cfg(all(target_os = "macos", test))]
#[cfg(feature = "desktop")]
pub(crate) mod macos_window_drag;

#[cfg(target_os = "macos")]
#[cfg(feature = "desktop")]
mod macos_image_inspector;

#[cfg(all(target_os = "macos", not(test)))]
#[cfg(feature = "desktop")]
mod macos_window_backdrop;
#[cfg(all(target_os = "macos", test))]
#[cfg(feature = "desktop")]
pub(crate) mod macos_window_backdrop;

#[cfg(target_os = "macos")]
#[cfg(feature = "desktop")]
mod macos_window_frame;

#[cfg(target_os = "macos")]
#[cfg(feature = "desktop")]
mod macos_status_menu;

pub(crate) mod shell_integration;
pub(crate) mod shell_launch;

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[cfg_attr(
    not(feature = "desktop"),
    allow(
        dead_code,
        unused_imports,
        reason = "desktop composition owns this host capability"
    )
)]
pub(crate) mod launch_host;

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
compile_error!("SpaceTerm supports macOS and Linux only");

#[cfg(target_os = "macos")]
#[cfg(feature = "desktop")]
mod macos_composition;
#[cfg(feature = "desktop")]
pub(crate) mod services_registration;
#[cfg(feature = "desktop")]
pub(crate) mod window_movement;
#[cfg(target_os = "macos")]
#[cfg(feature = "desktop")]
pub(crate) use macos_composition::main;
#[cfg(target_os = "linux")]
#[cfg(feature = "desktop")]
mod linux_composition;
#[cfg(all(target_os = "linux", not(test)))]
#[cfg(feature = "desktop")]
mod linux_fonts;
#[cfg(all(target_os = "linux", test))]
#[cfg(feature = "desktop")]
pub(crate) mod linux_fonts;
#[cfg(target_os = "linux")]
#[cfg(feature = "desktop")]
mod linux_status_host;
#[cfg(target_os = "linux")]
#[cfg(feature = "desktop")]
mod linux_status_menu;
#[cfg(target_os = "linux")]
#[cfg(feature = "desktop")]
pub(crate) use linux_composition::main;
/// Runs a helper role this process was started for, returning its exit code.
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[cfg(feature = "desktop")]
pub(crate) fn dispatch_helper_from_environment() -> Option<i32> {
    unix_askpass_transport::dispatch_helper_from_environment()
}

#[cfg(feature = "desktop")]
pub(crate) mod locale;

#[cfg(all(test, target_os = "macos", feature = "native-tests"))]
#[path = "macos_adapter_tests/mod.rs"]
pub(crate) mod macos_adapter_tests;

#[cfg(all(
    test,
    any(target_os = "macos", target_os = "linux"),
    feature = "native-tests"
))]
#[path = "unix_adapter_tests/mod.rs"]
pub(crate) mod unix_adapter_tests;

#[cfg_attr(
    all(target_os = "macos", not(feature = "native-tests")),
    allow(dead_code, reason = "only macOS native tests start a peer process")
)]
#[cfg(all(any(target_os = "macos", target_os = "linux"), test))]
mod unix_peer_credentials_tests;

#[cfg(test)]
#[cfg_attr(
    not(feature = "desktop"),
    allow(
        dead_code,
        reason = "desktop connections consume peer checks and host test adapters"
    )
)]
pub(crate) mod testing;

#[cfg(all(test, target_os = "macos", feature = "native-tests"))]
#[allow(dead_code)]
#[cfg(feature = "desktop")]
pub(crate) mod native_main_thread_tests;

#[cfg(target_os = "macos")]
pub(crate) mod macos_repository_tools;
#[cfg(target_os = "macos")]
#[cfg(feature = "desktop")]
mod macos_reserved_shortcuts;
#[cfg(target_os = "macos")]
#[cfg(feature = "desktop")]
mod macos_shortcut_glyphs;

// POSIX mechanics shared by macOS and Linux.
#[cfg(all(any(target_os = "macos", target_os = "linux"), not(test)))]
#[cfg(feature = "desktop")]
mod unix_askpass_transport;
#[cfg(all(any(target_os = "macos", target_os = "linux"), test))]
#[cfg(feature = "desktop")]
pub(crate) mod unix_askpass_transport;

#[cfg(all(any(target_os = "macos", target_os = "linux"), not(test)))]
#[cfg(feature = "desktop")]
mod unix_host_config_filesystem;
#[cfg(all(any(target_os = "macos", target_os = "linux"), test))]
#[cfg(feature = "desktop")]
pub(crate) mod unix_host_config_filesystem;

#[cfg(all(any(target_os = "macos", target_os = "linux"), not(test)))]
mod unix_local_identity;
#[cfg(all(any(target_os = "macos", target_os = "linux"), test))]
pub(crate) mod unix_local_identity;

#[cfg(all(any(target_os = "macos", target_os = "linux"), not(test)))]
#[cfg_attr(
    not(feature = "desktop"),
    allow(
        dead_code,
        unused_imports,
        reason = "desktop composition owns this host capability"
    )
)]
mod unix_local_socket;
#[cfg(all(any(target_os = "macos", target_os = "linux"), test))]
#[cfg_attr(
    not(feature = "desktop"),
    allow(
        dead_code,
        unused_imports,
        reason = "desktop composition owns this host capability"
    )
)]
pub(crate) mod unix_local_socket;

#[cfg(all(any(target_os = "macos", target_os = "linux"), not(test)))]
mod unix_pty;
#[cfg(all(any(target_os = "macos", target_os = "linux"), test))]
pub(crate) mod unix_pty;

#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) mod repository_marker_reader;
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[cfg(feature = "desktop")]
mod repository_status_host;
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) mod unix_repository_program;

#[cfg(all(any(target_os = "macos", target_os = "linux"), not(test)))]
#[cfg_attr(
    not(feature = "desktop"),
    allow(
        dead_code,
        unused_imports,
        reason = "desktop composition owns this host capability"
    )
)]
mod unix_secure_filesystem;
#[cfg(all(any(target_os = "macos", target_os = "linux"), test))]
#[cfg_attr(
    not(feature = "desktop"),
    allow(
        dead_code,
        unused_imports,
        reason = "desktop composition owns this host capability"
    )
)]
pub(crate) mod unix_secure_filesystem;

#[cfg(all(any(target_os = "macos", target_os = "linux"), not(test)))]
#[cfg(feature = "desktop")]
mod unix_ssh_process;
#[cfg(all(any(target_os = "macos", target_os = "linux"), test))]
#[cfg(feature = "desktop")]
pub(crate) mod unix_ssh_process;

// Irreducible macOS differences inside the shared POSIX mechanics.
#[cfg(target_os = "macos")]
#[cfg_attr(
    not(feature = "desktop"),
    allow(
        dead_code,
        unused_imports,
        reason = "desktop composition owns this host capability"
    )
)]
mod macos_atomic_rename;

#[cfg(target_os = "macos")]
#[cfg_attr(
    not(feature = "desktop"),
    allow(
        dead_code,
        reason = "desktop connections consume peer checks and host test adapters"
    )
)]
mod macos_peer_credentials;

#[cfg(target_os = "macos")]
mod macos_pty_host;

// Linux host adapters.
#[cfg(target_os = "linux")]
#[cfg(feature = "desktop")]
mod linux_appearance;

#[cfg(target_os = "linux")]
#[cfg(feature = "desktop")]
mod linux_application;

#[cfg(target_os = "linux")]
#[cfg(feature = "desktop")]
mod linux_application_menu;

#[cfg(target_os = "linux")]
#[cfg(feature = "desktop")]
mod linux_application_quit;

#[cfg(target_os = "linux")]
mod linux_atomic_rename;

#[cfg(target_os = "linux")]
#[cfg(feature = "desktop")]
mod linux_attention;

#[cfg(target_os = "linux")]
#[cfg(feature = "desktop")]
mod linux_clipboard;

#[cfg(target_os = "linux")]
#[cfg(feature = "desktop")]
mod linux_default_keymap;

#[cfg(target_os = "linux")]
#[cfg(feature = "desktop")]
mod linux_file_preview;

#[cfg(target_os = "linux")]
#[cfg(feature = "desktop")]
mod linux_keyboard;

#[cfg(target_os = "linux")]
#[cfg(feature = "desktop")]
mod linux_keycodes;

#[cfg(target_os = "linux")]
#[cfg(feature = "desktop")]
mod linux_keyboard_layout;

#[cfg(target_os = "linux")]
#[cfg(feature = "desktop")]
mod linux_locale;

#[cfg(target_os = "linux")]
#[cfg(feature = "desktop")]
mod linux_notification;

#[cfg(target_os = "linux")]
#[cfg_attr(
    not(feature = "desktop"),
    allow(
        dead_code,
        reason = "desktop connections consume peer checks and host test adapters"
    )
)]
mod linux_peer_credentials;

#[cfg(target_os = "linux")]
mod linux_pty_host;

#[cfg(target_os = "linux")]
mod linux_service_pty;

#[cfg(any(target_os = "linux", test))]
mod bounded_path;
#[cfg(any(target_os = "linux", test))]
#[cfg_attr(
    not(target_os = "linux"),
    allow(dead_code, reason = "Linux adapter tests also run on macOS")
)]
pub(crate) mod linux_repository_tools;

#[cfg(target_os = "linux")]
#[cfg(feature = "desktop")]
mod linux_reserved_shortcuts;

#[cfg(target_os = "linux")]
#[cfg(feature = "desktop")]
mod linux_scroll;

#[cfg(target_os = "linux")]
#[cfg(feature = "desktop")]
mod linux_shortcut_text;

#[cfg(target_os = "linux")]
#[cfg(feature = "desktop")]
mod linux_window_drag;

#[cfg(target_os = "linux")]
#[cfg(feature = "desktop")]
mod linux_window_style;
#[cfg(target_os = "linux")]
#[cfg(feature = "desktop")]
mod linux_window_visibility;

#[cfg(target_os = "linux")]
#[cfg(feature = "desktop")]
mod linux_application_instance;
#[cfg(target_os = "linux")]
#[cfg(feature = "desktop")]
mod linux_desktop_events;
#[cfg(target_os = "linux")]
#[cfg(feature = "desktop")]
mod linux_session_bus;

#[cfg(any(target_os = "linux", test))]
#[cfg(feature = "desktop")]
mod linux_ssh_executable;

#[cfg(target_os = "linux")]
#[cfg(feature = "desktop")]
mod linux_clock_changes;
#[cfg(target_os = "linux")]
#[cfg(feature = "desktop")]
mod linux_service_watch;
#[cfg(target_os = "macos")]
#[cfg(feature = "desktop")]
mod macos_service_watch;

/// The watch Machine updates learn of local service changes through: kqueue on macOS and
/// inotify with a pidfd on Linux.
#[cfg(feature = "desktop")]
pub(crate) fn service_watch(
    directories: &[std::path::PathBuf],
    process: Option<u32>,
    stop: std::os::fd::BorrowedFd<'_>,
) -> Option<Box<dyn crate::updates::machines::live::service_changes::Watch>> {
    #[cfg(target_os = "macos")]
    return macos_service_watch::start(directories, process, stop);
    #[cfg(target_os = "linux")]
    linux_service_watch::start(directories, process, stop)
}
#[cfg(target_os = "linux")]
#[cfg(feature = "desktop")]
mod linux_updates;
#[cfg(feature = "desktop")]
#[cfg_attr(
    not(any(target_os = "linux", spaceterm_sparkle)),
    allow(
        dead_code,
        reason = "only builds with a signed updater keep update history"
    )
)]
pub(crate) mod update_history_file;

/// Composes the existing native PTY adapter without opening a graphical session. Its PTYs count
/// their native reads in `counters`.
pub(crate) fn runtime_pty_factory(
    counters: std::sync::Arc<spaceterm_core::diagnostics::TerminalCounters>,
) -> std::sync::Arc<dyn native_pty::NativePtyAdapterFactory> {
    #[cfg(target_os = "macos")]
    let host = std::sync::Arc::new(macos_pty_host::MacosPtyHost);
    #[cfg(target_os = "linux")]
    let host = std::sync::Arc::new(linux_pty_host::LinuxPtyHost);
    std::sync::Arc::new(unix_pty::UnixNativePtyAdapterFactory::new(host, counters))
}

pub(crate) fn service_pty_factory(
    counters: std::sync::Arc<spaceterm_core::diagnostics::TerminalCounters>,
) -> std::sync::Arc<dyn native_pty::NativePtyAdapterFactory> {
    let factory = runtime_pty_factory(counters);
    #[cfg(target_os = "linux")]
    return linux_service_pty::factory(factory);
    #[cfg(not(target_os = "linux"))]
    factory
}

/// Composes local file authority from the existing native identity adapter.
pub(crate) fn runtime_local_filesystem() -> local_filesystem::LocalFilesystemAuthority {
    local_filesystem::LocalFilesystemAuthority::new(
        crate::local_path::LocalPathSemantics::Posix,
        std::sync::Arc::new(unix_local_identity::UnixLocalIdentity),
    )
}

#[cfg(all(feature = "desktop", any(target_os = "macos", target_os = "linux")))]
mod unix_local_time;
