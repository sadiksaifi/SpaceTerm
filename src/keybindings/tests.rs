use std::collections::HashSet;

use gpui::KeyBinding;

use super::preferences::KeybindingPreferencesError;
use super::*;

fn shortcut(source: &str) -> Shortcut {
    Shortcut::parse(source).unwrap()
}

fn preferences(source: &str) -> KeybindingPreferences {
    serde_json::from_str(source).unwrap()
}

fn profile() -> KeymapProfile {
    KeymapProfile::new(
        crate::platform::keyboard_layout::testing::us(),
        crate::keybindings::TerminalConventions::CommandShortcuts,
        [
            (
                Command::NewScratchWorkspace,
                Some(DefaultBinding::new("cmd-n", &[])),
            ),
            (Command::KillWorkspace, None),
            (Command::NewTab, Some(DefaultBinding::new("cmd-t", &[]))),
            (
                Command::CloseTab,
                Some(DefaultBinding::new("shift-cmd-w", &[])),
            ),
            (
                Command::ActivateWorkspace1,
                Some(DefaultBinding::new("ctrl-1", &[])),
            ),
            (Command::SplitRight, Some(DefaultBinding::new("cmd-d", &[]))),
            (
                Command::OpenTerminalFind,
                Some(DefaultBinding::new("cmd-f", &[])),
            ),
            (Command::FindNext, Some(DefaultBinding::new("cmd-g", &[]))),
            (
                Command::FindPrevious,
                Some(DefaultBinding::new("shift-cmd-g", &[])),
            ),
            (
                Command::IncreaseTerminalFontSize,
                Some(DefaultBinding::new("cmd-=", &["cmd-+", "alt-cmd-="])),
            ),
        ],
        vec![SystemReserved {
            shortcut: shortcut("cmd-q"),
            reason: SystemReservation::Quit,
        }],
        vec![KeyBinding::new("cmd-q", crate::app::QuitApplication, None)],
        vec![KeyBinding::new(
            "escape",
            crate::ui::CloseTerminalFind,
            Some(crate::ui::TERMINAL_FIND_KEY_CONTEXT),
        )],
    )
    .unwrap()
}

#[test]
fn command_ids_round_trip_and_groups_are_contiguous_in_settings_order() {
    let mut ids = HashSet::new();
    let mut actions = HashSet::new();
    let mut completed_groups = HashSet::new();
    let mut previous_group = Command::ALL[0].group();
    for command in Command::ALL {
        assert!(ids.insert(command.id()));
        assert!(actions.insert(command.action().name()));
        assert_eq!(Command::from_id(command.id()), Some(command));
        assert_eq!(
            serde_json::from_str::<Command>(&serde_json::to_string(&command).unwrap()).unwrap(),
            command
        );
        assert!(!command.label().is_empty());
        if command.group() != previous_group {
            completed_groups.insert(previous_group);
            assert!(!completed_groups.contains(&command.group()));
            previous_group = command.group();
        }
    }
    assert_eq!(Command::NewScratchWorkspace.id(), "new_scratch_workspace");
    assert_eq!(Command::CloseTab.id(), "close_tab");
    assert_eq!(Command::from_id("NewScratchWorkspace"), None);
    assert!(serde_json::from_str::<Command>("\"unknown\"").is_err());
    assert_eq!(
        Command::NewScratchWorkspace.label(),
        "New Scratch Workspace"
    );
    assert_eq!(Command::ActivateWorkspace1.label(), "Workspace 1");
    assert_eq!(Command::ActivateTab1.label(), "Tab 1");
    assert_eq!(Command::OpenTerminalFind.label(), "Find");
    assert_eq!(
        Command::ClearTerminalScreenAndScrollback.label(),
        "Clear Screen and Scrollback"
    );
    assert_eq!(
        Command::IncreaseTerminalFontSize.label(),
        "Increase Font Size"
    );
    assert_eq!(Command::NextTab.label(), "Next Tab");
    assert_eq!(Command::MoveTabLeft.label(), "Move Tab Left");
    assert_eq!(Command::ScrollToTop.label(), "Scroll to Top");
    assert_eq!(Command::KeyboardShortcuts.label(), "Keyboard Shortcuts");
    assert_eq!(Command::About.label(), "About SpaceTerm");
}

