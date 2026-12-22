#[cfg_attr(
    not(feature = "desktop"),
    allow(
        dead_code,
        unused_imports,
        reason = "desktop composition owns this host capability"
    )
)]
pub(crate) mod app_directories;
#[cfg(feature = "desktop")]
pub(crate) mod app_paths;
#[cfg(feature = "desktop")]
pub(crate) mod appearance;
#[cfg(feature = "desktop")]
pub(crate) mod application_activity;
#[cfg(feature = "desktop")]
pub(crate) mod application_menu;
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
#[cfg(feature = "desktop")]
mod macos_appearance;
#[cfg(feature = "desktop")]
#[cfg_attr(
    all(not(spaceterm_sparkle), not(test)),
    expect(dead_code, reason = "only the Sparkle adapter observes the clock")
)]
pub(crate) mod macos_clock_changes;
#[cfg(feature = "desktop")]
mod macos_keyboard_layout;
#[cfg(feature = "desktop")]
mod macos_launch_alerts;
#[cfg(feature = "desktop")]
pub(crate) mod macos_presence;
#[cfg(feature = "desktop")]
mod macos_quick_look_window;
#[cfg(feature = "desktop")]
mod macos_text_input_focus;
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
pub(crate) mod unix_desktop_channel;
#[cfg(feature = "desktop")]
pub(crate) mod unix_quit_signal;

