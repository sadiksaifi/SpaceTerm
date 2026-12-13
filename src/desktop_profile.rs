//! Validated desktop policy supplied by host composition, with no host detection.
pub(crate) mod default_keymap;

use std::rc::Rc;

use crate::keybindings::{KeybindingPreferences, KeymapProfile, Shortcut};
use crate::platform::keyboard_layout::KeyboardLayout;
use gpui::{Action, App, KeyContext, Keymap, Modifiers, OperatingSystem, SharedString};
use spaceterm_ui::{
    ComboBoxKeybindingProfile, CommandPaletteKeybindingProfile, MenuKeybindingProfile,
    ModalDesktopPolicy, ModalKeybindingProfile, TextInputKeybindingProfile,
};

#[derive(Clone, Copy)]
pub(crate) struct DesktopWording {
    pub(crate) file_preview: &'static str,
    /// This computer's name beside other machines, as the sidebar heads its Workspaces.
    pub(crate) this_computer: &'static str,
    /// This computer inside a sentence, such as "this Mac".
    pub(crate) this_computer_phrase: &'static str,
    /// The command that opens System Directory Selection.
    pub(crate) system_directory_selection: &'static str,
    /// What Settings > Uninstall SpaceTerm removes from this computer, as its row's description.
    pub(crate) uninstall_description: &'static str,
    /// What the person does to remove SpaceTerm after Uninstall removed SpaceTerm Core but not
    /// the app, inside a sentence, such as "move SpaceTerm to the Trash".
    pub(crate) uninstall_app_remedy: &'static str,
}

pub(crate) trait ShortcutFormatter {
    /// Presents one key with its modifiers. The key is GPUI's lowercase key name, such as `k`,
    /// `enter`, or `f5`.
    fn format_chord(
        &self,
        modifiers: Modifiers,
        key: &str,
        layout: &KeyboardLayout,
    ) -> SharedString;
    fn format_modifiers(&self, modifiers: Modifiers) -> SharedString;
}

/// Uppercase shortcut keys without turning a single layout key into several characters.
pub(crate) fn uppercase_shortcut_key(key: &str) -> String {
    let uppercase = key.to_uppercase();
    if key.chars().count() == 1 && uppercase.chars().count() != 1 {
        key.to_owned()
    } else {
        uppercase
    }
}

/// Which installed binding a desktop presents for an action.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ShortcutSelection {
    /// The binding GPUI's native application menu shows, so hints agree with the menu bar.
    #[cfg_attr(
        not(target_os = "macos"),
        allow(
            dead_code,
            reason = "only a desktop with a native menu bar composes this selection"
        )
    )]
    NativeMenu,
    /// The binding that reaches the terminal first, for a desktop without a native menu whose
    /// text fields use other chords than the terminal.
    #[cfg_attr(
        target_os = "macos",
        allow(
            dead_code,
            reason = "only the Linux desktop, which has no native menu bar, composes this selection"
        )
    )]
    TerminalSurface,
}

/// A desktop capability supplied by host composition.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum HostFeature {
    ApplicationMenuBar,
    Updates,
    CaptureAccess,
    SystemPermissions,
}

/// A local calendar time: year, month from 0, day of the month, hour and minute.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct LocalTime {
    pub(crate) year: i32,
    pub(crate) month: usize,
    pub(crate) day: u32,
    pub(crate) hour: u32,
    pub(crate) minute: u32,
}

#[derive(Clone)]
pub(crate) struct DesktopPresentation {
    wording: DesktopWording,
    formatter: Rc<dyn ShortcutFormatter>,
    selection: ShortcutSelection,
    shortcuts: Vec<PresentedShortcut>,
    layout: KeyboardLayout,
    /// Features this desktop has no equivalent for; their surfaces are omitted rather than shown
    /// as unavailable.
    absent_features: &'static [HostFeature],
    local_time: fn(u64) -> Option<LocalTime>,
}

struct PresentedShortcut {
    action: Box<dyn Action>,
    display: SharedString,
}

impl Clone for PresentedShortcut {
    fn clone(&self) -> Self {
        Self {
            action: self.action.boxed_clone(),
            display: self.display.clone(),
        }
    }
}