#[test]
fn command_scopes_match_their_dispatch_contexts() {
    let application_commands = [
        Command::ChooseWorkspace,
        Command::NewScratchWorkspace,
        Command::NewWorkspace,
        Command::NewRemoteWorkspace,
        Command::NewWorktree,
        Command::NewWorkspaceInGroup,
        Command::NewScratchWorkspaceInGroup,
        Command::KillWorkspace,
        Command::NewTab,
        Command::ClosePane,
        Command::CloseTab,
        Command::KeyboardShortcuts,
        Command::About,
    ];
    for command in Command::ALL {
        let application = application_commands.contains(&command);
        assert_eq!(
            command.scope(),
            if application {
                KeyScope::Application
            } else {
                KeyScope::Workspace
            }
        );
        assert_eq!(
            command.key_context(),
            if application {
                None
            } else {
                Some(crate::ui::TERMINAL_KEY_CONTEXT)
            }
        );
    }
}

#[test]
fn preferences_are_sparse_and_validate_only_override_conflicts() {
    let prefs = preferences(r#"{"close_tab":null,"new_scratch_workspace":"CMD-SHIFT-T"}"#);
    assert_eq!(prefs.get(Command::CloseTab), Some(&None));
    assert_eq!(
        prefs.get(Command::NewScratchWorkspace),
        Some(&Some(shortcut("shift-cmd-t")))
    );
    assert!(!prefs.is_overridden(Command::NewTab));
    assert_eq!(prefs.iter().count(), 2);
    assert_eq!(prefs.validate(), Ok(()));
    assert_eq!(
        serde_json::to_value(&prefs).unwrap(),
        serde_json::json!({"close_tab": null, "new_scratch_workspace": "shift-cmd-t"})
    );
    assert_eq!(
        preferences(r#"{"close_tab":"cmd-t","new_scratch_workspace":"CMD-T"}"#).validate(),
        Err(KeybindingPreferencesError::DuplicateShortcut)
    );
    assert!(serde_json::from_str::<KeybindingPreferences>(r#"{"unknown":null}"#).is_err());
    let reserved = profile().resolve(&preferences(r#"{"close_tab":"ctrl-c"}"#));
    assert_eq!(reserved.state(Command::CloseTab), KeybindingState::Default);
    assert_eq!(
        reserved.inactive_override(Command::CloseTab),
        Some(Reservation::Terminal(TerminalConvention::ControlCharacter))
    );
    assert!(serde_json::from_str::<KeybindingPreferences>(r#"{"close_tab":12}"#).is_err());
    assert_eq!(preferences(r#"{"close_tab":"cmd-q"}"#).validate(), Ok(()));
    assert_eq!(
        serde_json::to_string(&KeybindingPreferences::default()).unwrap(),
        "{}"
    );
}

#[test]
fn profile_rejects_invalid_duplicate_and_system_reserved_defaults() {
    let build = |defaults| {
        KeymapProfile::new(
            crate::platform::keyboard_layout::testing::us(),
            crate::keybindings::TerminalConventions::CommandShortcuts,
            defaults,
            vec![SystemReserved {
                shortcut: shortcut("cmd-q"),
                reason: SystemReservation::Quit,
            }],
            vec![],
            vec![],
        )
    };
    for (key, expected) in [
        (
            "cmd-unknown",
            KeymapProfileError::InvalidDefault(ShortcutRejection::UnsupportedKey),
        ),
        (
            "ctrl-c",
            KeymapProfileError::TerminalReserved(TerminalConvention::ControlCharacter),
        ),
        (
            "ctrl-shift-c",
            KeymapProfileError::TerminalReserved(TerminalConvention::ControlCharacter),
        ),
        (
            "cmd-q",
            KeymapProfileError::SystemReserved(SystemReservation::Quit),
        ),
    ] {
        for default in [
            DefaultBinding::new(key, &[]),
            DefaultBinding::new("cmd-n", &[key]),
        ] {
            assert_eq!(
                build(vec![(Command::NewScratchWorkspace, Some(default))]).unwrap_err(),
                expected
            );
        }
    }
    assert_eq!(
        build(vec![
            (Command::NewScratchWorkspace, None),
            (Command::NewScratchWorkspace, None)
        ])
        .unwrap_err(),
        KeymapProfileError::DuplicateCommand
    );
    for defaults in [
        vec![(
            Command::NewScratchWorkspace,
            Some(DefaultBinding::new("cmd-n", &["CMD-N"])),
        )],
        vec![
            (
                Command::NewScratchWorkspace,
                Some(DefaultBinding::new("cmd-n", &[])),
            ),
            (Command::SplitRight, Some(DefaultBinding::new("cmd-n", &[]))),
        ],
        vec![
            (
                Command::NewScratchWorkspace,
                Some(DefaultBinding::new("cmd-n", &["cmd-="])),
            ),
            (Command::SplitRight, Some(DefaultBinding::new("cmd-=", &[]))),
        ],
    ] {
        assert_eq!(
            build(defaults).unwrap_err(),
            KeymapProfileError::DuplicateShortcut
        );
    }
    let reserved = SystemReserved {
        shortcut: shortcut("cmd-q"),
        reason: SystemReservation::Quit,
    };
    assert_eq!(
        KeymapProfile::new(
            crate::platform::keyboard_layout::testing::us(),
            crate::keybindings::TerminalConventions::CommandShortcuts,
            [],
            vec![reserved.clone(), reserved],
            vec![],
            vec![]
        )
        .unwrap_err(),
        KeymapProfileError::DuplicateSystemReservation
    );
}

#[gpui::test]
fn resolve_defaults_preserves_primary_alias_order_and_separates_fixed_controls(
    cx: &mut gpui::TestAppContext,
) {
    let profile = profile();
    let resolved = profile.resolve(&KeybindingPreferences::default());
    assert_eq!(
        resolved.state(Command::NewScratchWorkspace),
        KeybindingState::Default
    );
    assert_eq!(
        resolved.shortcut(Command::NewScratchWorkspace),
        Some(&shortcut("cmd-n"))
    );
    assert_eq!(
        resolved.shortcuts(Command::IncreaseTerminalFontSize),
        &[shortcut("cmd-="), shortcut("cmd-+"), shortcut("alt-cmd-=")]
    );
    assert_eq!(
        resolved.state(Command::KillWorkspace),
        KeybindingState::Unassigned
    );
    assert_eq!(resolved.shortcut(Command::KillWorkspace), None);
    assert_eq!(
        resolved.owner(&shortcut("cmd-+")),
        Some(Command::IncreaseTerminalFontSize)
    );
    assert_eq!(resolved.owner(&shortcut("cmd-q")), None);
    let (fixed, control, os) = cx.read(|cx| {
        (
            profile.fixed_bindings(cx),
            profile.control_bindings(cx),
            cx.platform_info().os,
        )
    });
    assert_eq!(fixed.len(), 1);
    assert_eq!(fixed[0].keystrokes()[0].unparse(os), spelling("cmd-q", os));
    assert_eq!(control.len(), 1);
    assert_eq!(control[0].keystrokes()[0].unparse(os), "escape");
    assert_eq!(fixed[0].meta(), Some(FIXED_BINDINGS));
    assert_eq!(control[0].meta(), Some(CONTROL_BINDINGS));
}

#[test]
fn resolve_overrides_displace_default_primaries_and_drop_claimed_aliases() {
    let profile = profile();
    let prefs = preferences(
        r#"{"new_scratch_workspace":"ctrl-1","close_tab":null,"split_right":"cmd-+","new_tab":"cmd-q"}"#,
    );
    let resolved = profile.resolve(&prefs);
    assert_eq!(
        resolved.state(Command::NewScratchWorkspace),
        KeybindingState::Overridden
    );
    assert_eq!(
        resolved.shortcut(Command::NewScratchWorkspace),
        Some(&shortcut("ctrl-1"))
    );
    assert_eq!(
        resolved.state(Command::ActivateWorkspace1),
        KeybindingState::Displaced {
            by: Command::NewScratchWorkspace
        }
    );
    assert!(resolved.shortcuts(Command::ActivateWorkspace1).is_empty());
    assert_eq!(
        resolved.state(Command::CloseTab),
        KeybindingState::Unassigned
    );
    // A Reserved override is inactive, and its Command keeps the host default.
    assert_eq!(resolved.state(Command::NewTab), KeybindingState::Default);
    assert_eq!(
        resolved.inactive_override(Command::NewTab),
        Some(Reservation::System(SystemReservation::Quit))
    );
    assert_eq!(resolved.shortcuts(Command::NewTab), &[shortcut("cmd-t")]);
    assert_eq!(
        resolved.inactive_override(Command::NewScratchWorkspace),
        None
    );
    assert_eq!(
        resolved.state(Command::IncreaseTerminalFontSize),
        KeybindingState::Default
    );
    assert_eq!(
        resolved.shortcuts(Command::IncreaseTerminalFontSize),
        &[shortcut("cmd-="), shortcut("alt-cmd-=")]
    );
    assert_eq!(resolved.owner(&shortcut("cmd-n")), None);
    assert_eq!(resolved.owner(&shortcut("cmd-t")), Some(Command::NewTab));
    assert_eq!(profile.resolve(&prefs), resolved);
}

#[test]
fn a_displaced_primary_disables_all_its_aliases() {
    let resolved = profile().resolve(&preferences(r#"{"new_scratch_workspace":"cmd-="}"#));
    assert_eq!(
        resolved.state(Command::IncreaseTerminalFontSize),
        KeybindingState::Displaced {
            by: Command::NewScratchWorkspace
        }
    );
    assert!(
        resolved
            .shortcuts(Command::IncreaseTerminalFontSize)
            .is_empty()
    );
    assert_eq!(resolved.owner(&shortcut("cmd-+")), None);
}

#[test]
fn every_system_reason_blocks_hand_edits_and_rejects_assign_without_mutation() {
    for reason in [
        SystemReservation::Copy,
        SystemReservation::Paste,
        SystemReservation::Cut,
        SystemReservation::Undo,
        SystemReservation::Redo,
        SystemReservation::SelectAll,
        SystemReservation::Quit,
        SystemReservation::Hide,
        SystemReservation::HideOthers,
        SystemReservation::Minimize,
        SystemReservation::MinimizeAll,
        SystemReservation::FullScreen,
        SystemReservation::AppSwitcher,
        SystemReservation::WindowCycling,
        SystemReservation::Spotlight,
        SystemReservation::CharacterViewer,
        SystemReservation::ForceQuit,
        SystemReservation::LockScreen,
        SystemReservation::LogOut,
        SystemReservation::Screenshot,
        SystemReservation::Help,
    ] {
        let profile = KeymapProfile::new(
            crate::platform::keyboard_layout::testing::us(),
            crate::keybindings::TerminalConventions::CommandShortcuts,
            [],
            vec![SystemReserved {
                shortcut: shortcut("cmd-q"),
                reason,
            }],
            vec![],
            vec![],
        )
        .unwrap();
        let mut prefs = preferences(r#"{"new_scratch_workspace":"cmd-q"}"#);
        let before = prefs.clone();
        let resolved = profile.resolve(&prefs);
        assert_eq!(
            resolved.state(Command::NewScratchWorkspace),
            KeybindingState::Unassigned
        );
        assert_eq!(
            resolved.inactive_override(Command::NewScratchWorkspace),
            Some(Reservation::System(reason))
        );
        assert_eq!(
            profile.check(&shortcut("cmd-q")),
            Err(Reservation::System(reason))
        );
        assert_eq!(
            profile.assign(&mut prefs, Command::NewTab, Some(shortcut("cmd-q"))),
            Err(Reservation::System(reason))
        );
        assert_eq!(prefs, before);
    }
    assert_eq!(profile().check(&shortcut("ctrl-1")), Ok(()));
}

#[test]
fn assigning_a_primary_clears_its_previous_owner_across_scopes() {
    let profile = profile();
    let mut prefs = KeybindingPreferences::default();
    let result = profile
        .assign(
            &mut prefs,
            Command::NewScratchWorkspace,
            Some(shortcut("ctrl-1")),
        )
        .unwrap();
    assert_eq!(result.displaced, Some(Command::ActivateWorkspace1));
    assert_eq!(prefs.get(Command::ActivateWorkspace1), Some(&None));
    profile
        .assign(&mut prefs, Command::NewScratchWorkspace, None)
        .unwrap();
    assert_eq!(
        profile.resolve(&prefs).state(Command::ActivateWorkspace1),
        KeybindingState::Unassigned
    );
    assert_eq!(profile.resolve(&prefs).owner(&shortcut("ctrl-1")), None);
}

#[test]
fn assigning_an_alias_pins_the_primary_and_drops_all_aliases() {
    let profile = profile();
    let mut prefs = KeybindingPreferences::default();
    assert_eq!(
        profile
            .assign(
                &mut prefs,
                Command::NewScratchWorkspace,
                Some(shortcut("cmd-+"))
            )
            .unwrap()
            .displaced,
        Some(Command::IncreaseTerminalFontSize)
    );
    assert_eq!(
        prefs.get(Command::IncreaseTerminalFontSize),
        Some(&Some(shortcut("cmd-=")))
    );
    let resolved = profile.resolve(&prefs);
    assert_eq!(
        resolved.state(Command::IncreaseTerminalFontSize),
        KeybindingState::Overridden
    );
    assert_eq!(
        resolved.shortcuts(Command::IncreaseTerminalFontSize),
        &[shortcut("cmd-=")]
    );
    assert_eq!(resolved.owner(&shortcut("alt-cmd-=")), None);
    profile
        .assign(&mut prefs, Command::NewScratchWorkspace, None)
        .unwrap();
    assert_eq!(profile.resolve(&prefs).owner(&shortcut("cmd-+")), None);
}

#[test]
fn assigning_defaults_normalizes_only_alias_free_defaults() {
    let profile = profile();
    let mut prefs = preferences(r#"{"new_scratch_workspace":"cmd-y"}"#);
    assert_eq!(
        profile
            .assign(
                &mut prefs,
                Command::NewScratchWorkspace,
                Some(shortcut("cmd-n"))
            )
            .unwrap()
            .displaced,
        None
    );
    assert!(!prefs.is_overridden(Command::NewScratchWorkspace));
    profile
        .assign(
            &mut prefs,
            Command::IncreaseTerminalFontSize,
            Some(shortcut("cmd-=")),
        )
        .unwrap();
    assert!(prefs.is_overridden(Command::IncreaseTerminalFontSize));
    assert_eq!(
        profile
            .resolve(&prefs)
            .shortcuts(Command::IncreaseTerminalFontSize),
        &[shortcut("cmd-=")]
    );
    profile
        .assign(&mut prefs, Command::KillWorkspace, None)
        .unwrap();
    assert!(!prefs.is_overridden(Command::KillWorkspace));
    profile
        .assign(&mut prefs, Command::KillWorkspace, Some(shortcut("cmd-y")))
        .unwrap();
    profile.reset(&mut prefs, Command::KillWorkspace);
    assert!(!prefs.is_overridden(Command::KillWorkspace));
}

#[test]
fn assigning_an_owned_shortcut_keeps_the_command_assigned() {
    let profile = profile();
    let mut prefs = KeybindingPreferences::default();
    for source in ["cmd-+", "cmd-+", "cmd-="] {
        assert_eq!(
            profile
                .assign(
                    &mut prefs,
                    Command::IncreaseTerminalFontSize,
                    Some(shortcut(source))
                )
                .unwrap()
                .displaced,
            None
        );
        assert_eq!(
            profile
                .resolve(&prefs)
                .shortcut(Command::IncreaseTerminalFontSize),
            Some(&shortcut(source))
        );
    }
}

#[test]
fn reset_reclaims_the_primary_and_every_alias_from_current_owners() {
    let profile = profile();
    let mut prefs = preferences(
        r#"{"increase_terminal_font_size":null,"new_scratch_workspace":"cmd-=","new_tab":"cmd-+","close_tab":"alt-cmd-="}"#,
    );
    profile.reset(&mut prefs, Command::IncreaseTerminalFontSize);
    assert!(!prefs.is_overridden(Command::IncreaseTerminalFontSize));
    for command in [
        Command::NewScratchWorkspace,
        Command::NewTab,
        Command::CloseTab,
    ] {
        assert_eq!(prefs.get(command), Some(&None));
    }
    let resolved = profile.resolve(&prefs);
    assert_eq!(
        resolved.shortcuts(Command::IncreaseTerminalFontSize),
        &[shortcut("cmd-="), shortcut("cmd-+"), shortcut("alt-cmd-=")]
    );
    assert_eq!(prefs.validate(), Ok(()));
}

#[test]
fn reset_reclaims_a_default_even_without_an_override_on_the_reset_command() {
    let profile = profile();
    let mut prefs = preferences(r#"{"split_right":"cmd-n"}"#);
    profile.reset(&mut prefs, Command::NewScratchWorkspace);
    assert_eq!(prefs.get(Command::SplitRight), Some(&None));
    assert_eq!(
        profile.resolve(&prefs).state(Command::NewScratchWorkspace),
        KeybindingState::Default
    );
}

#[test]
fn a_displacement_that_restores_a_default_retains_no_override() {
    let profile = profile();
    let mut prefs = preferences(r#"{"kill_workspace":"cmd-n"}"#);
    profile.reset(&mut prefs, Command::NewScratchWorkspace);
    assert_eq!(prefs.get(Command::KillWorkspace), None);
    let mut prefs = preferences(r#"{"kill_workspace":"cmd-y"}"#);
    let displaced = profile
        .assign(&mut prefs, Command::NewTab, Some(shortcut("cmd-y")))
        .unwrap()
        .displaced;
    assert_eq!(displaced, Some(Command::KillWorkspace));
    assert_eq!(prefs.get(Command::KillWorkspace), None);
}

#[gpui::test]
fn bindings_follow_command_order_and_mirror_each_find_shortcut_immediately(
    cx: &mut gpui::TestAppContext,
) {
    let resolved = profile().resolve(&preferences(
        r#"{"find_next":"cmd-y","find_previous":null}"#,
    ));
    let (bindings, os) = cx.read(|cx| (resolved.key_bindings(), cx.platform_info().os));
    let actual: Vec<_> = bindings
        .into_iter()
        .map(|binding| {
            assert_eq!(binding.meta(), Some(CUSTOMIZABLE_BINDINGS));
            assert_eq!(binding.keystrokes().len(), 1);
            (
                binding.action().name(),
                binding.keystrokes()[0].unparse(os),
                binding.predicate().map(|predicate| predicate.to_string()),
            )
        })
        .collect();
    let expected = [
        (Command::NewScratchWorkspace, "cmd-n", None),
        (
            Command::ActivateWorkspace1,
            "ctrl-1",
            Some(crate::ui::TERMINAL_KEY_CONTEXT),
        ),
        (Command::NewTab, "cmd-t", None),
        (Command::CloseTab, "cmd-shift-w", None),
        (
            Command::SplitRight,
            "cmd-d",
            Some(crate::ui::TERMINAL_KEY_CONTEXT),
        ),
        (
            Command::OpenTerminalFind,
            "cmd-f",
            Some(crate::ui::TERMINAL_KEY_CONTEXT),
        ),
        (
            Command::OpenTerminalFind,
            "cmd-f",
            Some(crate::ui::TERMINAL_FIND_KEY_CONTEXT),
        ),
        (
            Command::FindNext,
            "cmd-y",
            Some(crate::ui::TERMINAL_KEY_CONTEXT),
        ),
        (
            Command::FindNext,
            "cmd-y",
            Some(crate::ui::TERMINAL_FIND_KEY_CONTEXT),
        ),
        (
            Command::IncreaseTerminalFontSize,
            "cmd-=",
            Some(crate::ui::TERMINAL_KEY_CONTEXT),
        ),
        (
            Command::IncreaseTerminalFontSize,
            "cmd-+",
            Some(crate::ui::TERMINAL_KEY_CONTEXT),
        ),
        (
            Command::IncreaseTerminalFontSize,
            "alt-cmd-=",
            Some(crate::ui::TERMINAL_KEY_CONTEXT),
        ),
    ]
    .map(|(command, keys, context)| {
        (
            command.action().name(),
            spelling(keys, os),
            context.map(str::to_owned),
        )
    });
    assert_eq!(actual, expected);
}

#[test]
fn deterministic_assign_reset_clear_sequence_preserves_unique_ownership() {
    let profile = profile();
    let mut prefs = KeybindingPreferences::default();
    let keys = [
        "cmd-n",
        "cmd-t",
        "shift-cmd-w",
        "ctrl-1",
        "cmd-d",
        "cmd-f",
        "cmd-g",
        "shift-cmd-g",
        "cmd-=",
        "cmd-+",
        "alt-cmd-=",
        "cmd-y",
        "cmd-q",
    ];
    let mut seed = 0xa53c_9e71_u64;
    for _ in 0..4096 {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        let command = Command::ALL[(seed >> 32) as usize % Command::ALL.len()];
        match seed % 4 {
            0 => profile.reset(&mut prefs, command),
            1 => {
                profile.assign(&mut prefs, command, None).unwrap();
            }
            _ => {
                let source = keys[(seed >> 16) as usize % keys.len()];
                let before = prefs.clone();
                if profile
                    .assign(&mut prefs, command, Some(shortcut(source)))
                    .is_err()
                {
                    assert_eq!(prefs, before);
                }
            }
        }
        assert_eq!(prefs.validate(), Ok(()));
        let resolved = profile.resolve(&prefs);
        let mut seen = HashSet::new();
        for command in Command::ALL {
            for shortcut in resolved.shortcuts(command) {
                assert!(seen.insert(shortcut.clone()));
                assert_eq!(resolved.owner(shortcut), Some(command));
                assert_eq!(profile.check(shortcut), Ok(()));
            }
        }
        for source in keys {
            let key = shortcut(source);
            assert_eq!(seen.contains(&key), resolved.owner(&key).is_some());
        }
        assert_eq!(
            serde_json::from_str::<KeybindingPreferences>(&serde_json::to_string(&prefs).unwrap())
                .unwrap(),
            prefs
        );
    }
}

#[test]
fn layout_collisions_have_one_owner_and_recording_reassigns_the_resolved_chord() {
    let mut layout = crate::platform::keyboard_layout::KeyboardLayout::default();
    layout.insert(true, "7", "/");
    let mut profile = KeymapProfile::new(
        std::rc::Rc::new(layout),
        crate::keybindings::TerminalConventions::CommandShortcuts,
        [],
        vec![],
        vec![],
        vec![],
    )
    .unwrap();
    profile
        .refresh_layout(&crate::platform::keyboard_layout::testing::UnknownLayout)
        .unwrap();
    let prefs = preferences(r#"{"new_scratch_workspace":"shift-cmd-7","new_tab":"cmd-/"}"#);
    assert_eq!(prefs.validate(), Ok(()));
    let resolved = profile.resolve(&prefs);
    assert_eq!(
        resolved.owner(&shortcut("cmd-/")),
        Some(Command::NewScratchWorkspace)
    );
    assert_eq!(
        resolved.state(Command::NewTab),
        KeybindingState::Displaced {
            by: Command::NewScratchWorkspace
        }
    );
    for target in [
        Command::CloseTab,
        Command::NewScratchWorkspace,
        Command::NewTab,
    ] {
        let mut assigned = prefs.clone();
        let displaced = profile
            .assign(&mut assigned, target, Some(shortcut("cmd-/")))
            .unwrap()
            .displaced;
        assert_eq!(
            displaced,
            (target != Command::NewScratchWorkspace).then_some(Command::NewScratchWorkspace)
        );
        assert_eq!(assigned.validate(), Ok(()));
        let resolved = profile.resolve(&assigned);
        assert_eq!(resolved.owner(&shortcut("cmd-/")), Some(target));
        for previous in [Command::NewScratchWorkspace, Command::NewTab] {
            if previous != target {
                assert_eq!(resolved.shortcut(previous), None);
            }
        }
    }
}

#[test]
fn layout_derived_terminal_controls_cannot_be_installed_or_recorded() {
    let mut layout = crate::platform::keyboard_layout::KeyboardLayout::default();
    layout.insert(false, "7", "/");
    let mut profile = KeymapProfile::new(
        std::rc::Rc::new(layout),
        crate::keybindings::TerminalConventions::CommandShortcuts,
        [],
        vec![],
        vec![],
        vec![],
    )
    .unwrap();
    profile
        .refresh_layout(&crate::platform::keyboard_layout::testing::UnknownLayout)
        .unwrap();
    let mut prefs = preferences(r#"{"new_scratch_workspace":"ctrl-shift-7"}"#);
    let before = prefs.clone();
    assert_eq!(
        profile
            .resolve(&prefs)
            .inactive_override(Command::NewScratchWorkspace),
        Some(Reservation::Terminal(TerminalConvention::ControlCharacter))
    );
    assert_eq!(
        profile.assign(&mut prefs, Command::NewTab, Some(shortcut("ctrl-shift-7"))),
        Err(Reservation::Terminal(TerminalConvention::ControlCharacter))
    );
    assert_eq!(prefs, before);
}

#[test]
fn resetting_a_default_reclaims_it_from_every_layout_conflict() {
    let mut layout = crate::platform::keyboard_layout::KeyboardLayout::default();
    layout.insert(true, "7", "/");
    let mut profile = KeymapProfile::new(
        std::rc::Rc::new(layout),
        crate::keybindings::TerminalConventions::CommandShortcuts,
        [(Command::CloseTab, Some(DefaultBinding::new("cmd-/", &[])))],
        vec![],
        vec![],
        vec![],
    )
    .unwrap();
    profile
        .refresh_layout(&crate::platform::keyboard_layout::testing::UnknownLayout)
        .unwrap();
    let mut prefs = preferences(r#"{"new_scratch_workspace":"shift-cmd-7","new_tab":"cmd-/"}"#);
    profile.reset(&mut prefs, Command::CloseTab);
    assert_eq!(prefs.validate(), Ok(()));
    assert_eq!(
        profile.resolve(&prefs).owner(&shortcut("cmd-/")),
        Some(Command::CloseTab)
    );
}

#[test]
fn shifted_ascii_outputs_keep_native_identity_when_bindings_are_installed() {
    let mut layout = crate::platform::keyboard_layout::KeyboardLayout::default();
    layout.insert(true, "ı", "I");
    let mut profile = KeymapProfile::new(
        std::rc::Rc::new(layout),
        crate::keybindings::TerminalConventions::CommandShortcuts,
        [],
        vec![],
        vec![],
        vec![],
    )
    .unwrap();
    profile
        .refresh_layout(&crate::platform::keyboard_layout::testing::UnknownLayout)
        .unwrap();
    let prefs = preferences(r#"{"new_scratch_workspace":"shift-cmd-ı","new_tab":"shift-cmd-i"}"#);
    let resolved = profile.resolve(&prefs);
    let native = gpui::Keystroke {
        modifiers: gpui::Modifiers::command(),
        key: "I".into(),
        key_char: None,
    };
    let other = gpui::Keystroke::parse("shift-cmd-i").unwrap();
    for (command, matches, excludes) in [
        (Command::NewScratchWorkspace, &native, &other),
        (Command::NewTab, &other, &native),
    ] {
        let bindings = resolved.key_bindings();
        let binding = bindings
            .iter()
            .find(|binding| binding.action().partial_eq(command.action().as_ref()))
            .unwrap();
        assert!(
            matches.should_match(&binding.keystrokes()[0]),
            "{command:?}"
        );
        assert!(
            !excludes.should_match(&binding.keystrokes()[0]),
            "{command:?}"
        );
    }
}

#[test]
fn control_shift_reservations_are_resolved_after_the_settings_document_is_read() {
    let mut json = serde_json::to_value(crate::settings::SettingsDocument::default()).unwrap();
    json["keybindings"] = serde_json::json!({
        "new_scratch_workspace": "ctrl-shift-2",
        "new_tab": "ctrl-shift-6",
        "close_tab": "ctrl-shift--",
    });
    let document = crate::settings::parse_settings(&serde_json::to_vec(&json).unwrap()).unwrap();
    let us = KeymapProfile::new(
        crate::platform::keyboard_layout::testing::us(),
        crate::keybindings::TerminalConventions::CommandShortcuts,
        [],
        vec![],
        vec![],
        vec![],
    )
    .unwrap();
    for command in [
        Command::NewScratchWorkspace,
        Command::NewTab,
        Command::CloseTab,
    ] {
        assert_eq!(
            us.resolve(&document.keybindings).inactive_override(command),
            Some(Reservation::Terminal(TerminalConvention::ControlCharacter))
        );
    }

    let mut layout = crate::platform::keyboard_layout::KeyboardLayout::default();
    layout.insert(false, "2", "\"");
    let mut norwegian = KeymapProfile::new(
        std::rc::Rc::new(layout),
        crate::keybindings::TerminalConventions::CommandShortcuts,
        [],
        vec![],
        vec![],
        vec![],
    )
    .unwrap();
    norwegian
        .refresh_layout(&crate::platform::keyboard_layout::testing::UnknownLayout)
        .unwrap();
    let native = gpui::Keystroke::parse("ctrl-\"").unwrap();
    let recorded = Shortcut::from_keystroke(&native).unwrap();
    let resolved = norwegian.resolve(&document.keybindings);
    assert_eq!(
        resolved.shortcut(Command::NewScratchWorkspace),
        Some(&recorded)
    );
    assert_eq!(norwegian.check(&recorded), Ok(()));
    assert_eq!(norwegian.check(&shortcut("ctrl-shift-2")), Ok(()));
    assert!(resolved.key_bindings().iter().any(|binding| {
        binding
            .action()
            .partial_eq(Command::NewScratchWorkspace.action().as_ref())
            && native.should_match(&binding.keystrokes()[0])
    }));
    assert_eq!(
        serde_json::to_value(&document).unwrap()["keybindings"],
        json["keybindings"]
    );
}

#[test]
fn an_inactive_override_keeps_its_reason_when_another_override_owns_its_default() {
    let profile = KeymapProfile::new(
        crate::platform::keyboard_layout::testing::us(),
        TerminalConventions::ControlShiftShortcuts,
        [
            (
                Command::NewTab,
                Some(DefaultBinding::new("ctrl-shift-t", &[])),
            ),
            (
                Command::SplitRight,
                Some(DefaultBinding::new("ctrl-shift-d", &[])),
            ),
        ],
        vec![],
        vec![],
        vec![],
    )
    .unwrap();
    for (retained, reason) in [
        (
            "cmd-t",
            Reservation::System(SystemReservation::DesktopShortcut),
        ),
        (
            "ctrl-c",
            Reservation::Terminal(TerminalConvention::ControlCharacter),
        ),
    ] {
        let mut prefs = KeybindingPreferences::default();
        prefs.set(Command::NewTab, Some(shortcut(retained)));
        prefs.set(Command::SplitRight, Some(shortcut("ctrl-shift-t")));
        let original = prefs.clone();
        assert_eq!(prefs.validate(), Ok(()));

        let resolved = profile.resolve(&prefs);

        assert_eq!(resolved.inactive_override(Command::NewTab), Some(reason));
        assert_eq!(
            resolved.state(Command::NewTab),
            KeybindingState::Displaced {
                by: Command::SplitRight
            }
        );
        assert_eq!(resolved.shortcut(Command::NewTab), None);
        assert_eq!(
            resolved.owner(&shortcut("ctrl-shift-t")),
            Some(Command::SplitRight)
        );
        assert_eq!(
            resolved.shortcut(Command::SplitRight),
            Some(&shortcut("ctrl-shift-t"))
        );
        assert_eq!(
            resolved.state(Command::SplitRight),
            KeybindingState::Overridden
        );
        assert!(!resolved.key_bindings().iter().any(|binding| {
            binding
                .action()
                .partial_eq(Command::NewTab.action().as_ref())
        }));
        assert_eq!(prefs, original);
    }
}

/// GPUI spells the platform modifier per host, so expectations use its own spelling.
fn spelling(source: &str, os: gpui::OperatingSystem) -> String {
    gpui::Keystroke::parse_with_os(source, os)
        .unwrap()
        .unparse(os)
}
