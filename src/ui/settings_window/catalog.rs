//! The identity, order, and search vocabulary of every Settings Row.
//! A row not listed here cannot be found by Settings Search.

use spaceterm_ui::{FuzzyTarget, fuzzy_filter};

use crate::appearance::{Appearance, ResetTarget};
use crate::keybindings::{Command, CommandGroup};
use crate::platform::permission_access::AccessibilityNaming;

/// One named group of Settings presented as one navigation entry and one content region.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) enum SettingsSectionId {
    /// How SpaceTerm's windows present themselves: density, opacity, blur, the sidebar, and Tabs.
    Interface,
    /// Terminal typography and text rendering.
    Font,
    /// The light, dark, or automatic appearance, and the Terminal Theme each appearance uses.
    Themes,
    /// The Shortcut each Command resolves to.
    Keybindings,
    /// System permissions and clipboard access for terminal programs, and the desktop's own
    /// notifications.
    Privacy,
    /// Repository Status and Pull Requests, and the tools that provide them.
    Git,
    /// The servers this desktop presents, and the selected server's state, connection and
    /// Server Settings.
    Machines,
    /// The installed version, the latest check, and how SpaceTerm keeps itself current.
    Updates,
    /// Settings as a whole: the settings file, export and import, and Reset All.
    Advanced,
}

impl SettingsSectionId {
    /// Every section in presentation order.
    pub(super) const ALL: [Self; 9] = [
        Self::Interface,
        Self::Font,
        Self::Themes,
        Self::Keybindings,
        Self::Privacy,
        Self::Git,
        Self::Machines,
        Self::Updates,
        Self::Advanced,
    ];

    pub(super) const fn title(self) -> &'static str {
        match self {
            Self::Interface => "Interface",
            Self::Font => "Font",
            Self::Themes => "Themes",
            Self::Keybindings => "Keybindings",
            Self::Privacy => "Privacy",
            Self::Git => "Git",
            Self::Machines => "Machines",
            Self::Updates => "Updates",
            Self::Advanced => "Advanced",
        }
    }

    pub(super) fn description(
        self,
        desktop: &crate::desktop_profile::DesktopPresentation,
    ) -> &'static str {
        match self {
            Self::Interface => "Density, opacity, blur, sidebar, and tabs.",
            Self::Font => "Terminal typeface and text rendering.",
            Self::Themes => "Choose an appearance and a Terminal Theme for each.",
            Self::Keybindings => {
                "Click a Shortcut and press its new keys, or press Delete to remove it."
            }
            Self::Privacy
                if desktop.has_feature(crate::desktop_profile::HostFeature::SystemPermissions) =>
            {
                "System permissions, notifications, and clipboard access."
            }
            Self::Privacy => "Notifications and clipboard access.",
            Self::Git => "Repository Status, Pull Requests, and Worktrees.",
            Self::Machines => "Machines run Workspaces and Terminal Sessions.",
            // The rows say what each update changes, and Restart Core asks before it ends a
            // Terminal Session, so the page needs no introduction.
            Self::Updates => "",
            Self::Advanced => {
                "Every setting at once: edit them as JSON, export or import them, or start over."
            }
        }
    }

    pub(super) const fn selector(self) -> &'static str {
        match self {
            Self::Interface => "settings-section-interface",
            Self::Font => "settings-section-font",
            Self::Themes => "settings-section-themes",
            Self::Keybindings => "settings-section-keybindings",
            Self::Privacy => "settings-section-privacy",
            Self::Git => "settings-section-git",
            Self::Machines => "settings-section-servers",
            Self::Updates => "settings-section-updates",
            Self::Advanced => "settings-section-advanced",
        }
    }
}

/// One labeled Setting control within a Section.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) enum SettingsRowId {
    /// The shared light, dark, or automatic choice.
    AppearanceMode,
    Opacity,
    Blur,
    /// The image Workspace windows present in place of the desktop.
    BackgroundImage,
    Density,
    /// Whether a new window opens with the sidebar expanded or collapsed.
    SidebarDefaultState,
    /// Whether New Tab opens the Tab right after the Active Tab.
    OpenTabsNextToActive,
    /// The Terminal Theme in use, or both slots under Auto.
    TerminalTheme,
    TerminalFontFamily,
    TerminalBaseSize,
    TerminalLineHeight,
    TerminalRegularWeight,
    TerminalBoldWeight,
    TerminalItalic,
    TerminalBoldAsBright,
    /// The installed Terminal Themes for the chosen appearance, and the way to get more.
    InstalledThemes,
    /// The system's microphone authorization, which voice tools in a Terminal Session inherit.
    MicrophoneAccess,
    /// The system's camera authorization, which video tools in a Terminal Session inherit.
    CameraAccess,
    /// The system's Screen Recording authorization, which programs in a Terminal Session inherit
    /// to take screenshots.
    ScreenRecordingAccess,
    /// The system's Accessibility authorization, which programs in a Terminal Session inherit to
    /// click and type. Its label follows the name System Settings gives it.
    AccessibilityAccess,
    /// The desktop's own notification authorization, which no Terminal Session inherits.
    NotificationAccess,
    /// Whether a bell or finished command in a Pane posts a notification.
    TerminalAttentionNotifications,
    ClipboardWrites,
    ClipboardReads,
    ShowRepositoryStatus,
    /// The Git the selected server runs, and its version.
    GitTool,
    ShowPullRequests,
    /// Whether the GitHub CLI is installed and logged in.
    GitHubCli,
    /// The selected server: its state, version and update, and the steps they allow.
    CoreStatus,
    /// Whether the selected server starts on its own when its computer or account starts.
    CoreAutoStart,
    /// Ends every live Terminal Session on the selected server, keeping its organization.
    EndAllSessions,
    /// Whether the selected server lets other devices connect over the network, and where.
    NetworkAccess,
    /// The devices paired with the selected server, and inviting another.
    PairedDevices,
    /// Every server this desktop presents. Choosing one selects it, as the server picker does.
    AllMachines,
    /// Adds a server over SSH or with an invitation.
    AddMachine,
    /// This build's command in the account's own bin directory, and installing it.
    CommandLineTool,
    /// The selected server's New Worktree Location, a Server Setting.
    MachineWorktreeLocation,
    /// SpaceTerm's version, status and update step, with its menu of checks and notes.
    UpdateStatus,
    /// SpaceTerm's automatic downloads, in SpaceTerm's card.
    AutomaticUpdateDownloads,
    /// Check Now, which checks SpaceTerm and each connected Machine, in SpaceTerm's card.
    UpdateCheckNow,
    /// SpaceTerm's check interval, in SpaceTerm's card.
    UpdateCheckInterval,
    /// One row per Machine under `SpaceTerm Core`, after SpaceTerm's card.
    CoreUpdates,
    /// The Keybinding of one Command.
    Shortcut(Command),
    /// The settings file, shown read-only and edited in the person's own editor.
    SettingsFile,
    /// Writes the Settings Document to a file the person chooses.
    ExportSettings,
    /// Replaces the Settings Document with one read from a file the person chooses.
    ImportSettings,
    /// Removes SpaceTerm Core and the SpaceTerm app from this computer.
    UninstallSpaceTerm,
    /// Returns every Setting to its default and removes the installed Terminal Themes.
    ResetAllSettings,
}