impl DesktopPresentation {
    pub(crate) fn new(
        wording: DesktopWording,
        formatter: Rc<dyn ShortcutFormatter>,
        selection: ShortcutSelection,
        absent_features: &'static [HostFeature],
        local_time: fn(u64) -> Option<LocalTime>,
    ) -> Self {
        Self {
            wording,
            formatter,
            selection,
            shortcuts: Vec::new(),
            layout: KeyboardLayout::default(),
            absent_features,
            local_time,
        }
    }

    /// Replaces the features this desktop has no equivalent for.
    #[cfg(test)]
    pub(crate) const fn without_features(mut self, absent: &'static [HostFeature]) -> Self {
        self.absent_features = absent;
        self
    }

    /// Whether this desktop has `feature`. A present feature keeps its surfaces even while its
    /// capability is unavailable, so they can explain why.
    pub(crate) fn has_feature(&self, feature: HostFeature) -> bool {
        !self.absent_features.contains(&feature)
    }

    pub(crate) fn get(cx: &App) -> &Self {
        cx.global::<Self>()
    }

    pub(crate) fn local_time(&self, unix_seconds: u64) -> Option<LocalTime> {
        (self.local_time)(unix_seconds)
    }

    pub(crate) const fn wording(&self) -> DesktopWording {
        self.wording
    }

    pub(crate) fn shortcut(&self, action: &dyn Action) -> Option<SharedString> {
        self.shortcuts
            .iter()
            .find(|entry| entry.action.partial_eq(action))
            .map(|entry| entry.display.clone())
    }

    pub(crate) fn format(&self, shortcut: &Shortcut) -> SharedString {
        self.formatter
            .format_chord(shortcut.modifiers(), shortcut.key(), &self.layout)
    }

    /// Presents a chord that need not be a valid [`Shortcut`], such as one a recorder refused.
    pub(crate) fn format_keystroke(&self, keystroke: &gpui::Keystroke) -> SharedString {
        self.formatter.format_chord(
            keystroke.modifiers,
            &keystroke.key.to_ascii_lowercase(),
            &self.layout,
        )
    }

    pub(crate) fn format_modifiers(&self, modifiers: Modifiers) -> SharedString {
        self.formatter.format_modifiers(modifiers)
    }

    pub(crate) fn refresh(&mut self, cx: &App) {
        if cx.has_global::<crate::keybindings::runtime::KeymapRuntime>() {
            self.layout = crate::keybindings::runtime::KeymapRuntime::profile(cx)
                .layout()
                .clone();
        }
        self.refresh_keymap(&cx.key_bindings().borrow(), cx.platform_info().os);
    }

    fn refresh_keymap(&mut self, keymap: &Keymap, os: OperatingSystem) {
        self.shortcuts.clear();
        for binding in keymap.bindings() {
            let action = binding.action();
            if self
                .shortcuts
                .iter()
                .any(|entry| entry.action.partial_eq(action))
            {
                continue;
            }
            let shortcut = match self.selection {
                ShortcutSelection::NativeMenu => installed_shortcut(keymap, action, os),
                ShortcutSelection::TerminalSurface => {
                    selected_shortcut(keymap, action, Some(crate::ui::TERMINAL_KEY_CONTEXT), os)
                }
            };
            if let Some(shortcut) = shortcut {
                self.shortcuts.push(PresentedShortcut {
                    action: action.boxed_clone(),
                    display: self.format(&shortcut),
                });
            }
        }
    }
}

/// Match GPUI's native menu selection among presentable bindings: first default-context
/// match, or first binding. Terminal chords are presented only when the host explicitly
/// installed a fixed application binding, such as F11 for full screen. `os` is the host whose
/// default contexts GPUI matches bindings in.
pub(crate) fn installed_shortcut(
    keymap: &Keymap,
    action: &dyn Action,
    os: OperatingSystem,
) -> Option<Shortcut> {
    selected_shortcut(keymap, action, None, os)
}

