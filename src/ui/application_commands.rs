//! The Command Palette: every Command and Add Server, found by name from one search field.
//!
//! The palette belongs to the Workspace Window, where Commands act. Opening it from another
//! window, such as Settings, brings the Workspace Window forward first. Choosing an entry closes
//! the palette, returns focus to where it was, and runs the entry there, exactly as its Shortcut
//! or menu item would.

use std::any::TypeId;
use std::collections::{HashMap, HashSet};

use gpui::prelude::*;
use gpui::{
    Action, App, Context, Entity, FocusHandle, Global, SharedString, Window, WindowId, actions,
};
use spaceterm_ui::{
    CommandPalette, CommandPaletteAccessory, CommandPaletteEvent, CommandPaletteItem,
    CommandPaletteLifecycleEvent,
};

use super::WorkspaceManager;
use crate::keybindings::{Command, CommandGroup};

actions!(spaceterm, [OpenCommandPalette]);

/// One entry the palette offers.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PaletteEntry {
    Command(Command),
    /// Opens the Add Server sheet. It is an application action rather than a Command, so it has
    /// no configurable Shortcut.
    AddMachine,
}

/// The palette each Workspace Window presents, keyed by that window.
#[derive(Default)]
struct ApplicationPalettes(HashMap<WindowId, Entity<ApplicationPalette>>);

impl Global for ApplicationPalettes {}

/// Registers the application-scoped action that opens the palette.
pub(crate) fn init(cx: &mut App) {
    // A Shortcut delivers the action while its window is updating, and GPUI can't update a window
    // inside its own update. Opening waits until that update ends.
    cx.on_action(|_: &OpenCommandPalette, cx| cx.defer(open));
}

/// The palette `window` presents, for the window to mount above its content.
pub(crate) fn overlay(window: &Window, cx: &App) -> Option<Entity<ApplicationPalette>> {
    cx.try_global::<ApplicationPalettes>()?
        .0
        .get(&window.window_handle().window_id())
        .cloned()
}

/// Opens the palette in the active Workspace Window, or in the first one when another window is
/// active.
fn open(cx: &mut App) {
    let target = cx
        .active_window()
        .and_then(|window| window.downcast::<WorkspaceManager>())
        .or_else(|| {
            cx.windows()
                .into_iter()
                .find_map(|window| window.downcast::<WorkspaceManager>())
        });
    let Some(target) = target else {
        return;
    };
    // A window that closed takes its palette with it.
    let open_windows: Vec<WindowId> = cx
        .windows()
        .into_iter()
        .map(|window| window.window_id())
        .collect();
    cx.default_global::<ApplicationPalettes>()
        .0
        .retain(|window, _| open_windows.contains(window));
    let _ = target.update(cx, |_, window, cx| {
        window.activate_window();
        let id = window.window_handle().window_id();
        let existing = cx
            .try_global::<ApplicationPalettes>()
            .and_then(|palettes| palettes.0.get(&id).cloned());
        let palette = match existing {
            Some(palette) => palette,
            None => {
                let palette = cx.new(|cx| ApplicationPalette::new(window, cx));
                cx.default_global::<ApplicationPalettes>()
                    .0
                    .insert(id, palette.clone());
                palette
            }
        };
        palette.update(cx, |palette, cx| palette.open(window, cx));
        // The window mounts the palette on its next frame.
        cx.notify();
    });
}

/// One Workspace Window's palette.
pub(crate) struct ApplicationPalette {
    palette: Entity<CommandPalette<PaletteEntry>>,
    /// The Commands the palette lists disabled now.
    disabled: HashSet<Command>,
}

impl ApplicationPalette {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let palette = cx.new(|cx| {
            let mut palette = CommandPalette::new("Search commands", Vec::new(), window, cx);
            palette.set_empty(
                spaceterm_ui::CommandPaletteEmpty::no_match("No commands match"),
                cx,
            );
            palette
        });
        cx.subscribe_in(
            &palette,
            window,
            |this, _, event: &CommandPaletteEvent<PaletteEntry>, window, cx| match event {
                CommandPaletteEvent::Activated(activation) => {
                    run(*activation.item_id(), window, cx);
                }
                // A palette opened over a modal waits for it to close and only then learns
                // where focus returns, so each Command is read again there.
                CommandPaletteEvent::Lifecycle(CommandPaletteLifecycleEvent::Opened) => {
                    this.list_entries(window, cx);
                }
                _ => {}
            },
        )
        .detach();
        Self {
            palette,
            disabled: HashSet::new(),
        }
    }

    /// Lists the entries afresh, so each Shortcut reads as it is assigned now and each Command
    /// is available where its menu item is.
    fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.list_entries(window, cx);
        self.palette.update(cx, |palette, cx| {
            palette.set_query("", cx);
            palette.open(window, cx);
        });
    }

    /// Lists every entry as it reads where the palette returns focus, or where focus is now
    /// before the palette has opened.
    fn list_entries(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let focus = self.palette.read(cx).return_focus();
        let availability = Availability::new(focus.as_ref(), window, cx);
        self.disabled = disabled_commands(&availability, window, cx);
        let items = entries(&self.disabled, cx);
        self.palette
            .update(cx, |palette, cx| palette.set_items(items, cx));
    }

    /// Lists the entries again when a Command's availability changed while the palette is open,
    /// as when another client takes the Active Workspace out of its Group.
    fn follow_availability(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(focus) = self.palette.read(cx).return_focus() else {
            return;
        };
        let availability = Availability::new(Some(&focus), window, cx);
        if disabled_commands(&availability, window, cx) != self.disabled {
            self.list_entries(window, cx);
        }
    }
}