impl SettingsRowId {
    pub(super) fn descriptor(self) -> &'static SettingsRowDescriptor {
        rows()
            .find(|descriptor| descriptor.id == self)
            .expect("every row identity is listed in the catalog")
    }

    /// The reset target restoring this row alone. A theme row leaves the appearance mode alone.
    pub(super) fn reset_target(self, appearance: Appearance) -> Option<ResetTarget> {
        Some(match self {
            Self::AppearanceMode => ResetTarget::AppearanceMode,
            Self::Opacity => ResetTarget::Opacity,
            Self::Blur => ResetTarget::Blur,
            Self::BackgroundImage => ResetTarget::BackgroundImage,
            Self::Density => ResetTarget::Density,
            Self::TerminalTheme => ResetTarget::TerminalTheme(appearance),
            Self::TerminalFontFamily => ResetTarget::TerminalFontFamily,
            Self::TerminalBaseSize => ResetTarget::TerminalBaseSize,
            Self::TerminalRegularWeight => ResetTarget::TerminalRegularWeight,
            Self::TerminalBoldWeight => ResetTarget::TerminalBoldWeight,
            Self::TerminalLineHeight => ResetTarget::TerminalLineHeight,
            Self::TerminalItalic => ResetTarget::TerminalItalic,
            Self::TerminalBoldAsBright => ResetTarget::TerminalBoldAsBright,
            // Update preferences live outside the appearance preferences, so their rows reset
            // through their own field instead of an appearance reset target.
            Self::SidebarDefaultState
            | Self::OpenTabsNextToActive
            | Self::InstalledThemes
            | Self::MicrophoneAccess
            | Self::CameraAccess
            | Self::ScreenRecordingAccess
            | Self::AccessibilityAccess
            | Self::NotificationAccess
            | Self::TerminalAttentionNotifications
            | Self::ClipboardWrites
            | Self::ClipboardReads
            | Self::ShowRepositoryStatus
            | Self::GitTool
            | Self::ShowPullRequests
            | Self::GitHubCli
            | Self::MachineWorktreeLocation
            // The server rows hold status and actions, not a preference of this client.
            | Self::CoreStatus
            | Self::CoreAutoStart
            | Self::EndAllSessions
            | Self::NetworkAccess
            | Self::PairedDevices
            | Self::AllMachines
            | Self::AddMachine
            | Self::CommandLineTool
            | Self::UpdateStatus
            | Self::CoreUpdates
            | Self::AutomaticUpdateDownloads
            | Self::UpdateCheckNow
            | Self::UpdateCheckInterval
            // Keybindings live outside the appearance preferences and reset through the keymap
            // profile, which returns a displaced default to its Command.
            | Self::Shortcut(_)
            // The Advanced rows act on Settings as a whole and hold no preference of their own.
            | Self::SettingsFile
            | Self::ExportSettings
            | Self::ImportSettings
            | Self::UninstallSpaceTerm
            | Self::ResetAllSettings => {
                return None;
            }
        })
    }
}

/// A row's presentation and search vocabulary.
pub(super) struct SettingsRowDescriptor {
    pub(super) id: SettingsRowId,
    pub(super) section: SettingsSectionId,
    /// The titled box this row shares with adjacent rows in the table; a row that leaves its
    /// neighbours starts a new box.
    pub(super) group: &'static str,
    /// The row's name. [`Self::label`] presents it, naming a permission as the running system does.
    label: &'static str,
    /// Words a person might search for that do not appear in the label.
    pub(super) keywords: &'static [&'static str],
    pub(super) selector: &'static str,
}

impl SettingsRowDescriptor {
    /// Whether `query` appears whole in the row's name or one of its keywords, rather than only
    /// as letters scattered through them.
    pub(super) fn names(&self, query: &str, naming: AccessibilityNaming) -> bool {
        let query = query.trim().to_lowercase();
        !query.is_empty()
            && std::iter::once(self.label(naming))
                .chain(self.keywords.iter().copied())
                .any(|text| text.to_lowercase().contains(&query))
    }