/// The native menu selection with `surface` joining GPUI's default contexts.
fn selected_shortcut(
    keymap: &Keymap,
    action: &dyn Action,
    surface: Option<&str>,
    os: OperatingSystem,
) -> Option<Shortcut> {
    let mut context = KeyContext::new_with_defaults(os);
    for name in ["Workspace", "Pane", "Editor"].into_iter().chain(surface) {
        context.add(name);
    }
    let contexts = [context];
    let mut bindings = keymap.bindings_for_action(action).filter_map(|binding| {
        let [keystroke] = binding.keystrokes() else {
            return None;
        };
        let shortcut = Shortcut::from_keystroke(keystroke.inner()).ok()?;
        (binding.meta() == Some(crate::keybindings::FIXED_BINDINGS)
            || crate::keybindings::is_presentable(&shortcut))
        .then_some((binding, shortcut))
    });
    let first = bindings.next()?;
    let matches = |binding: &gpui::KeyBinding| {
        binding
            .predicate()
            .is_none_or(|predicate| predicate.eval(&contexts))
    };
    let (_, shortcut) = if matches(first.0) {
        first
    } else {
        bindings
            .find(|(binding, _)| matches(binding))
            .unwrap_or(first)
    };
    Some(shortcut)
}
impl gpui::Global for DesktopPresentation {}

pub(crate) struct DesktopProfile {
    presentation: DesktopPresentation,
    modal_policy: ModalDesktopPolicy,
    control_keys: ControlKeybindingProfiles,
    keymap: KeymapProfile,
    locale: std::rc::Rc<dyn crate::platform::locale::LocaleDirection>,
    fonts: crate::host_fonts::HostFonts,
}

#[derive(Clone, Copy)]
pub(crate) struct ControlKeybindingProfiles {
    modal: ModalKeybindingProfile,
    menu: MenuKeybindingProfile,
    command_palette: CommandPaletteKeybindingProfile,
    combo_box: ComboBoxKeybindingProfile,
    text_input: TextInputKeybindingProfile,
}