impl Render for ApplicationPalette {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The frame being drawn may register or drop a Command's handler, and availability reads
        // the drawn frame, so it is read again once this frame is drawn.
        if self.palette.read(cx).is_open() {
            let palette = cx.entity().downgrade();
            window.on_next_frame(move |window, cx| {
                let _ = palette.update(cx, |palette, cx| palette.follow_availability(window, cx));
            });
        }
        self.palette.clone()
    }
}

/// Runs `entry` where focus returned when the palette closed. A Command that became unavailable
/// there since the palette listed it does nothing.
fn run(entry: PaletteEntry, window: &mut Window, cx: &mut App) {
    match entry {
        PaletteEntry::Command(command) => {
            let action = command.action();
            if Availability::new(None, window, cx).of(action.as_ref(), window, cx) {
                window.dispatch_action(action, cx);
            }
        }
        PaletteEntry::AddMachine => {
            cx.defer(|cx| crate::ui::settings_window::open_add_machine(None, None, cx));
        }
    }
}

/// Every entry in presentation order, grouped as the menus group them. Add Server follows the
/// Workspace Commands, because a server is where a new Workspace runs.
fn entry_order() -> Vec<PaletteEntry> {
    let workspace = Command::ALL
        .into_iter()
        .filter(|command| command.group() == CommandGroup::Workspace);
    let others = Command::ALL
        .into_iter()
        .filter(|command| command.group() != CommandGroup::Workspace);
    workspace
        .map(PaletteEntry::Command)
        .chain([PaletteEntry::AddMachine])
        .chain(others.map(PaletteEntry::Command))
        .collect()
}

/// Which actions have a handler at one focus, as the drawn frame registered them.
struct Availability<'a> {
    focus: Option<&'a FocusHandle>,
    /// The window's available actions add the application's own handlers, such as Keyboard
    /// Shortcuts and About, to those along the current focus's path, which the menus offer too.
    handled: HashSet<TypeId>,
}

impl<'a> Availability<'a> {
    /// Availability at `focus`, where focus returns when the palette closes, or where focus is
    /// now without one.
    fn new(focus: Option<&'a FocusHandle>, window: &Window, cx: &App) -> Self {
        Self {
            focus,
            handled: window
                .available_actions(cx)
                .iter()
                .map(|action| action.as_any().type_id())
                .collect(),
        }
    }

    fn of(&self, action: &dyn Action, window: &Window, cx: &App) -> bool {
        let at_focus = match self.focus {
            Some(focus) => window.is_action_available_in(action, focus, cx),
            None => window.is_action_available(action, cx),
        };
        at_focus || self.handled.contains(&action.as_any().type_id())
    }
}

/// The Commands that would do nothing where `availability` reads, as New Workspace in Group
/// outside a Group, so the palette lists them disabled, as their menu items are.
fn disabled_commands(
    availability: &Availability<'_>,
    window: &Window,
    cx: &App,
) -> HashSet<Command> {
    Command::ALL
        .into_iter()
        .filter(|command| !availability.of(command.action().as_ref(), window, cx))
        .collect()
}

/// Every entry, each Command in `disabled` disabled.
fn entries(disabled: &HashSet<Command>, cx: &App) -> Vec<CommandPaletteItem<PaletteEntry>> {
    entry_order()
        .into_iter()
        .map(|entry| match entry {
            PaletteEntry::AddMachine => add_machine_entry(),
            PaletteEntry::Command(command) => {
                let item = CommandPaletteItem::new(entry, command.label())
                    .section(section_title(command.group()))
                    .disabled(disabled.contains(&command))
                    .debug_selector(format!("command-palette-{}", command.id()));
                match shortcut_text(command, cx) {
                    Some(shortcut) => item.trailing(CommandPaletteAccessory::Shortcut(shortcut)),
                    None => item,
                }
            }
        })
        .collect()
}