    /// The row's name, with its permission named as System Settings does under `naming`.
    pub(super) fn label(&self, naming: AccessibilityNaming) -> &'static str {
        match (self.id, naming) {
            (SettingsRowId::AccessibilityAccess, AccessibilityNaming::Accessibility) => {
                "Accessibility"
            }
            _ => self.label,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct SettingsRowMatch {
    pub(super) id: SettingsRowId,
    pub(super) score: i64,
    pub(super) matched_indices: Vec<usize>,
}

/// Matches `query` against each row's label as presented under `naming` and its keywords.
pub(super) fn matching_row_matches(
    query: &str,
    naming: AccessibilityNaming,
) -> Vec<SettingsRowMatch> {
    let rows = rows().collect::<Vec<_>>();
    let fields = rows
        .iter()
        .enumerate()
        .flat_map(|(row_index, descriptor)| {
            std::iter::once((row_index, true, descriptor.label(naming))).chain(
                descriptor
                    .keywords
                    .iter()
                    .map(move |keyword| (row_index, false, *keyword)),
            )
        })
        .collect::<Vec<_>>();
    let mut seen_rows = vec![false; rows.len()];

    fuzzy_filter(&fields, query, |(_, _, text)| FuzzyTarget::new(text))
        .into_iter()
        .filter_map(|matched| {
            let (row_index, is_label, _) = fields[matched.item_index()];
            if std::mem::replace(&mut seen_rows[row_index], true) {
                return None;
            }
            Some(SettingsRowMatch {
                id: rows[row_index].id,
                score: matched.score(),
                matched_indices: if is_label {
                    matched.field_highlight_indices(0)
                } else {
                    Vec::new()
                },
            })
        })
        .collect()
}

/// Returns the rows answering `query`, or every row when the query is empty.
pub(super) fn matching_rows(query: &str, naming: AccessibilityNaming) -> Vec<SettingsRowId> {
    matching_row_matches(query, naming)
        .into_iter()
        .map(|matched| matched.id)
        .collect()
}

/// Every row in table order: the preference rows, then one row per Command.
pub(super) fn rows() -> impl Iterator<Item = &'static SettingsRowDescriptor> + Clone {
    PREFERENCE_ROWS.iter().chain(SHORTCUT_ROWS)
}

const PREFERENCE_ROWS: &[SettingsRowDescriptor] = &[
    SettingsRowDescriptor {
        id: SettingsRowId::Density,
        section: SettingsSectionId::Interface,
        group: "Window",
        label: "Density",
        keywords: &["compact", "comfortable", "spacing", "padding"],
        selector: "settings-row-density",
    },
    SettingsRowDescriptor {
        id: SettingsRowId::Opacity,
        section: SettingsSectionId::Interface,
        group: "Window",
        label: "Opacity",
        keywords: &["opaque", "window", "terminal"],
        selector: "settings-row-opacity",
    },
    SettingsRowDescriptor {
        id: SettingsRowId::Blur,
        section: SettingsSectionId::Interface,
        group: "Window",
        label: "Blur",
        keywords: &["blurred", "background", "window", "glass"],
        selector: "settings-row-blur",
    },
    SettingsRowDescriptor {
        id: SettingsRowId::BackgroundImage,
        section: SettingsSectionId::Interface,
        group: "Window",
        label: "Background image",
        keywords: &["wallpaper", "picture", "photo", "backdrop"],
        selector: "settings-row-background-image",
    },
    SettingsRowDescriptor {
        id: SettingsRowId::SidebarDefaultState,
        section: SettingsSectionId::Interface,
        group: "Sidebar",
        label: "Default state",
        keywords: &[
            "sidebar",
            "expanded",
            "collapsed",
            "hidden",
            "shown",
            "new window",
            "launch",
            "startup",
            "workspaces",
        ],
        selector: "settings-row-sidebar-default-state",
    },
    SettingsRowDescriptor {
        id: SettingsRowId::OpenTabsNextToActive,
        section: SettingsSectionId::Interface,
        group: "Tabs",
        label: "Open new tabs next to the active tab",
        keywords: &[
            "tab",
            "tabs",
            "new tab",
            "position",
            "placement",
            "next",
            "after",
            "beside",
            "end",
            "order",
        ],
        selector: "settings-row-open-tabs-next-to-active",
    },
    SettingsRowDescriptor {
        id: SettingsRowId::TerminalFontFamily,
        section: SettingsSectionId::Font,
        group: "Typeface",
        label: "Family",
        keywords: &["typeface", "family", "monospace", "font"],
        selector: "settings-row-terminal-font-family",
    },
    SettingsRowDescriptor {
        id: SettingsRowId::TerminalBaseSize,
        section: SettingsSectionId::Font,
        group: "Typeface",
        label: "Size",
        keywords: &["points", "size", "bigger", "smaller", "zoom", "font"],
        selector: "settings-row-terminal-base-size",
    },
    SettingsRowDescriptor {
        id: SettingsRowId::TerminalLineHeight,
        section: SettingsSectionId::Font,
        group: "Typeface",
        label: "Line height",
        keywords: &["leading", "spacing", "line"],
        selector: "settings-row-terminal-line-height",
    },
    SettingsRowDescriptor {
        id: SettingsRowId::TerminalRegularWeight,
        section: SettingsSectionId::Font,
        group: "Weight",
        label: "Regular",
        keywords: &["weight", "font"],
        selector: "settings-row-terminal-regular-weight",
    },
    SettingsRowDescriptor {
        id: SettingsRowId::TerminalBoldWeight,
        section: SettingsSectionId::Font,
        group: "Weight",
        label: "Bold",
        keywords: &["weight", "font", "bold"],
        selector: "settings-row-terminal-bold-weight",
    },
    SettingsRowDescriptor {
        id: SettingsRowId::TerminalItalic,
        section: SettingsSectionId::Font,
        group: "Rendering",
        label: "Italic text",
        keywords: &["oblique", "slant", "italic"],
        selector: "settings-row-terminal-italic",
    },
    SettingsRowDescriptor {
        id: SettingsRowId::TerminalBoldAsBright,
        section: SettingsSectionId::Font,
        group: "Rendering",
        label: "Show bold text in bright colors",
        keywords: &["ansi", "bright", "bold", "colour"],
        selector: "settings-row-terminal-bold-as-bright",
    },
    SettingsRowDescriptor {
        id: SettingsRowId::AppearanceMode,
        section: SettingsSectionId::Themes,
        // The appearance and the theme it shows lead the page together and need no title: they
        // are what the page is about.
        group: "",
        label: "Appearance",
        keywords: &[
            "light",
            "dark",
            "auto",
            "automatic",
            "system",
            "mode",
            "interface",
            "chrome",
            "terminal",
        ],
        selector: "settings-row-appearance-mode",
    },
    SettingsRowDescriptor {
        id: SettingsRowId::TerminalTheme,
        section: SettingsSectionId::Themes,
        group: "",
        label: "Current theme",
        keywords: &[
            "color",
            "colour",
            "palette",
            "terminal theme",
            "ansi",
            "preview",
            "light",
            "dark",
            "unavailable",
            "fallback",
            "missing",
        ],
        selector: "settings-row-terminal-theme",
    },
    SettingsRowDescriptor {
        id: SettingsRowId::InstalledThemes,
        section: SettingsSectionId::Themes,
        group: "Themes",
        label: "Installed themes",
        keywords: &[
            "choose",
            "gallery",
            "remove",
            "delete",
            "get more",
            "download",
            "install",
            "update",
            "zed",
            "extension",
            "registry",
            "import",
            "file",
            "json",
        ],
        selector: "settings-row-installed-themes",
    },
    SettingsRowDescriptor {
        id: SettingsRowId::MicrophoneAccess,
        section: SettingsSectionId::Privacy,
        group: "Permissions",
        label: "Microphone access",
        keywords: &[
            "voice",
            "audio",
            "dictation",
            "speech",
            "record",
            "permission",
            "permissions",
            "privacy",
            "authorization",
            "allow",
            "denied",
        ],
        selector: "settings-row-microphone-access",
    },
    SettingsRowDescriptor {
        id: SettingsRowId::CameraAccess,
        section: SettingsSectionId::Privacy,
        group: "Permissions",
        label: "Camera access",
        keywords: &[
            "video",
            "webcam",
            "call",
            "record",
            "permission",
            "permissions",
            "privacy",
            "authorization",
            "allow",
            "denied",
        ],
        selector: "settings-row-camera-access",
    },
    SettingsRowDescriptor {
        id: SettingsRowId::ScreenRecordingAccess,
        section: SettingsSectionId::Privacy,
        group: "Permissions",
        label: "Screen recording",
        keywords: &[
            "computer use",
            "screenshot",
            "screen capture",
            "capture",
            "agent",
            "permission",
            "permissions",
            "privacy",
            "authorization",
            "allow",
            "denied",
            "troubleshoot",
            "reset",
        ],
        selector: "settings-row-screen-recording-access",
    },
    SettingsRowDescriptor {
        id: SettingsRowId::AccessibilityAccess,
        section: SettingsSectionId::Privacy,
        group: "Permissions",
        label: "Device control",
        keywords: &[
            "accessibility",
            "computer use",
            "data access",
            "click",
            "type",
            "input",
            "automation",
            "agent",
            "permission",
            "permissions",
            "privacy",
            "authorization",
            "allow",
            "denied",
            "troubleshoot",
            "reset",
        ],
        selector: "settings-row-accessibility-access",
    },
    SettingsRowDescriptor {
        id: SettingsRowId::NotificationAccess,
        section: SettingsSectionId::Privacy,
        group: "Notifications",
        label: "Notifications",
        keywords: &[
            "notification",
            "alert",
            "alerts",
            "banner",
            "notification center",
            "deliver quietly",
            "permission",
            "permissions",
            "privacy",
            "authorization",
            "allow",
            "denied",
        ],
        selector: "settings-row-notifications-access",
    },
    SettingsRowDescriptor {
        id: SettingsRowId::TerminalAttentionNotifications,
        section: SettingsSectionId::Privacy,
        group: "Notifications",
        label: "Terminal attention notifications",
        keywords: &[
            "notification",
            "notifications",
            "bell",
            "attention",
            "command finished",
            "alert",
            "background",
        ],
        selector: "settings-row-terminal-attention-notifications",
    },
    SettingsRowDescriptor {
        id: SettingsRowId::ClipboardWrites,
        section: SettingsSectionId::Privacy,
        group: "Clipboard",
        label: "Let terminal programs copy text",
        keywords: &[
            "clipboard",
            "copy",
            "paste",
            "ssh",
            "osc 52",
            "neovim",
            "tui",
        ],
        selector: "settings-row-clipboard-writes",
    },
    SettingsRowDescriptor {
        id: SettingsRowId::ClipboardReads,
        section: SettingsSectionId::Privacy,
        group: "Clipboard",
        label: "Let terminal programs read clipboard text",
        keywords: &[
            "clipboard",
            "copy",
            "paste",
            "ssh",
            "osc 52",
            "neovim",
            "tui",
        ],
        selector: "settings-row-clipboard-reads",
    },
    SettingsRowDescriptor {
        id: SettingsRowId::ShowRepositoryStatus,
        section: SettingsSectionId::Git,
        group: "Repository Status",
        label: "Show Repository Status",
        keywords: &[
            "git",
            "branch",
            "repository",
            "changes",
            "caption",
            "version control",
            "vcs",
        ],
        selector: "settings-row-show-repository-status",
    },
    SettingsRowDescriptor {
        id: SettingsRowId::ShowPullRequests,
        section: SettingsSectionId::Git,
        group: "Pull Requests",
        label: "Show Pull Requests",
        keywords: &["pull request", "pr", "github", "gh", "branch", "sidebar"],
        selector: "settings-row-show-pull-requests",
    },
    SettingsRowDescriptor {
        id: SettingsRowId::GitHubCli,
        section: SettingsSectionId::Git,
        group: "Pull Requests",
        label: "GitHub CLI",
        keywords: &["gh", "login", "auth", "sign in", "install", "enterprise"],
        selector: "settings-row-github-cli",
    },
    SettingsRowDescriptor {
        id: SettingsRowId::CoreStatus,
        section: SettingsSectionId::Machines,
        group: super::machine_list::CORE_GROUP,
        label: "Machine",
        keywords: &[
            "core",
            "spaceterm core",
            "status",
            "version",
            "update",
            "update spaceterm core",
            "core update",
            "upgrade",
            "check now",
            "needs update",
            "incompatible",
            "restore",
            "return to previous version",
            "finish update",
            "running",
            "start spaceterm core",
            "stop spaceterm core",
            "restart spaceterm core",
            "uninstall spaceterm core",
            "install",
            "connect",
            "disconnect",
            "reconnect",
            "check status",
            "unpair",
            "authorize",
            "service",
            "paired",
            "this mac",
            "this computer",
        ],
        selector: "settings-row-server-status",
    },
    SettingsRowDescriptor {
        id: SettingsRowId::CoreAutoStart,
        section: SettingsSectionId::Machines,
        group: super::machine_list::CORE_GROUP,
        label: "Start automatically",
        keywords: &[
            "start automatically",
            "start at login",
            "automatic",
            "startup",
            "login",
            "boot",
            "launch agent",
            "systemd",
            "linger",
            "service",
        ],
        selector: "settings-row-server-auto-start",
    },
    SettingsRowDescriptor {
        id: SettingsRowId::EndAllSessions,
        section: SettingsSectionId::Machines,
        group: super::machine_list::CORE_GROUP,
        label: "Terminal Sessions",
        keywords: &[
            "end all sessions",
            "end all",
            "end sessions",
            "sessions",
            "terminal sessions",
            "running",
            "kill",
            "shells",
            "clear",
            "scrollback",
        ],
        selector: "settings-row-end-all-sessions",
    },
    SettingsRowDescriptor {
        id: SettingsRowId::NetworkAccess,
        section: SettingsSectionId::Machines,
        group: super::machine_list::NETWORK_GROUP,
        label: "Network access",
        keywords: &[
            "network",
            "network access",
            "direct network",
            "listen",
            "address",
            "port",
            "ip",
            "lan",
            "wi-fi",
            "phone",
            "other devices",
        ],
        selector: "settings-row-network-access",
    },
    SettingsRowDescriptor {
        id: SettingsRowId::PairedDevices,
        section: SettingsSectionId::Machines,
        group: super::machine_list::NETWORK_GROUP,
        label: "Devices",
        keywords: &[
            "devices",
            "paired",
            "paired devices",
            "pair",
            "invite",
            "invite device",
            "invitation",
            "qr code",
            "phone",
            "unpair",
            "remove device",
        ],
        selector: "settings-row-paired-devices",
    },
    SettingsRowDescriptor {
        id: SettingsRowId::AllMachines,
        section: SettingsSectionId::Machines,
        group: super::machine_list::ALL_MACHINES_GROUP,
        label: "All Machines",
        keywords: &[
            "machines",
            "machine list",
            "computer",
            "machine",
            "select",
            "switch",
            "remote",
        ],
        selector: "settings-row-all-servers",
    },
    SettingsRowDescriptor {
        id: SettingsRowId::AddMachine,
        section: SettingsSectionId::Machines,
        group: super::machine_list::ALL_MACHINES_GROUP,
        label: "Add Machine\u{2026}",
        keywords: &[
            "add machine",
            "add",
            "new machine",
            "ssh",
            "openssh",
            "set up",
            "host",
            "invitation",
            "invite",
            "join",
            "pair",
            "connect",
            "remote",
        ],
        selector: "settings-row-add-server",
    },
    SettingsRowDescriptor {
        id: SettingsRowId::CommandLineTool,
        section: SettingsSectionId::Machines,
        group: super::machine_list::COMMAND_LINE_GROUP,
        label: "Command Line Tool",
        keywords: &[
            "command line tool",
            "command line",
            "cli",
            "spaceterm command",
            "terminal command",
            "install",
            "path",
            "launcher",
            "shell",
            "local bin",
        ],
        selector: "settings-row-command-line-tool",
    },
    // Git on the selected server follows the Servers rows, so a query for "server" that both
    // match equally opens Servers. Within Git these rows stay last.
    SettingsRowDescriptor {
        id: SettingsRowId::GitTool,
        section: SettingsSectionId::Git,
        // The heading names the selected server, whose Git this is.
        group: super::machine_list::GIT_CORE_GROUP,
        label: "Git",
        keywords: &[
            "version",
            "install",
            "installed",
            "not found",
            "xcode",
            "command line tools",
            "core",
        ],
        selector: "settings-row-git-tool",
    },
    SettingsRowDescriptor {
        id: SettingsRowId::MachineWorktreeLocation,
        section: SettingsSectionId::Git,
        group: super::machine_list::GIT_CORE_GROUP,
        label: "New Worktree Location",
        keywords: &[
            "core",
            "machine settings",
            "worktree",
            "worktrees",
            "path",
            "folder",
            "directory",
            "template",
            "branch",
            "repository",
        ],
        selector: "settings-row-server-worktree-location",
    },
    SettingsRowDescriptor {
        id: SettingsRowId::UpdateStatus,
        section: SettingsSectionId::Updates,
        // SpaceTerm's own row leads the page and needs no title: it is what the page is about.
        group: "",
        label: super::updates::SPACETERM_LABEL,
        keywords: &[
            "version",
            "last checked",
            "update",
            "upgrade",
            "restart",
            "install",
            "release",
            "about",
        ],
        selector: "settings-row-update-status",
    },
    SettingsRowDescriptor {
        id: SettingsRowId::AutomaticUpdateDownloads,
        section: SettingsSectionId::Updates,
        // SpaceTerm's own preferences share its card, so they visibly govern only SpaceTerm.
        group: "",
        label: crate::updates::copy::settings::AUTOMATIC_DOWNLOADS,
        keywords: &["automatic", "background", "download", "update", "auto"],
        selector: "settings-row-automatic-update-downloads",
    },
    SettingsRowDescriptor {
        id: SettingsRowId::UpdateCheckNow,
        section: SettingsSectionId::Updates,
        // Check Now covers SpaceTerm and each connected Machine. It shares SpaceTerm's card so
        // it stays in view above a long Machine list, and its label names both.
        group: "",
        label: crate::updates::copy::settings::CHECK_NOW_LABEL,
        keywords: &[
            "check",
            "check now",
            "check for updates",
            "machines",
            "core",
            "update",
        ],
        selector: "settings-row-update-check-now",
    },
    SettingsRowDescriptor {
        id: SettingsRowId::UpdateCheckInterval,
        section: SettingsSectionId::Updates,
        group: "",
        label: crate::updates::copy::settings::CHECK_INTERVAL,
        keywords: &[
            "frequency",
            "interval",
            "hourly",
            "daily",
            "schedule",
            "update",
        ],
        selector: "settings-row-update-check-interval",
    },
    SettingsRowDescriptor {
        id: SettingsRowId::CoreUpdates,
        section: SettingsSectionId::Updates,
        group: crate::updates::copy::settings::CORE_HEADING,
        label: crate::updates::copy::settings::CORE_HEADING,
        keywords: &[
            "core",
            "machine",
            "machines",
            "server",
            "restart",
            "restart core",
            "version",
            "update",
        ],
        selector: "settings-row-core-updates",
    },
    SettingsRowDescriptor {
        id: SettingsRowId::SettingsFile,
        section: SettingsSectionId::Advanced,
        group: "Settings File",
        label: "Settings file",
        keywords: &[
            "json", "edit", "editor", "source", "raw", "text", "file", "path", "location",
            "reload", "refresh", "advanced",
        ],
        selector: "settings-row-settings-file",
    },
    SettingsRowDescriptor {
        id: SettingsRowId::ExportSettings,
        section: SettingsSectionId::Advanced,
        group: "Transfer",
        label: "Export settings",
        keywords: &[
            "export", "backup", "save", "copy", "file", "transfer", "migrate",
        ],
        selector: "settings-row-export-settings",
    },
    SettingsRowDescriptor {
        id: SettingsRowId::ImportSettings,
        section: SettingsSectionId::Advanced,
        group: "Transfer",
        label: "Import settings",
        keywords: &[
            "import", "restore", "backup", "load", "file", "transfer", "migrate",
        ],
        selector: "settings-row-import-settings",
    },
    SettingsRowDescriptor {
        id: SettingsRowId::UninstallSpaceTerm,
        section: SettingsSectionId::Advanced,
        group: "Uninstall",
        label: "Uninstall SpaceTerm",
        keywords: &["uninstall", "remove", "delete", "trash", "core", "app"],
        selector: "settings-row-uninstall-spaceterm",
    },
    SettingsRowDescriptor {
        id: SettingsRowId::ResetAllSettings,
        section: SettingsSectionId::Advanced,
        group: "Reset",
        label: "Reset all settings",
        keywords: &[
            "reset",
            "defaults",
            "factory",
            "clear",
            "start over",
            "restore",
        ],
        selector: "settings-row-reset-all-settings",
    },
];

/// The titled box each Command's row shares with the other Commands of its group.
const fn shortcut_group(group: CommandGroup) -> &'static str {
    match group {
        CommandGroup::Workspace => "Workspaces",
        CommandGroup::Tab => "Tabs",
        CommandGroup::Pane => "Panes",
        CommandGroup::Terminal => "Terminal",
        CommandGroup::View => "View",
        CommandGroup::Help => "Help",
    }
}