impl ControlKeybindingProfiles {
    pub(crate) const fn new(
        modal: ModalKeybindingProfile,
        menu: MenuKeybindingProfile,
        command_palette: CommandPaletteKeybindingProfile,
        combo_box: ComboBoxKeybindingProfile,
        text_input: TextInputKeybindingProfile,
    ) -> Self {
        Self {
            modal,
            menu,
            command_palette,
            combo_box,
            text_input,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub(crate) enum DesktopProfileError {
    #[error("desktop policy and capabilities disagree")]
    InvalidCombination,
}
impl DesktopProfile {
    pub(crate) fn new(
        modal_policy: ModalDesktopPolicy,
        control_keys: ControlKeybindingProfiles,
        keymap: KeymapProfile,
        presentation: DesktopPresentation,
        locale: std::rc::Rc<dyn crate::platform::locale::LocaleDirection>,
    ) -> Self {
        Self {
            presentation,
            modal_policy,
            control_keys,
            keymap,
            locale,
            fonts: crate::host_fonts::HostFonts::default(),
        }
    }

    pub(crate) fn with_fonts(mut self, fonts: crate::host_fonts::HostFonts) -> Self {
        self.fonts = fonts;
        self
    }
    pub(crate) fn install(&self, cx: &mut App) -> KeymapProfile {
        cx.set_global(self.fonts.clone());
        let mut keymap = self.keymap.clone();
        if let Err(error) = keymap.refresh_layout(cx.keyboard_layout()) {
            eprintln!("failed to install keyboard layout: {error}");
        }
        let mut presentation = self.presentation.clone();
        presentation.layout = keymap.layout().clone();
        cx.set_global(presentation);
        spaceterm_ui::install_pointer_conventions(
            cx,
            match keymap.terminal_conventions() {
                crate::keybindings::TerminalConventions::CommandShortcuts => {
                    spaceterm_ui::PointerConventions::ControlClickSecondary
                }
                crate::keybindings::TerminalConventions::ControlShiftShortcuts => {
                    spaceterm_ui::PointerConventions::SecondaryButton
                }
            },
        );
        spaceterm_ui::install_modal_policy(
            cx,
            self.modal_policy
                .with_text_direction(self.locale.text_direction()),
        );
        spaceterm_ui::install_menu_keybindings(cx, self.control_keys.menu);
        spaceterm_ui::install_command_palette_keybindings(cx, self.control_keys.command_palette);
        spaceterm_ui::install_portable_combo_box_keybindings(cx);
        spaceterm_ui::install_combo_box_keybindings(cx, self.control_keys.combo_box);
        spaceterm_ui::install_portable_modal_keybindings(cx);
        spaceterm_ui::install_modal_keybindings(cx, self.control_keys.modal);
        spaceterm_ui::install_text_input_keybindings(cx, self.control_keys.text_input);
        spaceterm_ui::install_text_area_keybindings(cx, self.control_keys.text_input);
        cx.bind_keys(
            keymap
                .resolve(&KeybindingPreferences::default())
                .key_bindings(),
        );
        cx.bind_keys(keymap.control_bindings(cx));
        cx.bind_keys(keymap.fixed_bindings(cx));
        keymap
    }
}

#[cfg(test)]
struct TestingShortcutFormatter;

#[cfg(test)]
impl ShortcutFormatter for TestingShortcutFormatter {
    fn format_chord(&self, modifiers: Modifiers, key: &str, _: &KeyboardLayout) -> SharedString {
        let key = match key {
            "enter" => "Enter".to_owned(),
            "space" => "Space".to_owned(),
            "tab" => "Tab".to_owned(),
            _ => uppercase_shortcut_key(key),
        };
        let modifiers = self.format_modifiers(modifiers);
        if modifiers.is_empty() {
            key.into()
        } else {
            format!("{modifiers}+{key}").into()
        }
    }

    fn format_modifiers(&self, modifiers: Modifiers) -> SharedString {
        [
            (modifiers.platform, "Primary"),
            (modifiers.control, "Ctrl"),
            (modifiers.alt, "Alt"),
            (modifiers.shift, "Shift"),
        ]
        .into_iter()
        .filter_map(|(enabled, label)| enabled.then_some(label))
        .collect::<Vec<_>>()
        .join("+")
        .into()
    }
}

/// A System Reserved table for tests, standing in for a host's.
#[cfg(test)]
fn testing_reserved_shortcuts() -> Vec<crate::keybindings::SystemReserved> {
    vec![crate::keybindings::SystemReserved {
        shortcut: Shortcut::parse("cmd-q").expect("static reserved shortcut"),
        reason: crate::keybindings::SystemReservation::Quit,
    }]
}

/// The test desktop's wording.
#[cfg(test)]
pub(crate) fn testing_wording() -> DesktopWording {
    DesktopWording {
        file_preview: "Preview File",
        this_computer: "This Computer",
        this_computer_phrase: "this computer",
        system_directory_selection: "Choose Directory…",
        uninstall_description: "Removes SpaceTerm and SpaceTerm Core from this computer.",
        uninstall_app_remedy: "remove SpaceTerm the way you installed it",
    }
}

/// The test desktop's presentation before it reads any installed binding, as a host composes it.
#[cfg(test)]
fn unrefreshed_testing_presentation() -> DesktopPresentation {
    DesktopPresentation::new(
        testing_wording(),
        Rc::new(TestingShortcutFormatter),
        ShortcutSelection::NativeMenu,
        &[],
        |_| None,
    )
}

/// The test desktop's presentation of its default bindings.
#[cfg(test)]
pub(crate) fn testing_presentation(cx: &App) -> DesktopPresentation {
    let mut presentation = unrefreshed_testing_presentation();
    let profile = default_keymap::profile(
        crate::platform::keyboard_layout::testing::us(),
        testing_reserved_shortcuts(),
    )
    .unwrap();
    let keymap = Keymap::new(
        profile
            .resolve(&KeybindingPreferences::default())
            .key_bindings()
            .into_iter()
            .chain(profile.control_bindings(cx))
            .chain(profile.fixed_bindings(cx))
            .collect(),
    );
    presentation.refresh_keymap(&keymap, cx.platform_info().os);
    presentation
}

#[cfg(test)]
pub(crate) fn testing_profile(direction: spaceterm_ui::TextDirection) -> DesktopProfile {
    DesktopProfile::new(
        ModalDesktopPolicy::mac_os(),
        ControlKeybindingProfiles::new(
            ModalKeybindingProfile::MacOs,
            MenuKeybindingProfile::MacOs,
            CommandPaletteKeybindingProfile::MacOs,
            ComboBoxKeybindingProfile::MacOs,
            TextInputKeybindingProfile::MacOs,
        ),
        default_keymap::profile(
            crate::platform::keyboard_layout::testing::us(),
            testing_reserved_shortcuts(),
        )
        .unwrap(),
        unrefreshed_testing_presentation(),
        std::rc::Rc::new(crate::platform::locale::FixedLocaleDirection(direction)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::{ChooseWorkspace, NewScratchWorkspace};
    use gpui::KeyBinding;

    #[gpui::test]
    fn the_first_layout_snapshot_is_taken_at_installation(cx: &mut gpui::TestAppContext) {
        #[derive(Debug)]
        struct CountedLayout(Rc<std::cell::Cell<usize>>);
        impl crate::platform::keyboard_layout::KeyboardLayoutAdapter for CountedLayout {
            fn snapshot(
                &self,
                _: &dyn gpui::PlatformKeyboardLayout,
            ) -> Result<KeyboardLayout, crate::platform::keyboard_layout::KeyboardLayoutUnavailable>
            {
                self.0.set(self.0.get() + 1);
                Ok(KeyboardLayout::us_english())
            }
        }
        let snapshots = Rc::new(std::cell::Cell::new(0));
        let mut profile = testing_profile(spaceterm_ui::TextDirection::LeftToRight);
        profile.keymap =
            default_keymap::profile(Rc::new(CountedLayout(snapshots.clone())), vec![]).unwrap();
        assert_eq!(snapshots.get(), 0);
        cx.update(|cx| {
            profile.install(cx);
        });
        assert_eq!(snapshots.get(), 1);
    }

    #[gpui::test]
    fn complete_profile_installs_the_expected_bindings(cx: &mut gpui::TestAppContext) {
        let os = cx.read(|cx| cx.platform_info().os);
        let actual = cx.update(|cx| {
            crate::ui::init(cx).unwrap();
            let menu = std::rc::Rc::new(crate::platform::application_menu::testing::RecordingApplicationMenuAdapter::default());
            crate::app::init(
                cx,
                menu.clone(),
                std::rc::Rc::new(
                    crate::platform::application_quit::testing::RecordingApplicationQuitAdapter::default(),
                ),
            )
            .unwrap();
            assert_eq!(menu.installs(), 1);
            let bindings = cx.key_bindings();
            let keymap = bindings.borrow();
            let tagged = keymap.bindings().enumerate().filter_map(|(index, binding)| {
                (binding.meta() == Some(crate::keybindings::CUSTOMIZABLE_BINDINGS)).then_some(index)
            }).collect::<Vec<_>>();
            assert_eq!(tagged.len(), 56);
            assert!(tagged.windows(2).all(|pair| pair[1] == pair[0] + 1));
            assert_eq!(DesktopPresentation::get(cx).shortcut(&crate::ui::IncreaseTerminalFontSize).as_deref(), Some("Primary+="));
            // Settings keeps its fixed Shortcut outside the customizable segment.
            assert_eq!(DesktopPresentation::get(cx).shortcut(&crate::ui::settings_window::OpenSettings).as_deref(), Some("Primary+,"));
            cx.key_bindings()
                .borrow()
                .bindings()
                .map(|binding| {
                    let keys = binding
                        .keystrokes()
                        .iter()
                        .map(|key| key.unparse(os))
                        .collect::<Vec<_>>()
                        .join(" ");
                    format!(
                        "{}\t{:?}\t{}",
                        keys,
                        binding.predicate(),
                        binding.action().name()
                    )
                })
                .collect::<Vec<_>>()
        });
        // The baseline spells the platform modifier as "cmd"; GPUI spells it per host.
        let expected = include_str!("keybindings_baseline.txt")
            .lines()
            .map(|line| {
                let (keys, rest) = line.split_once('\t').unwrap();
                let keys = keys
                    .split(' ')
                    .map(|key| {
                        gpui::Keystroke::parse_with_os(key, os)
                            .unwrap()
                            .unparse(os)
                    })
                    .collect::<Vec<_>>()
                    .join(" ");
                format!("{keys}\t{rest}")
            })
            .collect::<Vec<_>>();
        #[cfg(feature = "developer-tools")]
        let expected = {
            use gpui::Action as _;
            let mut expected = expected;
            expected.extend([
                format!(
                    "{}\tNone\t{}",
                    gpui::Keystroke::parse("alt-cmd-a").unwrap().unparse(os),
                    crate::ui::developer_workbench::OpenDeveloperWorkbench.name()
                ),
                format!(
                    "{}\tNone\t{}",
                    gpui::Keystroke::parse("alt-cmd-c").unwrap().unparse(os),
                    crate::ui::developer_workbench::ToggleAppearancePreview.name()
                ),
                format!(
                    "{}\tSome(Identifier(\"DeveloperWorkbench\"))\t{}",
                    gpui::Keystroke::parse("cmd-w").unwrap().unparse(os),
                    crate::ui::developer_workbench::CloseDeveloperWorkbench.name()
                ),
            ]);
            expected
        };
        assert_eq!(actual, expected);
    }

    #[cfg(feature = "developer-tools")]
    #[test]
    fn develop_menu_chords_are_system_reserved_and_block_retained_overrides() {
        use crate::keybindings::{
            Command, KeybindingState, Reservation, Shortcut, SystemReservation,
        };

        let profile = default_keymap::profile(
            crate::platform::keyboard_layout::testing::us(),
            testing_reserved_shortcuts(),
        )
        .unwrap();
        let workbench = Shortcut::parse("cmd-alt-a").unwrap();
        assert_eq!(
            profile.check(&workbench),
            Err(Reservation::System(SystemReservation::DeveloperWorkbench))
        );
        assert_eq!(
            profile.check(&Shortcut::parse("cmd-alt-c").unwrap()),
            Err(Reservation::System(SystemReservation::AppearancePreview))
        );

        let preferences: KeybindingPreferences =
            serde_json::from_str(r#"{"new_scratch_workspace":"cmd-alt-a"}"#).unwrap();
        let resolved = profile.resolve(&preferences);
        assert_eq!(
            resolved.inactive_override(Command::NewScratchWorkspace),
            Some(Reservation::System(SystemReservation::DeveloperWorkbench))
        );
        assert_eq!(
            resolved.state(Command::NewScratchWorkspace),
            KeybindingState::Default
        );
        assert!(
            !resolved
                .shortcuts(Command::NewScratchWorkspace)
                .contains(&workbench)
        );
    }

    #[gpui::test]
    fn terminal_surface_selection_presents_the_terminal_binding_over_text_field_chords(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(|cx| {
            cx.bind_keys([
                KeyBinding::new(
                    "ctrl-insert",
                    NewScratchWorkspace,
                    Some("SpaceTermTextInput"),
                ),
                KeyBinding::new(
                    "ctrl-shift-y",
                    NewScratchWorkspace,
                    Some(crate::ui::TERMINAL_KEY_CONTEXT),
                ),
            ]);
            let mut native = testing_presentation(cx);
            native.refresh(cx);
            assert_eq!(
                native.shortcut(&NewScratchWorkspace).as_deref(),
                Some("Ctrl+INSERT")
            );
            let mut terminal = DesktopPresentation::new(
                native.wording(),
                Rc::new(TestingShortcutFormatter),
                ShortcutSelection::TerminalSurface,
                &[],
                |_| None,
            );
            terminal.refresh(cx);
            assert_eq!(
                terminal.shortcut(&NewScratchWorkspace).as_deref(),
                Some("Ctrl+Shift+Y")
            );
        });
    }

    #[gpui::test]
    fn presentation_refresh_follows_installed_bindings_and_clears_removed_hints(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(|cx| {
            let mut presentation = testing_presentation(cx);
            assert_eq!(
                presentation
                    .format_modifiers(gpui::Modifiers {
                        platform: true,
                        shift: true,
                        ..Default::default()
                    })
                    .as_ref(),
                "Primary+Shift"
            );
            cx.bind_keys([
                KeyBinding::new(
                    "cmd-y",
                    NewScratchWorkspace,
                    Some(crate::ui::TERMINAL_KEY_CONTEXT),
                ),
                KeyBinding::new("cmd-u", NewScratchWorkspace, None),
                KeyBinding::new("cmd-i", NewScratchWorkspace, None),
            ]);
            presentation.refresh(cx);
            assert_eq!(
                presentation.shortcut(&NewScratchWorkspace).as_deref(),
                Some("Primary+U")
            );
            cx.clear_key_bindings();
            cx.bind_keys([
                KeyBinding::new(
                    "cmd-y",
                    NewScratchWorkspace,
                    Some(crate::ui::TERMINAL_KEY_CONTEXT),
                ),
                KeyBinding::new(
                    "cmd-u",
                    NewScratchWorkspace,
                    Some(crate::ui::TERMINAL_KEY_CONTEXT),
                ),
            ]);
            presentation.refresh(cx);
            assert_eq!(
                presentation.shortcut(&NewScratchWorkspace).as_deref(),
                Some("Primary+Y")
            );
            assert_eq!(presentation.shortcut(&ChooseWorkspace), None);
            cx.clear_key_bindings();
            presentation.refresh(cx);
            assert_eq!(presentation.shortcut(&NewScratchWorkspace), None);
        });
    }
}
