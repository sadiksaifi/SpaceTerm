#[cfg(feature = "desktop")]
mod about;
#[cfg(feature = "desktop")]
mod app;
#[cfg_attr(
    not(feature = "desktop"),
    allow(
        dead_code,
        unused_imports,
        reason = "desktop policy shares types with the headless runtime"
    )
)]
mod appearance;
#[cfg(feature = "desktop")]
mod application_identity;
#[cfg_attr(
    not(feature = "desktop"),
    allow(
        dead_code,
        unused_imports,
        reason = "desktop policy shares types with the headless runtime"
    )
)]
mod background_image;
#[cfg_attr(
    not(feature = "desktop"),
    allow(
        dead_code,
        unused_imports,
        reason = "desktop policy shares types with the headless runtime"
    )
)]
mod bundled_font;
/// Byte counts and transfer rates for people, shared by the desktop and `spaceterm`.
pub mod byte_count;
mod cancellation;
#[cfg_attr(
    not(feature = "desktop"),
    allow(
        dead_code,
        unused_imports,
        reason = "desktop policy shares types with the headless runtime"
    )
)]
mod close_confirmation;
#[cfg(feature = "desktop")]
mod command_line_tool;
#[cfg(feature = "desktop")]
mod core_context;
#[cfg(feature = "desktop")]
mod core_resource_manifest;
#[cfg_attr(
    not(feature = "desktop"),
    allow(
        dead_code,
        unused_imports,
        reason = "desktop policy shares types with the headless runtime"
    )
)]
mod domain;
#[cfg(feature = "desktop")]
mod file_viewer;
#[cfg(feature = "desktop")]
mod host_fonts;
#[cfg(feature = "desktop")]
mod invitation_links;
#[cfg(feature = "desktop")]
mod keybindings;
mod machine_settings;
#[cfg(feature = "desktop")]
mod migration;
mod platform;
#[cfg_attr(
    not(feature = "desktop"),
    allow(
        dead_code,
        unused_imports,
        reason = "shared Git policy is composed by the headless runtime"
    )
)]
mod repository_status;
#[cfg(feature = "desktop")]
mod settings;
#[cfg(feature = "desktop")]
mod ssh;
#[cfg(feature = "desktop")]
mod status_menu;
#[cfg(feature = "desktop")]
mod system_wake;
mod terminal;
#[cfg(feature = "desktop")]
mod theme_registry;
#[cfg(feature = "desktop")]
mod ui;
#[cfg(feature = "desktop")]
mod updates;
#[cfg_attr(
    not(feature = "desktop"),
    allow(
        dead_code,
        unused_imports,
        reason = "shared Git policy is composed by the headless runtime"
    )
)]
mod worktrees;

#[cfg(feature = "desktop")]
mod desktop_profile;

/// The account-local channel from `spaceterm` to the desktop on this machine.
pub mod desktop_channel;

#[cfg(test)]
#[cfg(feature = "desktop")]
mod architecture_tests;

#[cfg(feature = "desktop")]
mod direct_connection_storage;
#[cfg(feature = "desktop")]
mod direct_connections;
#[cfg(feature = "desktop")]
mod directory_selection;
mod local_path;
#[cfg(feature = "desktop")]
pub mod local_startup;

/// The installed SpaceTerm desktop app and its removal, shared by Settings and `spaceterm uninstall`.
pub mod installed_app;

/// Terminal runtime contracts shared by graphical and headless hosts.
pub mod runtime;

#[cfg(feature = "desktop")]
pub(crate) use spaceterm_core as machine_connection;