const SHORTCUT_KEYWORDS: &[&str] = &["shortcut", "keyboard", "keybinding", "hotkey"];

/// One row per Command, in [`Command::ALL`] order, which already runs group by group.
macro_rules! shortcut_rows {
    ($($command:ident => $slug:literal),+ $(,)?) => {
        const SHORTCUT_ROWS: &[SettingsRowDescriptor] = &[
            $(
                SettingsRowDescriptor {
                    id: SettingsRowId::Shortcut(Command::$command),
                    section: SettingsSectionId::Keybindings,
                    group: shortcut_group(Command::$command.group()),
                    label: Command::$command.label(),
                    keywords: SHORTCUT_KEYWORDS,
                    selector: concat!("settings-row-shortcut-", $slug),
                },
            )+
        ];
    };
}

shortcut_rows! {
    ChooseWorkspace => "choose-workspace",
    NewScratchWorkspace => "new-scratch-workspace",
    NewWorkspace => "new-workspace",
    NewRemoteWorkspace => "new-remote-workspace",
    NewWorktree => "new-worktree",
    NewWorkspaceInGroup => "new-workspace-in-group",
    NewScratchWorkspaceInGroup => "new-scratch-workspace-in-group",
    NextWorkspaceInGroup => "next-workspace-in-group",
    PreviousWorkspaceInGroup => "previous-workspace-in-group",
    KillWorkspace => "kill-workspace",
    ActivateWorkspace1 => "activate-workspace-1",
    ActivateWorkspace2 => "activate-workspace-2",
    ActivateWorkspace3 => "activate-workspace-3",
    ActivateWorkspace4 => "activate-workspace-4",
    ActivateWorkspace5 => "activate-workspace-5",
    ActivateWorkspace6 => "activate-workspace-6",
    ActivateWorkspace7 => "activate-workspace-7",
    ActivateWorkspace8 => "activate-workspace-8",
    ActivateWorkspace9 => "activate-workspace-9",
    NewTab => "new-tab",
    CloseTab => "close-tab",
    ActivateTab1 => "activate-tab-1",
    ActivateTab2 => "activate-tab-2",
    ActivateTab3 => "activate-tab-3",
    ActivateTab4 => "activate-tab-4",
    ActivateTab5 => "activate-tab-5",
    ActivateTab6 => "activate-tab-6",
    ActivateTab7 => "activate-tab-7",
    ActivateTab8 => "activate-tab-8",
    ActivateTab9 => "activate-tab-9",
    NextTab => "next-tab",
    PreviousTab => "previous-tab",
    MoveTabRight => "move-tab-right",
    MoveTabLeft => "move-tab-left",
    ClosePane => "close-pane",
    SplitRight => "split-right",
    SplitDown => "split-down",
    FocusPaneLeft => "focus-pane-left",
    FocusPaneRight => "focus-pane-right",
    FocusPaneUp => "focus-pane-up",
    FocusPaneDown => "focus-pane-down",
    FocusPreviousPane => "focus-previous-pane",
    FocusNextPane => "focus-next-pane",
    TogglePaneZoom => "toggle-pane-zoom",
    ShowRepositoryStatus => "show-repository-status",
    OpenTerminalFind => "open-terminal-find",
    FindNext => "find-next",
    FindPrevious => "find-previous",
    ClearTerminalScreenAndScrollback => "clear-terminal-screen-and-scrollback",
    ScrollPageUp => "scroll-page-up",
    ScrollPageDown => "scroll-page-down",
    ScrollToTop => "scroll-to-top",
    ScrollToBottom => "scroll-to-bottom",
    IncreaseTerminalFontSize => "increase-terminal-font-size",
    DecreaseTerminalFontSize => "decrease-terminal-font-size",
    ResetTerminalFontSize => "reset-terminal-font-size",
    ToggleSidebar => "toggle-sidebar",
    ToggleSidebarFocus => "toggle-sidebar-focus",
    KeyboardShortcuts => "keyboard-shortcuts",
    About => "about",
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[gpui::test]
    fn privacy_description_promises_only_host_features(cx: &mut gpui::TestAppContext) {
        let desktop = cx.read(crate::desktop_profile::testing_presentation);
        assert_eq!(
            SettingsSectionId::Privacy.description(&desktop),
            "System permissions, notifications, and clipboard access."
        );
        let desktop =
            desktop.without_features(&[crate::desktop_profile::HostFeature::SystemPermissions]);
        assert_eq!(
            SettingsSectionId::Privacy.description(&desktop),
            "Notifications and clipboard access."
        );
    }

    /// Searches as on macOS 27 and later; the naming tests below cover earlier systems.
    fn matching_rows(query: &str) -> Vec<SettingsRowId> {
        super::matching_rows(query, AccessibilityNaming::DeviceControl)
    }

    fn matching_row_matches(query: &str) -> Vec<SettingsRowMatch> {
        super::matching_row_matches(query, AccessibilityNaming::DeviceControl)
    }

    /// The Accessibility row carries the name System Settings shows on the running system.
    #[test]
    fn the_accessibility_row_follows_the_system_name() {
        let row = SettingsRowId::AccessibilityAccess.descriptor();
        assert_eq!(
            row.label(AccessibilityNaming::Accessibility),
            "Accessibility"
        );
        assert_eq!(
            row.label(AccessibilityNaming::DeviceControl),
            "Device control"
        );

        let matched =
            super::matching_row_matches("accessibility", AccessibilityNaming::Accessibility);
        assert_eq!(matched[0].id, SettingsRowId::AccessibilityAccess);
        assert!(
            !matched[0].matched_indices.is_empty(),
            "the presented label carries the match"
        );
    }

    macro_rules! preference_rows {
        ($($variant:ident),+ $(,)?) => {
            fn every_row() -> Vec<SettingsRowId> {
                fn preference(id: SettingsRowId) -> Option<SettingsRowId> {
                    match id {
                        $(SettingsRowId::$variant => Some(SettingsRowId::$variant),)+
                        SettingsRowId::Shortcut(_) => None,
                    }
                }
                [$(SettingsRowId::$variant,)+]
                    .into_iter()
                    .map(|id| preference(id).expect("preference identity"))
                    .chain(Command::ALL.map(SettingsRowId::Shortcut))
                    .collect()
            }
        };
    }

    preference_rows! {
        AppearanceMode,
        Opacity,
        Blur,
        BackgroundImage,
        Density,
        SidebarDefaultState,
        OpenTabsNextToActive,
        TerminalTheme,
        TerminalFontFamily,
        TerminalBaseSize,
        TerminalLineHeight,
        TerminalRegularWeight,
        TerminalBoldWeight,
        TerminalItalic,
        TerminalBoldAsBright,
        InstalledThemes,
        MicrophoneAccess,
        CameraAccess,
        ScreenRecordingAccess,
        AccessibilityAccess,
        NotificationAccess,
        TerminalAttentionNotifications,
        ClipboardWrites,
        ClipboardReads,
        ShowRepositoryStatus,
        GitTool,
        ShowPullRequests,
        GitHubCli,
        CoreStatus,
        CoreAutoStart,
        EndAllSessions,
        NetworkAccess,
        PairedDevices,
        AllMachines,
        AddMachine,
        CommandLineTool,
        MachineWorktreeLocation,
        UpdateStatus,
        AutomaticUpdateDownloads,
        UpdateCheckNow,
        UpdateCheckInterval,
        CoreUpdates,
        SettingsFile,
        ExportSettings,
        ImportSettings,
        UninstallSpaceTerm,
        ResetAllSettings,
    }

    #[test]
    fn every_row_identity_is_listed_exactly_once() {
        let every_row = every_row();
        for &id in &every_row {
            let listed = rows().filter(|row| row.id == id).count();
            assert_eq!(listed, 1, "{id:?} should be listed exactly once");
        }
        assert_eq!(rows().count(), every_row.len());
    }

    #[test]
    fn shortcut_rows_follow_command_order_in_the_keybindings_section() {
        assert!(
            SHORTCUT_ROWS
                .iter()
                .map(|row| row.id)
                .eq(Command::ALL.map(SettingsRowId::Shortcut))
        );
        for row in SHORTCUT_ROWS {
            let SettingsRowId::Shortcut(command) = row.id else {
                unreachable!()
            };
            assert_eq!(row.section, SettingsSectionId::Keybindings);
            assert_eq!(row.label, command.label());
        }
    }

    #[test]
    fn every_row_selector_is_unique() {
        let selectors = rows().map(|row| row.selector).collect::<HashSet<_>>();

        assert_eq!(selectors.len(), rows().count());
    }

    #[test]
    fn every_row_belongs_to_a_presented_section() {
        for row in rows() {
            assert!(SettingsSectionId::ALL.contains(&row.section));
        }
    }

    #[test]
    fn every_section_presents_at_least_one_row() {
        for section in SettingsSectionId::ALL {
            assert!(
                rows().any(|row| row.section == section),
                "{section:?} has no rows"
            );
        }
    }

    /// Rendering makes one box per run of neighbouring rows sharing a group, so a group that
    /// appears twice in one section would silently become two identical boxes.
    #[test]
    fn every_group_occupies_one_run_of_the_table() {
        let mut seen = HashSet::new();
        let mut previous: Option<(SettingsSectionId, &str)> = None;
        for row in rows() {
            let current = (row.section, row.group);
            if previous == Some(current) {
                continue;
            }
            assert!(
                seen.insert(current),
                "{current:?} is split across the table"
            );
            previous = Some(current);
        }
    }

    #[test]
    fn an_empty_query_matches_every_row() {
        assert_eq!(matching_rows("   ").len(), rows().count());
    }

    #[test]
    fn a_label_query_matches_only_the_relevant_rows() {
        assert_eq!(
            matching_rows("line height"),
            vec![SettingsRowId::TerminalLineHeight]
        );
    }

    #[test]
    fn chrome_search_matches_only_appearance_mode() {
        assert_eq!(matching_rows("chrome"), vec![SettingsRowId::AppearanceMode]);
    }

    #[test]
    fn theme_search_matches_only_the_themes_section() {
        assert_eq!(
            matching_rows("theme").into_iter().collect::<HashSet<_>>(),
            HashSet::from([SettingsRowId::TerminalTheme, SettingsRowId::InstalledThemes,])
        );
    }

    #[test]
    fn terminal_theme_search_reaches_the_current_theme() {
        assert_eq!(
            matching_rows("terminal theme"),
            vec![SettingsRowId::TerminalTheme]
        );
    }

    #[test]
    fn a_wallpaper_query_reaches_the_background_image() {
        for query in ["background image", "wallpaper", "photo"] {
            assert_eq!(
                matching_rows(query).first(),
                Some(&SettingsRowId::BackgroundImage),
                "{query:?} should rank the background image first"
            );
        }
    }

    #[test]
    fn blur_search_matches_only_blur() {
        assert_eq!(matching_rows("blur"), vec![SettingsRowId::Blur]);
    }

    #[test]
    fn interface_search_matches_only_appearance_mode() {
        assert_eq!(
            matching_rows("interface"),
            vec![SettingsRowId::AppearanceMode]
        );
    }

    #[test]
    fn a_keyword_query_reaches_a_row_whose_label_omits_the_word() {
        assert!(matching_rows("leading").contains(&SettingsRowId::TerminalLineHeight));
        assert!(matching_rows("registry").contains(&SettingsRowId::InstalledThemes));
        assert!(matching_rows("import").contains(&SettingsRowId::InstalledThemes));
        assert!(matching_rows("automatic").contains(&SettingsRowId::AppearanceMode));
        for (query, expected) in [
            ("accessibility", SettingsRowId::AccessibilityAccess),
            ("voice", SettingsRowId::MicrophoneAccess),
        ] {
            assert_eq!(matching_rows(query).first(), Some(&expected), "{query}");
        }
    }

    /// The diagnostics notice is not a row of its own, so the words a person searches for when a
    /// theme is missing reach the theme selection it describes.
    #[test]
    fn a_missing_theme_query_reaches_the_theme_selection() {
        assert!(matching_rows("fallback").contains(&SettingsRowId::TerminalTheme));
    }

    /// A person whose voice tool cannot hear them searches for what they were doing, not for the
    /// name of the permission.
    #[test]
    fn a_voice_query_reaches_microphone_access() {
        for query in [
            "microphone",
            "Mic",
            "voice",
            "dictation",
            "privacy",
            "permissions",
        ] {
            let matches = matching_rows(query);
            assert_eq!(
                matches.first(),
                Some(&SettingsRowId::MicrophoneAccess),
                "{query:?} should rank microphone access first"
            );
        }
    }

    /// A person whose program cannot see or control the screen searches for what the program
    /// does, for the permission's name in System Settings, or for a common use of both.
    /// A person whose video tool shows no picture searches for what they were doing.
    #[test]
    fn a_video_query_reaches_camera_access() {
        for query in ["camera", "webcam", "video"] {
            assert_eq!(
                matching_rows(query).first(),
                Some(&SettingsRowId::CameraAccess),
                "{query:?} should rank camera access first"
            );
        }
    }

    #[test]
    fn a_permission_query_reaches_its_row() {
        for (query, row) in [
            ("screen recording", SettingsRowId::ScreenRecordingAccess),
            ("screenshot", SettingsRowId::ScreenRecordingAccess),
            ("accessibility", SettingsRowId::AccessibilityAccess),
            ("device control", SettingsRowId::AccessibilityAccess),
            ("click", SettingsRowId::AccessibilityAccess),
        ] {
            assert_eq!(
                matching_rows(query).first(),
                Some(&row),
                "{query:?} should rank {row:?} first"
            );
        }
        let common_use = matching_rows("computer use");
        for row in [
            SettingsRowId::ScreenRecordingAccess,
            SettingsRowId::AccessibilityAccess,
        ] {
            assert!(
                common_use.contains(&row),
                "computer use should reach {row:?}"
            );
        }
    }

    /// A person whose notifications never appear searches for the system's words for them, and
    /// a person tired of them searches for what triggers them.
    #[test]
    fn a_notification_query_reaches_its_row() {
        for (query, row) in [
            ("notifications", SettingsRowId::NotificationAccess),
            ("notification center", SettingsRowId::NotificationAccess),
            ("alerts", SettingsRowId::NotificationAccess),
            ("banner", SettingsRowId::NotificationAccess),
            ("bell", SettingsRowId::TerminalAttentionNotifications),
            (
                "command finished",
                SettingsRowId::TerminalAttentionNotifications,
            ),
            ("attention", SettingsRowId::TerminalAttentionNotifications),
        ] {
            assert_eq!(
                matching_rows(query).first(),
                Some(&row),
                "{query:?} should rank {row:?} first"
            );
        }
    }

    #[test]
    fn a_command_query_reaches_its_shortcut_row() {
        assert_eq!(
            matching_rows("close tab").first(),
            Some(&SettingsRowId::Shortcut(Command::CloseTab))
        );
        assert_eq!(
            matching_rows("split right").first(),
            Some(&SettingsRowId::Shortcut(Command::SplitRight))
        );
    }

    #[test]
    fn a_shortcut_query_reaches_every_command() {
        for query in ["shortcut", "keyboard", "hotkey"] {
            let matches = matching_rows(query);
            for command in Command::ALL {
                assert!(
                    matches.contains(&SettingsRowId::Shortcut(command)),
                    "{query:?} should reach {command:?}"
                );
            }
        }
    }

    #[test]
    fn a_section_name_is_not_an_implicit_search_target() {
        let matches = matching_rows("terminal");

        assert!(!matches.contains(&SettingsRowId::TerminalBaseSize));
    }

    #[test]
    fn a_group_title_is_not_an_implicit_search_target() {
        assert!(matching_rows("rendering").is_empty());
    }

    #[test]
    fn label_matches_report_character_indices() {
        let matched = matching_row_matches("line");

        assert_eq!(matched[0].id, SettingsRowId::TerminalLineHeight);
        assert_eq!(matched[0].matched_indices, vec![0, 1, 2, 3]);
    }

    #[test]
    fn non_empty_matches_are_ranked_by_descending_score() {
        let matched = matching_row_matches("font");

        assert!(
            matched
                .windows(2)
                .all(|pair| pair[0].score >= pair[1].score)
        );
    }

    #[test]
    fn an_unmatched_query_matches_nothing() {
        assert!(matching_rows("kubernetes").is_empty());
    }

    /// The Advanced rows answer what a person looking to act on all of Settings types.
    #[test]
    fn a_whole_settings_query_reaches_the_advanced_rows() {
        for (query, row) in [
            ("json", SettingsRowId::SettingsFile),
            ("export", SettingsRowId::ExportSettings),
            ("backup", SettingsRowId::ExportSettings),
            ("restore", SettingsRowId::ImportSettings),
            ("reset all", SettingsRowId::ResetAllSettings),
            ("factory", SettingsRowId::ResetAllSettings),
            ("uninstall", SettingsRowId::UninstallSpaceTerm),
        ] {
            assert!(
                matching_rows(query).contains(&row),
                "{query:?} should reach {row:?}"
            );
        }
    }

    #[test]
    fn a_git_query_reaches_the_git_rows() {
        for (query, row) in [
            ("git", SettingsRowId::ShowRepositoryStatus),
            ("branch", SettingsRowId::ShowRepositoryStatus),
            ("pull request", SettingsRowId::ShowPullRequests),
            ("gh", SettingsRowId::GitHubCli),
            ("command line tools", SettingsRowId::GitTool),
            // "login" also means the GitHub CLI's sign in, so it reaches both rows.
            ("login", SettingsRowId::GitHubCli),
            ("login", SettingsRowId::CoreAutoStart),
        ] {
            assert!(
                matching_rows(query).contains(&row),
                "{query:?} should reach {row:?}"
            );
        }
    }

    #[test]
    fn a_machine_query_reaches_the_machine_rows() {
        for (query, row) in [
            ("start at login", SettingsRowId::CoreAutoStart),
            ("end all", SettingsRowId::EndAllSessions),
            ("invite device", SettingsRowId::PairedDevices),
            ("other devices", SettingsRowId::NetworkAccess),
        ] {
            assert_eq!(
                matching_rows(query).first(),
                Some(&row),
                "{query:?} should rank {row:?} first"
            );
        }
    }

    /// A person searches for an action by the name its button or menu entry shows.
    #[test]
    fn a_search_for_a_visible_core_action_reaches_the_machine_row() {
        for query in [
            "Start SpaceTerm Core",
            "Stop SpaceTerm Core",
            "Restart SpaceTerm Core",
            "Update SpaceTerm Core",
            "Uninstall SpaceTerm Core",
        ] {
            assert_eq!(
                matching_rows(query).first(),
                Some(&SettingsRowId::CoreStatus),
                "{query:?} should rank {:?} first",
                SettingsRowId::CoreStatus
            );
        }
    }

    /// Settings Search is one of the ways in to Add Machine, for a person who never opens the
    /// machine picker.
    #[test]
    fn an_add_machine_query_reaches_add_machine_first() {
        for query in ["add machine", "join"] {
            assert_eq!(
                matching_rows(query).first(),
                Some(&SettingsRowId::AddMachine),
                "{query:?} should rank Add Machine first"
            );
        }
    }
}