/// Whether the operating system opened SpaceTerm at login rather than the person opening it.
#[cfg(feature = "desktop")]
pub(crate) fn launched_at_login() -> bool {
    macos_application::launched_at_login()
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
#[cfg(feature = "desktop")]
mod macos_file_viewer;
#[cfg(feature = "desktop")]
pub(crate) mod secure_filesystem;
#[cfg(feature = "desktop")]
pub(crate) mod selected_file;
#[cfg(feature = "desktop")]
pub(crate) mod settings_file;
#[cfg(feature = "desktop")]
pub(crate) mod setup_guide_host;
#[cfg(feature = "desktop")]
mod unix_selected_file;
#[cfg(feature = "desktop")]
pub(crate) mod window_chrome;
#[cfg(feature = "desktop")]
pub(crate) mod window_frame;
#[cfg(feature = "desktop")]
pub(crate) mod window_visibility;

pub(crate) mod local_filesystem;
pub(crate) mod native_pty;
#[cfg(feature = "desktop")]
pub(crate) mod terminal_accessibility;

#[cfg(feature = "desktop")]
mod macos_attention;

#[cfg(feature = "desktop")]
mod macos_application;

#[cfg(feature = "desktop")]
pub(crate) mod macos_application_menu;

#[cfg(feature = "desktop")]
mod macos_alert;

#[cfg(feature = "desktop")]
mod macos_application_quit;

#[cfg(feature = "desktop")]
mod macos_setup_guide_host;

#[cfg(feature = "desktop")]
mod macos_accessibility;

#[cfg(feature = "desktop")]
mod macos_keyboard;

#[cfg(feature = "desktop")]
mod macos_locale;

#[cfg(feature = "desktop")]
mod macos_notification;

#[cfg(feature = "desktop")]
mod macos_pasteboard;

#[cfg(feature = "desktop")]
pub(crate) mod macos_quick_look;

#[cfg(feature = "desktop")]
mod macos_render_lifecycle;

#[cfg(feature = "desktop")]
mod macos_secure_input;

#[cfg(feature = "desktop")]
mod macos_scroll;

#[cfg(feature = "desktop")]
mod macos_services;

#[cfg(feature = "desktop")]
pub(crate) mod core_permission_access;
#[cfg(feature = "desktop")]
pub(crate) mod macos_app_location;
#[cfg(feature = "desktop")]
pub(crate) mod macos_login_items;
#[cfg(feature = "desktop")]
pub(crate) mod macos_system_settings;

#[cfg(feature = "desktop")]
mod macos_window_drag;

#[cfg(feature = "desktop")]
mod macos_image_inspector;

#[cfg(feature = "desktop")]
mod macos_window_backdrop;

#[cfg(feature = "desktop")]
mod macos_window_frame;

#[cfg(feature = "desktop")]
mod macos_status_menu;

pub(crate) mod shell_integration;
pub(crate) mod shell_launch;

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

#[cfg(feature = "desktop")]
mod macos_composition;
#[cfg(feature = "desktop")]
pub(crate) mod services_registration;
#[cfg(feature = "desktop")]
pub(crate) mod window_movement;
#[cfg(feature = "desktop")]
pub(crate) use macos_composition::main;
/// Runs a helper role this process was started for, returning its exit code.
#[cfg(feature = "desktop")]
pub(crate) fn dispatch_helper_from_environment() -> Option<i32> {
    unix_askpass_transport::dispatch_helper_from_environment()
}

#[cfg(feature = "desktop")]
pub(crate) mod locale;

#[cfg(all(test, feature = "desktop", feature = "native-tests"))]
#[path = "macos_adapter_tests/mod.rs"]
pub(crate) mod macos_adapter_tests;

#[cfg(all(test, feature = "native-tests"))]
#[path = "unix_adapter_tests/mod.rs"]
pub(crate) mod unix_adapter_tests;

#[cfg(all(test, feature = "desktop", feature = "native-tests"))]
mod unix_peer_credentials_tests;

#[cfg(all(test, feature = "desktop"))]
pub(crate) mod testing;

#[cfg(all(test, feature = "desktop", feature = "native-tests"))]
#[allow(dead_code)]
pub(crate) mod native_main_thread_tests;

#[cfg(target_os = "macos")]
pub(crate) mod macos_repository_tools;
#[cfg(feature = "desktop")]
mod macos_reserved_shortcuts;
#[cfg(feature = "desktop")]
pub(crate) mod macos_shortcut_glyphs;

#[cfg(feature = "desktop")]
mod unix_askpass_transport;

#[cfg(feature = "desktop")]
pub(crate) mod unix_host_config_filesystem;

pub(crate) mod unix_local_identity;

#[cfg(feature = "desktop")]
mod unix_local_socket;

pub(crate) mod unix_pty;

pub(crate) mod repository_marker_reader;
#[cfg(feature = "desktop")]
mod repository_status_host;
pub(crate) mod unix_repository_program;

#[cfg(feature = "desktop")]
pub(crate) mod unix_secure_filesystem;

#[cfg(feature = "desktop")]
pub(crate) mod unix_ssh_process;

#[cfg(feature = "desktop")]
mod macos_atomic_rename;

#[cfg(target_os = "macos")]
#[cfg_attr(
    not(feature = "desktop"),
    allow(dead_code, reason = "only AskPass checks the peer process")
)]
mod macos_peer_credentials;

#[cfg(target_os = "macos")]
mod macos_pty_host;

#[cfg(target_os = "linux")]
mod linux_pty_host;

#[cfg(target_os = "linux")]
mod linux_service_pty;

#[cfg(target_os = "linux")]
mod bounded_path;

#[cfg(target_os = "linux")]
pub(crate) mod linux_repository_tools;

#[cfg(feature = "desktop")]
mod macos_service_watch;

/// The kqueue watch Machine updates learn of local service changes through.
#[cfg(feature = "desktop")]
pub(crate) fn service_watch(
    directories: &[std::path::PathBuf],
    process: Option<u32>,
    stop: std::os::fd::BorrowedFd<'_>,
) -> Option<Box<dyn crate::updates::machines::live::service_changes::Watch>> {
    macos_service_watch::start(directories, process, stop)
}
#[cfg(feature = "desktop")]
#[cfg_attr(
    not(spaceterm_sparkle),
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

#[cfg(feature = "desktop")]
mod unix_local_time;