fn add_machine_entry() -> CommandPaletteItem<PaletteEntry> {
    CommandPaletteItem::new(PaletteEntry::AddMachine, "Add Machine\u{2026}")
        .section("Machines")
        .keywords([
            "ssh",
            "remote",
            "invitation",
            "pair",
            "join",
            "connect",
            "computer",
        ])
        .debug_selector("command-palette-add-server")
}

const fn section_title(group: CommandGroup) -> &'static str {
    match group {
        CommandGroup::Workspace => "Workspaces",
        CommandGroup::Tab => "Tabs",
        CommandGroup::Pane => "Panes",
        CommandGroup::Terminal => "Terminal",
        CommandGroup::View => "View",
        CommandGroup::Help => "Help",
    }
}

/// The Shortcut assigned to `command` now, written the way this desktop writes Shortcuts.
fn shortcut_text(command: Command, cx: &App) -> Option<SharedString> {
    crate::desktop_profile::DesktopPresentation::get(cx).shortcut(command.action().as_ref())
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use gpui::{TestAppContext, VisualTestContext};

    use super::*;
    use crate::settings::sidebar::SidebarState;

    /// A Workspace Window presenting one Workspace, with the application's actions and Shortcuts
    /// installed as at launch.
    fn workspace_window(
        cx: &mut TestAppContext,
    ) -> (Entity<WorkspaceManager>, &mut VisualTestContext) {
        cx.update(crate::ui::init)
            .expect("UI initialization should succeed");
        cx.update(|cx| {
            crate::app::init(
                cx,
                Rc::new(
                    crate::platform::application_menu::testing::RecordingApplicationMenuAdapter::default(),
                ),
                Rc::new(
                    crate::platform::application_quit::testing::RecordingApplicationQuitAdapter::default(),
                ),
            )
            .expect("application initialization should succeed");
        });
        let (manager, cx) = cx.add_window_view(|window, cx| {
            crate::ui::workspace_manager::tests::local_core_manager(
                Rc::new(crate::ui::workspace_manager::tests::core_sessions(
                    crate::terminal::testing::TestTerminalSessionRecords::default(),
                )),
                std::env::temp_dir(),
                crate::ui::workspace_manager::tests::workspace_adapters(),
                SidebarState::Expanded,
                window,
                cx,
            )
        });
        cx.update(|window, cx| {
            window.activate_window();
            manager.update(cx, |manager, cx| manager.focus(window, cx));
        });
        cx.run_until_parked();
        (manager, cx)
    }

    fn palette_open(cx: &mut VisualTestContext) -> bool {
        cx.update(|window, cx| {
            overlay(window, cx).is_some_and(|palette| palette.read(cx).palette.read(cx).is_open())
        })
    }

    /// New Workspace in Group and New Scratch Workspace in Group need the Active Workspace to be
    /// in a Group. Outside one the palette offers them disabled, as the File menu does, and New
    /// Workspace stays available.
    #[gpui::test]
    fn group_creation_commands_should_be_disabled_outside_a_group(cx: &mut TestAppContext) {
        let (_manager, cx) = workspace_window(cx);
        cx.dispatch_action(OpenCommandPalette);
        cx.run_until_parked();
        cx.simulate_input("New");
        cx.run_until_parked();

        let tree = spaceterm_ui::a11y_testing::A11yTree::read(cx);
        let disabled = |label: &str| {
            tree.find(label)
                .unwrap_or_else(|| panic!("the palette lists {label}"))["aria"]["disabled"]
                == true
        };
        assert!(disabled("New Workspace in Group"));
        assert!(disabled("New Scratch Workspace in Group"));
        assert!(!disabled("New Scratch Workspace"));
    }

    /// Whether the open palette offers `label` disabled, found by searching for it.
    fn disabled_in_palette(label: &str, cx: &mut VisualTestContext) -> bool {
        cx.simulate_input(label);
        cx.run_until_parked();
        let tree = spaceterm_ui::a11y_testing::A11yTree::read(cx);
        tree.find(label)
            .unwrap_or_else(|| panic!("the palette lists {label}"))["aria"]["disabled"]
            == true
    }

    /// Keyboard Shortcuts and About SpaceTerm are handled by the application rather than by an
    /// element of the window, and the palette offers them as their menu items do.
    #[gpui::test]
    fn application_commands_should_be_available(cx: &mut TestAppContext) {
        let (_manager, cx) = workspace_window(cx);
        cx.dispatch_action(OpenCommandPalette);
        cx.run_until_parked();

        assert!(!disabled_in_palette("Keyboard Shortcuts", cx));
        cx.simulate_keystrokes("escape");
        cx.dispatch_action(OpenCommandPalette);
        cx.run_until_parked();
        assert!(!disabled_in_palette("About SpaceTerm", cx));
    }

    /// Opened over an alert, the palette waits for the alert to close and then reads each
    /// Command where focus returns, not inside the alert it waited for.
    #[gpui::test]
    fn a_palette_opened_over_an_alert_should_read_commands_where_focus_returns(
        cx: &mut TestAppContext,
    ) {
        let (manager, cx) = workspace_window(cx);
        cx.update(|window, cx| {
            manager.update(cx, |_, cx| {
                let _ = spaceterm_ui::Alert::new(
                    spaceterm_ui::ModalId::new("palette-test-alert"),
                    "Test alert",
                    "Test alert",
                    "Detail",
                    vec![spaceterm_ui::ModalAction::new(
                        (),
                        "OK",
                        spaceterm_ui::ModalActionRole::Cancel,
                        "palette-test-alert-ok",
                    )],
                )
                .present(window, cx, |_, _| {});
            });
        });
        cx.run_until_parked();
        cx.dispatch_action(OpenCommandPalette);
        cx.run_until_parked();
        assert!(!palette_open(cx), "the palette waits for the alert");
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(palette_open(cx), "the palette opens once the alert closes");

        assert!(
            !disabled_in_palette("Increase Font Size", cx),
            "the terminal that regains focus handles it"
        );
    }

    /// Whether the open palette's list shows `label` disabled now, without searching again.
    fn listed_disabled(label: &str, cx: &mut VisualTestContext) -> bool {
        let tree = spaceterm_ui::a11y_testing::A11yTree::read(cx);
        tree.find(label)
            .unwrap_or_else(|| panic!("the palette lists {label}"))["aria"]["disabled"]
            == true
    }

    /// Another client puts the Active Workspace in a Group, or takes it out, as `group` says.
    fn group_elsewhere(
        group: Option<spaceterm_core::hierarchy::Group>,
        cx: &mut VisualTestContext,
    ) {
        let core = cx.update(|_, cx| {
            cx.global::<crate::ui::workspace_manager::tests::LocalCore>()
                .clone()
        });
        let workspace = core.edits.applied_inventory().workspaces[0].clone();
        let outcome = core.edits.apply_from_another_client(
            spaceterm_core::hierarchy::Mutation::SetWorkspaceGroup {
                workspace: workspace.id,
                version: workspace.group_version,
                group,
            },
        );
        assert!(matches!(
            outcome,
            spaceterm_core::hierarchy::Outcome::Accepted { .. }
        ));
        cx.run_until_parked();
    }

    /// The palette opened in a Group. Another client takes the Active Workspace out of it, and
    /// the open palette offers the Group's Commands disabled from then on.
    #[gpui::test]
    fn group_commands_should_follow_the_active_workspaces_group_while_the_palette_is_open(
        cx: &mut TestAppContext,
    ) {
        let (_manager, cx) = workspace_window(cx);
        group_elsewhere(
            Some(spaceterm_core::hierarchy::Group {
                id: [5; 32],
                name: "app".to_owned(),
                named_at: 1,
            }),
            cx,
        );
        cx.dispatch_action(OpenCommandPalette);
        cx.run_until_parked();
        assert!(!disabled_in_palette("New Scratch Workspace in Group", cx));

        group_elsewhere(None, cx);
        // Test windows have no frame loop, so the frame after the one without the handlers runs
        // here.
        cx.update(|window, cx| window.simulate_next_frame(cx));
        cx.run_until_parked();

        assert!(
            listed_disabled("New Scratch Workspace in Group", cx),
            "the Workspace left its Group"
        );
    }

    #[gpui::test]
    fn choosing_new_tab_in_the_palette_opens_a_tab_in_the_workspace_window(
        cx: &mut TestAppContext,
    ) {
        let (_manager, cx) = workspace_window(cx);
        let created_tabs = |cx: &mut VisualTestContext| {
            cx.update(|_, cx| {
                cx.global::<crate::ui::workspace_manager::tests::LocalCore>()
                    .edits
                    .submitted()
                    .into_iter()
                    .filter(|mutation| {
                        matches!(
                            mutation,
                            spaceterm_core::hierarchy::Mutation::CreateTab { .. }
                        )
                    })
                    .count()
            })
        };

        cx.dispatch_action(OpenCommandPalette);
        cx.run_until_parked();
        assert!(
            palette_open(cx),
            "the Workspace Window presents the palette"
        );

        cx.simulate_input("New Tab");
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();

        assert!(!palette_open(cx), "choosing an entry closes the palette");
        assert_eq!(
            created_tabs(cx),
            1,
            "New Tab runs where focus returned, asking the server for one Tab"
        );
    }
}
