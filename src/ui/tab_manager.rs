use super::pane_lifecycle::PaneConstruction;
use crate::ui::appearance::gpui_color;
#[cfg(test)]
use gpui::rgba;
#[cfg(test)]
use std::cell::Cell;
use std::rc::Rc;

use super::chrome_icons::IconRole;
use super::chrome_typography::{ChromeTextStyleExt as _, TextRole};
use super::drag_and_drop::{
    DragPreview, DragSession, ItemMotion, Leaving, ReorderableStrip, SelectionOverlay,
    SelectionPart, StripShape, drag_release_observer, lift_shadow, prepaint_selection_last,
};
use super::selection_chip::{ChipPaint, ChipShape, SelectionChip};
use super::tab_view::{DragFace, DragPicture, TabFace};
use super::terminal_focus::{TabFocusOwners, TerminalFocusBlocker, TerminalFocusCoordinator};
use super::terminal_status::{StatusColors, StatusGlyph};
use super::{
    ActivateTab1, ActivateTab2, ActivateTab3, ActivateTab4, ActivateTab5, ActivateTab6,
    ActivateTab7, ActivateTab8, ActivateTab9, CloseTab, MoveTabLeft, MoveTabRight, NewTab, NextTab,
    PreviousTab, SplitDown, SplitRight, TERMINAL_KEY_CONTEXT, TabIdentity, TabView, TabViewEvent,
    WORKSPACE_SIDEBAR_DEFAULT_WIDTH,
};
#[cfg(test)]
use super::{TOP_CHROME_HEIGHT, WORKSPACE_SIDEBAR_MINIMUM_WIDTH};

use crate::appearance::ChromeColors;
use crate::appearance::Color;
use crate::domain::{
    CloseTabOutcome, PaneId, SplitAxis, TabCollection, TabError, TabId, TabStep, WorkspaceId,
};
use crate::platform::window_movement::{
    OperatingSystemWindowDragError, OperatingSystemWindowDragPlatform, WindowMoveStart,
};
use crate::terminal::{NativeServiceOrigin, NativeServiceStatus, WorkspaceTerminalSessionFactory};
use gpui::prelude::*;
use gpui::{
    AnyElement, App, Bounds, Context, Edges, Element, ElementId, Entity, EventEmitter,
    GlobalElementId, InspectorElementId, LayoutId, MouseButton, Pixels, Render, ScrollHandle,
    Window, accesskit, div, px, relative,
};
use spaceterm_ui::{
    Alert, AlertIntent, ButtonSize, ButtonTheme, ButtonVariant, ContextMenu, ContextMenuTarget,
    CustomIconName, HoverFade, Icon, IconButton, IconName, MenuEntry, MenuLifecycleEvent, MenuSize,
    ModalAction, ModalActionRole, ModalId, Tooltip, WindowDragRegion, WindowDragRegionEvent,
    WindowDragRegionResponse, WindowDragRegionStatus,
};

#[cfg(test)]
const TAB_BAR_HEIGHT: f32 = TOP_CHROME_HEIGHT;
/// How wide each Tab is while the Tab bar has room for every Tab at that width.
const TAB_ITEM_WIDTH: f32 = 178.2;
/// How long a Tab that arrives in the Tab bar waits for its Terminal Session to name it before it
/// says Terminal.
const TAB_NAME_WAIT: std::time::Duration = std::time::Duration::from_millis(1000);
/// The narrowest the Tabs get as the Tab bar fills, which still shows each Tab's glyph, some of
/// its words and its close control. Past it the bar scrolls.
const TAB_ITEM_MINIMUM_WIDTH: f32 = 112.0;
pub(super) const TAB_ITEM_MAXIMUM_WIDTH: f32 = 216.0;
/// The title starts as far inside the chip as a Settings navigation label does inside its own, and
/// Close uses the same inset at the chip's right, top, and bottom edges.
const TAB_ITEM_LEFT_PADDING: f32 = 11.0;
const TAB_ITEM_RIGHT_PADDING: f32 = 7.0;
/// The geometry of the chip carrying one Tab's material, resolved from the Workspace frame.
/// A Tab keeps the full title-bar height as its hit target; only the paint moves inward.
fn tab_chip_shape(appearance: &super::appearance::ChromeAppearance, cx: &App) -> ChipShape {
    let frame = super::workspace_frame::WorkspaceFrame::for_appearance(appearance, cx);
    ChipShape {
        inset_leading: frame.strip_chip_leading_inset(),
        inset_trailing: frame.strip_chip_trailing_inset(),
        inset_y: frame.space(),
        radius: frame.chip_radius(),
    }
}

/// The leading Terminal glyph every Tab carries, and its gap to the Tab's identity.
const TAB_ORIGIN_GAP: f32 = 6.0;
/// The gap between the status glyph and close control.
const TAB_TRAILING_GAP: f32 = 4.0;
/// The share of a Tab's identity the activity may claim, so a wordy title never pushes the
/// directory leaf out of the Tab.
const TAB_ACTIVITY_MAXIMUM_SHARE: f32 = 0.6;
/// The Compact-density length of the hairline at a Tab-strip boundary that no chip touches.
const TAB_SEPARATOR_LENGTH: f32 = 18.0;
/// One logical point at every density. It covers at least one device pixel at every supported
/// scale, where a scale-derived width would leave layout rounding to pick a side of the edge.
const TAB_SEPARATOR_WIDTH: f32 = 1.0;

/// The selected Tab material shared by the collapsed Workspace Switcher.
pub(super) fn active_tab_surface(
    appearance: &super::appearance::ChromeAppearance,
    window_active: bool,
) -> ChipPaint {
    let presentation = TabChromePresentation::resolve(
        window_active,
        appearance.capabilities.show_borders,
        &appearance.colors,
    );
    presentation.selected_chip_paint(appearance)
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct TabChromePresentation {
    window_active: bool,
    show_borders: bool,
    background: Color,
    active_tab_background: Color,
    active_tab_border: Color,
    active_tab_hover_background: Color,
    active_tab_hover_border: Color,
    active_tab_hover_foreground: Color,
    active_tab_hover_icon: Color,
    inactive_tab_background: Color,
    active_tab_foreground: Color,
    inactive_tab_foreground: Color,
    active_tab_icon: Color,
    inactive_tab_icon: Color,
    hover_background: Color,
    hover_foreground: Color,
    hover_icon: Color,
    tab_separator: Color,
}

impl TabChromePresentation {
    fn resolve(window_active: bool, show_borders: bool, colors: &ChromeColors) -> Self {
        if window_active {
            Self {
                window_active,
                show_borders,
                background: colors.title_bar_background,
                active_tab_background: colors.tab_active_background,
                active_tab_border: colors.tab_active_border,
                active_tab_hover_background: colors.tab_active_hover_background,
                active_tab_hover_border: colors.tab_active_border,
                active_tab_hover_foreground: colors.tab_active_hover_foreground,
                active_tab_hover_icon: colors.tab_active_hover_icon,
                inactive_tab_background: colors.tab_inactive_background,
                active_tab_foreground: colors.tab_active_foreground,
                inactive_tab_foreground: colors.tab_inactive_foreground,
                active_tab_icon: colors.tab_active_icon,
                inactive_tab_icon: colors.tab_inactive_icon,
                hover_background: colors.tab_hover_background,
                hover_foreground: colors.tab_hover_foreground,
                hover_icon: colors.tab_hover_icon,
                tab_separator: colors.tab_separator,
            }
        } else {
            Self {
                window_active,
                show_borders,
                background: colors.title_bar_inactive_background,
                // ChromeAppearance has already prepared the active-state roles for an inactive window.
                active_tab_background: colors.tab_active_background,
                active_tab_border: colors.tab_active_border,
                active_tab_hover_background: colors.tab_active_hover_background,
                active_tab_hover_border: colors.tab_active_border,
                active_tab_hover_foreground: colors.tab_active_hover_foreground,
                active_tab_hover_icon: colors.tab_active_hover_icon,
                inactive_tab_background: colors.title_bar_inactive_background,
                active_tab_foreground: colors.tab_active_foreground,
                inactive_tab_foreground: colors.tab_inactive_foreground,
                active_tab_icon: colors.tab_active_icon,
                inactive_tab_icon: colors.tab_inactive_icon,
                hover_background: colors.tab_hover_background,
                hover_foreground: colors.tab_hover_foreground,
                hover_icon: colors.tab_hover_icon,
                tab_separator: colors.tab_separator,
            }
        }
    }

    /// The material one Tab rests on, as an inset chip within the title-bar surface.
    /// An inactive Tab paints its own fill so a scheme's distinct inactive Tab color still shows.
    fn tab_chip(
        &self,
        active: bool,
        appearance: &super::appearance::ChromeAppearance,
        cx: &App,
    ) -> SelectionChip {
        let paint = self.tab_chip_paint(active);
        let paint = if active {
            self.selected_chip_paint(appearance)
        } else {
            paint.raised_on(appearance, self.background)
        };
        SelectionChip::new(tab_chip_shape(appearance, cx), paint)
    }

    fn selected_chip_paint(&self, appearance: &super::appearance::ChromeAppearance) -> ChipPaint {
        self.tab_chip_paint(true)
            .selected_on(appearance, self.background)
    }

    fn tab_chip_paint(&self, active: bool) -> ChipPaint {
        let mut paint = if active {
            ChipPaint {
                fill: Some(self.active_tab_background),
                rim: Some(self.active_tab_border),
                hover_fill: Some(self.active_tab_hover_background),
                hover_rim: Some(self.active_tab_hover_border),
            }
        } else {
            ChipPaint {
                fill: (self.inactive_tab_background != self.background)
                    .then_some(self.inactive_tab_background),
                rim: self.show_borders.then_some(self.active_tab_border),
                hover_fill: Some(self.hover_background),
                hover_rim: self.show_borders.then_some(self.active_tab_border),
            }
        };
        if !self.window_active {
            paint.hover_fill = None;
            paint.hover_rim = None;
        }
        paint
    }

    fn tab_foreground(&self, active: bool) -> Color {
        if active {
            self.active_tab_foreground
        } else {
            self.inactive_tab_foreground
        }
    }

    /// The text a Tab's title takes while the pointer is over its chip.
    fn tab_hover_foreground(&self, active: bool) -> Color {
        if active {
            self.active_tab_hover_foreground
        } else {
            self.hover_foreground
        }
    }

    /// Status glyph colors resolved for this Tab's current rest or hover surface.
    fn tab_status(
        &self,
        active: bool,
        hovered: bool,
        colors: &ChromeColors,
    ) -> crate::appearance::StatusPaint {
        colors.status(self.tab_surface(active, hovered))
    }

    fn tab_surface(&self, active: bool, hovered: bool) -> Color {
        match (active, hovered) {
            (true, true) => self.active_tab_hover_background,
            (true, false) => self.active_tab_background,
            (false, true) => self.hover_background,
            (false, false) => self.inactive_tab_background,
        }
        .source_over(self.background)
    }

    fn close_control_style(
        &self,
        active: bool,
        ancestor_hovered: bool,
        colors: &ChromeColors,
        materials: crate::appearance::SurfaceMaterials,
    ) -> spaceterm_ui::ButtonVariantStyle {
        let host = if active {
            self.active_tab_hover_background
        } else {
            self.hover_background
        };
        self.control_style(active, ancestor_hovered, colors, materials, host)
    }

    fn bar_control_style(
        &self,
        colors: &ChromeColors,
        materials: crate::appearance::SurfaceMaterials,
    ) -> spaceterm_ui::ButtonVariantStyle {
        self.control_style(false, false, colors, materials, self.background)
    }

    /// The close glyph's color while the close control itself is not under the pointer.
    fn close_icon(&self, active: bool, ancestor_hovered: bool) -> Color {
        match (active, ancestor_hovered) {
            (true, true) => self.active_tab_hover_icon,
            (false, true) => self.hover_icon,
            (true, false) => self.active_tab_icon,
            (false, false) => self.inactive_tab_icon,
        }
    }

    fn control_style(
        &self,
        active: bool,
        ancestor_hovered: bool,
        colors: &ChromeColors,
        materials: crate::appearance::SurfaceMaterials,
        host: Color,
    ) -> spaceterm_ui::ButtonVariantStyle {
        let clear = gpui::rgba(0);
        let icon = self.close_icon(active, ancestor_hovered);
        let normal = spaceterm_ui::ButtonPaint::new(clear, gpui_color(icon), clear);
        let hover_background = materials.paint(
            crate::appearance::SurfaceRole::Surface,
            host,
            self.hover_background,
        );
        let hover = spaceterm_ui::ButtonPaint::new(
            gpui_color(hover_background),
            gpui_color(self.hover_icon),
            clear,
        );
        let disabled =
            spaceterm_ui::ButtonPaint::new(clear, gpui_color(colors.text_disabled), clear);
        let hovered = if self.window_active { hover } else { normal };
        spaceterm_ui::ButtonVariantStyle::new(normal, hovered, hover, disabled)
    }
}

#[derive(Clone, Eq, PartialEq)]
pub(crate) enum TabManagerEvent {
    ClosePaneRequested {
        tab_id: TabId,
        pane_id: PaneId,
        shortcut: bool,
    },
    CloseTabRequested {
        tab_id: TabId,
        shortcut: bool,
    },
    FinalTabCloseRequested {
        final_tab_id: TabId,
    },
    PresentationChanged,
    /// The Active Tab's Focused Pane asked to show work the server created for it.
    RevealRequested {
        tab_id: TabId,
        origin: PaneId,
        target: spaceterm_core::hierarchy::Placement,
    },
}

impl std::fmt::Debug for TabManagerEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::ClosePaneRequested { .. } => "TabManagerEvent::ClosePaneRequested",
            Self::CloseTabRequested { .. } => "TabManagerEvent::CloseTabRequested",
            Self::FinalTabCloseRequested { .. } => "TabManagerEvent::FinalTabCloseRequested",
            Self::PresentationChanged => "TabManagerEvent::PresentationChanged",
            Self::RevealRequested { .. } => "TabManagerEvent::RevealRequested",
        })
    }
}

/// Whether a Tab face is the Tab in the Tab bar, its lifted copy following the pointer, or a
/// closed Tab fading where it stood before its place closes.
#[derive(Clone, Copy, Debug, PartialEq)]
enum TabItemRole {
    InBar,
    Lifted,
    /// A closed Tab, which shows as much of its growth as it had made when it closed.
    Leaving(ItemMotion),
}

/// What a closed Tab showed, which its face keeps while it fades from the Tab bar.
#[derive(Clone)]
struct LeavingTab {
    identity: TabIdentity,
    /// Whether the Tab carried the selection, which fades with it.
    active: bool,
}

/// Where the pointer stands over one Tab.
#[derive(Clone, Copy)]
struct TabHover {
    /// How far the Tab has eased toward its hovered paint.
    level: f32,
    /// Whether the pointer is over the Tab now, which selects the glyph paints at once.
    under_pointer: bool,
}

/// A command in a Tab's context menu. Each one targets the Tab whose menu chose it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TabMenuCommand {
    NewTab,
    SplitRight,
    SplitDown,
    MoveLeft,
    MoveRight,
    Close,
}

/// The middle share of another Tab where a dragged Tab joins it instead of reordering.
const TAB_MERGE_SHARE: f32 = 0.5;

/// What a Pane released over the Tab bar does.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum StripDrop {
    /// Moves the Pane into a new Tab at this position among the strip's Tabs.
    NewTab { position: usize },
    /// Moves the Pane into this other Tab.
    Tab(TabId),
}

/// The value a Tab drag carries, scoped to the Tab bar that owns the Tab.
struct DraggedTab {
    tab_id: TabId,
    owner: gpui::EntityId,
}

/// One server Workspace's Tabs, when a SpaceTerm Server owns the Workspace.
type WorkspaceTabBinding = super::workspaces::WorkspaceTabs;

/// A server Workspace's Root Tab and Root Pane, and the connection the Root Pane reads.
pub(crate) struct WorkspaceRoot {
    pub(crate) tab: spaceterm_core::hierarchy::Id,
    pub(crate) pane: spaceterm_core::hierarchy::Id,
    pub(crate) state: std::sync::Arc<dyn crate::ui::core_pane::MachinePaneConnection>,
}

/// What a server Workspace's Tab strip offers. Creating a Tab, splitting a Pane, and
/// closing a Tab ask the server. They are unavailable offline or when the bounded connected
/// queue is full.
#[derive(Clone, Copy)]
struct WorkspaceStripControls {
    edits: bool,
    reorder: bool,
    edits_reason: &'static str,
}

pub(crate) struct TabManager {
    tabs: TabCollection<Entity<TabView>>,
    /// Counts explicit Tab activations, so a deferred completion can tell that the person moved
    /// between Tabs since it began, even back to the same Tab.
    tab_epoch: u64,
    readiness: super::terminal_readiness::Readiness,
    active: bool,
    sidebar_visible: bool,
    /// How much of the sidebar the current frame shows, from 0 when hidden to 1 when shown.
    sidebar_reveal: f32,
    sidebar_width: Pixels,
    top_chrome_width: Pixels,
    trailing_accessory: Option<gpui::AnyView>,
    window_close_handler: Option<spaceterm_ui::WindowCloseHandler>,
    parent_focus_blocker: Option<TerminalFocusBlocker>,
    tab_selector_pressed: Option<TabId>,
    tab_menu: Option<TabId>,
    tab_reorder: ReorderableStrip<TabId>,
    operating_system_window_drag_platform: Rc<dyn OperatingSystemWindowDragPlatform>,
    window_drag_status: WindowDragRegionStatus,
    tab_bar_scroll_handle: ScrollHandle,
    close_workspace_requested: bool,
    /// The server Workspace this Tab strip presents.
    binding: WorkspaceTabBinding,
    parked_tabs: std::collections::BTreeMap<
        TabId,
        crate::domain::tab_collection::ParkedTab<Entity<TabView>>,
    >,
    /// The parked Tabs that held the keyboard as their close parked them, which a refusal
    /// returns it to while it still rests in the Tab parking opened in their place.
    parked_keyboard: std::collections::BTreeSet<TabId>,
    /// The Tab a refusal returned the selection to while a modal, such as another Machine's
    /// confirmation, held the keyboard its close had moved. The refusal's review returns the
    /// keyboard to it. Choosing a Tab clears it.
    returned_keyboard: Option<TabId>,
    /// The Active Tab this client's just-submitted shared close ends, when the keyboard rested
    /// in this strip as the person asked for it. The next reconciliation takes it.
    close_keyboard: Option<TabId>,
    /// Where a Pane carried out of one of this strip's Tabs lands if released over the Tab bar
    /// now.
    pane_strip_drop: Option<StripDrop>,
    /// The picture a Tab drag carries.
    tab_picture: Option<Rc<DragPicture>>,
    /// Where the Tab bar stood when a drag last moved over the window.
    tab_bar_bounds: Option<gpui::Bounds<Pixels>>,
    /// The Tab view carrying a Pane drag, the Pane, and where the pointer last stood, so the
    /// strip's answer follows the strip when it moves beneath a still pointer.
    pane_strip_drag: Option<(gpui::EntityId, PaneId, gpui::Point<Pixels>)>,
    /// Whether the dragged Tab is over the Pane Layout rather than the Tab bar.
    tab_over_layout: bool,
    /// The Tab whose middle the dragged Tab covers in the Tab bar, which it joins if released
    /// now.
    tab_strip_merge: Option<TabId>,
    /// The closed Tabs whose faces still fade in the Tab bar.
    leaving_tabs: std::collections::HashMap<TabId, LeavingTab>,
    /// Whether the strip has drawn a frame. Tabs it holds before then were already there.
    presented: bool,
    /// When each Tab created since the strip first drew started waiting for its Terminal
    /// Session to name it, which hides the word Terminal it says until then, for at most
    /// [`TAB_NAME_WAIT`].
    unnamed_since: std::collections::HashMap<TabId, std::time::Instant>,
    /// When the strip draws again for the earliest wait for a name to end, and what wakes it.
    naming_wake: Option<(std::time::Instant, gpui::Task<()>)>,
    #[cfg(test)]
    rendered_active_close_icon: Rc<Cell<gpui::Rgba>>,
    #[cfg(test)]
    rendered_inactive_close_icon: Rc<Cell<gpui::Rgba>>,
    #[cfg(test)]
    rendered_create_tab_icon: Rc<Cell<gpui::Rgba>>,
}

impl TabManager {
    fn report_tab_error(operation: &str, error: TabError) {
        eprintln!("failed to {operation} Tab: {error}");
    }

    /// A Tab strip presenting one server Workspace. Its Root Tab presents the server's Root Tab,
    /// whose Root Pane reads `root_state` and runs in `session_factory`, and every later Tab
    /// arrives with the published membership.
    pub(crate) fn new(
        mut binding: WorkspaceTabBinding,
        root: WorkspaceRoot,
        session_factory: WorkspaceTerminalSessionFactory,
        operating_system_window_drag_platform: Rc<dyn OperatingSystemWindowDragPlatform>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let pane_construction = binding.sessions().panes().clone();
        let panes = super::workspaces::WorkspacePanes::new(
            binding.edits(),
            binding.sessions().clone(),
            binding.workspace(),
            root.tab,
        );
        let tabs = TabCollection::new(|tab_id| {
            Self::create_tab_view(
                tab_id,
                session_factory,
                pane_construction,
                panes,
                (root.pane, root.state),
                window,
                cx,
            )
        });
        binding.register(tabs.root_tab_id(), root.tab);
        Self {
            tabs,
            tab_epoch: 0,
            readiness: super::terminal_readiness::Readiness::for_window(window, cx),
            active: true,
            sidebar_visible: true,
            sidebar_reveal: 1.0,
            sidebar_width: px(WORKSPACE_SIDEBAR_DEFAULT_WIDTH),
            top_chrome_width: px(WORKSPACE_SIDEBAR_DEFAULT_WIDTH),
            trailing_accessory: None,
            window_close_handler: None,
            parent_focus_blocker: None,
            tab_selector_pressed: None,
            tab_menu: None,
            // A closed Tab's place closes as it fades, so the Tabs, their scroll and New Tab
            // move while it still shows.
            tab_reorder: ReorderableStrip::joinable(gpui::Axis::Horizontal)
                .with_place_closing(super::drag_and_drop::PlaceClosing::WithFade),
            operating_system_window_drag_platform,
            window_drag_status: WindowDragRegionStatus::new(),
            tab_bar_scroll_handle: ScrollHandle::new(),
            close_workspace_requested: false,
            binding,
            parked_tabs: std::collections::BTreeMap::new(),
            parked_keyboard: std::collections::BTreeSet::new(),
            returned_keyboard: None,
            close_keyboard: None,
            pane_strip_drop: None,
            tab_picture: None,
            tab_bar_bounds: None,
            pane_strip_drag: None,
            tab_over_layout: false,
            tab_strip_merge: None,
            leaving_tabs: std::collections::HashMap::new(),
            presented: false,
            unnamed_since: std::collections::HashMap::new(),
            naming_wake: None,
            #[cfg(test)]
            rendered_active_close_icon: Rc::new(Cell::new(rgba(0))),
            #[cfg(test)]
            rendered_inactive_close_icon: Rc::new(Cell::new(rgba(0))),
            #[cfg(test)]
            rendered_create_tab_icon: Rc::new(Cell::new(rgba(0))),
        }
    }

    fn create_tab_view(
        tab_id: TabId,
        session_factory: WorkspaceTerminalSessionFactory,
        pane_construction: PaneConstruction,
        binding: super::workspaces::WorkspacePanes,
        root: (
            spaceterm_core::hierarchy::Id,
            std::sync::Arc<dyn crate::ui::core_pane::MachinePaneConnection>,
        ),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<TabView> {
        let view = cx.new(|cx| {
            TabView::with_pane_construction(
                tab_id,
                session_factory,
                pane_construction,
                binding,
                root,
                window,
                cx,
            )
        });
        debug_assert_eq!(view.read(cx).tab_id(), tab_id);
        cx.subscribe_in(
            &view,
            window,
            |manager, _, event: &TabViewEvent, window, cx| match event {
                TabViewEvent::UserClosePaneRequested {
                    tab_id,
                    pane_id,
                    shortcut,
                } => {
                    cx.emit(TabManagerEvent::ClosePaneRequested {
                        tab_id: *tab_id,
                        pane_id: *pane_id,
                        shortcut: *shortcut,
                    });
                }
                TabViewEvent::CloseTabRequested { tab_id } => {
                    manager.close_tab(*tab_id, window, cx);
                }
                TabViewEvent::PresentationChanged { .. } => {
                    cx.emit(TabManagerEvent::PresentationChanged);
                    cx.notify();
                }
                TabViewEvent::RevealRequested {
                    tab_id,
                    origin,
                    target,
                } if manager.active && manager.tabs.active_tab_id() == *tab_id => {
                    cx.emit(TabManagerEvent::RevealRequested {
                        tab_id: *tab_id,
                        origin: *origin,
                        target: *target,
                    });
                }
                TabViewEvent::RevealRequested { .. } => {}
                TabViewEvent::PaneDropped { tab_id, pane_id } => {
                    manager.drop_pane(*tab_id, *pane_id, window, cx);
                }
                // A press in the Active Tab's Pane chooses that Tab, so a refused close no longer
                // returns the selection or keyboard it moved.
                TabViewEvent::PanePressed { tab_id } => {
                    if manager.tabs.active_tab_id() == *tab_id {
                        manager.tabs.claim_active_tab();
                    }
                }
            },
        )
        .detach();
        view
    }

    pub(crate) fn focus(&self, window: &mut Window, cx: &mut App) {
        if self.active {
            self.tabs
                .active_tab()
                .update(cx, |tab, cx| tab.focus(window, cx));
        }
    }

    #[cfg_attr(
        not(target_os = "macos"),
        allow(
            dead_code,
            reason = "only a desktop Services Adapter queries Services state"
        )
    )]
    pub(crate) fn native_service_status(
        &self,
        workspace_id: WorkspaceId,
        window: &Window,
        cx: &mut App,
    ) -> NativeServiceStatus {
        if !self.active {
            return NativeServiceStatus::default();
        }
        let blocker = self.terminal_focus_blocker();
        self.tabs.active_tab().update(cx, |view, cx| {
            view.set_focus_branch(true, blocker, cx);
            view.native_service_status(workspace_id, window, cx)
        })
    }

    #[cfg_attr(
        not(target_os = "macos"),
        allow(
            dead_code,
            reason = "only a desktop Services Adapter queries Services state"
        )
    )]
    pub(crate) fn native_service_target(
        &self,
        origin: NativeServiceOrigin,
        cx: &App,
    ) -> Option<Entity<super::TerminalPane>> {
        if !self.active || self.tabs.active_tab_id() != origin.tab_id() {
            return None;
        }
        self.tabs
            .tab(origin.tab_id())?
            .read(cx)
            .native_service_target(origin)
    }

    /// Opens this Workspace's Tabs for a person, which is an explicit opening of its Active Tab
    /// and so an explicit selection of that Tab's Focused Pane.
    ///
    /// Only that Pane is asked for: every other Pane keeps the grant it already has, or none.
    /// Restoring an Active Workspace while publishing membership, or while a person's focus stays
    /// in the sidebar, uses [`Self::activate_without_focus`], which asks the server for nothing.
    pub(crate) fn activate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.activate_without_focus(cx);
        self.tabs
            .active_tab()
            .update(cx, |view, cx| view.open_focused_pane(window, cx));
    }

    /// Opens this Workspace in place of one that went away. The keyboard moves into its Active
    /// Tab, but nobody chose the Workspace, so no Pane is selected and a restored Pane waits for
    /// its first use.
    pub(crate) fn activate_in_place(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.activate_without_focus(cx);
        self.focus(window, cx);
    }

    pub(crate) fn activate_without_focus(&mut self, cx: &mut Context<Self>) {
        self.active = true;
        self.tabs
            .active_tab()
            .update(cx, |view, cx| view.activate_without_focus(cx));
        self.sync_terminal_focus_blocker(cx);
    }

    /// Where the Tab strip's Tabs and selection stand in the window, so the strip of the
    /// Workspace that takes this one's place can start from there.
    pub(crate) fn tab_strip_shape(&self) -> Option<StripShape> {
        self.tab_reorder.shape(&self.tab_bar_scroll_handle)
    }

    /// Starts the Tab strip from `from`, the shape of the strip it takes the place of.
    pub(crate) fn arrive_from(&mut self, from: StripShape, cx: &mut Context<Self>) {
        self.tab_reorder.arrive(from, cx);
        cx.notify();
    }

    pub(crate) fn deactivate(&mut self, cx: &mut Context<Self>) {
        self.active = false;
        self.tabs
            .active_tab()
            .update(cx, |view, cx| view.deactivate(cx));
        self.tab_selector_pressed = None;
        self.sync_terminal_focus_blocker(cx);
    }

    /// Reconnects each Pane the person's stop interrupted, once they started the server.
    pub(crate) fn core_started(&self, cx: &mut App) {
        for (_, view) in self.tabs.iter() {
            view.update(cx, |view, cx| view.core_started(cx));
        }
    }

    pub(crate) fn close_all(&self, cx: &mut App) {
        for (_, view) in self.tabs.iter() {
            view.update(cx, |view, cx| view.close_all(cx));
        }
        for parked in self.parked_tabs.values() {
            parked.payload().update(cx, |view, cx| view.close_all(cx));
        }
    }

    #[cfg(test)]
    pub(crate) fn terminal_panes<'a>(
        &'a self,
        cx: &'a App,
    ) -> impl Iterator<Item = (TabId, PaneId, &'a super::terminal_pane::TerminalPane)> {
        self.tabs.iter().flat_map(move |(tab, view)| {
            view.read(cx)
                .terminal_panes(cx)
                .map(move |(pane, terminal)| (tab, pane, terminal))
        })
    }

    #[cfg(test)]
    pub(crate) fn aggregate_counts(&self, cx: &App) -> (usize, usize) {
        let panes = self
            .tabs
            .iter()
            .map(|(_, view)| view.read(cx).pane_count())
            .sum();
        (self.tabs.len(), panes)
    }

    /// Where explicit navigation inside this Workspace stands: its Tab activations, the Active
    /// Tab, and that Tab's Focused Pane changes. Routine presentation updates leave it unchanged.
    pub(crate) fn navigation(&self, cx: &App) -> (u64, TabId, u64) {
        (
            self.tab_epoch,
            self.tabs.active_tab_id(),
            self.tabs.active_tab().read(cx).focus_epoch(),
        )
    }

    /// The server identity of the Active Tab's Focused Pane, when the server owns it.
    #[cfg(test)]
    pub(crate) fn focused_core_pane(&self, cx: &App) -> Option<spaceterm_core::hierarchy::Id> {
        let view = self.tabs.active_tab().read(cx);
        view.core_pane(view.focused_pane_id())
    }

    /// Whether a Tab of this strip holds the server Pane `pane`.
    pub(crate) fn presents_pane(&self, pane: spaceterm_core::hierarchy::Id, cx: &App) -> bool {
        self.tabs
            .iter()
            .any(|(_, view)| view.read(cx).holds_pane(pane))
    }

    /// Whether this strip presents the server Tab `tab`, and the server Pane `pane` within it
    /// when both are given.
    pub(crate) fn presents_target(
        &self,
        tab: Option<spaceterm_core::hierarchy::Id>,
        pane: Option<spaceterm_core::hierarchy::Id>,
        cx: &App,
    ) -> bool {
        let tab_id = match tab {
            Some(tab) => match self.binding.local_tab(tab) {
                Some(tab_id) => Some(tab_id),
                None => return false,
            },
            None => None,
        };
        pane.is_none_or(|pane| {
            self.tabs.iter().any(|(id, view)| {
                tab_id.is_none_or(|tab_id| tab_id == id) && view.read(cx).holds_pane(pane)
            })
        })
    }

    /// Presents the prepared File Preview for the server Pane `pane`. `false` when no Tab of
    /// this strip holds the Pane or it cannot preview a local file.
    pub(crate) fn preview_local_file(
        &mut self,
        pane: spaceterm_core::hierarchy::Id,
        prepared: crate::terminal::native_services::PreparedFilePreview,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(view) = self
            .tabs
            .iter()
            .find(|(_, view)| view.read(cx).holds_pane(pane))
            .map(|(_, view)| view.clone())
        else {
            return false;
        };
        view.update(cx, |view, cx| {
            view.preview_local_file(pane, prepared, window, cx)
        })
    }

    pub(crate) fn active_terminal_identity(&self, cx: &App) -> (TabId, PaneId) {
        let tab_id = self.tabs.active_tab_id();
        let pane_id = self.tabs.active_tab().read(cx).focused_pane_id();
        (tab_id, pane_id)
    }

    pub(crate) fn set_sidebar_layout(
        &mut self,
        visible: bool,
        sidebar_width: Pixels,
        top_chrome_width: Pixels,
        cx: &mut Context<Self>,
    ) {
        let reveal = if visible { 1.0 } else { 0.0 };
        if self.sidebar_visible != visible
            || self.sidebar_reveal != reveal
            || self.sidebar_width != sidebar_width
            || self.top_chrome_width != top_chrome_width
        {
            self.readiness.invalidate_layout();
            self.sidebar_visible = visible;
            self.sidebar_reveal = reveal;
            self.sidebar_width = sidebar_width;
            self.top_chrome_width = top_chrome_width;
            cx.notify();
        }
    }

    /// Where the stage's leading edge rests and where this frame draws it. The stage is laid out
    /// where it rests and drawn a whole number of device pixels from there, so the active Tab's
    /// layout, and the size of its Terminal Sessions, is the same in every frame.
    fn stage_leading_edge(&self, window: &Window, cx: &App) -> StageLeadingEdge {
        let frame = super::workspace_frame::WorkspaceFrame::for_appearance(
            super::appearance::chrome(cx),
            cx,
        );
        // The stage's leading margin and inset beside `reveal` of the sidebar.
        let leading_edge = |reveal: f32| {
            let hidden = frame.stage_leading_inset(false);
            let inset = hidden + (frame.stage_leading_inset(true) - hidden) * reveal;
            (self.sidebar_width * reveal, inset)
        };
        let (rest_margin, rest_inset) = leading_edge(if self.sidebar_visible { 1.0 } else { 0.0 });
        let scale = window.scale_factor();
        let snap = |length: Pixels| (length * scale).round() / scale;
        let (margin, inset) = leading_edge(self.sidebar_reveal);
        let inset = snap(inset);
        let offset = snap(rest_margin + rest_inset - margin - inset);
        StageLeadingEdge {
            rest_margin,
            rest_inset,
            margin: rest_margin + rest_inset - offset - inset,
            inset,
            offset,
        }
    }

    /// Presents `reveal` of the sidebar in the current frame while it shows or hides. The stage's
    /// leading edge follows the sidebar, and the active Tab keeps the width it has at rest, so its
    /// Terminal Sessions resize once per change rather than once per frame.
    pub(crate) fn present_sidebar(&mut self, reveal: f32, cx: &mut Context<Self>) {
        if self.sidebar_reveal != reveal {
            self.sidebar_reveal = reveal;
            cx.notify();
        }
    }

    /// Places the Operating-System Window's own control at the trailing end of the Tab bar.
    pub(crate) fn set_window_close_handler(&mut self, handler: spaceterm_ui::WindowCloseHandler) {
        self.window_close_handler = Some(handler);
    }

    pub(crate) fn set_trailing_accessory(
        &mut self,
        accessory: Option<gpui::AnyView>,
        cx: &mut Context<Self>,
    ) {
        let current = self
            .trailing_accessory
            .as_ref()
            .map(gpui::AnyView::entity_id);
        if current != accessory.as_ref().map(gpui::AnyView::entity_id) {
            self.trailing_accessory = accessory;
            cx.notify();
        }
    }

    pub(crate) fn set_parent_focus_blocker(
        &mut self,
        blocker: Option<TerminalFocusBlocker>,
        cx: &mut Context<Self>,
    ) {
        if self.parent_focus_blocker == blocker {
            return;
        }
        self.parent_focus_blocker = blocker;
        self.sync_terminal_focus_blocker(cx);
        cx.notify();
    }

    fn terminal_focus_blocker(&self) -> Option<TerminalFocusBlocker> {
        TerminalFocusCoordinator::tab_blocker(TabFocusOwners {
            parent: self.parent_focus_blocker,
            window_drag: self.window_drag_status.is_active(),
            selector: self.tab_selector_pressed.is_some(),
            context_menu: self.tab_menu.is_some(),
        })
    }

    fn sync_terminal_focus_blocker(&self, cx: &mut Context<Self>) {
        let blocker = self.terminal_focus_blocker();
        let active_tab_id = self.tabs.active_tab_id();
        let display = self.visible_tab_ids();
        let workspace = cx.entity_id();
        for (index, (tab_id, view)) in self.tabs.iter().enumerate() {
            let order = display
                .iter()
                .position(|id| *id == tab_id)
                .unwrap_or(display.len() + index);
            let active = self.active && tab_id == active_tab_id;
            let identity = view.entity_id();
            view.update(cx, |view, cx| {
                view.readiness_navigation(workspace, identity, order, active, cx);
                view.set_focus_branch(active, blocker, cx);
            });
        }
    }

    fn handle_operating_system_window_drag_event(
        &mut self,
        event: WindowDragRegionEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> WindowDragRegionResponse {
        match event {
            WindowDragRegionEvent::InteractionStarted { .. } => {
                let response = match self
                    .operating_system_window_drag_platform
                    .interaction_started(window)
                {
                    Ok(WindowMoveStart::Started) => {
                        WindowDragRegionResponse::OperatingSystemWindowMoveStarted
                    }
                    Ok(WindowMoveStart::AwaitMovement) => WindowDragRegionResponse::Continue,
                    Err(error) => {
                        Self::report_operating_system_window_drag_error("begin", error);
                        WindowDragRegionResponse::Continue
                    }
                };
                self.sync_terminal_focus_blocker(cx);
                response
            }
            WindowDragRegionEvent::MoveRequested { .. } => {
                match self
                    .operating_system_window_drag_platform
                    .start_window_move(window)
                {
                    Ok(()) => WindowDragRegionResponse::OperatingSystemWindowMoveStarted,
                    Err(error) => {
                        Self::report_operating_system_window_drag_error("start", error);
                        WindowDragRegionResponse::Continue
                    }
                }
            }
            WindowDragRegionEvent::SecondaryActivationRequested { position } => {
                self.operating_system_window_drag_platform
                    .show_window_menu(window, position);
                WindowDragRegionResponse::Continue
            }
            WindowDragRegionEvent::MiddleActivationRequested => {
                window.titlebar_middle_click();
                WindowDragRegionResponse::Continue
            }
            WindowDragRegionEvent::DoubleActivationRequested => {
                window.titlebar_double_click();
                WindowDragRegionResponse::Continue
            }
            WindowDragRegionEvent::InteractionFinished { .. } => {
                self.operating_system_window_drag_platform
                    .interaction_finished();
                self.sync_terminal_focus_blocker(cx);
                WindowDragRegionResponse::Continue
            }
        }
    }

    fn report_operating_system_window_drag_error(
        operation: &str,
        error: OperatingSystemWindowDragError,
    ) {
        eprintln!("failed to {operation} Operating-System Window drag: {error}");
    }

    fn begin_tab_selector(&mut self, tab_id: TabId, cx: &mut Context<Self>) {
        self.tab_selector_pressed = Some(tab_id);
        self.sync_terminal_focus_blocker(cx);
        cx.notify();
    }

    fn cancel_tab_selector(&mut self, tab_id: TabId, cx: &mut Context<Self>) {
        if self.tab_selector_pressed != Some(tab_id) {
            return;
        }
        self.tab_selector_pressed = None;
        self.sync_terminal_focus_blocker(cx);
        cx.notify();
    }

    fn commit_tab_selector(&mut self, tab_id: TabId, window: &mut Window, cx: &mut Context<Self>) {
        if self.tab_selector_pressed != Some(tab_id) {
            return;
        }
        let _ = self.activate_tab(tab_id, window, cx);
        self.tab_selector_pressed = None;
        self.sync_terminal_focus_blocker(cx);
        cx.notify();
    }

    /// Lifts a Tab to move it in the Tab bar. A press that becomes a drag never selects its Tab.
    /// The starting motion already marks a slot, so a drag released on its first move still lands.
    fn begin_tab_drag(
        &mut self,
        tab_id: TabId,
        cursor_offset: gpui::Point<Pixels>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> DragPreview {
        self.cancel_tab_selector(tab_id, cx);
        let size = self.tab_position(tab_id).and_then(|position| {
            self.tab_reorder
                .item_size(&self.tab_bar_scroll_handle, tab_id, position)
        });
        let session = DragSession::begin(cx, |manager: &mut Self, _, cx| {
            let ids = manager.visible_tab_ids();
            manager
                .tab_reorder
                .cancel(&manager.tab_bar_scroll_handle, &ids, cx);
            manager.end_tab_drag_over_layout(cx);
            cx.notify();
        });
        let lifted = size.unwrap_or_else(|| {
            gpui::size(
                super::appearance::chrome(cx).spacing(TAB_ITEM_MAXIMUM_WIDTH),
                super::appearance::chrome(cx).top_height(),
            )
        });
        let picture = self.tabs.tab(tab_id).map(|view| {
            Rc::new(DragPicture::new(
                view.read(cx).tab_stand_in(cx),
                (
                    f32::from(cursor_offset.x) / f32::from(lifted.width).max(1.0),
                    cursor_offset.y,
                ),
            ))
        });
        let face_manager = cx.entity().downgrade();
        let tab_face: Rc<TabFace> = Rc::new(move |size, window, cx| {
            face_manager
                .upgrade()
                .map(|owner| {
                    owner.read(cx).render_lifted_tab(
                        tab_id,
                        Some(size),
                        face_manager.clone(),
                        window,
                        cx,
                    )
                })
                .unwrap_or_else(|| div().into_any_element())
        });
        if let Some(picture) = &picture {
            picture.present(
                DragFace::Tab {
                    top: px(0.0),
                    size: lifted,
                },
                Some(tab_face),
            );
        }
        self.tab_picture = picture.clone();
        self.tab_over_layout = false;
        let ids = self.visible_tab_ids();
        self.tab_reorder.begin(
            tab_id,
            None,
            session,
            &self.tab_bar_scroll_handle,
            &ids,
            window,
            cx,
        );
        self.drag_tab_to(tab_id, window.mouse_position(), true, cx);
        cx.notify();
        let Some(picture) = picture else {
            return DragPreview::empty();
        };
        let placement = cx.entity().downgrade();
        let placed = Rc::clone(&picture);
        // The picture shows what the drop makes: a Tab along the strip, Panes over the Pane
        // Layout, and Panes joining the lit Tab over its middle.
        DragPreview::new(window, cx, move |window, cx| picture.render(window, cx)).placed(
            cursor_offset,
            move |pointer, viewport, cx| {
                let owner = placement.upgrade()?;
                let owner = owner.read(cx);
                // The lifted Tab keeps the size its place in the strip has, which narrows with
                // the other Tabs while the strip fills, so it lands at the size it shows.
                let lifted = owner
                    .tab_position(tab_id)
                    .and_then(|position| {
                        owner
                            .tab_reorder
                            .item_size(&owner.tab_bar_scroll_handle, tab_id, position)
                    })
                    .unwrap_or(lifted);
                let face = owner.tab_drag_face(lifted, cx);
                placed.present(face, None);
                let held = matches!(face, DragFace::Tab { .. })
                    .then(|| owner.tab_reorder.lifted_origin())
                    .flatten();
                Some(placed.place(pointer, viewport, held, cx))
            },
        )
    }

    /// What the picture of a Tab drag shows now. A lifted Tab is `lifted` large.
    fn tab_drag_face(&self, lifted: gpui::Size<Pixels>, cx: &App) -> DragFace {
        if self.tab_over_layout {
            DragFace::Pane
        } else if self.tab_strip_merge.is_some() {
            DragFace::Joining {
                below: self.tab_bar_bottom(cx),
            }
        } else {
            DragFace::Tab {
                top: px(0.0),
                size: lifted,
            }
        }
    }

    /// Where the Tab bar ends at the bottom, in window coordinates.
    fn tab_bar_bottom(&self, cx: &App) -> Pixels {
        self.tab_bar_bounds.map_or_else(
            || {
                super::workspace_frame::WorkspaceFrame::for_appearance(
                    super::appearance::chrome(cx),
                    cx,
                )
                .top_chrome_height(super::appearance::chrome(cx).top_height())
            },
            |bar| bar.bottom(),
        )
    }

    /// Follows a Tab drag. Along the Tab bar it reorders; over the Pane Layout it shows where
    /// the Tab merges into the Active Tab.
    fn drag_tab_to(
        &mut self,
        tab_id: TabId,
        pointer: gpui::Point<Pixels>,
        over_bar: bool,
        cx: &mut Context<Self>,
    ) {
        if self.tab_reorder.dragged() != Some(tab_id) {
            return;
        }
        if self.tab_over_layout == over_bar {
            self.tab_over_layout = !over_bar;
            cx.notify();
        }
        let incoming = (!over_bar)
            .then(|| self.merge_target(tab_id, pointer, cx))
            .flatten();
        self.tabs
            .active_tab()
            .update(cx, |view, cx| view.present_incoming_drop(incoming, cx));
        if !over_bar {
            self.present_strip_merge(None, cx);
            return;
        }
        // Over another Tab's middle the dragged Tab joins that Tab, so the gap holds still and the
        // Tab stays under it.
        let merge = self.strip_merge_target(tab_id, pointer, cx);
        self.present_strip_merge(merge, cx);
        let ids = self.visible_tab_ids();
        let moved = if merge.is_some() {
            self.tab_reorder
                .track_holding_gap(&self.tab_bar_scroll_handle, &ids, pointer, cx)
        } else {
            self.tab_reorder
                .track(&self.tab_bar_scroll_handle, &ids, pointer, cx)
        };
        if moved {
            cx.notify();
        }
    }

    fn present_strip_merge(&mut self, target: Option<TabId>, cx: &mut Context<Self>) {
        if self.tab_strip_merge != target {
            self.tab_strip_merge = target;
            cx.notify();
        }
    }

    /// The Active Tab's Pane edge under `pointer` where the dragged Tab `tab_id` merges. The
    /// Active Tab never merges into itself.
    fn merge_target(
        &self,
        tab_id: TabId,
        pointer: gpui::Point<Pixels>,
        cx: &App,
    ) -> Option<(PaneId, crate::domain::PaneEdge)> {
        if tab_id == self.tabs.active_tab_id() {
            return None;
        }
        let incoming = self.merged_minimum(tab_id, cx)?;
        self.tabs
            .active_tab()
            .read(cx)
            .incoming_drop_target(pointer, incoming, cx)
    }

    /// Clears what a Tab drag showed over the Pane Layout and the Tab bar.
    fn end_tab_drag_over_layout(&mut self, cx: &mut Context<Self>) {
        self.tab_over_layout = false;
        self.tab_strip_merge = None;
        self.tab_picture = None;
        self.tabs
            .active_tab()
            .update(cx, |view, cx| view.present_incoming_drop(None, cx));
    }

    /// Lands the dragged Tab: in the slot marked at the release point along the Tab bar, or in the
    /// Active Tab at the Pane edge marked over the Pane Layout.
    fn finish_tab_drag(
        &mut self,
        pointer: gpui::Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(tab_id) = self.tab_reorder.dragged() else {
            return;
        };
        let ids = self.visible_tab_ids();
        if self.tab_over_layout {
            let target = self.merge_target(tab_id, pointer, cx);
            self.tab_reorder
                .cancel(&self.tab_bar_scroll_handle, &ids, cx);
            self.end_tab_drag_over_layout(cx);
            cx.notify();
            if let Some((pane_id, edge)) = target {
                let active = self.tabs.active_tab_id();
                self.merge_tab(tab_id, active, pane_id, edge, window, cx);
            }
            return;
        }
        // A release joins the lit Tab while it is still under the pointer with room. Otherwise
        // it lands where the gap shows.
        if let Some(target) = self
            .tab_strip_merge
            .filter(|target| self.strip_merge_target(tab_id, pointer, cx) == Some(*target))
        {
            self.tab_reorder
                .cancel(&self.tab_bar_scroll_handle, &ids, cx);
            self.end_tab_drag_over_layout(cx);
            cx.notify();
            if let Some(view) = self.tabs.tab(target) {
                let beside = view.read(cx).focused_pane_id();
                self.merge_tab(
                    tab_id,
                    target,
                    beside,
                    crate::domain::PaneEdge::Right,
                    window,
                    cx,
                );
            }
            return;
        }
        self.end_tab_drag_over_layout(cx);
        self.drag_tab_to(tab_id, pointer, true, cx);
        let landing = self
            .tab_reorder
            .finish(&self.tab_bar_scroll_handle, &ids, cx);
        if let Some((tab_id, position)) = landing {
            self.move_tab(tab_id, position, window, cx);
        }
        cx.notify();
    }

    /// Asks the server to merge Tab `tab_id` into Tab `into` on `edge` of its Pane `pane_id`, and
    /// shows the merged Panes there at once, with `into` open.
    fn merge_tab(
        &mut self,
        tab_id: TabId,
        into: TabId,
        pane_id: PaneId,
        edge: crate::domain::PaneEdge,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(merged), Some(target)) = (
            self.tabs.tab(tab_id).map(|view| view.read(cx)),
            self.tabs.tab(into).map(|view| view.read(cx)),
        ) else {
            return;
        };
        let (Some(tab), Some(into), Some(beside), Some(opened)) = (
            self.binding.core_tab(tab_id),
            self.binding.core_tab(into),
            target.core_pane(pane_id),
            merged.core_pane(merged.focused_pane_id()),
        ) else {
            return;
        };
        let submission =
            self.binding
                .merge_tab(tab, into, beside, super::tab_view::edge_side(edge));
        self.present_tab_submission(
            submission,
            "Couldn\u{2019}t Merge Tab",
            Some(opened),
            window,
            cx,
        );
    }

    #[cfg(test)]
    pub(super) fn dragged_tab(&self) -> Option<TabId> {
        self.tab_reorder.dragged()
    }

    #[cfg(test)]
    pub(super) fn tab_ids(&self) -> Vec<TabId> {
        self.tabs.iter().map(|(tab_id, _)| tab_id).collect()
    }

    fn move_tab(
        &mut self,
        tab_id: TabId,
        position: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use spaceterm_core::hierarchy::TabPosition;

        if !self.binding.shared_order() {
            let moved = self.tabs.move_tab(tab_id, position);
            Self::present_tab_move(moved, cx);
            return;
        }
        let Some(from) = self.tabs.position_of(tab_id) else {
            return;
        };
        let Some((landing, _)) = self.tabs.iter().nth(position) else {
            return;
        };
        if landing == tab_id || !self.binding.editability().available() {
            return;
        }
        let Some((tab, landing)) = self
            .binding
            .core_tab(tab_id)
            .zip(self.binding.core_tab(landing))
        else {
            return;
        };
        let position = if from < position {
            TabPosition::After(landing)
        } else {
            TabPosition::Before(landing)
        };
        let submission = self.binding.reorder_tab(tab, position);
        self.present_tab_submission(submission, "Couldn\u{2019}t Move Tab", None, window, cx);
    }

    fn step_tab(
        &mut self,
        tab_id: TabId,
        step: TabStep,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.binding.shared_order() {
            let moved = self.tabs.step_tab(tab_id, step);
            Self::present_tab_move(moved, cx);
            return;
        }
        let Some(position) = self.tabs.position_of(tab_id) else {
            return;
        };
        let landing = match step {
            TabStep::Previous => position.checked_sub(1),
            TabStep::Next => Some(position + 1),
        };
        if let Some(landing) = landing {
            self.move_tab(tab_id, landing, window, cx);
        }
    }

    fn present_tab_move(moved: Result<bool, TabError>, cx: &mut Context<Self>) {
        match moved {
            Ok(true) => {
                cx.emit(TabManagerEvent::PresentationChanged);
                cx.notify();
            }
            Ok(false) => {}
            Err(error) => Self::report_tab_error("move", error),
        }
    }

    /// A Tab's position in the tab strip, which shows every Tab of the Workspace.
    fn tab_position(&self, tab_id: TabId) -> Option<usize> {
        self.tabs.position_of(tab_id)
    }

    fn visible_tabs(&self) -> impl Iterator<Item = (TabId, &Entity<TabView>)> {
        self.tabs.iter()
    }

    fn visible_tab_ids(&self) -> Vec<TabId> {
        self.visible_tabs().map(|(tab_id, _)| tab_id).collect()
    }

    pub(crate) fn directory_recovery(
        &self,
        cx: &App,
    ) -> Option<Entity<super::core_pane::DirectoryRecovery>> {
        self.tabs.active_tab().read(cx).directory_recovery(cx)
    }

    fn visible_len(&self) -> usize {
        self.visible_tabs().count()
    }

    #[cfg(test)]
    pub(crate) fn active_tab_view(&self) -> Entity<TabView> {
        self.tabs.active_tab().clone()
    }

    #[cfg(test)]
    pub(crate) fn focused_terminal_is_focused(&self, window: &Window, cx: &App) -> bool {
        self.tabs
            .active_tab()
            .read(cx)
            .focused_terminal_is_focused(window, cx)
    }

    #[cfg(test)]
    pub(crate) fn focused_terminal_has_input_focus(&self, window: &Window, cx: &App) -> bool {
        self.tabs
            .active_tab()
            .read(cx)
            .focused_terminal_has_input_focus(window, cx)
    }

    fn scroll_active_tab_into_view(&self) {
        if let Some(index) = self.tab_position(self.tabs.active_tab_id()) {
            self.tab_bar_scroll_handle.scroll_to_item(index);
        }
    }

    /// Ends the wait for a name of each Tab that got one or waited [`TAB_NAME_WAIT`], and draws
    /// the strip again when the earliest remaining wait ends.
    fn wait_for_tab_names(&mut self, cx: &mut Context<Self>) {
        let now = super::drag_and_drop::now(cx);
        self.presented = true;
        // A Tab whose shell is still starting keeps waiting for its first name, and its wait for
        // a name starts over once the shell has started, so it never says Terminal meanwhile.
        for (tab_id, view) in self.tabs.iter() {
            if view.read(cx).tab_identity().pending {
                self.unnamed_since.insert(tab_id, now);
            }
        }
        let tabs = &self.tabs;
        self.unnamed_since.retain(|tab_id, since| {
            now.saturating_duration_since(*since) < TAB_NAME_WAIT
                && tabs
                    .tab(*tab_id)
                    .is_some_and(|view| !view.read(cx).tab_identity().is_named())
        });
        // The strip draws again when the earliest wait ends, and then for the next one.
        let earliest = self
            .unnamed_since
            .values()
            .map(|since| *since + TAB_NAME_WAIT)
            .min();
        match earliest {
            Some(deadline)
                if self
                    .naming_wake
                    .as_ref()
                    .is_none_or(|(scheduled, _)| deadline < *scheduled) =>
            {
                let remaining = deadline.saturating_duration_since(now);
                let task = cx.spawn(async move |manager, cx| {
                    cx.background_executor().timer(remaining).await;
                    let _ = manager.update(cx, |manager, cx| {
                        manager.naming_wake = None;
                        cx.notify();
                    });
                });
                self.naming_wake = Some((deadline, task));
            }
            None => self.naming_wake = None,
            Some(_) => {}
        }
    }

    /// Asks the server for another Tab. The Tab appears here with the published membership, and
    /// its initiating interaction presents it provisionally until then.
    pub(crate) fn create_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.request_tab(self.tabs.active_tab_id(), window, cx);
    }

    /// Opens `tab_id` for a person. Choosing a Tab, even the Active Tab, is an explicit
    /// selection, which a refused close's return of the selection no longer overrides.
    fn activate_tab(&mut self, tab_id: TabId, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let activated = self.activate_tab_focusing(tab_id, true, window, cx);
        if activated {
            self.tabs.claim_active_tab();
        }
        activated
    }

    fn activate_tab_focusing(
        &mut self,
        tab_id: TabId,
        focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(next_tab) = self.tabs.tab(tab_id).cloned() else {
            eprintln!("cannot activate unknown Tab {tab_id}");
            return false;
        };
        self.returned_keyboard = None;
        let previous_tab_id = self.tabs.active_tab_id();
        let previous_tab = self.tabs.active_tab().clone();
        if let Err(error) = self.tabs.activate_tab(tab_id) {
            Self::report_tab_error("activate", error);
            return false;
        }
        self.tab_epoch = self.tab_epoch.wrapping_add(1);

        if previous_tab_id != tab_id {
            previous_tab.update(cx, |view, cx| view.deactivate(cx));
        }
        let blocker = self.terminal_focus_blocker();
        next_tab.update(cx, |view, cx| {
            view.set_focus_branch(self.active, blocker, cx);
        });
        if self.active && focus {
            next_tab.update(cx, |view, cx| view.activate(window, cx));
        } else if self.active {
            next_tab.update(cx, |view, cx| view.activate_without_focus(cx));
        } else {
            next_tab.update(cx, |view, cx| view.deactivate(cx));
        }
        self.sync_terminal_focus_blocker(cx);
        self.scroll_active_tab_into_view();
        cx.emit(TabManagerEvent::PresentationChanged);
        cx.notify();
        true
    }

    fn activate_tab_at(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let tab_id = self.visible_tabs().nth(index).map(|(tab_id, _)| tab_id);
        if let Some(tab_id) = tab_id {
            self.activate_tab(tab_id, window, cx);
        }
    }

    fn step_active_tab(&mut self, step: TabStep, window: &mut Window, cx: &mut Context<Self>) {
        let tab_id = self.tabs.neighbor_of_active_tab(step);
        if tab_id != self.tabs.active_tab_id() {
            self.activate_tab(tab_id, window, cx);
        }
    }

    fn move_active_tab(&mut self, step: TabStep, window: &mut Window, cx: &mut Context<Self>) {
        if !self.binding.shared_order() {
            if self.tabs.move_active_tab(step) {
                self.scroll_active_tab_into_view();
                cx.emit(TabManagerEvent::PresentationChanged);
                cx.notify();
            }
            return;
        }
        self.step_tab(self.tabs.active_tab_id(), step, window, cx);
        self.scroll_active_tab_into_view();
    }

    fn close_tab(&mut self, tab_id: TabId, window: &mut Window, cx: &mut Context<Self>) {
        self.close_tab_activating(tab_id, true, window, cx);
    }

    /// Closes a Tab. `activate_next` opens the Tab that takes its place for the person, which
    /// selects that Tab's Focused Pane; a close the server published passes `false`, because
    /// nobody asked for a Pane there.
    fn close_tab_activating(
        &mut self,
        tab_id: TabId,
        activate_next: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.close_workspace_requested {
            return;
        }

        let was_active = self.tabs.active_tab_id() == tab_id;
        match self.tabs.close_tab(tab_id) {
            Ok(CloseTabOutcome::TabClosed {
                closed_tab_id,
                payload,
                active_tab_id,
            }) => {
                debug_assert_eq!(closed_tab_id, tab_id);
                self.leaving_tabs.insert(
                    tab_id,
                    LeavingTab {
                        identity: payload.read(cx).tab_identity(),
                        active: was_active,
                    },
                );
                let tab_focused = payload.read(cx).tab_focus().contains_focused(window, cx);
                payload.update(cx, |view, cx| view.close_all(cx));
                if was_active {
                    let active_tab = self.tabs.active_tab().clone();
                    if self.active && activate_next {
                        active_tab.update(cx, |view, cx| view.activate(window, cx));
                    } else if self.active {
                        active_tab.update(cx, |view, cx| view.activate_without_focus(cx));
                    } else {
                        active_tab.update(cx, |view, cx| view.deactivate(cx));
                    }
                } else if tab_focused {
                    // Focus on the closed Tab or its Close Tab button leaves with it, so the
                    // Active Tab takes it.
                    self.focus(window, cx);
                }
                self.tab_selector_pressed = None;
                if self.tab_menu == Some(tab_id) {
                    self.tab_menu = None;
                }
                self.forget_tab(tab_id);
                self.sync_terminal_focus_blocker(cx);
                debug_assert_eq!(active_tab_id, self.tabs.active_tab_id());
                // Closing another Tab leaves the bar where it was scrolled.
                if was_active {
                    self.scroll_active_tab_into_view();
                }
                cx.emit(TabManagerEvent::PresentationChanged);
                cx.notify();
            }
            Ok(CloseTabOutcome::CloseWorkspace { final_tab_id }) => {
                self.close_workspace_requested = true;
                self.tab_selector_pressed = None;
                cx.emit(TabManagerEvent::FinalTabCloseRequested { final_tab_id });
            }
            Err(error) => {
                self.tab_selector_pressed = None;
                self.sync_terminal_focus_blocker(cx);
                Self::report_tab_error("close", error);
            }
        }
    }

    fn request_close_tab(&mut self, tab_id: TabId, shortcut: bool, cx: &mut Context<Self>) {
        // A Tab's close goes up to the Workspace Window, which asks the server after Close
        // Confirmation. Nothing here closes it locally.
        if self.close_workspace_requested || self.tabs.tab(tab_id).is_none() {
            return;
        }
        cx.emit(TabManagerEvent::CloseTabRequested { tab_id, shortcut });
    }

    /// Admits a context menu for a Tab without activating it. A Tab mid-drag or a Workspace
    /// already closing offers no menu.
    fn request_tab_menu(&mut self, tab_id: TabId, cx: &mut Context<Self>) -> bool {
        if self.close_workspace_requested
            || self.tab_reorder.dragged().is_some()
            || self.tabs.tab(tab_id).is_none()
        {
            return false;
        }
        self.cancel_tab_selector(tab_id, cx);
        true
    }

    fn handle_tab_menu_lifecycle(
        &mut self,
        tab_id: TabId,
        event: MenuLifecycleEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            MenuLifecycleEvent::Opened => self.tab_menu = Some(tab_id),
            MenuLifecycleEvent::Closed(_) if self.tab_menu == Some(tab_id) => self.tab_menu = None,
            MenuLifecycleEvent::Closed(_) => return,
        }
        self.sync_terminal_focus_blocker(cx);
        cx.notify();
    }

    fn perform_tab_menu_command(
        &mut self,
        tab_id: TabId,
        command: TabMenuCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match command {
            TabMenuCommand::NewTab => {
                if !self
                    .tabs
                    .tab(tab_id)
                    .is_some_and(|view| view.read(cx).closing())
                {
                    self.request_tab(tab_id, window, cx);
                }
            }
            TabMenuCommand::SplitRight => self.split_tab(tab_id, SplitAxis::Horizontal, window, cx),
            TabMenuCommand::SplitDown => self.split_tab(tab_id, SplitAxis::Vertical, window, cx),
            TabMenuCommand::MoveLeft => self.step_tab(tab_id, TabStep::Previous, window, cx),
            TabMenuCommand::MoveRight => self.step_tab(tab_id, TabStep::Next, window, cx),
            TabMenuCommand::Close => self.request_close_tab(tab_id, false, cx),
        }
    }

    /// Splits a Tab's Focused Pane. The Tab becomes active first so the new Pane is visible.
    fn split_tab(
        &mut self,
        tab_id: TabId,
        axis: SplitAxis,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A split needs no measured Pane, because the server decides the membership and this
        // client inserts the Pane beside its source in its own layout.
        if self.activate_tab(tab_id, window, cx) {
            let view = self.tabs.active_tab().clone();
            view.update(cx, |view, cx| view.split_focused(axis, window, cx));
        }
    }

    fn on_close_tab(&mut self, _: &CloseTab, _: &mut Window, cx: &mut Context<Self>) {
        self.request_close_tab(self.tabs.active_tab_id(), true, cx);
    }

    fn on_new_tab(&mut self, _: &NewTab, window: &mut Window, cx: &mut Context<Self>) {
        self.create_tab(window, cx);
    }

    fn on_activate_tab_1(&mut self, _: &ActivateTab1, window: &mut Window, cx: &mut Context<Self>) {
        self.activate_tab_at(0, window, cx);
    }

    fn on_activate_tab_2(&mut self, _: &ActivateTab2, window: &mut Window, cx: &mut Context<Self>) {
        self.activate_tab_at(1, window, cx);
    }

    fn on_activate_tab_3(&mut self, _: &ActivateTab3, window: &mut Window, cx: &mut Context<Self>) {
        self.activate_tab_at(2, window, cx);
    }

    fn on_activate_tab_4(&mut self, _: &ActivateTab4, window: &mut Window, cx: &mut Context<Self>) {
        self.activate_tab_at(3, window, cx);
    }

    fn on_activate_tab_5(&mut self, _: &ActivateTab5, window: &mut Window, cx: &mut Context<Self>) {
        self.activate_tab_at(4, window, cx);
    }

    fn on_activate_tab_6(&mut self, _: &ActivateTab6, window: &mut Window, cx: &mut Context<Self>) {
        self.activate_tab_at(5, window, cx);
    }

    fn on_activate_tab_7(&mut self, _: &ActivateTab7, window: &mut Window, cx: &mut Context<Self>) {
        self.activate_tab_at(6, window, cx);
    }

    fn on_activate_tab_8(&mut self, _: &ActivateTab8, window: &mut Window, cx: &mut Context<Self>) {
        self.activate_tab_at(7, window, cx);
    }

    fn on_activate_tab_9(&mut self, _: &ActivateTab9, window: &mut Window, cx: &mut Context<Self>) {
        self.activate_tab_at(8, window, cx);
    }

    fn on_next_tab(&mut self, _: &NextTab, window: &mut Window, cx: &mut Context<Self>) {
        self.step_active_tab(TabStep::Next, window, cx);
    }

    fn on_previous_tab(&mut self, _: &PreviousTab, window: &mut Window, cx: &mut Context<Self>) {
        self.step_active_tab(TabStep::Previous, window, cx);
    }

    fn on_move_tab_right(&mut self, _: &MoveTabRight, window: &mut Window, cx: &mut Context<Self>) {
        self.move_active_tab(TabStep::Next, window, cx);
    }

    fn on_move_tab_left(&mut self, _: &MoveTabLeft, window: &mut Window, cx: &mut Context<Self>) {
        self.move_active_tab(TabStep::Previous, window, cx);
    }

    /// The copy of a dragged Tab that follows the pointer, at the size its Tab was painted.
    fn render_lifted_tab(
        &self,
        tab_id: TabId,
        size: Option<gpui::Size<Pixels>>,
        manager: gpui::WeakEntity<Self>,
        window: &Window,
        cx: &App,
    ) -> AnyElement {
        let Some(view) = self.tabs.tab(tab_id) else {
            return div().into_any_element();
        };
        let identity = view.read(cx).tab_identity();
        let active = tab_id == self.tabs.active_tab_id();
        self.render_lifted_face(tab_id, identity, active, size, manager, window, cx)
    }

    /// A lifted Tab face showing `identity`, as a lifted Tab, or a Pane about to become a Tab,
    /// shows it.
    #[expect(
        clippy::too_many_arguments,
        reason = "a lifted face needs the Tab, what it shows, whether it is active, its size, its owner and host"
    )]
    fn render_lifted_face(
        &self,
        tab_id: TabId,
        identity: TabIdentity,
        active: bool,
        size: Option<gpui::Size<Pixels>>,
        manager: gpui::WeakEntity<Self>,
        window: &Window,
        cx: &App,
    ) -> AnyElement {
        let appearance = super::appearance::chrome(cx);
        let presentation = TabChromePresentation::resolve(
            window.is_window_active(),
            appearance.capabilities.show_borders,
            &appearance.colors,
        );
        self.render_tab_item(
            tab_id,
            identity,
            active,
            TabItemRole::Lifted,
            TabHover {
                level: 1.0,
                under_pointer: true,
            },
            &presentation,
            self.strip_controls(),
            manager,
            appearance,
            window,
            cx,
        )
        .h(size.map_or_else(
            || {
                super::workspace_frame::WorkspaceFrame::for_appearance(appearance, cx)
                    .top_chrome_height(appearance.top_height())
            },
            |size| size.height,
        ))
        .when_some(size, |item, size| item.w(size.width))
        .into_any_element()
    }

    /// One Tab in the Tab bar, or the lifted copy that follows the pointer during a drag.
    /// The copy claims no pointer input because it lies over every drop target.
    #[expect(
        clippy::too_many_arguments,
        reason = "one Tab render step needs its identity, role, hover, presentation, owner, appearance, and host geometry"
    )]
    fn render_tab_item(
        &self,
        tab_id: TabId,
        identity: TabIdentity,
        active: bool,
        role: TabItemRole,
        hover: TabHover,
        presentation: &TabChromePresentation,
        binding: WorkspaceStripControls,
        manager: gpui::WeakEntity<Self>,
        appearance: &super::appearance::ChromeAppearance,
        window: &Window,
        cx: &App,
    ) -> gpui::Stateful<gpui::Div> {
        let press_manager = manager.clone();
        let release_manager = manager.clone();
        let click_manager = manager.clone();
        let drag_manager = manager.clone();
        let owner = manager.entity_id();
        let close_manager = manager;
        let hover_active = appearance.active && presentation.window_active;
        let under_pointer = hover_active && hover.under_pointer;
        let hover = if hover_active { hover.level } else { 0.0 };
        let chip = presentation.tab_chip(active, appearance, cx);
        // Content follows the chip's paired hover paint, preserving selected identity.
        let foreground = presentation
            .tab_foreground(active)
            .fade(presentation.tab_hover_foreground(active), f64::from(hover));
        let control_style = presentation.close_control_style(
            active,
            under_pointer,
            &appearance.colors,
            appearance.materials,
        );
        // Native activation can precede dispatch of an accepts-first-mouse event. Retain whether
        // this action was visible in the pre-activation frame so a hidden inactive-Tab control
        // cannot close its Tab through a stale hitbox. The selected Tab remains available.
        // A Tab's close asks the server, so its control waits, and says why, while this
        // client cannot ask.
        let close_reason = (!binding.edits).then_some(binding.edits_reason);
        let close_action_available = (active || appearance.active) && close_reason.is_none();
        let status = presentation.tab_status(active, under_pointer, &appearance.colors);
        let status_host = presentation.tab_surface(active, under_pointer);
        let close_button_size = cx
            .global::<ButtonTheme>()
            .icon_button_size(ButtonSize::Compact);
        let close_clearance = close_button_size + appearance.spacing(TAB_TRAILING_GAP);
        let close_icon_size = appearance.icons.metrics(IconRole::Control).glyph_size;
        #[cfg(test)]
        let rendered_active_close_icon = Rc::clone(&self.rendered_active_close_icon);
        #[cfg(test)]
        let rendered_inactive_close_icon = Rc::clone(&self.rendered_inactive_close_icon);
        let text_style = appearance.typography.style(TextRole::Navigation);
        let mut identity = identity;
        identity.glyph =
            super::tab_view::drawable_reported_glyph(identity.glyph.as_ref(), |glyph| {
                super::terminal_status::reported_glyph_is_drawable(
                    glyph,
                    &text_style.font,
                    text_style.size,
                    window,
                )
            });
        let element_name = match role {
            TabItemRole::InBar => "tab-item",
            TabItemRole::Lifted => "tab-preview",
            TabItemRole::Leaving(_) => "tab-leaving",
        };
        // The lifted copy shows its whole lift. A Tab in the bar slides aside, shows a faded face
        // where a release would land it, and shows what remains of its lift as it settles.
        let motion = match role {
            TabItemRole::InBar => self.tab_reorder.motion(tab_id, cx),
            TabItemRole::Lifted => ItemMotion {
                lift: 1.0,
                ..ItemMotion::default()
            },
            TabItemRole::Leaving(motion) => motion,
        };
        let chip_selector = format!("{element_name}-{}-chip", tab_id.get());
        // The Tab bar draws the selection beneath every Tab, so nothing a Tab clips cuts it off,
        // and fades the selection a closed Tab held where it was drawn. The selected Tab draws
        // its own chip only as the place a release would land it.
        let chip = if motion.lifted {
            Some(chip.landing(foreground))
        } else if active && role != TabItemRole::Lifted {
            None
        } else {
            Some(chip)
        };
        let chip = chip.map(|chip| {
            if motion.lift > 0.0 {
                chip.render_lifted(
                    chip_selector,
                    hover.max(motion.lift),
                    lift_shadow(appearance, motion.lift),
                )
            } else {
                chip.render(chip_selector, hover)
            }
        });
        // A Tab growing in lays its parts out at its whole width and shows each once its slot
        // holds all of it, so its slot never cuts through a glyph, a word or a control. Its
        // words count as held once the slot holds the title they say, so a short title shows
        // with the glyph instead of waiting for the slot to reach the close control.
        let title_width = {
            let measure = |text: &gpui::SharedString| {
                appearance
                    .typography
                    .measure(TextRole::Navigation, text, window)
                    .ceil()
            };
            let place = if identity.place.is_empty() {
                px(0.0)
            } else {
                measure(&identity.place)
            };
            if identity.says_place_alone() {
                place
            } else {
                let activity = if identity.activity.is_empty() {
                    measure(&"Terminal".into())
                } else {
                    measure(&identity.activity)
                };
                if identity.place.is_empty() {
                    activity
                } else {
                    activity
                        + appearance.spacing(TAB_TRAILING_GAP) * 2.0
                        + measure(&"·".into())
                        + place
                }
            }
        };
        let reveal = TabReveal::new(
            motion,
            close_button_size,
            close_clearance,
            Some(title_width),
            appearance,
        );
        // A Tab that arrived says nothing of what it is doing until its Terminal Session names
        // it, however fast it grows in, so the first activity it says is its real name. One that
        // never gets a name says Terminal once its wait ends. While its Focused Pane's shell
        // starts, any name it has is provisional, such as the shell's executable, so the Tab says
        // only where the shell starts, or nothing when nothing says where that is.
        let named =
            !identity.pending && (identity.is_named() || !self.unnamed_since.contains_key(&tab_id));
        let worded = named || identity.says_place_alone() || identity.predicts_activity();
        // A Tab growing in offers its close control once the control shows whole, so no part of
        // it cut off by the Tab's slot takes a press or reaches assistive technology.
        let close_control = if role != TabItemRole::InBar || reveal.close <= 0.0 {
            // The close control's glyph at rest, without a control that could take the pointer.
            div()
                .size(close_button_size)
                .flex()
                .items_center()
                .justify_center()
                .child(Icon::new(
                    IconName::X,
                    close_icon_size,
                    gpui_color(presentation.close_icon(active, under_pointer)),
                ))
                .into_any_element()
        } else {
            IconButton::new(
                ("tab-close-button", tab_id.get()),
                "Close Tab",
                move |foreground| {
                    #[cfg(test)]
                    if active {
                        rendered_active_close_icon.set(foreground);
                    } else {
                        rendered_inactive_close_icon.set(foreground);
                    }
                    Icon::new(IconName::X, close_icon_size, foreground).into_any_element()
                },
            )
            .variant(ButtonVariant::Ghost)
            .disabled(!close_action_available)
            .when_some(close_reason, |button, reason| {
                button.accessibility_description(reason)
            })
            .accept_first_mouse(active)
            .contextual_style(
                control_style,
                gpui_color(title_bar_control_focus_ring(appearance)),
            )
            .size(ButtonSize::Compact)
            .preserve_ancestor_hover()
            .debug_selector(format!("tab-close-button-{}", tab_id.get()))
            .tooltip(
                Tooltip::new(("tab-close-tooltip", tab_id.get()), "Close Tab")
                    .debug_selector(format!("tab-close-tooltip-{}", tab_id.get())),
            )
            .on_activate(move |_, _, cx| {
                if !close_action_available {
                    return;
                }
                let _ = close_manager.update(cx, |manager, cx| {
                    manager.request_close_tab(tab_id, false, cx);
                });
            })
            .into_any_element()
        };
        let content = div()
            .h_full()
            .flex_none()
            .pl(appearance.spacing(TAB_ITEM_LEFT_PADDING))
            .pr(appearance.spacing(TAB_ITEM_RIGHT_PADDING))
            .flex()
            .items_center()
            .child(render_tab_identity(
                tab_id,
                identity,
                status,
                status_host,
                close_clearance,
                TabIdentityReveal {
                    glyph: reveal.glyph,
                    words: if worded { reveal.words } else { 0.0 },
                    naming: !worded,
                },
                appearance,
            ))
            .child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .right(appearance.spacing(TAB_ITEM_RIGHT_PADDING))
                    .flex()
                    .items_center()
                    // An inactive Tab shows its close control only under the pointer, where its
                    // lifted copy always is.
                    .opacity(if active { 1.0 } else { hover } * reveal.close)
                    .child(close_control),
            );
        // A Tab in the bar fills its slot. While it grows in, its parts keep the width the Tab
        // reaches, from the end of the slot it grows from, which then shows as much as fits.
        // A Tab's slot grows in proportion to the width its resting neighbors take, so the Tab
        // reaches its slot's width over how far it has grown.
        let content = match (role, motion.entering) {
            (TabItemRole::InBar | TabItemRole::Leaving(_), Some(presence)) => content
                .relative()
                .w(relative(1.0 / presence.max(f32::EPSILON)))
                .min_w(appearance.spacing(TAB_ITEM_MINIMUM_WIDTH))
                .max_w(appearance.spacing(TAB_ITEM_WIDTH)),
            _ => content.relative().w_full(),
        };
        let content = div()
            .absolute()
            .inset_0()
            .overflow_hidden()
            .flex()
            .when(motion.grows_from_end, |clip| clip.justify_end())
            .child(content);
        let face = div()
            .id((element_name, tab_id.get()))
            .debug_selector(move || {
                format!(
                    "{element_name}-{}-{}",
                    tab_id.get(),
                    if active { "active" } else { "inactive" }
                )
            })
            .relative()
            .left(motion.offset.x)
            .top(motion.offset.y)
            .opacity(motion.opacity())
            .h_full()
            .when(role == TabItemRole::InBar, |face| face.w_full().min_w_0())
            .when(role != TabItemRole::InBar, |face| {
                face.flex_none().w(appearance.spacing(TAB_ITEM_WIDTH))
            })
            .chrome_text(text_style)
            .text_color(gpui_color(foreground))
            .children(chip)
            .child(content);
        if role != TabItemRole::InBar {
            return face;
        }
        face.cursor_pointer()
            .block_mouse_except_scroll()
            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                let _ = press_manager.update(cx, |manager, cx| {
                    manager.begin_tab_selector(tab_id, cx);
                });
                cx.stop_propagation();
            })
            .on_mouse_up_out(MouseButton::Left, move |_, _, cx| {
                let _ = release_manager.update(cx, |manager, cx| {
                    manager.cancel_tab_selector(tab_id, cx);
                });
            })
            .on_click(move |_, window, cx| {
                let _ = click_manager.update(cx, |manager, cx| {
                    manager.commit_tab_selector(tab_id, window, cx);
                });
                cx.stop_propagation();
            })
            .on_drag(
                DraggedTab { tab_id, owner },
                move |_, cursor_offset, window, cx| {
                    let preview = drag_manager
                        .update(cx, |manager, cx| {
                            manager.begin_tab_drag(tab_id, cursor_offset, window, cx)
                        })
                        .unwrap_or_else(|_| DragPreview::empty());
                    cx.new(|_| preview)
                },
            )
    }

    /// The selection on the Tab `selected`, which the Tab bar draws beneath its Tabs where the
    /// frame lays that Tab out, gliding there from where it was drawn when it moves. `hover` is
    /// how far that Tab has eased toward its hovered paint.
    fn render_selection(
        &self,
        selected: TabId,
        hover: f32,
        presentation: &TabChromePresentation,
        appearance: &super::appearance::ChromeAppearance,
        cx: &App,
    ) -> SelectionOverlay {
        let ids = self.visible_tab_ids();
        let motion = self.tab_reorder.motion(selected, cx);
        let place = self
            .tab_reorder
            .place_face(selected, &ids, &self.tab_bar_scroll_handle, cx);
        // A lifted Tab shows where a release would land it instead.
        let lifted = motion.lifted;
        let hover = if appearance.active && presentation.window_active {
            hover
        } else {
            0.0
        };
        let chip = presentation.tab_chip(true, appearance, cx);
        let lift = motion.lift;
        let shadow = lift_shadow(appearance, lift);
        let selector = format!("tab-item-{}-chip", selected.get());
        SelectionOverlay::new(
            gpui::Axis::Horizontal,
            &self.tab_bar_scroll_handle,
            self.tab_reorder.selection_motion(selected, (), cx),
            move |cx| if lifted { None } else { place(cx) },
            move |size, opacity, part| {
                let face = div()
                    .relative()
                    .w(size.width)
                    .h(size.height)
                    .opacity(opacity);
                match part {
                    // The selection a closed Tab held fades where it was drawn.
                    SelectionPart::Departing => {
                        face.child(chip.render("tab-departing-selection-chip".to_owned(), 0.0))
                    }
                    SelectionPart::Selected if lift > 0.0 => face.child(chip.render_lifted(
                        selector.clone(),
                        hover.max(lift),
                        shadow.clone(),
                    )),
                    SelectionPart::Selected => face.child(chip.render(selector.clone(), hover)),
                }
                .into_any_element()
            },
        )
    }

    /// The closed Tabs in a closing gap `extent` long at the `edge` of a Tab's slot, each at its
    /// own width, fading where they stood. Their place closes once they have faded, so nothing
    /// cuts through them. They take no input and present no accessible element.
    #[expect(
        clippy::too_many_arguments,
        reason = "a closing gap's faces need what left, where, how much shows, and the Tab bar's paint, owner and host"
    )]
    fn render_leaving_tabs(
        &self,
        leaving: &[Leaving<TabId>],
        edge: StripEdge,
        extent: Pixels,
        presentation: &TabChromePresentation,
        manager: gpui::WeakEntity<Self>,
        appearance: &super::appearance::ChromeAppearance,
        window: &Window,
        cx: &App,
    ) -> Option<AnyElement> {
        // A Tab closed from this strip paints where it was drawn instead, behind the others.
        let leaving = leaving
            .iter()
            .filter(|leaving| leaving.drawn().is_none())
            .collect::<Vec<_>>();
        if leaving.is_empty() {
            return None;
        }
        let faces = leaving.into_iter().map(|leaving| {
            let face = leaving.id.and_then(|tab_id| {
                let shown = self.leaving_tabs.get(&tab_id)?;
                Some(
                    self.render_tab_item(
                        tab_id,
                        shown.identity.clone(),
                        shown.active,
                        TabItemRole::Leaving(leaving.motion()),
                        TabHover {
                            level: 0.0,
                            under_pointer: false,
                        },
                        presentation,
                        self.strip_controls(),
                        manager.clone(),
                        appearance,
                        window,
                        cx,
                    )
                    .w(leaving.extent)
                    .opacity(leaving.opacity(cx)),
                )
            });
            div().flex_none().h_full().w(leaving.extent).children(face)
        });
        Some(
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .map(|gap| match edge {
                    StripEdge::Start => gap.left_0(),
                    StripEdge::End => gap.right_0(),
                })
                .w(extent)
                .overflow_hidden()
                .flex()
                .flex_row()
                .children(faces)
                .into_any_element(),
        )
    }

    /// The Tabs closed from this strip, each where it was drawn as it closed, fading, as much of
    /// each as the strip showed then. They paint behind the live Tabs and New Tab, which move
    /// over them as their places close, unclipped by those places or by the strip's end as it
    /// moves. They take no input and present no accessible element.
    fn render_closed_tabs(
        &self,
        presentation: &TabChromePresentation,
        manager: gpui::WeakEntity<Self>,
        appearance: &super::appearance::ChromeAppearance,
        window: &Window,
        cx: &App,
    ) -> Option<AnyElement> {
        let strip = self.tab_bar_scroll_handle.bounds();
        let faces = self
            .tab_reorder
            .leaving_faces()
            .filter_map(|leaving| {
                let drawn = leaving.drawn()?;
                let tab_id = leaving.id?;
                let shown = self.leaving_tabs.get(&tab_id)?;
                let opacity = leaving.opacity(cx);
                let (face, visible) = (drawn.face, drawn.shown);
                (opacity > 0.0 && !visible.is_empty()).then(|| {
                    // The face shows as much of itself as the strip showed as it closed.
                    div()
                        .debug_selector(move || format!("tab-closed-shown-{}", tab_id.get()))
                        .absolute()
                        .left(visible.left() - strip.left())
                        .top(visible.top() - strip.top())
                        .w(visible.size.width)
                        .h(visible.size.height)
                        .overflow_hidden()
                        .child(
                            div()
                                .absolute()
                                .left(face.left() - visible.left())
                                .top(face.top() - visible.top())
                                .w(face.size.width)
                                .h(face.size.height)
                                .child(
                                    self.render_tab_item(
                                        tab_id,
                                        shown.identity.clone(),
                                        shown.active,
                                        TabItemRole::Leaving(leaving.motion()),
                                        TabHover {
                                            level: 0.0,
                                            under_pointer: false,
                                        },
                                        presentation,
                                        self.strip_controls(),
                                        manager.clone(),
                                        appearance,
                                        window,
                                        cx,
                                    )
                                    .w(face.size.width)
                                    .opacity(opacity),
                                ),
                        )
                })
            })
            .collect::<Vec<_>>();
        (!faces.is_empty()).then(|| {
            div()
                .absolute()
                .left_0()
                .top_0()
                .children(faces)
                .into_any_element()
        })
    }

    /// Each Tab's hover, in Tab bar order.
    fn tab_hovers(&self, window: &mut Window, cx: &mut App) -> Vec<(HoverFade, TabHover)> {
        self.visible_tabs()
            .map(|(tab_id, _)| {
                let fade = HoverFade::new(("tab-hover", tab_id.get()), window, cx);
                let hover = TabHover {
                    level: fade.level(window, cx),
                    under_pointer: fade.is_hovered(cx),
                };
                (fade, hover)
            })
            .collect()
    }

    fn render_tab_bar(
        &self,
        presentation: &TabChromePresentation,
        hovers: Vec<(HoverFade, TabHover)>,
        manager: gpui::WeakEntity<Self>,
        window: &Window,
        cx: &App,
    ) -> AnyElement {
        let appearance = super::appearance::chrome(cx);
        // A Tab a drop would join shows the selected chip, as the drop opens it.
        let active_tab_id = self
            .join_target(cx)
            .unwrap_or_else(|| self.tabs.active_tab_id());
        let strip = self.strip_controls();
        let desktop_presentation = crate::desktop_profile::DesktopPresentation::get(cx);
        let background = presentation.background;
        let create_icon_size = appearance.icons.metrics(IconRole::Chrome).glyph_size;
        // The strip pulls back the chip inset so the first Tab sits one frame space from the
        // identity.
        let leading_alignment =
            super::workspace_frame::WorkspaceFrame::for_appearance(appearance, cx)
                .chip_strip_leading_offset();
        let mut items = div()
            .id("tab-items")
            .role(accesskit::Role::TabList)
            .aria_label("Tabs")
            .debug_selector(|| "tab-items".to_owned())
            .h_full()
            .min_w_0()
            .flex()
            .flex_row()
            .overflow_x_scroll()
            .track_scroll(&self.tab_bar_scroll_handle);
        let last_index = self.visible_len() - 1;
        // The strip's own ends carry the outer marks, so they stay put while Tabs slide or scroll.
        // Each hides only while the active Tab covers its end of the visible strip.
        let tab_count = self.visible_len();
        let active_position = self.tab_position(active_tab_id);
        let strip_marks = self
            .visible_tabs()
            .next()
            .filter(|_| self.sidebar_reveal > 0.0)
            .map(|(tab_id, _)| (TabBoundary::StripStart(tab_id), StripEdge::Start))
            .into_iter()
            .chain(
                self.visible_tabs()
                    .last()
                    .map(|(tab_id, _)| (TabBoundary::StripEnd(tab_id), StripEdge::End)),
            )
            .map(|(boundary, edge)| {
                let items = self.tab_bar_scroll_handle.clone();
                PaintWhen {
                    visible: Box::new(move || {
                        !active_position.is_some_and(|active| {
                            active_tab_covers(edge, &items, active, tab_count)
                        })
                    }),
                    child: render_tab_separator(boundary, presentation, appearance),
                }
            })
            .collect::<Vec<_>>();
        let selection = self.render_selection(
            active_tab_id,
            active_position
                .and_then(|position| hovers.get(position))
                .map_or(0.0, |(_, hover)| hover.level),
            presentation,
            appearance,
            cx,
        );
        let closed_tabs =
            self.render_closed_tabs(presentation, manager.clone(), appearance, window, cx);
        let natural = appearance.spacing(TAB_ITEM_WIDTH);
        let minimum = appearance.spacing(TAB_ITEM_MINIMUM_WIDTH);
        let mut previous_inactive_tab = None;
        for (index, ((tab_id, view), (fade, hover))) in self.visible_tabs().zip(hovers).enumerate()
        {
            let active = tab_id == active_tab_id;
            let separator = previous_inactive_tab
                .filter(|_| !active)
                .map(|leading_tab_id| {
                    render_tab_separator(
                        TabBoundary::Between(leading_tab_id, tab_id),
                        presentation,
                        appearance,
                    )
                });
            previous_inactive_tab = (!active).then_some(tab_id);
            let identity = view.read(cx).tab_identity();
            let tab_focus = view.read(cx).tab_focus().clone();
            let closing = view.read(cx).closing();
            let title = if identity.pending {
                super::tab_view::STARTING_NAME
            } else if identity.activity.is_empty() {
                "Terminal"
            } else {
                identity.activity.as_ref()
            };
            let accessibility_name = if identity.place.is_empty() {
                format!("Tab actions for {title}")
            } else {
                format!("Tab actions for {title} in {}", identity.place)
            };
            let press_manager = manager.clone();
            let mut target = ContextMenuTarget::new(accesskit::Role::Tab, title.to_owned())
                .selected(active)
                .on_press(move |window, cx| {
                    let _ = press_manager.update(cx, |manager, cx| {
                        manager.activate_tab(tab_id, window, cx);
                    });
                });
            if !identity.place.is_empty() {
                target = target.description(identity.place.clone());
            }
            let face = self
                .render_tab_item(
                    tab_id,
                    identity,
                    active,
                    TabItemRole::InBar,
                    hover,
                    presentation,
                    strip,
                    manager.clone(),
                    appearance,
                    window,
                    cx,
                )
                .children(separator)
                .child(fade.tracker());
            let open_manager = manager.clone();
            let lifecycle_manager = manager.clone();
            let activate_manager = manager.clone();
            let motion = self.tab_reorder.motion(tab_id, cx);
            // Each slot asks for the roomy width, of which a new Tab asks for as much as it has
            // grown, and gives up width in proportion as the bar fills, down to the readable
            // minimum. The Tabs narrow together, and a new Tab keeps its share as it grows. The
            // closing gaps beside a Tab stay inside its slot as padding, which keeps its size as
            // the slot gives up width, so the Tab narrows as much as its neighbours do.
            let presence = motion.presence();
            let gaps = motion.leading_gap + motion.trailing_gap;
            let (before, after) = self.tab_reorder.leaving_beside(tab_id);
            let slot = div()
                .relative()
                .flex()
                .flex_row()
                .h_full()
                .w(natural * presence + gaps)
                .flex_shrink(1.0)
                .min_w(minimum * presence + gaps)
                .pl(motion.leading_gap)
                .pr(motion.trailing_gap)
                .children(self.render_leaving_tabs(
                    before,
                    StripEdge::Start,
                    motion.leading_gap,
                    presentation,
                    manager.clone(),
                    appearance,
                    window,
                    cx,
                ))
                .children(self.render_leaving_tabs(
                    after,
                    StripEdge::End,
                    motion.trailing_gap,
                    presentation,
                    manager.clone(),
                    appearance,
                    window,
                    cx,
                ));
            items = items.child(
                slot.child(
                    ContextMenu::new(
                        ("tab-context-menu", tab_id.get()),
                        accessibility_name,
                        face,
                        tab_menu_entries(
                            active,
                            closing,
                            index == 0,
                            index == last_index,
                            strip,
                            desktop_presentation,
                        ),
                    )
                    .size(MenuSize::Wide)
                    .fill_parent_width()
                    .fill_parent_height()
                    .preserve_trigger_cursor()
                    .keyboard_trigger(&tab_focus)
                    .target(target)
                    .debug_selector(format!("tab-context-menu-{}", tab_id.get()))
                    .on_open_request(move |_, _, cx| {
                        open_manager
                            .update(cx, |manager, cx| manager.request_tab_menu(tab_id, cx))
                            .unwrap_or(false)
                    })
                    .on_lifecycle(move |event, cx| {
                        let manager = lifecycle_manager.clone();
                        let event = *event;
                        // Menu lifecycle delivery can occur while its Window is borrowed.
                        cx.defer(move |cx| {
                            let _ = manager.update(cx, |manager, cx| {
                                manager.handle_tab_menu_lifecycle(tab_id, event, cx);
                            });
                        });
                    })
                    .on_activate(move |activation, window, cx| {
                        let command = *activation.action();
                        let _ = activate_manager.update(cx, |manager, cx| {
                            manager.perform_tab_menu_command(tab_id, command, window, cx);
                        });
                    }),
                ),
            );
        }
        let release_manager = manager.clone();
        let release_observer = drag_release_observer(move |window, cx| {
            let pointer = window.mouse_position();
            let _ = release_manager.update(cx, |manager, cx| {
                manager.finish_tab_drag(pointer, window, cx);
            });
        });

        // The gap a Pane opens to become a Tab shows where that Tab lands, as a dragged Tab's
        // faded face does.
        let incoming_landing = self
            .tab_bar_bounds
            .filter(|_| cx.has_active_drag())
            .zip(self.tab_reorder.incoming_gap(&self.tab_bar_scroll_handle))
            .zip(self.tab_bar_scroll_handle.bounds_for_item(0))
            .and_then(|((bar, (start, extent)), slot)| {
                // The place shows only as much of itself as the strip shows, as a Tab does, so it
                // never paints over New Tab past the strip's end. A place that only begins to
                // open there has no width yet.
                let strip = self.tab_bar_scroll_handle.bounds();
                let shown_start = start.max(strip.left());
                let shown_end = (start + extent).min(strip.right());
                (shown_end >= shown_start).then(|| {
                    div()
                        .debug_selector(|| "tab-bar-incoming-landing".to_owned())
                        .absolute()
                        .left(shown_start - bar.origin.x)
                        .top(slot.origin.y - bar.origin.y)
                        .w(shown_end - shown_start)
                        .h(slot.size.height)
                        .child(
                            presentation
                                .tab_chip(false, appearance, cx)
                                .landing(presentation.tab_foreground(false))
                                .render("tab-bar-incoming-landing-chip".to_owned(), 0.0),
                        )
                })
            });
        let drag_manager = manager.clone();
        let create_manager = manager.clone();
        // A Workspace's New Tab asks the server, so it waits while this client is offline
        // or an earlier edit is unanswered.
        let create_tab_available = strip.edits;
        let create_tab_unavailable = (!strip.edits).then_some(strip.edits_reason);
        #[cfg(test)]
        let rendered_create_tab_icon = Rc::clone(&self.rendered_create_tab_icon);
        // The window paints its own edge over the top of the bar, so the Tabs and the create
        // control centre in the band beneath it, on the line the top-left chrome shares.
        let content = div()
            .relative()
            .size_full()
            .min_w_0()
            .pt(
                super::workspace_frame::WorkspaceFrame::for_appearance(appearance, cx)
                    .window_edge(),
            )
            .flex()
            .flex_row()
            .items_center()
            .child({
                // The selection paints beneath the Tabs, and prepaints after them, from the
                // layout and scroll the frame settles. Closed Tabs fade between them.
                let children = 3 + strip_marks.len();
                div()
                    .relative()
                    .h_full()
                    .min_w_0()
                    .ml(leading_alignment)
                    .flex()
                    .flex_row()
                    .child(selection)
                    .child(closed_tabs.unwrap_or_else(|| div().into_any_element()))
                    .child(items)
                    .children(strip_marks)
                    .with_dynamic_prepaint_order(move |_, _| prepaint_selection_last(children))
            })
            .child(release_observer)
            .child(
                div()
                    .debug_selector(|| "create-tab-area".to_owned())
                    .h_full()
                    .w(appearance.top_height())
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        IconButton::new("create-tab-button", "New Tab", move |foreground| {
                            #[cfg(test)]
                            rendered_create_tab_icon.set(foreground);
                            Icon::custom(CustomIconName::Plus, create_icon_size, foreground)
                                .into_any_element()
                        })
                        .variant(ButtonVariant::Ghost)
                        .contextual_style(
                            presentation
                                .bar_control_style(&appearance.colors, appearance.materials),
                            gpui_color(title_bar_control_focus_ring(appearance)),
                        )
                        .size(ButtonSize::Regular)
                        .disabled(!create_tab_available)
                        .when_some(create_tab_unavailable, |button, reason| {
                            button.accessibility_description(reason)
                        })
                        .debug_selector("create-tab-button")
                        .tooltip(
                            Tooltip::new("create-tab-tooltip", "New Tab")
                                .shortcut(
                                    create_tab_shortcut(
                                        crate::desktop_profile::DesktopPresentation::get(cx),
                                    )
                                    .unwrap_or_default(),
                                )
                                .debug_selector("create-tab-tooltip"),
                        )
                        .on_activate(move |_, window, cx| {
                            let _ = create_manager.update(cx, |manager, cx| {
                                manager.create_tab(window, cx);
                            });
                        }),
                    ),
            )
            .child(div().flex_1().min_w_0())
            .when_some(self.trailing_accessory.clone(), |content, accessory| {
                content.child(
                    div()
                        .debug_selector(|| "tab-bar-trailing-accessory".to_owned())
                        .flex_none()
                        .h_full()
                        .flex()
                        .items_center()
                        .child(accessory),
                )
            })
            .when_some(
                self.window_close_handler.clone().filter(|_| {
                    matches!(
                        window.window_decorations(),
                        gpui::Decorations::Client { .. }
                    ) && !window.is_fullscreen()
                }),
                |content, close| {
                    content.child(
                        div()
                            .flex_none()
                            .pr(px(spaceterm_ui::DesktopWindowStyle::current(cx)
                                .control_metrics()
                                .edge_margin))
                            .child(spaceterm_ui::ControlHost::TitleBar.mount(
                                spaceterm_ui::ClientWindowControls::new(close).surface_color(
                                    gpui_color(appearance.colors.title_bar_background),
                                ),
                            )),
                    )
                },
            );

        let drag_region = WindowDragRegion::new("tab-bar-drag-region", "Move Window", content)
            .middle_activation(matches!(
                window.window_decorations(),
                gpui::Decorations::Client { .. }
            ))
            .status(self.window_drag_status.clone())
            .pointer_insets(Edges {
                left: super::control_theme::resize_handle::spacious_target_half_thickness(cx),
                ..Edges::default()
            })
            .debug_selector("tab-bar-drag-region")
            .on_event(move |event, window, cx| {
                let event = *event;
                drag_manager
                    .update(cx, |manager, cx| {
                        manager.handle_operating_system_window_drag_event(event, window, cx)
                    })
                    .unwrap_or_default()
            });

        let pane_drop_manager = manager.clone();
        let tab_drag_manager = manager.clone();
        let owner = manager.entity_id();
        div()
            .id("tab-bar")
            .debug_selector(|| "tab-bar".to_owned())
            .relative()
            .on_drag_move::<super::tab_view::DraggedPane>(move |event, _, cx| {
                let dragged = event.drag(cx);
                let (source, pane_id) = (dragged.owner, dragged.pane_id);
                let (pointer, bar) = (event.event.position, event.bounds);
                let _ = pane_drop_manager.update(cx, |manager, cx| {
                    manager.drag_pane_over_tab_bar(source, pane_id, pointer, bar, cx);
                });
            })
            .on_drag_move::<DraggedTab>(move |event, _, cx| {
                let dragged = event.drag(cx);
                if dragged.owner != owner {
                    return;
                }
                let tab_id = dragged.tab_id;
                let (pointer, bar) = (event.event.position, event.bounds);
                let _ = tab_drag_manager.update(cx, |manager, cx| {
                    manager.tab_bar_bounds = Some(bar);
                    manager.drag_tab_to(tab_id, pointer, bar.contains(&pointer), cx);
                });
            })
            .h(
                super::workspace_frame::WorkspaceFrame::for_appearance(appearance, cx)
                    .top_chrome_height(appearance.top_height()),
            )
            .min_w_0()
            .flex_1()
            .flex_shrink_0()
            .bg(gpui_color(
                appearance.surface(crate::appearance::SurfaceRole::Base, background),
            ))
            .child(drag_region)
            .children(incoming_landing)
            .into_any_element()
    }
}

impl Render for TabManager {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        debug_assert!(self.tabs.len() > 0);
        self.sync_terminal_focus_blocker(cx);
        let ids = self.visible_tab_ids();
        self.wait_for_tab_names(cx);
        // A Pane drag that ended without a drop on the Tab bar closes the gap it opened. A Pane
        // drag still in progress follows the strip as it moves beneath a still pointer.
        if !cx.has_active_drag() {
            self.pane_strip_drag = None;
            self.pane_strip_drop = None;
            self.tab_reorder.hold_incoming(&ids, None, cx);
        } else if let (Some((source, pane_id, pointer)), Some(bar)) =
            (self.pane_strip_drag, self.tab_bar_bounds)
        {
            self.drag_pane_over_tab_bar(source, pane_id, pointer, bar, cx);
        }
        self.tab_reorder
            .set_natural_extent(super::appearance::chrome(cx).spacing(TAB_ITEM_WIDTH));
        self.tab_reorder
            .refresh(&self.tab_bar_scroll_handle, &ids, window, cx);
        let leaving = self.tab_reorder.leaving().collect::<Vec<_>>();
        self.leaving_tabs
            .retain(|tab_id, _| leaving.contains(tab_id));
        self.refresh_strip_merge(cx);
        self.tab_reorder.reveal_while_entering(
            self.tabs.active_tab_id(),
            &self.tab_bar_scroll_handle,
            &ids,
        );
        self.tab_reorder.follow_selection(
            Some(
                self.join_target(cx)
                    .unwrap_or_else(|| self.tabs.active_tab_id()),
            ),
            window,
            cx,
        );
        let manager = cx.entity().downgrade();
        let active_tab = self.tabs.active_tab().clone();
        let edge = self.stage_leading_edge(window, cx);
        // The active Tab keeps its resting width, and its Panes stretch across the stage.
        active_tab.update(cx, |view, cx| view.present_stage_stretch(edge.offset, cx));
        let hovers = self.tab_hovers(window, cx);
        let appearance = super::appearance::chrome(cx);
        let presentation = TabChromePresentation::resolve(
            window.is_window_active(),
            appearance.capabilities.show_borders,
            &appearance.colors,
        );
        let tab_bar = self.render_tab_bar(&presentation, hovers, manager.clone(), window, cx);
        let frame = super::workspace_frame::WorkspaceFrame::for_appearance(appearance, cx);
        let stage_surface = super::workspace_frame::base_surface(&appearance.colors);
        let stage_color =
            gpui_color(appearance.surface(crate::appearance::SurfaceRole::Base, stage_surface));

        div()
            .id("tab-manager")
            .debug_selector(|| "tab-manager".to_owned())
            .key_context(TERMINAL_KEY_CONTEXT)
            .relative()
            .size_full()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .overflow_hidden()
            .font(
                appearance
                    .typography
                    .style(TextRole::Navigation)
                    .font
                    .clone(),
            )
            .on_action(cx.listener(Self::on_new_tab))
            .on_action(cx.listener(Self::on_activate_tab_1))
            .on_action(cx.listener(Self::on_activate_tab_2))
            .on_action(cx.listener(Self::on_activate_tab_3))
            .on_action(cx.listener(Self::on_activate_tab_4))
            .on_action(cx.listener(Self::on_activate_tab_5))
            .on_action(cx.listener(Self::on_activate_tab_6))
            .on_action(cx.listener(Self::on_activate_tab_7))
            .on_action(cx.listener(Self::on_activate_tab_8))
            .on_action(cx.listener(Self::on_activate_tab_9))
            .on_action(cx.listener(Self::on_next_tab))
            .on_action(cx.listener(Self::on_previous_tab))
            .on_action(cx.listener(Self::on_move_tab_right))
            .on_action(cx.listener(Self::on_move_tab_left))
            .on_action(cx.listener(Self::on_close_tab))
            .child(
                div()
                    .h(frame.top_chrome_height(appearance.top_height()))
                    .w_full()
                    .flex_shrink_0()
                    .flex()
                    .flex_row()
                    .child(
                        div()
                            .id("tab-manager-top-spacer")
                            .debug_selector(|| "tab-manager-top-spacer".to_owned())
                            .w(self.top_chrome_width)
                            .h_full()
                            .flex_shrink_0(),
                    )
                    .child(tab_bar),
            )
            .child(
                div()
                    .on_children_prepainted({
                        let readiness = self.readiness.clone();
                        let active = self.active;
                        move |children, _, _| {
                            // The stage's available rectangle wins over an active Tab's minimum
                            // size, which can overflow it. Hidden targets validate their own minimum.
                            if active && let Some(stage) = children.last() {
                                readiness.measured(stage.size);
                            }
                        }
                    })
                    .id("tab-manager-content")
                    .debug_selector(|| "tab-manager-content".to_owned())
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .relative()
                    .when(edge.offset == px(0.0), |content| content.overflow_hidden())
                    .ml(edge.rest_margin)
                    // No top edge: the chrome above carries that space. No leading edge beside a
                    // sidebar: the sidebar chip's trailing margin is already that gap. A moving
                    // stage keeps these widths, so its layout holds, and paints its edges itself.
                    .border_color(if edge.offset == px(0.0) {
                        stage_color
                    } else {
                        gpui::rgba(0x0000_0000)
                    })
                    .border_b(frame.window_edge_inset())
                    .border_r(frame.window_edge_inset())
                    .border_l(edge.rest_inset)
                    .child(
                        div()
                            .debug_selector(move || {
                                format!(
                                    "tab-manager-stage-surface-{:08x}",
                                    stage_surface.rgba_hex()
                                )
                            })
                            .absolute()
                            .inset_0(),
                    )
                    // The stage as this frame draws it, from its leading edge to the window's
                    // edges. Like the stage at rest, it paints only its edges, so translucent
                    // Panes show the same backdrop while they move. Each corner is painted once.
                    .when(edge.offset != px(0.0), |content| {
                        let window_edge_inset = frame.window_edge_inset();
                        content.child(
                            div()
                                .debug_selector(|| "tab-manager-moving-stage".to_owned())
                                .absolute()
                                .top_0()
                                .left(edge.margin - edge.rest_margin - edge.rest_inset)
                                .right(-window_edge_inset)
                                .bottom(-window_edge_inset)
                                .child(
                                    div()
                                        .debug_selector(|| {
                                            "tab-manager-moving-stage-leading-edge".to_owned()
                                        })
                                        .absolute()
                                        .top_0()
                                        .left_0()
                                        .bottom(window_edge_inset)
                                        .w(edge.inset)
                                        .bg(stage_color),
                                )
                                .child(
                                    div()
                                        .debug_selector(|| {
                                            "tab-manager-moving-stage-bottom-edge".to_owned()
                                        })
                                        .absolute()
                                        .left_0()
                                        .right_0()
                                        .bottom_0()
                                        .h(window_edge_inset)
                                        .bg(stage_color),
                                )
                                .child(
                                    div()
                                        .debug_selector(|| {
                                            "tab-manager-moving-stage-trailing-edge".to_owned()
                                        })
                                        .absolute()
                                        .top_0()
                                        .right_0()
                                        .bottom(window_edge_inset)
                                        .w(window_edge_inset)
                                        .bg(stage_color),
                                ),
                        )
                    })
                    .child(StageOffset {
                        offset: edge.offset,
                        child: div().size_full().child(active_tab).into_any_element(),
                    }),
            )
    }
}

impl EventEmitter<TabManagerEvent> for TabManager {}

/// A boundary of the Tab strip that a quiet mark can separate.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TabBoundary {
    /// Between the strip's leading neighbour and its first Tab.
    StripStart(TabId),
    /// Between two neighbouring Tabs, in strip order.
    Between(TabId, TabId),
    /// Between the strip's last Tab and the Create Tab control.
    StripEnd(TabId),
}

impl TabBoundary {
    fn debug_selector(self) -> String {
        match self {
            Self::StripStart(tab_id) => format!("tab-separator-start-{}", tab_id.get()),
            Self::Between(leading, trailing) => {
                format!("tab-separator-{}-{}", leading.get(), trailing.get())
            }
            Self::StripEnd(tab_id) => format!("tab-separator-{}-end", tab_id.get()),
        }
    }
}

/// One end of the visible Tab strip.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum StripEdge {
    Start,
    End,
}

/// Whether the active Tab, as scrolled this frame, covers one end of the visible Tab strip. Before
/// the strip is laid out, the first Tab covers its start and the last Tab its end.
fn active_tab_covers(edge: StripEdge, items: &ScrollHandle, active: usize, len: usize) -> bool {
    let Some(span) = items.bounds_for_item(active) else {
        return match edge {
            StripEdge::Start => active == 0,
            StripEdge::End => active + 1 == len,
        };
    };
    let offset = items.offset().x;
    let viewport = items.bounds();
    let edge = match edge {
        StripEdge::Start => viewport.left() + px(0.5),
        StripEdge::End => viewport.right() - px(0.5),
    };
    span.left() + offset < edge && edge < span.right() + offset
}

/// Where the stage's leading edge rests and where one frame draws it.
#[derive(Clone, Copy, Debug)]
struct StageLeadingEdge {
    /// The leading margin of the stage at rest.
    rest_margin: Pixels,
    /// The leading inset of the stage at rest.
    rest_inset: Pixels,
    /// The leading margin this frame draws.
    margin: Pixels,
    /// The leading inset this frame draws.
    inset: Pixels,
    /// How far this frame draws the stage's content leading of where it rests, in whole device
    /// pixels.
    offset: Pixels,
}

/// Draws its child `offset` leading of where it is laid out, clipped to the space from there to
/// its own trailing edge. The child's layout, and so the size of everything in it, does not
/// depend on the offset.
struct StageOffset {
    offset: Pixels,
    child: AnyElement,
}

impl StageOffset {
    fn content_mask(&self, bounds: Bounds<Pixels>) -> gpui::ContentMask<Pixels> {
        gpui::ContentMask {
            bounds: Bounds::from_corners(
                gpui::point(bounds.left() - self.offset, bounds.top()),
                bounds.bottom_right(),
            ),
        }
    }
}

impl IntoElement for StageOffset {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for StageOffset {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let child = self.child.request_layout(window, cx);
        let style = gpui::Style {
            size: gpui::size(relative(1.0).into(), relative(1.0).into()),
            ..gpui::Style::default()
        };
        (window.request_layout(style, [child], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let mask = self.content_mask(bounds);
        window.with_content_mask(Some(mask), |window| {
            window.with_element_offset(gpui::point(-self.offset, px(0.0)), |window| {
                self.child.prepaint(window, cx)
            })
        });
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let mask = self.content_mask(bounds);
        window.with_content_mask(Some(mask), |window| self.child.paint(window, cx));
    }
}

/// Paints its child only when `visible` holds at prepaint, after the elements before it have
/// prepainted. A scroll container settles its offset there, so the decision sees this frame's
/// scroll rather than the one render saw.
struct PaintWhen {
    visible: Box<dyn Fn() -> bool>,
    child: AnyElement,
}

impl IntoElement for PaintWhen {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for PaintWhen {
    type RequestLayoutState = ();
    type PrepaintState = bool;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> bool {
        let visible = (self.visible)();
        if visible {
            self.child.prepaint(window, cx);
        }
        visible
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        visible: &mut bool,
        window: &mut Window,
        cx: &mut App,
    ) {
        if *visible {
            self.child.paint(window, cx);
        }
    }
}

/// The quiet mark at one boundary of the Tab strip whose Tabs are all inactive.
/// It paints inside its host, the trailing Tab or the strip itself, on whole points so layout
/// rounding cannot move it. It uses its own
/// `tab_separator` role because `border` is too close to the bar to show on a mark this short.
fn render_tab_separator(
    boundary: TabBoundary,
    presentation: &TabChromePresentation,
    appearance: &super::appearance::ChromeAppearance,
) -> AnyElement {
    div()
        .absolute()
        .top_0()
        .bottom_0()
        .map(|mark| match boundary {
            TabBoundary::StripStart(_) | TabBoundary::Between(..) => mark.left_0(),
            TabBoundary::StripEnd(_) => mark.right_0(),
        })
        .w(px(TAB_SEPARATOR_WIDTH))
        .flex()
        .items_center()
        .child(
            div()
                .debug_selector(move || boundary.debug_selector())
                .w_full()
                .h(appearance.spacing(TAB_SEPARATOR_LENGTH))
                .bg(gpui_color(
                    appearance
                        .materials
                        .edge(presentation.background, presentation.tab_separator),
                )),
        )
        .into_any_element()
}

/// How opaque each part of a Tab growing into the Tab bar is: hidden until the Tab's slot holds
/// all of that part, then fading in. A Tab at rest shows every part.
#[derive(Clone, Copy, Debug)]
struct TabReveal {
    glyph: f32,
    words: f32,
    close: f32,
}

impl TabReveal {
    /// `title` is how wide the words the Tab says are. Words of unknown width fill their room.
    fn new(
        motion: ItemMotion,
        close_button: Pixels,
        close_clearance: Pixels,
        title: Option<Pixels>,
        appearance: &super::appearance::ChromeAppearance,
    ) -> Self {
        let leading = appearance.spacing(TAB_ITEM_LEFT_PADDING);
        let trailing = appearance.spacing(TAB_ITEM_RIGHT_PADDING);
        let glyph = appearance.icons.metrics(IconRole::Status).glyph_size;
        let words = leading + glyph + appearance.spacing(TAB_ORIGIN_GAP);
        // A Tab grows toward any width from its readable minimum to its roomy width, so a part
        // shows once it fits a Tab of every width between them.
        let widths = [
            appearance.spacing(TAB_ITEM_MINIMUM_WIDTH),
            appearance.spacing(TAB_ITEM_WIDTH),
        ];
        // A part that ends at a fixed distance from either end of the Tab needs the largest
        // share of it at one of those two widths. One that ends where its own content does
        // needs the most at `also`, the width at which that content first fits.
        let whole_at = |part: &dyn Fn(Pixels) -> (Pixels, Pixels), also: Option<Pixels>| {
            widths
                .into_iter()
                .chain(also.map(|width| width.clamp(widths[0], widths[1])))
                .map(|width| {
                    let (start, end) = part(width);
                    if motion.grows_from_end {
                        1.0 - start / width
                    } else {
                        end / width
                    }
                })
                .fold(0.0, f32::max)
        };
        let glyph = motion.reveal(whole_at(&|_| (leading, leading + glyph), None));
        let words = motion.reveal(whole_at(
            &|width| {
                let room = width - trailing - close_clearance;
                (words, title.map_or(room, |title| (words + title).min(room)))
            },
            title.map(|title| words + title + trailing + close_clearance),
        ));
        let close = motion.reveal(whole_at(
            &|width| (width - trailing - close_button, width - trailing),
            None,
        ));
        // A Tab says what it is before it shows anything else: neither its glyph nor its close
        // control shows before its words. A Tab growing from its start uncovers the glyph
        // first, which then waits for the words. One growing from its end uncovers the close
        // control first, which waits likewise, and its glyph follows the words.
        Self {
            glyph: glyph.min(words),
            words,
            close: close.min(words),
        }
    }
}

/// How opaque a Tab's status glyph and words are, and whether its words wait for its name.
#[derive(Clone, Copy, Debug)]
struct TabIdentityReveal {
    glyph: f32,
    words: f32,
    naming: bool,
}

/// One Tab's identity: `<status glyph> <activity> · <place>`. The status glyph never narrows.
fn render_tab_identity(
    tab_id: TabId,
    identity: TabIdentity,
    status: crate::appearance::StatusPaint,
    status_host: crate::appearance::Color,
    close_clearance: Pixels,
    reveal: TabIdentityReveal,
    appearance: &super::appearance::ChromeAppearance,
) -> AnyElement {
    let origin_location = if identity.remote { "remote" } else { "local" };
    let icon_size = appearance.icons.metrics(IconRole::Status).glyph_size;
    let has_place = !identity.place.is_empty();
    let mut words = div()
        .id(("tab-identity", tab_id.get()))
        .debug_selector(move || format!("tab-identity-{}", tab_id.get()))
        .flex_1()
        .min_w_0()
        .flex()
        .flex_row()
        .items_center()
        .overflow_hidden()
        .opacity(reveal.words)
        .when(reveal.naming, |words| {
            words.child(div().debug_selector(move || format!("tab-name-pending-{}", tab_id.get())))
        });
    // A starting shell has not said what it is doing. Its Tab says the shell predicted for it
    // quietly, or only where it starts when nothing predicts one.
    let place_alone = identity.says_place_alone();
    let predicted = identity.predicts_activity();
    let quiet = move |part: gpui::Div| {
        part.when(predicted, |part| {
            part.opacity(super::tab_view::PREDICTED_OPACITY)
        })
    };
    if !place_alone {
        words = words
            .child(quiet(
                div()
                    .debug_selector(move || format!("tab-activity-{}", tab_id.get()))
                    .flex_shrink_0()
                    .min_w_0()
                    .when(has_place, |activity| {
                        activity.max_w(relative(TAB_ACTIVITY_MAXIMUM_SHARE))
                    })
                    .truncate()
                    .child(if identity.activity.is_empty() {
                        gpui::SharedString::from("Terminal")
                    } else {
                        identity.activity.clone()
                    }),
            ))
            .when(predicted, |words| {
                words.child(
                    div()
                        .debug_selector(move || format!("tab-activity-predicted-{}", tab_id.get())),
                )
            });
    }
    if has_place {
        words = words
            .when(!place_alone, |words| {
                words.child(quiet(
                    div()
                        .flex_shrink_0()
                        .mx(appearance.spacing(TAB_TRAILING_GAP))
                        .child("·"),
                ))
            })
            .child(
                div()
                    .debug_selector(move || format!("tab-place-{}", tab_id.get()))
                    .flex_shrink(1.0)
                    .min_w_0()
                    .truncate()
                    .child(identity.place.clone()),
            );
    }

    div()
        .id(("tab-title", tab_id.get()))
        .debug_selector(move || format!("tab-title-{}", tab_id.get()))
        .flex_1()
        .min_w_0()
        .overflow_hidden()
        .pr(close_clearance)
        .flex()
        .flex_row()
        .items_center()
        // Status belongs to the Tab rather than to any one segment of its name, so the terminal glyph
        // that leads the row carries it and survives every narrowing.
        .child(
            div()
                .debug_selector(move || format!("tab-origin-{}-{origin_location}", tab_id.get()))
                .flex_shrink_0()
                .opacity(reveal.glyph)
                .mr(appearance.spacing(TAB_ORIGIN_GAP))
                .flex()
                .items_center()
                .child(
                    StatusGlyph {
                        icon: IconName::Terminal,
                        reported: identity.glyph,
                        size: icon_size,
                        progress: identity.progress,
                        attention: identity.attention,
                        id: ("tab-status", tab_id.get()).into(),
                        selector_prefix: format!("tab-status-{}", tab_id.get()),
                        colors: StatusColors {
                            host: gpui_color(status_host),
                            attention: gpui_color(status.attention),
                            busy: gpui_color(status.busy),
                            error: gpui_color(status.error),
                            paused: gpui_color(status.paused),
                        },
                        differentiate_without_color: appearance
                            .capabilities
                            .differentiate_without_color,
                    }
                    .render(),
                ),
        )
        .child(words)
        .into_any_element()
}

/// Every Tab command carries a symbol, so all labels share the icon column. A Shortcut acts on
/// the Active Tab, so only the Active Tab's menu advertises one.
/// Server Workspaces: how this Tab strip presents one server Workspace's Tabs and submits
/// their edits.
impl TabManager {
    pub(crate) fn arrangement(
        &self,
        cx: &App,
    ) -> Option<spaceterm_core::client_view::WorkspaceView> {
        use spaceterm_core::client_view::{TabView, WorkspaceView};
        let binding = &self.binding;
        let tabs = self
            .tabs
            .iter()
            .map(|(id, view)| {
                Some(TabView {
                    tab: binding.core_tab(id)?,
                    layout: view.read(cx).layout()?,
                })
            })
            .collect::<Option<Vec<_>>>()?;
        Some(WorkspaceView {
            workspace: binding.workspace(),
            tabs,
        })
    }

    pub(crate) fn restore_arrangement(
        &mut self,
        saved: &spaceterm_core::client_view::WorkspaceView,
        workspace: &spaceterm_core::hierarchy::Workspace,
        cx: &mut Context<Self>,
    ) {
        let saved = saved.reconcile(workspace);
        let shared_order = self.binding.shared_order();
        for (position, tab) in saved.tabs.iter().enumerate() {
            let Some(id) = self.binding.local_tab(tab.tab) else {
                continue;
            };
            if !shared_order {
                let _ = self.tabs.move_tab(id, position);
            }
            if let Some(view) = self.tabs.tab(id) {
                view.update(cx, |view, cx| view.restore_layout(&tab.layout, cx));
            }
        }
        if shared_order {
            self.align_shared_order(workspace);
        }
        cx.notify();
    }

    fn align_shared_order(&mut self, workspace: &spaceterm_core::hierarchy::Workspace) -> bool {
        let order = workspace
            .tabs
            .iter()
            .filter_map(|tab| self.binding.local_tab(tab.id))
            .collect::<Vec<_>>();
        self.tabs.align_order(&order)
    }

    /// Leaves this client's view of this server Workspace's Tabs for the next window, by server
    /// identity. A Workspace this window owns has none.
    pub(crate) fn remember(
        &self,
        cx: &App,
    ) -> Option<crate::ui::remembered_view::RememberedWorkspace> {
        let binding = &self.binding;
        Some(crate::ui::remembered_view::RememberedWorkspace {
            active_tab: binding.core_tab(self.tabs.active_tab_id()),
            tabs: self
                .tabs
                .iter()
                .filter_map(|(tab_id, view)| {
                    Some((binding.core_tab(tab_id)?, view.read(cx).remember(cx)?))
                })
                .collect(),
        })
    }

    /// Presents the view another window left of this Workspace's Tabs, without selecting a Pane.
    pub(crate) fn restore_remembered(
        &mut self,
        remembered: &crate::ui::remembered_view::RememberedWorkspace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for (view, tab) in self.remembered_tabs(remembered) {
            view.update(cx, |view, cx| view.restore_remembered(tab, window, cx));
        }
        self.restore_active_tab(remembered, window, cx);
    }

    /// What this client presents of this Workspace now, by server identity, for the next launch:
    /// the Workspace, its Active Tab and that Tab's Focused Pane. A Tab or Pane without a server
    /// identity yet has none.
    pub(crate) fn selection(&self, cx: &App) -> Option<spaceterm_core::client_view::Selection> {
        let tab_id = self.tabs.active_tab_id();
        let tab = self.tabs.tab(tab_id)?.read(cx);
        Some(spaceterm_core::client_view::Selection {
            workspace: self.binding.workspace(),
            tab: self.binding.core_tab(tab_id)?,
            pane: tab.core_pane(tab.focused_pane_id())?,
        })
    }

    /// Selects the Active Tab and Focused Pane a previous launch left, without selecting a Pane
    /// for the server. A Tab or Pane that is gone leaves the Root Tab or Root Pane.
    pub(crate) fn restore_saved_selection(
        &mut self,
        saved: spaceterm_core::client_view::Selection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::ui::remembered_view::{RememberedTab, RememberedWorkspace};
        let remembered = RememberedWorkspace {
            active_tab: Some(saved.tab),
            tabs: std::iter::once((
                saved.tab,
                RememberedTab {
                    history: Vec::new(),
                    focused: saved.pane,
                    zoomed: false,
                    panes: std::collections::HashMap::new(),
                },
            ))
            .collect(),
        };
        self.restore_selection(&remembered, window, cx);
    }

    /// Restores which Tab is active and each Tab's focus another window left. A Tab or Pane
    /// that is gone leaves the Root Tab or Root Pane, which nothing selects.
    pub(crate) fn restore_selection(
        &mut self,
        remembered: &crate::ui::remembered_view::RememberedWorkspace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for (view, tab) in self.remembered_tabs(remembered) {
            view.update(cx, |view, cx| view.restore_focus(tab, cx));
        }
        self.restore_active_tab(remembered, window, cx);
    }

    fn remembered_tabs<'a>(
        &self,
        remembered: &'a crate::ui::remembered_view::RememberedWorkspace,
    ) -> Vec<(
        Entity<TabView>,
        &'a crate::ui::remembered_view::RememberedTab,
    )> {
        let binding = &self.binding;
        remembered
            .tabs
            .iter()
            .filter_map(|(core, tab)| {
                Some((self.tabs.tab(binding.local_tab(*core)?)?.clone(), tab))
            })
            .collect()
    }

    fn restore_active_tab(
        &mut self,
        remembered: &crate::ui::remembered_view::RememberedWorkspace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let binding = &self.binding;
        let tab_id = remembered
            .active_tab
            .and_then(|core| binding.local_tab(core))
            .unwrap_or_else(|| self.tabs.root_tab_id());
        if tab_id != self.tabs.active_tab_id() {
            self.activate_tab_focusing(tab_id, false, window, cx);
        }
        cx.notify();
    }

    /// Adds the Tabs the server published that this strip does not present yet, then reconciles
    /// each Tab's Panes. A new Tab takes its place in the published order and never takes the
    /// Active Tab.
    pub(crate) fn reconcile(
        &mut self,
        workspace: &spaceterm_core::hierarchy::Workspace,
        removal: super::workspaces::WorkspaceRemoval<'_>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let close_keyboard = std::mem::take(&mut self.close_keyboard);
        let binding = &mut self.binding;
        let applied_aliases = binding.aliases_to_apply();
        let edits = binding.edits();
        binding.canonicalize();
        // Every Tab the server published joins before any Tab it removed leaves, so one poll
        // carrying both never closes this Workspace through membership it has not applied yet.
        let mut changed = false;
        let restoring = self
            .parked_tabs
            .keys()
            .copied()
            .filter(|id| {
                self.binding
                    .core_tab(*id)
                    .is_some_and(|core| workspace.tabs.iter().any(|tab| tab.id == core))
            })
            .collect::<Vec<_>>();
        for id in restoring {
            if let Some(parked) = self.parked_tabs.remove(&id) {
                // A refused close returns the selection it moved, and the keyboard it moved with
                // it, unless the person chose a Tab, even the one parking selected, or moved the
                // keyboard since.
                let held_keyboard = self.parked_keyboard.remove(&id);
                if self.tabs.restore_parked_tab(parked) {
                    let focus =
                        held_keyboard && self.tabs.active_tab().read(cx).holds_keyboard(window, cx);
                    self.activate_tab_focusing(id, focus, window, cx);
                    if held_keyboard && !focus && spaceterm_ui::window_modal_is_open(window, cx) {
                        self.returned_keyboard = Some(id);
                    }
                }
                changed = true;
            }
        }
        for tab in &workspace.tabs {
            let tab_id = match self.binding.local_tab(tab.id) {
                Some(tab_id) => tab_id,
                None => match self.submit_tab_creation(tab, window, cx) {
                    Some(tab_id) => {
                        changed = true;
                        tab_id
                    }
                    None => continue,
                },
            };
            let Some(view) = self.tabs.tab(tab_id).cloned() else {
                continue;
            };
            changed |= view.update(cx, |view, cx| view.reconcile(tab, window, cx));
        }
        let active = self.tabs.active_tab_id();
        changed |= self.remove_absent_tabs(workspace, removal, close_keyboard, window, cx);
        if self.binding.shared_order() {
            changed |= self.align_shared_order(workspace);
        }
        // A Tab taking the place of a removed Active Tab, such as its opener at the far end of
        // the strip, comes into view where the published order puts it.
        if self.tabs.active_tab_id() != active {
            self.scroll_active_tab_into_view();
        }
        let retired = self
            .parked_tabs
            .keys()
            .copied()
            .filter(|id| !self.binding.optimistically_removing(*id))
            .collect::<Vec<_>>();
        for id in retired {
            if let Some(parked) = self.parked_tabs.remove(&id) {
                self.parked_keyboard.remove(&id);
                self.tabs
                    .discard_parked_tab(parked)
                    .update(cx, |view, cx| view.close_all(cx));
                self.forget_tab(id);
            }
        }
        // Every Tab view, including a parked one, must translate its containing identities,
        // including its Panes', before their aliases retire.
        for view in self
            .parked_tabs
            .values()
            .map(|parked| parked.payload())
            .chain(self.tabs.iter().map(|(_, view)| view))
        {
            view.update(cx, |view, _| view.canonicalize_ids());
        }
        for id in applied_aliases {
            edits.retire_alias(id);
        }
        edits.retire_deferred_aliases();
        if changed {
            cx.emit(TabManagerEvent::PresentationChanged);
            cx.notify();
        }
        changed
    }

    /// Records, right after this client submits a shared close, whether the keyboard rested in
    /// this strip when the person asked for it, read before any Close Confirmation took it.
    ///
    /// Only a close that ends every Pane of the Active Tab counts, so another client's removal of
    /// the Active Tab never borrows a close of some other Tab. The reconciliation that removes
    /// that Tab, whether the server's answer arrived yet or not, opens the Tab that takes its
    /// place, as a local close does. Every reconciliation clears the record, so a later
    /// publication or the close's own settlement selects nothing.
    pub(crate) fn prepare_close_keyboard(&mut self, held_keyboard: bool, cx: &App) {
        let closes_active =
            held_keyboard && self.active && self.tabs.active_tab().read(cx).closing();
        self.close_keyboard = closes_active.then(|| self.tabs.active_tab_id());
    }

    /// Removes the Tabs the server no longer has.
    ///
    /// The server already removed them, so this needs no confirmation here. An inactive Tab's
    /// Panes may never have connected, so membership alone decides this rather than a Terminal
    /// Session reporting its own end.
    ///
    /// `close_keyboard` is [`Self::prepare_close_keyboard`]'s record. When this
    /// reconciliation removes that Tab, the Tab that takes its place opens once, after every
    /// removal, so no Pane of a Tab closing alongside it is selected.
    fn remove_absent_tabs(
        &mut self,
        workspace: &spaceterm_core::hierarchy::Workspace,
        removal: super::workspaces::WorkspaceRemoval<'_>,
        close_keyboard: Option<TabId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let binding = &self.binding;
        let absent: Vec<TabId> = self
            .tabs
            .iter()
            .map(|(tab_id, _)| tab_id)
            .filter(|&tab_id| {
                binding
                    .core_tab(tab_id)
                    .is_some_and(|core| !workspace.tabs.iter().any(|tab| tab.id == core))
            })
            .collect();
        // A Tab leaving in this change, even one parked until Core answers, is no return.
        self.tabs.set_departing(&absent);
        let active = self.tabs.active_tab_id();
        let keyboard_tab = absent.iter().copied().find(|&tab_id| {
            self.tabs
                .tab(tab_id)
                .is_some_and(|view| view.read(cx).holds_keyboard(window, cx))
        });
        let mut opens_successor = close_keyboard.is_some_and(|closed| absent.contains(&closed));
        let mut moves_keyboard = false;
        let removed = !absent.is_empty();
        for tab_id in absent {
            let optimistic = self.binding.optimistically_removing(tab_id);
            let own = matches!(removal, super::workspaces::WorkspaceRemoval::OwnClose { confirmation, .. }
                if self.tabs.tab(tab_id).is_some_and(|view| view.read(cx).ends_with(confirmation)));
            let held_keyboard = keyboard_tab == Some(tab_id);
            if optimistic {
                let was_active = self.tabs.active_tab_id() == tab_id;
                // The Tab its Panes merge into presents them now, which fences this Tab's own
                // presentation of them, so a refused merge opens them again here.
                let merging = self.binding.merging(tab_id);
                if let Ok(Some(parked)) = self.tabs.park_tab(tab_id) {
                    self.leaving_tabs.insert(
                        tab_id,
                        LeavingTab {
                            identity: parked.payload().read(cx).tab_identity(),
                            active: was_active,
                        },
                    );
                    parked.payload().update(cx, |view, cx| {
                        view.deactivate(cx);
                        if merging {
                            view.supersede_panes();
                        }
                    });
                    self.parked_tabs.insert(tab_id, parked);
                    if was_active && held_keyboard {
                        self.parked_keyboard.insert(tab_id);
                    }
                    if was_active && self.active {
                        self.tabs
                            .active_tab()
                            .update(cx, |view, cx| view.activate_without_focus(cx));
                        moves_keyboard |= held_keyboard;
                    }
                    self.sync_terminal_focus_blocker(cx);
                }
            } else {
                // The server's answer can arrive before this reconciliation, so the closed Tab
                // leaves here without being parked; its successor still opens once below.
                opens_successor |= own && held_keyboard && tab_id == active;
                self.close_tab_activating(tab_id, false, window, cx);
            }
            // Another client's close asks the server for no Pane here, but the keyboard that was
            // in the Tab it removed still needs a place, so it rests in the Active Tab's Focused
            // Pane without selecting it. Typing anywhere else stays where it is.
            moves_keyboard |= !own && held_keyboard;
        }
        self.tabs.set_departing(&[]);
        // The person's close opens the Tab that takes its place, which selects its Focused Pane
        // and so starts a retained shell there.
        if opens_successor && self.active && !self.close_workspace_requested {
            self.tabs
                .active_tab()
                .update(cx, |view, cx| view.open_focused_pane(window, cx));
        } else if moves_keyboard && !self.close_workspace_requested {
            self.focus(window, cx);
        }
        removed
    }

    /// Activates the Tab or focuses the Pane one accepted creation of this client's own made.
    pub(crate) fn open_accepted(
        &mut self,
        target: spaceterm_core::hierarchy::Id,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let binding = &self.binding;
        if let Some(tab_id) = binding.local_tab(target) {
            self.activate_tab(tab_id, window, cx);
            return;
        }
        // A split's new Pane belongs to a Tab this strip already presents.
        let holder = self
            .tabs
            .iter()
            .find(|(_, view)| view.read(cx).holds_pane(target))
            .map(|(tab_id, view)| (tab_id, view.clone()));
        if let Some((tab_id, view)) = holder {
            if !self.activate_tab(tab_id, window, cx) {
                return;
            }
            view.update(cx, |view, cx| {
                view.focus_pane_explicitly(target, window, cx);
            });
        }
    }

    /// Presents one server Tab this client has not seen before. It appends to the strip, until
    /// reconciliation aligns it with the published order, and keeps
    /// the Tab a person is working in active, because another client's creation is membership and
    /// not a view change here.
    fn submit_tab_creation(
        &mut self,
        tab: &spaceterm_core::hierarchy::Tab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<TabId> {
        let binding = &self.binding;
        let workspace = binding.workspace();
        let edits = binding.edits();
        let sessions = binding.sessions().clone();
        let (session_factory, state) = sessions.open(tab.root_pane)?;
        let pane_construction = sessions.panes().clone();
        let active_tab_id = self.tabs.active_tab_id();
        let panes = super::workspaces::WorkspacePanes::new(edits, sessions, workspace, tab.id);
        let created = self.tabs.create_tab(|tab_id| {
            Self::create_tab_view(
                tab_id,
                session_factory,
                pane_construction,
                panes,
                (tab.root_pane, state),
                window,
                cx,
            )
        });
        let tab_id = match created {
            Ok(tab_id) => tab_id,
            Err(error) => {
                Self::report_tab_error("present a Tab", error);
                return None;
            }
        };
        // A Tab created after the strip first drew waits for its Terminal Session to name it. One the strip held from the start says what it is
        // called, or Terminal, at once.
        if self.presented {
            self.unnamed_since
                .insert(tab_id, super::drag_and_drop::now(cx));
        }
        // Creating a Tab activates it. The Active Tab is this client's own view state, so it
        // returns to where a person left it. Restoring it is not a Pane selection, so it asks the
        // server for nothing: a publication must never start a retained shell.
        if let Err(error) = self.tabs.activate_tab(active_tab_id) {
            Self::report_tab_error("restore the Active", error);
        }
        let view = self.tabs.tab(tab_id)?.clone();
        view.update(cx, |view, cx| {
            view.deactivate(cx);
        });
        self.binding.register(tab_id, tab.id);
        self.sync_terminal_focus_blocker(cx);
        Some(tab_id)
    }

    /// Asks the server for another Tab in this Workspace from the Tab `opener`, the Active Tab or
    /// the Tab whose menu asked, and right after it when the Tab Settings say so. Closing the new
    /// Tab before activating another Tab returns to `opener`.
    fn request_tab(&mut self, opener: TabId, window: &mut Window, cx: &mut Context<Self>) {
        let binding = &self.binding;
        self.tab_selector_pressed = None;
        let Some(view) = self.tabs.tab(opener) else {
            return;
        };
        let view = view.read(cx);
        let Some(source) = view.core_pane(view.focused_pane_id()) else {
            return;
        };
        let position = (opens_next_to_active_tab(cx) && binding.shared_order())
            .then(|| binding.core_tab(opener))
            .flatten()
            .map(spaceterm_core::hierarchy::TabPosition::After);
        let submission = binding.create_tab(source, position);
        let created =
            self.present_tab_submission(submission, "Couldn\u{2019}t Create Tab", None, window, cx);
        if let Some(opened) = created.and_then(|created| self.binding.local_tab(created)) {
            self.tabs.record_opener(opened, opener);
        }
    }

    /// Records where the Pane `pane_id`, carried out of the Tab `source`, lands if released at
    /// `pointer` over the Tab bar at `bar`. Over another Tab's middle it joins that Tab, which
    /// shows the selected chip. Anywhere else on the bar the Tabs open a gap where it becomes a
    /// new Tab, and its picture becomes a lifted Tab.
    fn drag_pane_over_tab_bar(
        &mut self,
        source: gpui::EntityId,
        pane_id: PaneId,
        pointer: gpui::Point<Pixels>,
        bar: gpui::Bounds<Pixels>,
        cx: &mut Context<Self>,
    ) {
        self.tab_bar_bounds = Some(bar);
        let Some((carrier, view)) = self
            .tabs
            .iter()
            .find(|(_, view)| {
                view.entity_id() == source && view.read(cx).dragged_pane() == Some(pane_id)
            })
            .map(|(tab_id, view)| (tab_id, view.clone()))
        else {
            return;
        };
        self.pane_strip_drag = Some((source, pane_id, pointer));
        let ids = self.visible_tab_ids();
        let drop = self.strip_drop_at(carrier, pointer, bar, cx);
        let slot = self.tab_bar_scroll_handle.bounds_for_item(0);
        let gap = match drop {
            Some(StripDrop::NewTab { position }) => slot.map(|slot| (position, slot.size.width)),
            _ => None,
        };
        self.tab_reorder.hold_incoming(&ids, gap, cx);
        let face = match (drop, slot) {
            (Some(StripDrop::Tab(_)), _) => DragFace::Joining {
                below: bar.bottom(),
            },
            // The picture takes the width the new Tab lands at.
            (Some(StripDrop::NewTab { .. }), Some(slot)) => DragFace::Tab {
                top: slot.origin.y,
                size: gpui::size(
                    self.tab_reorder
                        .incoming_length()
                        .unwrap_or(slot.size.width),
                    slot.size.height,
                ),
            },
            _ => DragFace::Pane,
        };
        let tab_face = matches!(face, DragFace::Tab { .. })
            .then(|| view.read(cx).dragged_pane_identity())
            .flatten()
            .map(|identity| {
                let manager = cx.entity().downgrade();
                Rc::new(move |size, window: &mut Window, cx: &mut App| {
                    manager
                        .upgrade()
                        .map(|owner| {
                            owner.read(cx).render_lifted_face(
                                TabId::NONE,
                                identity.clone(),
                                false,
                                Some(size),
                                manager.clone(),
                                window,
                                cx,
                            )
                        })
                        .unwrap_or_else(|| div().into_any_element())
                }) as Rc<TabFace>
            });
        view.read(cx).present_pane_drag_face(face, tab_face);
        if self.pane_strip_drop != drop {
            self.pane_strip_drop = drop;
            cx.notify();
        }
    }

    /// What a Pane carried out of Tab `carrier` does if released at `pointer` over the Tab bar
    /// at `bar`, as the strip is drawn now.
    fn strip_drop_at(
        &self,
        carrier: TabId,
        pointer: gpui::Point<Pixels>,
        bar: gpui::Bounds<Pixels>,
        cx: &App,
    ) -> Option<StripDrop> {
        if !bar.contains(&pointer) {
            return None;
        }
        match self.tab_middle_at(pointer, cx) {
            // A Pane dropped on its own Tab stays where it is.
            Some(tab_id) if tab_id == carrier => None,
            Some(tab_id) if self.takes_pane(tab_id, cx) => Some(StripDrop::Tab(tab_id)),
            // A Tab without room takes nothing, and its middle is no gap either.
            Some(_) => None,
            None => {
                let ids = self.visible_tab_ids();
                self.tab_reorder
                    .incoming_position(&self.tab_bar_scroll_handle, &ids, pointer)
                    .map(|position| StripDrop::NewTab { position })
            }
        }
    }

    /// The Tab joined by a drop at this moment, which shows the selected chip.
    fn join_target(&self, cx: &App) -> Option<TabId> {
        if !cx.has_active_drag() {
            return None;
        }
        match self.pane_strip_drop {
            Some(StripDrop::Tab(tab_id)) => Some(tab_id),
            _ => self.tab_strip_merge,
        }
    }

    /// Whether Tab `tab_id` has room for one more Pane beside its Focused Pane.
    fn takes_pane(&self, tab_id: TabId, cx: &App) -> bool {
        self.tabs.tab(tab_id).is_some_and(|view| {
            let incoming = view.read(cx).minimum_pane_size();
            self.takes(tab_id, incoming, cx)
        })
    }

    /// Whether Tab `tab_id` has room beside its Focused Pane for content at least `incoming` in
    /// size, on the stage the Active Tab measured, which every Tab of this strip shares.
    fn takes(&self, tab_id: TabId, incoming: crate::domain::PaneSize, cx: &App) -> bool {
        let stage = self.tabs.active_tab().read(cx).pane_layout_size();
        self.tabs
            .tab(tab_id)
            .zip(stage)
            .is_some_and(|(view, stage)| view.read(cx).can_take(incoming, stage, cx))
    }

    /// The Tab whose middle the dragged Tab `tab_id` covers at `pointer`, when it has room for
    /// the dragged Tab's Panes.
    fn strip_merge_target(
        &self,
        tab_id: TabId,
        pointer: gpui::Point<Pixels>,
        cx: &App,
    ) -> Option<TabId> {
        let ids = self.visible_tab_ids();
        let target = self.tab_reorder.covered_item(
            &self.tab_bar_scroll_handle,
            &ids,
            pointer,
            TAB_MERGE_SHARE,
        )?;
        let incoming = self.merged_minimum(tab_id, cx)?;
        self.takes(target, incoming, cx).then_some(target)
    }

    /// The smallest room Tab `tab_id`'s Panes need once a merge places them, from the order and
    /// sides the server keeps for them, which is how every Tab receiving them arranges them.
    fn merged_minimum(&self, tab_id: TabId, cx: &App) -> Option<crate::domain::PaneSize> {
        let core = self.binding.core_tab(tab_id)?;
        let workspace = self.binding.presentation_workspace()?;
        let panes = &workspace.tabs.iter().find(|tab| tab.id == core)?.panes;
        let placements: Vec<_> = panes
            .iter()
            .enumerate()
            .skip(1)
            .map(|(index, pane)| {
                let beside = pane
                    .source
                    .and_then(|source| panes[..index].iter().position(|p| p.id == source))
                    .unwrap_or(0);
                (beside, super::tab_view::side_edge(pane.side))
            })
            .collect();
        let minimum = self.tabs.tab(tab_id)?.read(cx).minimum_pane_size();
        crate::domain::placed_minimum_size(minimum, super::tab_view::pane_gap(cx), &placements).ok()
    }

    /// Keeps the lit Tab under the pointer while autoscroll moves the strip beneath a held
    /// drag. When the Tab leaves the pointer, the gap follows the pointer again.
    fn refresh_strip_merge(&mut self, cx: &mut Context<Self>) {
        let (Some(tab_id), Some(pointer)) = (
            self.tab_reorder.dragged(),
            self.tab_reorder.lifted_pointer(),
        ) else {
            return;
        };
        if self.tab_over_layout || self.tab_strip_merge.is_none() {
            return;
        }
        let merge = self.strip_merge_target(tab_id, pointer, cx);
        if merge != self.tab_strip_merge {
            self.tab_strip_merge = merge;
            if merge.is_none() {
                let ids = self.visible_tab_ids();
                self.tab_reorder
                    .track(&self.tab_bar_scroll_handle, &ids, pointer, cx);
            }
            cx.notify();
        }
    }

    /// The shown Tab whose drawn middle half holds `pointer`, as where a drop joins that Tab.
    fn tab_middle_at(&self, pointer: gpui::Point<Pixels>, cx: &App) -> Option<TabId> {
        let items = &self.tab_bar_scroll_handle;
        // The strip clips Tabs scrolled out of view, so only a shown Tab takes a drop.
        if !items.bounds().contains(&pointer) {
            return None;
        }
        // Only the face a Tab shows takes a drop, never a gap its slot holds open, such as the
        // one a Pane opens as it would become a new Tab there.
        let ids = self.visible_tab_ids();
        ids.iter()
            .zip(self.tab_reorder.shown_faces(items, &ids, cx))
            .find(|(_, face)| {
                face.is_some_and(|face| {
                    let inset = face.size.width * (1.0 - TAB_MERGE_SHARE) / 2.0;
                    pointer.x >= face.left() + inset && pointer.x <= face.right() - inset
                })
            })
            .map(|(tab_id, _)| *tab_id)
    }

    /// Ends a Pane drag that no Pane took. A release over another Tab moves the Pane into that
    /// Tab, beside its Focused Pane; a release elsewhere on the Tab bar moves it into a new Tab.
    fn drop_pane(
        &mut self,
        tab_id: TabId,
        pane_id: PaneId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use spaceterm_core::hierarchy::{PaneDestination, Side};

        let ids = self.visible_tab_ids();
        // A release does what the strip shows under the release pointer now, which a strip
        // moving beneath a still pointer can have changed.
        self.pane_strip_drag = None;
        let drop = self.pane_strip_drop.take().and_then(|_| {
            let bar = self.tab_bar_bounds?;
            self.strip_drop_at(tab_id, window.mouse_position(), bar, cx)
        });
        // Only a new Tab that lands takes the gap held open for it; every other release closes
        // it, whatever stops the move.
        self.tab_reorder.hold_incoming(&ids, None, cx);
        let Some(drop) = drop else {
            return;
        };
        cx.notify();
        let Some(view) = self.tabs.tab(tab_id) else {
            return;
        };
        let (Some(tab), Some(pane)) = (
            self.binding.core_tab(tab_id),
            view.read(cx).core_pane(pane_id),
        ) else {
            return;
        };
        let destination = match drop {
            StripDrop::NewTab { position } if self.binding.shared_order() => {
                if let Some(landing) = ids.get(position) {
                    let Some(landing) = self.binding.core_tab(*landing) else {
                        return;
                    };
                    PaneDestination::NewTabBefore(landing)
                } else {
                    PaneDestination::NewTab
                }
            }
            StripDrop::NewTab { .. } => PaneDestination::NewTab,
            StripDrop::Tab(target) => {
                // The stage or the Tab can have changed since the drop target appeared.
                if !self.takes_pane(target, cx) {
                    return;
                }
                let Some(view) = self.tabs.tab(target).map(|view| view.read(cx)) else {
                    return;
                };
                let (Some(into), Some(beside)) = (
                    self.binding.core_tab(target),
                    view.core_pane(view.focused_pane_id()),
                ) else {
                    return;
                };
                PaneDestination::Beside {
                    tab: into,
                    pane: beside,
                    side: Side::Right,
                }
            }
        };
        let submission = self.binding.move_pane(tab, pane, destination);
        let opened = (!matches!(drop, StripDrop::NewTab { .. })).then_some(pane);
        let created = self.present_tab_submission(
            submission,
            "Couldn\u{2019}t Move Pane",
            opened,
            window,
            cx,
        );
        // The new Tab takes the place of the gap the strip held open for it, without growing in
        // again, and the strip shows it there.
        if let StripDrop::NewTab { position } = drop
            && let Some(new_tab) = created.and_then(|target| self.binding.local_tab(target))
        {
            if !self.binding.shared_order() {
                self.move_tab(new_tab, position, window, cx);
            }
            self.tab_reorder.land_incoming(new_tab, position);
            self.scroll_active_tab_into_view();
        }
    }

    /// Opens the Tab a submitted edit creates, or else the Pane `opened` it moves, or explains
    /// under `title` why the edit could not be submitted.
    fn present_tab_submission(
        &mut self,
        submission: super::workspaces::WorkspaceSubmission,
        title: &'static str,
        opened: Option<spaceterm_core::hierarchy::Id>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<spaceterm_core::hierarchy::Id> {
        use super::workspaces::WorkspaceSubmission;

        let edits = self.binding.edits();
        let mut created = None;
        if let WorkspaceSubmission::Refused(reason) = submission {
            let detail = match reason {
                super::workspaces::WorkspaceRefusalReason::Offline => "Reconnect, then try again.",
                super::workspaces::WorkspaceRefusalReason::Pending => {
                    "Wait for the current changes to finish, then try again."
                }
                super::workspaces::WorkspaceRefusalReason::Value => {
                    "A name or directory is too long."
                }
            };
            let _ = Alert::new(
                ModalId::new("workspace-tab-unavailable"),
                "Tab change unavailable",
                title,
                detail,
                vec![ModalAction::new(
                    (),
                    "OK",
                    ModalActionRole::Cancel,
                    "workspace-tab-unavailable-ok",
                )],
            )
            .intent(AlertIntent::Warning)
            .present(window, cx, |_, _| {});
        } else {
            let presentation = edits.take_presentation();
            let workspace = self.binding.presentation_workspace();
            let target = presentation
                .map(|event| event.target)
                .or(opened)
                .map(|target| edits.canonical(target));
            if let Some(workspace) = workspace {
                self.reconcile(
                    &workspace,
                    super::workspaces::WorkspaceRemoval::Published,
                    window,
                    cx,
                );
            }
            if let Some(target) = target {
                self.open_accepted(target, window, cx);
            }
            created = target;
        }
        cx.notify();
        created
    }

    fn forget_tab(&mut self, tab_id: TabId) {
        self.binding.forget(tab_id);
    }

    /// Whether a refusal returned `tab_id`, or its Pane `pane_id`, the selection while something
    /// else held the keyboard its close had moved, which the keyboard now owes it. Asking clears
    /// both records.
    pub(crate) fn take_returned_keyboard(
        &mut self,
        tab_id: TabId,
        pane_id: Option<PaneId>,
        cx: &mut App,
    ) -> bool {
        let tab = self
            .returned_keyboard
            .take_if(|returned| *returned == tab_id)
            .is_some();
        let pane = pane_id.is_some_and(|pane_id| {
            self.tabs
                .tab(tab_id)
                .is_some_and(|view| view.update(cx, |view, _| view.take_returned_keyboard(pane_id)))
        });
        tab || pane
    }

    /// Whether closing Tab `tab_id`, or only its Pane `pane_id`, removes the control `focus`.
    pub(crate) fn close_removes_focus(
        &self,
        tab_id: TabId,
        pane_id: Option<PaneId>,
        focus: &gpui::FocusHandle,
        window: &Window,
        cx: &App,
    ) -> bool {
        self.tabs.tab(tab_id).is_some_and(|view| {
            view.read(cx)
                .close_removes_focus(pane_id, focus, window, cx)
        })
    }

    /// Whether the keyboard rests in one of this strip's Tabs or their Panes.
    pub(crate) fn holds_keyboard(&self, window: &Window, cx: &App) -> bool {
        self.tabs
            .iter()
            .any(|(_, view)| view.read(cx).holds_keyboard(window, cx))
    }

    /// Presents the Repository Status the server read for every Pane in this strip.
    pub(crate) fn present_repositories(
        &mut self,
        view: &dyn Fn(spaceterm_core::hierarchy::Id) -> crate::repository_status::RepositoryView,
        cx: &mut Context<Self>,
    ) {
        let tabs: Vec<_> = self.tabs.iter().map(|(_, tab)| tab.clone()).collect();
        for tab in tabs {
            tab.update(cx, |tab, cx| tab.present_repositories(view, cx));
        }
    }

    /// Presents the Terminal Metadata the server published for every Pane in this strip,
    /// including Tabs this client never opened.
    pub(crate) fn present_metadata<'p>(
        &mut self,
        published: &dyn Fn(
            spaceterm_core::hierarchy::Id,
        ) -> Option<(
            crate::ui::terminal_pane::CoreSessionRun,
            &'p spaceterm_core::pane::metadata::Snapshot,
        )>,
        cx: &mut Context<Self>,
    ) {
        let tabs: Vec<_> = self.tabs.iter().map(|(_, tab)| tab.clone()).collect();
        for tab in tabs {
            tab.update(cx, |tab, cx| tab.present_metadata(published, cx));
        }
    }

    /// The server identity of one Tab this strip presents.
    pub(crate) fn core_tab(&self, tab_id: TabId) -> Option<spaceterm_core::hierarchy::Id> {
        self.binding.core_tab(tab_id)
    }

    /// The server identity of one Pane in one of this strip's Tabs.
    pub(crate) fn core_pane(
        &self,
        tab_id: TabId,
        pane_id: PaneId,
        cx: &App,
    ) -> Option<spaceterm_core::hierarchy::Id> {
        self.tabs.tab(tab_id)?.read(cx).core_pane(pane_id)
    }

    /// Whether the Pane `core`, which this strip presents, is still starting its Terminal
    /// Session.
    pub(crate) fn pane_shell_starting(
        &self,
        core: spaceterm_core::hierarchy::Id,
        cx: &App,
    ) -> bool {
        self.tabs
            .iter()
            .find_map(|(_, view)| view.read(cx).pane_shell_starting(core))
            .unwrap_or(false)
    }

    pub(crate) fn pane_closes_directly(
        &self,
        core: spaceterm_core::hierarchy::Id,
        live_session: bool,
        cx: &App,
    ) -> bool {
        self.tabs
            .iter()
            .find_map(|(_, view)| view.read(cx).pane_closes_directly(core, live_session, cx))
            .unwrap_or(false)
    }

    pub(crate) fn submitting_line(
        &self,
        core: spaceterm_core::hierarchy::Id,
        cx: &App,
    ) -> Option<async_channel::Receiver<()>> {
        self.tabs
            .iter()
            .find_map(|(_, view)| view.read(cx).submitting_line(core))
    }

    /// Delivers the Active Tab's Focused Pane exit, as its Terminal Session does when the server
    /// ends it.
    #[cfg(test)]
    pub(crate) fn exit_pane_for_test(&mut self, cx: &mut Context<Self>) {
        self.tabs
            .active_tab()
            .clone()
            .update(cx, |view, cx| view.exit_focused_pane_for_test(cx));
    }

    fn strip_controls(&self) -> WorkspaceStripControls {
        let editability = self.binding.editability();
        WorkspaceStripControls {
            edits: editability.available(),
            reorder: !self.binding.shared_order() || editability.available(),
            edits_reason: editability.explanation(),
        }
    }
}

fn tab_menu_entries(
    active: bool,
    closing: bool,
    first: bool,
    last: bool,
    binding: WorkspaceStripControls,
    presentation: &crate::desktop_profile::DesktopPresentation,
) -> Vec<MenuEntry<TabMenuCommand>> {
    // A Workspace's creations and Tab close wait for the server.
    let edits = binding.edits;
    let child_launch_available = edits;
    let with_shortcut =
        |entry: MenuEntry<TabMenuCommand>, action: &dyn gpui::Action| match presentation
            .shortcut(action)
            .filter(|_| active)
        {
            Some(shortcut) => entry.shortcut(shortcut),
            None => entry,
        };
    vec![
        with_shortcut(
            MenuEntry::action("New Tab", TabMenuCommand::NewTab),
            &NewTab,
        )
        .icon(|foreground, size| {
            Icon::new(IconName::SquarePlus, size, foreground).into_any_element()
        })
        // A Tab this client is closing opens nothing beside or from it.
        .disabled(!child_launch_available || closing)
        .debug_selector("tab-menu-row-new-tab"),
        MenuEntry::separator(),
        with_shortcut(
            MenuEntry::action("Split Right", TabMenuCommand::SplitRight),
            &SplitRight,
        )
        .disabled(!child_launch_available)
        .icon(|foreground, size| Icon::new(IconName::Columns2, size, foreground).into_any_element())
        .debug_selector("tab-menu-row-split-right"),
        with_shortcut(
            MenuEntry::action("Split Down", TabMenuCommand::SplitDown),
            &SplitDown,
        )
        .disabled(!child_launch_available)
        .icon(|foreground, size| Icon::new(IconName::Rows2, size, foreground).into_any_element())
        .debug_selector("tab-menu-row-split-down"),
        MenuEntry::separator(),
        with_shortcut(
            MenuEntry::action("Move Tab Left", TabMenuCommand::MoveLeft),
            &MoveTabLeft,
        )
        .disabled(first || !binding.reorder)
        .icon(|foreground, size| {
            Icon::new(IconName::ArrowLeft, size, foreground).into_any_element()
        })
        .debug_selector("tab-menu-row-move-left"),
        with_shortcut(
            MenuEntry::action("Move Tab Right", TabMenuCommand::MoveRight),
            &MoveTabRight,
        )
        .disabled(last || !binding.reorder)
        .icon(|foreground, size| {
            Icon::new(IconName::ArrowRight, size, foreground).into_any_element()
        })
        .debug_selector("tab-menu-row-move-right"),
        MenuEntry::separator(),
        with_shortcut(
            MenuEntry::action("Close Tab", TabMenuCommand::Close),
            &CloseTab,
        )
        .destructive(edits)
        .disabled(!edits)
        .icon(|foreground, size| Icon::new(IconName::X, size, foreground).into_any_element())
        .debug_selector("tab-menu-row-close"),
    ]
}

/// Whether New Tab opens the Tab right after the Active Tab, read when a person asks for one so
/// an open window follows the Setting.
fn opens_next_to_active_tab(cx: &App) -> bool {
    cx.try_global::<super::appearance_runtime::AppearanceRuntime>()
        .is_some_and(|runtime| {
            runtime
                .settings
                .snapshot()
                .candidate
                .tabs
                .open_next_to_active_tab
        })
}

fn title_bar_control_focus_ring(appearance: &super::appearance::ChromeAppearance) -> Color {
    appearance.title_bar_controls.colors.focus_ring
}

fn create_tab_shortcut(
    presentation: &crate::desktop_profile::DesktopPresentation,
) -> Option<gpui::SharedString> {
    presentation.shortcut(&crate::ui::NewTab)
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::path::PathBuf;
    use std::rc::Rc;
    use std::sync::Arc;

    use gpui::{
        Modifiers, MouseDownEvent, MouseExitEvent, MouseUpEvent, ScrollDelta, ScrollWheelEvent,
        TestAppContext, TouchPhase, VisualTestContext, point,
    };

    use super::*;

    #[test]
    fn create_tab_tooltip_should_use_the_host_neutral_profile_shortcut() {
        assert_eq!(
            create_tab_shortcut(&crate::desktop_profile::testing_presentation()),
            Some("Primary+T".into())
        );
    }

    fn prepared_opposing_title_bar(
        root: Color,
        title_bar: Color,
        increase_contrast: bool,
        show_borders: bool,
    ) -> super::super::appearance::ChromeAppearance {
        use crate::appearance::{
            AppearanceGeneration, AppearancePreferences, AvailableFonts, CompositionCapabilities,
            SystemAppearance, ThemeCatalog,
        };

        let mut resolved = ThemeCatalog::default()
            .resolve(
                AppearanceGeneration::INITIAL,
                &AppearancePreferences::default(),
                SystemAppearance::unavailable().with_composition(CompositionCapabilities {
                    increase_contrast,
                    show_borders,
                    ..CompositionCapabilities::new(true, true)
                }),
                &AvailableFonts::default(),
            )
            .unwrap();
        let chrome = Arc::make_mut(&mut resolved.chrome);
        chrome.colors.background = root;
        chrome.colors.title_bar_background = title_bar;
        chrome.colors.title_bar_inactive_background = title_bar;
        chrome.colors.tab_inactive_background = title_bar;
        chrome.colors.focus_ring = title_bar;
        chrome.colors.tab_active_border = title_bar;
        super::super::appearance::ChromeAppearance::prepare(&resolved.chrome)
    }

    #[test]
    fn title_bar_controls_use_focus_paint_prepared_for_their_actual_host() {
        let appearance = prepared_opposing_title_bar(Color::BLACK, Color::WHITE, true, false);
        let host = appearance.control_host_background(spaceterm_ui::ControlHost::TitleBar);
        let focus = title_bar_control_focus_ring(&appearance).source_over(host);
        assert!(
            focus.contrast_ratio(host) >= 4.5,
            "TitleBar focus {focus:?} must reach 4.5:1 on its final host {host:?}"
        );

        let presentation = TabChromePresentation::resolve(true, false, &appearance.colors);
        let selected = appearance
            .materials
            .paint(
                crate::appearance::SurfaceRole::Surface,
                presentation.background,
                presentation.active_tab_background,
            )
            .source_over(host);
        assert!(selected.contrast_ratio(host) >= 1.4);
    }

    #[test]
    fn show_borders_prepares_tab_edges_for_the_title_bar_host() {
        let appearance = prepared_opposing_title_bar(Color::WHITE, Color::BLACK, false, true);
        let presentation = TabChromePresentation::resolve(true, true, &appearance.colors);
        let host = appearance.control_host_background(spaceterm_ui::ControlHost::TitleBar);
        let chip = presentation
            .tab_chip_paint(false)
            .raised_on(&appearance, presentation.background);
        let background = chip.fill.unwrap_or(Color::rgba(0)).source_over(host);
        let edge = chip
            .rim
            .expect("Show Borders must retain an unselected Tab edge");
        let rendered_edge = edge.source_over(background);
        assert!(
            rendered_edge.contrast_ratio(background) >= 3.0,
            "unselected Tab edge {rendered_edge:?} must reach 3:1 on its final TitleBar background {background:?}"
        );
    }

    #[test]
    fn active_window_tab_chrome_should_resolve_authored_semantic_roles() {
        let colors = ChromeColors::default();
        let presentation = TabChromePresentation::resolve(true, false, &colors);

        assert_eq!(
            presentation,
            TabChromePresentation {
                window_active: true,
                show_borders: false,
                background: colors.title_bar_background,
                active_tab_background: colors.tab_active_background,
                active_tab_border: colors.tab_active_border,
                active_tab_hover_background: colors.tab_active_hover_background,
                active_tab_hover_border: colors.tab_active_border,
                active_tab_hover_foreground: colors.tab_active_hover_foreground,
                active_tab_hover_icon: colors.tab_active_hover_icon,
                inactive_tab_background: colors.tab_inactive_background,
                active_tab_foreground: colors.tab_active_foreground,
                inactive_tab_foreground: colors.tab_inactive_foreground,
                active_tab_icon: colors.tab_active_icon,
                inactive_tab_icon: colors.tab_inactive_icon,
                hover_background: colors.tab_hover_background,
                hover_foreground: colors.tab_hover_foreground,
                hover_icon: colors.tab_hover_icon,
                tab_separator: colors.tab_separator,
            }
        );
    }

    #[test]
    fn inactive_window_preserves_selected_tab_identity() {
        let colors = ChromeColors::default();
        let active = TabChromePresentation::resolve(true, false, &colors);

        assert_eq!(
            TabChromePresentation::resolve(false, false, &colors),
            TabChromePresentation {
                window_active: false,
                background: colors.title_bar_inactive_background,
                inactive_tab_background: colors.title_bar_inactive_background,
                ..active
            }
        );
    }

    #[test]
    fn tab_hover_paints_only_when_the_window_is_active() {
        let colors = ChromeColors {
            tab_active_background: Color::rgb(0x112233),
            tab_active_border: Color::rgb(0x223344),
            tab_active_hover_background: Color::rgb(0x2a3b4c),
            tab_active_hover_foreground: Color::rgb(0xeef0ff),
            tab_active_foreground: Color::rgb(0xddeeff),
            tab_hover_background: Color::rgb(0x556677),
            tab_hover_foreground: Color::rgb(0x99aabb),
            tab_hover_icon: Color::rgb(0x778899),
            ..ChromeColors::default()
        };
        for window_active in [true, false] {
            let presentation = TabChromePresentation::resolve(window_active, false, &colors);
            let selected = presentation.tab_chip_paint(true);
            assert_eq!(
                (
                    selected.fill,
                    selected.rim,
                    selected.hover_fill,
                    selected.hover_rim
                ),
                (
                    Some(colors.tab_active_background),
                    Some(colors.tab_active_border),
                    window_active.then_some(colors.tab_active_hover_background),
                    window_active.then_some(colors.tab_active_border),
                ),
                "window_active={window_active}: hover paint follows window activity"
            );
            assert_eq!(
                presentation.tab_hover_foreground(true),
                colors.tab_active_hover_foreground
            );
            let inactive = presentation.tab_chip_paint(false);
            assert_eq!(
                (inactive.rim, inactive.hover_fill, inactive.hover_rim),
                (
                    None,
                    window_active.then_some(colors.tab_hover_background),
                    None
                ),
                "window_active={window_active}: only the Active Tab should carry a rim"
            );
            assert_eq!(
                presentation.tab_hover_foreground(false),
                colors.tab_hover_foreground
            );
            let close = presentation.close_control_style(
                true,
                true,
                &colors,
                crate::appearance::SurfaceMaterials::OPAQUE,
            );
            assert_eq!(
                close.hovered().background(),
                if window_active {
                    gpui_color(colors.tab_hover_background)
                } else {
                    gpui::rgba(0)
                },
                "window_active={window_active}: Close hover paint follows window activity"
            );
            assert_eq!(
                close.hovered().foreground(),
                if window_active {
                    gpui_color(colors.tab_hover_icon)
                } else {
                    gpui_color(colors.tab_active_hover_icon)
                }
            );
            assert_eq!(
                presentation
                    .close_control_style(
                        false,
                        true,
                        &colors,
                        crate::appearance::SurfaceMaterials::OPAQUE,
                    )
                    .normal()
                    .foreground(),
                gpui_color(colors.tab_hover_icon),
                "window_active={window_active}: the revealed inactive-Tab Close glyph should follow the Tab hover paint"
            );
        }
    }

    #[test]
    fn show_borders_outlines_unselected_tabs_without_restoring_inactive_hover() {
        let colors = ChromeColors {
            tab_active_border: Color::rgb(0x223344),
            tab_hover_background: Color::rgb(0x556677),
            ..ChromeColors::default()
        };

        let active = TabChromePresentation::resolve(true, true, &colors).tab_chip_paint(false);
        assert_eq!(active.rim, Some(colors.tab_active_border));
        assert_eq!(active.hover_rim, Some(colors.tab_active_border));

        let inactive = TabChromePresentation::resolve(false, true, &colors).tab_chip_paint(false);
        assert_eq!(inactive.rim, Some(colors.tab_active_border));
        assert_eq!(inactive.hover_fill, None);
        assert_eq!(inactive.hover_rim, None);
    }

    #[test]
    fn built_in_active_tab_should_use_its_authored_chip_material_and_edge() {
        use crate::appearance::{Appearance, builtin_chrome_base};

        for appearance in [Appearance::Light, Appearance::Dark] {
            let colors = builtin_chrome_base(appearance);
            let presentation = TabChromePresentation::resolve(true, false, &colors);
            let chip = presentation.tab_chip_paint(true);

            assert_eq!(
                (chip.fill, chip.rim, chip.hover_fill, chip.hover_rim),
                (
                    Some(colors.tab_active_background),
                    Some(colors.tab_active_border),
                    Some(colors.tab_active_hover_background),
                    Some(colors.tab_active_border),
                ),
                "{appearance:?} Active Tab chip should use its own authored states"
            );
            assert_eq!(
                (
                    presentation.tab_foreground(true),
                    presentation.tab_hover_foreground(true),
                ),
                (
                    colors.row_selected_foreground,
                    colors.row_selected_hover_foreground,
                ),
                "{appearance:?} Active Tab title should match a selected navigation label"
            );
            assert!(
                colors.tab_active_border.a > 0,
                "{appearance:?} Active Tab should carry the chip hairline"
            );
            assert_eq!(
                chip.hover_fill == chip.fill,
                appearance == Appearance::Light,
                "Light uses the prepared hover rim; Dark retains its hovered fill"
            );
            assert_eq!(
                chip.fill == Some(colors.row_selected_background),
                appearance == Appearance::Light,
                "Light should share its selected fill across Tab and row hosts"
            );
            let tab_step = i32::from(colors.tab_active_background.r)
                - i32::from(colors.title_bar_background.r);
            let row_step = i32::from(colors.navigation_selected_background.r)
                - i32::from(colors.panel_background.r);
            assert!(
                tab_step * row_step > 0,
                "{appearance:?} Active Tab should follow the navigation selection direction"
            );
        }
    }

    #[test]
    fn built_in_tab_separator_should_be_visible_but_quiet_on_both_title_bar_surfaces() {
        use crate::appearance::{Appearance, builtin_chrome_base};

        const MINIMUM_SEPARATOR_CONTRAST: f64 = 1.4;
        const MAXIMUM_SEPARATOR_CONTRAST: f64 = 3.0;

        for appearance in [Appearance::Light, Appearance::Dark] {
            let colors = builtin_chrome_base(appearance).opaque_presentation();
            for (window_active, surface) in [
                (true, colors.title_bar_background),
                (false, colors.title_bar_inactive_background),
            ] {
                let presentation = TabChromePresentation::resolve(window_active, false, &colors);
                let bar = presentation.background;
                assert_eq!(bar, surface);
                let separator = presentation.tab_separator.source_over(bar);
                let contrast = separator.contrast_ratio(bar);
                assert!(
                    (MINIMUM_SEPARATOR_CONTRAST..=MAXIMUM_SEPARATOR_CONTRAST).contains(&contrast),
                    "{appearance:?} window_active={window_active}: separator contrast {contrast:.2} \
                     should be visible but quiet"
                );
                assert!(
                    contrast
                        < presentation
                            .tab_foreground(false)
                            .source_over(bar)
                            .contrast_ratio(bar),
                    "{appearance:?} window_active={window_active}: separator should stay quieter \
                     than an inactive Tab title"
                );
            }
        }
    }

    #[test]
    fn tab_separator_width_should_cover_at_least_one_device_pixel_at_every_display_scale() {
        for scale in [1.0_f32, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0] {
            let device = TAB_SEPARATOR_WIDTH * scale;
            assert!(
                device.floor() >= 1.0,
                "a {TAB_SEPARATOR_WIDTH}-point separator covers {device} device pixels at {scale}x"
            );
        }
    }

    #[test]
    fn tab_close_control_should_share_parent_at_rest_and_keep_direct_interaction_states() {
        let colors = ChromeColors {
            tab_active_background: Color::rgb(0x445566),
            tab_active_hover_background: Color::rgb(0x667788),
            tab_hover_background: Color::rgb(0x778899),
            tab_active_icon: Color::rgb(0x112233),
            tab_hover_icon: Color::rgb(0x334455),
            ..ChromeColors::default()
        };
        let colors = colors.opaque_presentation();
        for window_active in [false, true] {
            let presentation = TabChromePresentation::resolve(window_active, false, &colors);
            let style = presentation.close_control_style(
                true,
                false,
                &colors,
                crate::appearance::SurfaceMaterials::OPAQUE,
            );
            assert_eq!(style.normal().background(), rgba(0));
            assert_eq!(
                style.hovered().background(),
                if window_active {
                    gpui_color(colors.tab_hover_background)
                } else {
                    rgba(0)
                }
            );
            assert_eq!(
                style.pressed().background(),
                gpui_color(colors.tab_hover_background)
            );
            assert_eq!(
                style.normal().foreground(),
                gpui_color(colors.tab_active_icon)
            );
            assert_eq!(
                style.hovered().foreground(),
                if window_active {
                    gpui_color(colors.tab_hover_icon)
                } else {
                    gpui_color(colors.tab_active_icon)
                }
            );
            assert_eq!(
                style.pressed().foreground(),
                gpui_color(colors.tab_hover_icon)
            );

            for active in [true, false] {
                let style = presentation.close_control_style(
                    active,
                    true,
                    &colors,
                    crate::appearance::SurfaceMaterials::OPAQUE,
                );
                assert_eq!(
                    style.normal().background(),
                    rgba(0),
                    "window_active={window_active} active={active}: the revealed Close control should leave the parent Tab surface continuous"
                );
                assert_eq!(
                    style.hovered().background(),
                    if window_active {
                        gpui_color(colors.tab_hover_background)
                    } else {
                        rgba(0)
                    },
                    "window_active={window_active} active={active}: direct hover should follow window activity"
                );
            }
        }
    }

    #[test]
    fn tab_contextual_controls_should_materialize_hover_against_their_actual_host() {
        use crate::appearance::{
            AppearanceGeneration, AppearancePreferences, AvailableFonts, CompositionCapabilities,
            SurfaceRole, SystemAppearance, ThemeCatalog,
        };

        let mut preferences = AppearancePreferences::default();
        preferences.window.opacity = 0.0;
        let resolved = ThemeCatalog::default()
            .resolve(
                AppearanceGeneration::INITIAL,
                &preferences,
                SystemAppearance::unavailable()
                    .with_composition(CompositionCapabilities::new(true, true)),
                &AvailableFonts::default(),
            )
            .unwrap();
        let appearance = super::super::appearance::ChromeAppearance::prepare(&resolved.chrome);
        let presentation = TabChromePresentation::resolve(true, false, &appearance.colors);

        let close =
            presentation.close_control_style(true, true, &appearance.colors, appearance.materials);
        let expected_close = appearance.materials.paint(
            SurfaceRole::Surface,
            presentation.active_tab_hover_background,
            presentation.hover_background,
        );
        assert!(expected_close.a < 255);
        assert_eq!(close.hovered().background(), gpui_color(expected_close));

        let create = presentation.bar_control_style(&appearance.colors, appearance.materials);
        let expected_create = appearance.materials.paint(
            SurfaceRole::Surface,
            presentation.background,
            presentation.hover_background,
        );
        assert!(expected_create.a < 255);
        assert_eq!(create.hovered().background(), gpui_color(expected_create));
    }

    fn rendered_icon_foreground(
        selector: &'static str,
        pressed: bool,
        rendered: &Cell<gpui::Rgba>,
        cx: &mut VisualTestContext,
    ) -> gpui::Rgba {
        let position = cx
            .debug_bounds(selector)
            .expect("the tab IconButton was not rendered")
            .center();
        cx.simulate_mouse_move(position, None, Modifiers::none());
        if pressed {
            cx.simulate_mouse_down(position, MouseButton::Left, Modifiers::none());
        }
        crate::ui::settle_hover(cx);
        let foreground = rendered.get();
        if pressed {
            let outside = cx
                .debug_bounds("tab-manager-content")
                .expect("Tab content was not rendered")
                .center();
            cx.simulate_mouse_move(outside, Some(MouseButton::Left), Modifiers::none());
            cx.simulate_mouse_up(outside, MouseButton::Left, Modifiers::none());
            cx.run_until_parked();
        }
        foreground
    }

    #[gpui::test]
    fn tab_icon_glyphs_should_use_hovered_and_pressed_button_foregrounds(cx: &mut TestAppContext) {
        let (manager, _records, cx) = tab_manager(cx);
        let normal = rgba(0x11_22_33_ff);
        let hovered = rgba(0x22_cc_44_ff);
        let create_icon = manager.read_with(cx, |manager, _| {
            Rc::clone(&manager.rendered_create_tab_icon)
        });
        let close_icon = manager.read_with(cx, |manager, _| {
            Rc::clone(&manager.rendered_active_close_icon)
        });
        cx.update(|window, cx| {
            let mut active = crate::ui::appearance::chrome(cx).clone();
            active.colors.tab_hover_icon = Color::rgb(0x22cc44);
            let mut inactive = active.clone();
            inactive.active = false;
            inactive.colors.tab_inactive_icon = Color::rgb(0x112233);
            cx.set_global(crate::ui::appearance::InstalledChrome {
                active: Arc::new(active),
                inactive: Arc::new(inactive),
            });
            window.refresh();
        });
        cx.run_until_parked();

        for (selector, rendered) in [
            ("create-tab-button", create_icon.as_ref()),
            ("tab-close-button-1", close_icon.as_ref()),
        ] {
            assert_eq!(
                rendered_icon_foreground(selector, false, rendered, cx),
                hovered,
                "{selector} must paint its glyph with the hovered IconButton foreground"
            );
            assert_eq!(
                rendered_icon_foreground(selector, true, rendered, cx),
                hovered,
                "{selector} must paint its glyph with the pressed IconButton foreground"
            );
        }

        cx.deactivate_window();
        cx.run_until_parked();
        assert_eq!(
            rendered_icon_foreground("create-tab-button", false, &create_icon, cx),
            normal,
            "the new-tab SVG must retain the icon tint in an inactive window"
        );
    }

    #[gpui::test]
    fn tab_close_glyph_should_suppress_hover_presentation_in_an_inactive_window(
        cx: &mut TestAppContext,
    ) {
        let (manager, _records, cx) = tab_manager(cx);
        let parent_hover = rgba(0x11_22_33_ff);
        let direct_hover = rgba(0x44_55_66_ff);
        let rendered = manager.read_with(cx, |manager, _| {
            Rc::clone(&manager.rendered_active_close_icon)
        });
        let rendered_inactive = manager.read_with(cx, |manager, _| {
            Rc::clone(&manager.rendered_inactive_close_icon)
        });
        cx.update(|window, cx| {
            let mut active = crate::ui::appearance::chrome(cx).clone();
            active.colors.tab_active_background = Color::BLACK;
            active.colors.tab_active_icon = Color::WHITE;
            active.colors.tab_active_hover_background = Color::WHITE;
            active.colors.tab_active_hover_foreground = Color::BLACK;
            active.colors.tab_active_hover_icon = Color::rgb(0x112233);
            active.colors.tab_hover_icon = Color::rgb(0x445566);
            let mut inactive = active.clone();
            inactive.active = false;
            inactive.colors.tab_active_icon = Color::rgb(0x778899);
            inactive.colors.tab_inactive_icon = Color::rgb(0x8899aa);
            cx.set_global(crate::ui::appearance::InstalledChrome {
                active: Arc::new(active),
                inactive: Arc::new(inactive),
            });
            window.refresh();
        });
        cx.run_until_parked();

        let title = cx
            .debug_bounds("tab-title-1")
            .expect("the Active Tab title was not rendered")
            .center();
        let close = cx
            .debug_bounds("tab-close-button-1")
            .expect("the Active Tab close button was not rendered")
            .center();

        cx.simulate_mouse_move(title, None, Modifiers::none());
        crate::ui::settle_hover(cx);
        assert_eq!(
            rendered.get(),
            parent_hover,
            "hovering the Active Tab title should repaint its rendered close glyph for the selected-hover fill"
        );

        cx.simulate_mouse_move(close, None, Modifiers::none());
        crate::ui::settle_hover(cx);
        assert_eq!(
            rendered.get(),
            direct_hover,
            "direct close hover should retain the IconButton's own foreground"
        );

        cx.simulate_mouse_move(title, None, Modifiers::none());
        crate::ui::settle_hover(cx);
        cx.deactivate_window();
        cx.run_until_parked();
        let inactive_resting = rendered.get();
        cx.simulate_mouse_move(title, None, Modifiers::none());
        crate::ui::settle_hover(cx);
        assert_eq!(
            rendered.get(),
            inactive_resting,
            "an inactive window should retain the resting selected-Tab close glyph"
        );

        cx.simulate_mouse_move(close, None, Modifiers::none());
        crate::ui::settle_hover(cx);
        assert_eq!(
            rendered.get(),
            inactive_resting,
            "direct hover must not repaint a control in an inactive window"
        );

        cx.update(|window, cx| {
            manager.update(cx, |manager, cx| manager.create_tab(window, cx));
        });
        cx.run_until_parked();
        let inactive_title = cx
            .debug_bounds("tab-title-1")
            .expect("the inactive Tab title was not rendered")
            .center();
        let inactive_close = cx
            .debug_bounds("tab-close-button-1")
            .expect("the inactive Tab close button was not rendered")
            .center();

        let inactive_tab_resting = rendered_inactive.get();
        cx.simulate_mouse_move(inactive_title, None, Modifiers::none());
        crate::ui::settle_hover(cx);
        assert_eq!(rendered_inactive.get(), inactive_tab_resting);
        cx.simulate_mouse_move(inactive_close, None, Modifiers::none());
        crate::ui::settle_hover(cx);
        assert_eq!(rendered_inactive.get(), inactive_tab_resting);

        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        cx.simulate_mouse_move(inactive_title, None, Modifiers::none());
        crate::ui::settle_hover(cx);
        assert_eq!(rendered_inactive.get(), direct_hover);
        cx.simulate_mouse_move(inactive_close, None, Modifiers::none());
        crate::ui::settle_hover(cx);
        assert_eq!(rendered_inactive.get(), direct_hover);
    }
    use crate::domain::PaneId;
    use crate::platform::window_movement::RecordingOperatingSystemWindowDragPlatform;
    use crate::terminal::TerminalSessionFactory;
    use crate::terminal::testing::{RecordedCall, RecordedCommand, TestTerminalSessionRecords};

    fn tab_manager(
        cx: &mut TestAppContext,
    ) -> (
        Entity<TabManager>,
        TestTerminalSessionRecords,
        &mut VisualTestContext,
    ) {
        cx.update(crate::ui::init)
            .expect("UI initialization should succeed");
        open_tab_manager(cx)
    }

    /// Renders one Tab strip on its own, within the window activity it reads.
    struct TabManagerActivityHarness {
        manager: Entity<TabManager>,
    }

    impl Render for TabManagerActivityHarness {
        fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let activity = crate::ui::appearance::window_activity(window);
            activity.mount(activity.with_scope(|| self.manager.clone()))
        }
    }

    /// A Tab strip outside any Workspace Window, presenting the scripted account-local server's
    /// Workspace, so a test sets its sidebar layout itself.
    fn standalone_tab_manager(
        cx: &mut TestAppContext,
    ) -> (Entity<TabManager>, &mut VisualTestContext) {
        let (manager, _, cx) = standalone_tab_manager_with_edits(cx);
        (manager, cx)
    }

    fn standalone_tab_manager_with_edits(
        cx: &mut TestAppContext,
    ) -> (
        Entity<TabManager>,
        Rc<crate::ui::workspaces::testing::ScriptedEdits>,
        &mut VisualTestContext,
    ) {
        use crate::ui::workspaces::testing::{ScriptedEdits, ScriptedPanes};
        use crate::ui::workspaces::{WorkspaceEditSource, WorkspacePaneSessions, WorkspaceTabs};

        let directory = PathBuf::from("/tmp/spaceterm-tab-manager-test");
        let edits = Rc::new(ScriptedEdits::applying(directory.clone()));
        let inventory = edits.applied_inventory();
        let workspace = &inventory.workspaces[0];
        let root = &workspace.tabs[0];
        let factory = WorkspaceTerminalSessionFactory::new_core(Rc::new(
            crate::ui::workspace_manager::tests::core_sessions(
                TestTerminalSessionRecords::default(),
            ),
        ));
        let panes = ScriptedPanes::connected(factory.clone());
        let sessions = WorkspacePaneSessions::with_opener(
            Rc::clone(&panes) as Rc<_>,
            &crate::ui::pane_lifecycle::PaneConstruction::testing(),
        );
        let (_, state) = crate::ui::workspaces::WorkspacePaneOpener::open(&*panes, root.root_pane)
            .expect("the Root Pane opens");
        let binding = WorkspaceTabs::new(
            WorkspaceEditSource::new(Rc::clone(&edits) as Rc<_>),
            sessions,
            workspace.id,
        );
        let root = WorkspaceRoot {
            tab: root.id,
            pane: root.root_pane,
            state,
        };
        let (harness, cx) = cx.add_window_view(|window, cx| TabManagerActivityHarness {
            manager: cx.new(|cx| {
                TabManager::new(
                    binding,
                    root,
                    factory,
                    Rc::new(RecordingOperatingSystemWindowDragPlatform::default()),
                    window,
                    cx,
                )
            }),
        });
        let manager = harness.read_with(cx, |harness, _| harness.manager.clone());
        cx.update(|window, cx| {
            window.activate_window();
            manager.update(cx, |manager, cx| manager.focus(window, cx));
        });
        cx.run_until_parked();
        (manager, edits, cx)
    }

    fn open_tab_manager(
        cx: &mut TestAppContext,
    ) -> (
        Entity<TabManager>,
        TestTerminalSessionRecords,
        &mut VisualTestContext,
    ) {
        let records = TestTerminalSessionRecords::default();
        let (manager, cx) = workspace_window_tabs(
            records.clone(),
            crate::ui::workspace_manager::tests::workspace_adapters(),
            cx,
        );
        (manager, records, cx)
    }

    /// The Tab strip of the one Workspace a Workspace Window presents from the scripted
    /// account-local server, whose Panes run in sessions `records` records.
    fn workspace_window_tabs(
        records: TestTerminalSessionRecords,
        adapters: crate::ui::WorkspaceManagerAdapters,
        cx: &mut TestAppContext,
    ) -> (Entity<TabManager>, &mut VisualTestContext) {
        let session_factory: Rc<dyn TerminalSessionFactory> =
            Rc::new(crate::ui::workspace_manager::tests::core_sessions(records));
        let (window_manager, cx) = cx.add_window_view(|window, cx| {
            crate::ui::workspace_manager::tests::local_core_manager(
                session_factory,
                PathBuf::from("/tmp/spaceterm-tab-manager-test"),
                adapters,
                crate::settings::sidebar::SidebarState::Expanded,
                window,
                cx,
            )
        });
        cx.update(|window, cx| {
            window.activate_window();
            window_manager.update(cx, |manager, cx| manager.focus(window, cx));
        });
        cx.run_until_parked();
        let manager = window_manager.read_with(cx, |manager, _| {
            manager
                .active_tab_manager()
                .expect("the window presents its server's Workspace")
        });
        (manager, cx)
    }

    fn tab_manager_with_operating_system_window_drag_platform(
        cx: &mut TestAppContext,
    ) -> (
        Entity<TabManager>,
        Rc<RecordingOperatingSystemWindowDragPlatform>,
        &mut VisualTestContext,
    ) {
        cx.update(crate::ui::init)
            .expect("UI initialization should succeed");
        let platform = Rc::new(RecordingOperatingSystemWindowDragPlatform::default());
        let (manager, cx) = workspace_window_tabs(
            TestTerminalSessionRecords::default(),
            crate::ui::WorkspaceManagerAdapters {
                window_drag: Rc::clone(&platform) as Rc<_>,
                ..crate::ui::workspace_manager::tests::workspace_adapters()
            },
            cx,
        );
        (manager, platform, cx)
    }

    fn click(selector: &'static str, cx: &mut VisualTestContext) {
        let position = cx
            .debug_bounds(selector)
            .map(|bounds| bounds.center())
            .unwrap_or_else(|| panic!("{selector} was not rendered"));
        cx.simulate_mouse_move(position, None, Modifiers::none());
        cx.simulate_click(position, Modifiers::none());
        cx.run_until_parked();
    }

    fn right_click(selector: &'static str, cx: &mut VisualTestContext) {
        let position = cx
            .debug_bounds(selector)
            .map(|bounds| bounds.center())
            .unwrap_or_else(|| panic!("{selector} was not rendered"));
        cx.simulate_mouse_move(position, None, Modifiers::none());
        cx.simulate_mouse_down(position, MouseButton::Right, Modifiers::none());
        cx.simulate_mouse_up(position, MouseButton::Right, Modifiers::none());
        cx.run_until_parked();
    }

    #[gpui::test]
    fn right_clicking_a_tab_should_open_its_menu_without_activating_it(cx: &mut TestAppContext) {
        let (manager, records, cx) = tab_manager(cx);
        click("create-tab-button", cx);
        let commands_before = records.commands().len();
        right_click("tab-item-1-inactive", cx);
        assert!(cx.debug_bounds("menu-panel-0").is_some());
        assert_eq!(
            manager.read_with(cx, |manager, _| manager.tabs.active_tab_id()),
            TabId::new(2)
        );
        assert_eq!(
            manager.read_with(cx, |manager, _| manager.terminal_focus_blocker()),
            Some(TerminalFocusBlocker::ContextMenu)
        );

        cx.simulate_keystrokes("escape");
        cx.run_until_parked();

        assert!(cx.debug_bounds("menu-panel-0").is_none());
        assert_eq!(
            manager.read_with(cx, |manager, _| manager.tabs.active_tab_id()),
            TabId::new(2)
        );
        assert!(cx.update(|window, cx| {
            manager
                .read(cx)
                .focused_terminal_has_input_focus(window, cx)
        }));
        // Only the Active Tab's terminal hears the menu give focus back. Readiness can also ask
        // inactive Panes to prepare screens without giving them input.
        let commands = records
            .commands()
            .into_iter()
            .skip(commands_before)
            .filter(|call| !matches!(call.command, RecordedCommand::SetPreparationDemand(_)))
            .collect::<Vec<_>>();
        assert!(
            commands.iter().all(|call| call.session_id == 2),
            "{commands:?}"
        );
        assert_eq!(
            commands.last(),
            Some(&RecordedCall {
                session_id: 2,
                command: RecordedCommand::Focus(true),
            })
        );
    }

    /// A Shortcut acts on the Active Tab, so only the Active Tab's menu may advertise one.
    #[gpui::test]
    fn tab_menu_should_show_shortcuts_only_for_the_active_tab(cx: &mut TestAppContext) {
        let (_manager, _records, cx) = tab_manager(cx);
        click("create-tab-button", cx);
        let rows = [
            "tab-menu-row-new-tab-shortcut",
            "tab-menu-row-split-right-shortcut",
            "tab-menu-row-split-down-shortcut",
            "tab-menu-row-move-left-shortcut",
            "tab-menu-row-move-right-shortcut",
            "tab-menu-row-close-shortcut",
        ];

        right_click("tab-item-2-active", cx);
        assert!(cx.debug_bounds("tab-menu-row-close-shortcut").is_some());
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();

        right_click("tab-item-1-inactive", cx);
        assert!(cx.debug_bounds("menu-panel-0").is_some());
        for row in rows {
            assert!(
                cx.debug_bounds(row).is_none(),
                "{row} must not advertise a Shortcut"
            );
        }
    }

    #[gpui::test]
    fn tab_menu_new_tab_should_create_and_activate_a_tab(cx: &mut TestAppContext) {
        let (manager, _records, cx) = tab_manager(cx);
        right_click("tab-item-1-active", cx);
        click("tab-menu-row-new-tab", cx);

        assert_eq!(tab_order(&manager, cx), vec![1, 2]);
        assert_eq!(
            manager.read_with(cx, |manager, _| manager.tabs.active_tab_id()),
            TabId::new(2)
        );
    }

    #[gpui::test]
    fn tab_menu_close_should_close_the_clicked_tab_not_the_active_tab(cx: &mut TestAppContext) {
        let (manager, _records, cx) = tab_manager(cx);
        click("create-tab-button", cx);
        right_click("tab-item-1-inactive", cx);
        click("tab-menu-row-close", cx);

        assert_eq!(tab_order(&manager, cx), vec![2]);
        assert_eq!(
            manager.read_with(cx, |manager, _| (
                manager.tabs.active_tab_id(),
                manager.terminal_focus_blocker()
            )),
            (TabId::new(2), None)
        );
    }

    fn pane_counts(manager: &Entity<TabManager>, cx: &mut VisualTestContext) -> Vec<usize> {
        manager.read_with(cx, |manager, cx| {
            manager
                .tabs
                .iter()
                .map(|(_, view)| view.read(cx).pane_count())
                .collect()
        })
    }

    /// Presses Pane `pane`'s focused caption beside its name and carries it along `path`.
    fn drag_focused_pane(pane: u64, path: &[gpui::Point<Pixels>], cx: &mut VisualTestContext) {
        let caption = cx
            .debug_bounds(format!("pane-caption-{pane}-focused").leak())
            .unwrap();
        let press = point(caption.left() + px(24.0), caption.center().y);
        cx.simulate_mouse_move(press, None, Modifiers::none());
        cx.simulate_mouse_down(press, MouseButton::Left, Modifiers::none());
        for position in path {
            cx.simulate_mouse_move(*position, Some(MouseButton::Left), Modifiers::none());
            cx.run_until_parked();
        }
    }

    /// The Active Tab, and the server identity of its Focused Pane.
    fn active_focus(
        manager: &Entity<TabManager>,
        cx: &mut VisualTestContext,
    ) -> (TabId, Option<spaceterm_core::hierarchy::Id>) {
        manager.read_with(cx, |manager, cx| {
            let view = manager.tabs.active_tab().read(cx);
            (
                manager.tabs.active_tab_id(),
                view.core_pane(view.focused_pane_id()),
            )
        })
    }

    #[gpui::test]
    fn dropping_a_pane_after_the_tabs_should_move_it_with_its_session_into_a_new_active_tab(
        cx: &mut TestAppContext,
    ) {
        let (manager, _records, cx) = tab_manager(cx);
        cx.dispatch_action(SplitRight);
        cx.run_until_parked();
        let (source_tab, moved) = active_focus(&manager, cx);
        let empty = cx.debug_bounds("create-tab-area").unwrap().center() + point(px(60.0), px(0.0));

        drag_focused_pane(2, &[empty, empty + point(px(1.0), px(0.0))], cx);
        // The Tabs open a gap with a landing chip, and the Pane's picture becomes a lifted Tab.
        let offered = (
            cx.debug_bounds("tab-bar-incoming-landing").is_some(),
            cx.debug_bounds("tab-preview-0-inactive").is_some(),
        );
        cx.simulate_mouse_up(empty, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();

        let (active, focused) = active_focus(&manager, cx);
        assert_eq!(
            (
                offered,
                pane_counts(&manager, cx),
                active != source_tab,
                focused
            ),
            ((true, true), vec![1, 1], true, moved)
        );
        assert!(cx.debug_bounds("tab-bar-incoming-landing").is_none());
    }

    #[gpui::test]
    fn dropping_a_pane_between_two_tabs_should_make_its_new_tab_there(cx: &mut TestAppContext) {
        let (manager, _records, cx) = tab_manager(cx);
        click("create-tab-button", cx);
        click("create-tab-button", cx);
        cx.dispatch_action(SplitRight);
        cx.run_until_parked();
        let (_, moved) = active_focus(&manager, cx);
        let first = cx.debug_bounds("tab-item-1-inactive").unwrap();
        let second = cx.debug_bounds("tab-item-2-inactive").unwrap();
        // Between Tabs 1 and 2, away from either middle.
        let between = point(first.right(), first.center().y);

        drag_focused_pane(2, &[between, between + point(px(1.0), px(0.0))], cx);
        finish_slides(cx);
        let held = (
            lit_tab(&manager, cx),
            cx.debug_bounds("tab-bar-incoming-landing")
                .map(|landing| landing.left()),
            cx.debug_bounds("tab-item-2-inactive")
                .map(|tab| tab.left() > second.left()),
        );
        cx.simulate_mouse_up(between, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();

        assert_eq!(
            (held, tab_order(&manager, cx), active_focus(&manager, cx)),
            (
                (None, Some(second.left()), Some(true)),
                vec![1, 4, 2, 3],
                (TabId::new(4), moved)
            ),
            "Tab 2 slides aside, the landing chip takes its place, and the new Tab lands there"
        );
    }

    #[gpui::test]
    fn new_tab_opens_next_to_the_active_tab_under_the_setting_and_closing_it_returns_there(
        cx: &mut TestAppContext,
    ) {
        use crate::settings::{Settings, SettingsDocument, storage::testing::MemoryStorage};
        use spaceterm_core::hierarchy::{Mutation, TabPosition};

        let mut document = SettingsDocument::default();
        document.tabs.open_next_to_active_tab = true;
        cx.update(|cx| {
            crate::ui::appearance_runtime::install(
                Settings::load(MemoryStorage::with_document(&document)),
                Rc::new(
                    crate::platform::appearance::testing::RecordingAppearancePlatform::default(),
                ),
                cx,
            )
            .unwrap();
            crate::ui::init(cx).unwrap();
        });
        let (manager, edits, cx) = standalone_tab_manager_with_edits(cx);
        edits.set_shared_tab_order();
        for _ in 0..2 {
            cx.dispatch_action(NewTab);
            cx.run_until_parked();
        }
        assert_eq!(tab_order(&manager, cx), vec![1, 2, 3]);
        cx.update(|window, cx| {
            manager.update(cx, |manager, cx| {
                manager.activate_tab(TabId::new(2), window, cx);
            });
        });
        let opener = edits.applied_inventory().workspaces[0].tabs[1].id;

        cx.dispatch_action(NewTab);
        cx.run_until_parked();

        assert!(matches!(
            edits.submitted().last(),
            Some(Mutation::CreateTab { position: Some(TabPosition::After(anchor)), .. })
                if *anchor == opener
        ));
        assert_eq!(tab_order(&manager, cx), vec![1, 2, 4, 3]);
        assert_eq!(
            manager.read_with(cx, |manager, _| manager.tabs.active_tab_id()),
            TabId::new(4)
        );

        // A second New Tab before the first is answered anchors on the first's provisional Tab.
        cx.dispatch_action(NewTab);
        cx.dispatch_action(NewTab);
        cx.run_until_parked();
        assert_eq!(tab_order(&manager, cx), vec![1, 2, 4, 5, 6, 3]);
        let mut next = edits.applied_inventory();
        let fifth = next.workspaces[0].tabs[3].id;
        assert!(matches!(
            edits.submitted().last(),
            Some(Mutation::CreateTab { position: Some(TabPosition::After(anchor)), .. })
                if *anchor == fifth
        ));

        // SpaceTerm Core removes the newest Tab, as a confirmed close publishes.
        next.workspaces[0].tabs.remove(4);
        next.revision += 1;
        edits.set_inventory(next.clone());
        cx.update(|window, cx| {
            manager.update(cx, |manager, cx| {
                manager.reconcile(
                    &next.workspaces[0],
                    super::super::workspaces::WorkspaceRemoval::Published,
                    window,
                    cx,
                );
            });
        });
        assert_eq!(tab_order(&manager, cx), vec![1, 2, 4, 5, 3]);
        assert_eq!(
            manager.read_with(cx, |manager, _| manager.tabs.active_tab_id()),
            TabId::new(5),
            "closing the new Tab returns to the Tab it opened from, not the Tab now in its place"
        );

        // An anchor this client no longer presents, such as a provisional Tab just refused,
        // asks for the new Tab after the last Tab instead.
        let source = next.workspaces[0].tabs[0].root_pane;
        let submission = manager.read_with(cx, |manager, _| {
            manager
                .binding
                .create_tab(source, Some(TabPosition::After([77; 32])))
        });
        assert!(matches!(
            submission,
            super::super::workspaces::WorkspaceSubmission::Submitted
        ));
        assert!(matches!(
            edits.submitted().last(),
            Some(Mutation::CreateTab { position: None, .. })
        ));
    }

    #[gpui::test]
    fn a_tab_menus_new_tab_opens_beside_and_from_its_tab_and_closing_it_returns_there(
        cx: &mut TestAppContext,
    ) {
        use crate::settings::{Settings, SettingsDocument, storage::testing::MemoryStorage};
        use spaceterm_core::hierarchy::{Mutation, TabPosition};

        let mut document = SettingsDocument::default();
        document.tabs.open_next_to_active_tab = true;
        cx.update(|cx| {
            crate::ui::appearance_runtime::install(
                Settings::load(MemoryStorage::with_document(&document)),
                Rc::new(
                    crate::platform::appearance::testing::RecordingAppearancePlatform::default(),
                ),
                cx,
            )
            .unwrap();
            crate::ui::init(cx).unwrap();
        });
        let (manager, edits, cx) = standalone_tab_manager_with_edits(cx);
        edits.set_shared_tab_order();
        for _ in 0..2 {
            cx.dispatch_action(NewTab);
            cx.run_until_parked();
        }
        assert_eq!(tab_order(&manager, cx), vec![1, 2, 3]);
        let first = edits.applied_inventory().workspaces[0].tabs[0].clone();

        // The menu of Tab 1, while Tab 3 is active.
        cx.update(|window, cx| {
            manager.update(cx, |manager, cx| {
                manager.perform_tab_menu_command(TabId::new(1), TabMenuCommand::NewTab, window, cx);
            });
        });
        cx.run_until_parked();

        assert!(
            matches!(
                edits.submitted().last(),
                Some(Mutation::CreateTab { source: Some(source), position: Some(TabPosition::After(anchor)), .. })
                    if *source == first.root_pane && *anchor == first.id
            ),
            "the new Tab opens beside the menu's Tab and from its Focused Pane"
        );
        assert_eq!(tab_order(&manager, cx), vec![1, 4, 2, 3]);
        assert_eq!(
            manager.read_with(cx, |manager, _| manager.tabs.active_tab_id()),
            TabId::new(4)
        );

        let mut next = edits.applied_inventory();
        next.workspaces[0].tabs.remove(1);
        next.revision += 1;
        edits.set_inventory(next.clone());
        cx.update(|window, cx| {
            manager.update(cx, |manager, cx| {
                manager.reconcile(
                    &next.workspaces[0],
                    super::super::workspaces::WorkspaceRemoval::Published,
                    window,
                    cx,
                );
            });
        });
        assert_eq!(tab_order(&manager, cx), vec![1, 2, 3]);
        assert_eq!(
            manager.read_with(cx, |manager, _| manager.tabs.active_tab_id()),
            TabId::new(1),
            "closing it returns to the menu's Tab"
        );
    }

    #[gpui::test]
    fn closing_a_new_tab_with_its_opener_in_one_publication_follows_the_close_rule(
        cx: &mut TestAppContext,
    ) {
        use spaceterm_core::hierarchy::TabPosition;

        cx.update(crate::ui::init).unwrap();
        let (manager, edits, cx) = standalone_tab_manager_with_edits(cx);
        edits.set_shared_tab_order();
        for _ in 0..2 {
            cx.dispatch_action(NewTab);
            cx.run_until_parked();
        }
        cx.update(|window, cx| {
            manager.update(cx, |manager, cx| {
                manager.activate_tab(TabId::new(1), window, cx);
            });
        });
        // N opens from A, then another client moves it so the strip reads N, B, A, C.
        cx.dispatch_action(NewTab);
        cx.run_until_parked();
        let publish = |next: &spaceterm_core::hierarchy::Inventory, cx: &mut VisualTestContext| {
            edits.set_inventory(next.clone());
            cx.update(|window, cx| {
                manager.update(cx, |manager, cx| {
                    manager.reconcile(
                        &next.workspaces[0],
                        super::super::workspaces::WorkspaceRemoval::Published,
                        window,
                        cx,
                    );
                });
            });
        };
        let mut next = edits.applied_inventory();
        let opened = next.workspaces[0].tabs[3].id;
        let opener = next.workspaces[0].tabs[0].id;
        next.workspaces[0]
            .reorder_tab(opened, TabPosition::Index(0))
            .unwrap();
        next.workspaces[0]
            .reorder_tab(opener, TabPosition::Index(2))
            .unwrap();
        next.revision += 1;
        publish(&next, cx);
        assert_eq!(tab_order(&manager, cx), vec![4, 2, 1, 3]);

        next.workspaces[0]
            .tabs
            .retain(|tab| tab.id != opened && tab.id != opener);
        next.revision += 1;
        publish(&next, cx);

        assert_eq!(tab_order(&manager, cx), vec![2, 3]);
        assert_eq!(
            manager.read_with(cx, |manager, _| manager.tabs.active_tab_id()),
            TabId::new(2),
            "a closing opener is no return; the Tab in N's place is B"
        );
    }

    #[gpui::test]
    fn dropping_a_pane_in_a_shared_gap_submits_one_positioned_move(cx: &mut TestAppContext) {
        use spaceterm_core::hierarchy::{Mutation, PaneDestination};

        cx.update(crate::ui::init).unwrap();
        let (manager, edits, cx) = standalone_tab_manager_with_edits(cx);
        edits.set_shared_tab_order();
        for _ in 0..2 {
            cx.dispatch_action(NewTab);
            cx.run_until_parked();
        }
        cx.dispatch_action(SplitRight);
        cx.run_until_parked();
        let before = edits.submitted().len();
        let landing = edits.applied_inventory().workspaces[0].tabs[1].id;
        let first = cx.debug_bounds("tab-item-1-inactive").unwrap();
        let between = point(first.right(), first.center().y);
        drag_focused_pane(2, &[between, between + point(px(1.0), px(0.0))], cx);
        finish_slides(cx);
        cx.simulate_mouse_up(between, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();

        assert!(matches!(
            &edits.submitted()[before..],
            [Mutation::MovePane { destination: PaneDestination::NewTabBefore(anchor), .. }]
                if *anchor == landing
        ));
        assert_eq!(tab_order(&manager, cx), vec![1, 4, 2, 3]);
    }

    /// Two Tabs that fill a narrow bar, the first holding a second Pane that a drag can carry.
    fn two_full_tabs_with_a_carried_pane(cx: &mut VisualTestContext) -> u64 {
        cx.simulate_resize(gpui::size(px(630.0), px(600.0)));
        cx.run_until_parked();
        click("create-tab-button", cx);
        click("tab-item-1-inactive", cx);
        cx.dispatch_action(SplitRight);
        cx.run_until_parked();
        finish_slides(cx);
        // Pane ids count within their Tab, so the split's Pane is the first Tab's second.
        2
    }

    #[gpui::test]
    fn holding_a_pane_still_over_its_opening_gap_should_draw_one_tab_and_land_it_there(
        cx: &mut TestAppContext,
    ) {
        let (manager, _records, cx) = tab_manager(cx);
        let pane = two_full_tabs_with_a_carried_pane(cx);
        // Assistive technology reads the window on every frame, as VoiceOver does.
        spaceterm_ui::a11y_testing::A11yTree::read(cx);
        cx.update(|_, cx| cx.set_global(AnimatePresence));
        let strip = cx.debug_bounds("tab-items").unwrap();
        let second = cx.debug_bounds("tab-item-2-inactive").unwrap();
        // Just inside the second Tab, where the gap opens before it and narrows both Tabs, so
        // the pointer ends up deep inside the gap without moving.
        let held = point(second.left() + px(12.0), second.center().y);

        drag_focused_pane(pane, &[held, held + point(px(1.0), px(0.0))], cx);
        let mut lit = Vec::new();
        for _ in 0..12 {
            next_frame_after(30, cx);
            spaceterm_ui::a11y_testing::A11yTree::read(cx);
            lit.push(lit_tab(&manager, cx));
        }
        let landing = cx
            .debug_bounds("tab-bar-incoming-landing")
            .expect("the place the new Tab lands must show");
        cx.simulate_mouse_up(
            held + point(px(1.0), px(0.0)),
            MouseButton::Left,
            Modifiers::none(),
        );
        cx.run_until_parked();
        let landed = cx
            .debug_bounds("tab-item-3-active")
            .expect("the release must make a new Tab rather than join one");

        assert_eq!(
            (strip.size.width, held.x - strip.left()),
            (px(356.0), px(190.0)),
            "two Tabs fill the bar, and the pointer holds 190pt into it"
        );
        assert!(
            lit.iter().all(Option::is_none),
            "a still pointer in the gap must never join the Tab the gap pushed aside, got {lit:?}"
        );
        assert_eq!(tab_order(&manager, cx), vec![1, 3, 2]);
        assert!(
            (landed.left() - landing.left()).abs() <= px(1.0),
            "the new Tab must land where its place showed, got {landed:?} for {landing:?}"
        );
    }

    #[gpui::test]
    fn a_pane_release_that_lands_no_tab_should_close_the_gap_it_opened(cx: &mut TestAppContext) {
        let (manager, _records, cx) = tab_manager(cx);
        let pane = two_full_tabs_with_a_carried_pane(cx);
        let widths = tab_widths(&manager, cx);
        let first = cx.debug_bounds("tab-item-1-active").unwrap();
        let between = point(first.right(), first.center().y);
        drag_focused_pane(pane, &[between, between + point(px(1.0), px(0.0))], cx);
        finish_slides(cx);
        assert!(cx.debug_bounds("tab-bar-incoming-landing").is_some());

        // The server stopped knowing the carried Pane's Tab, as another client's change can,
        // so the release has nothing to move.
        manager.update(cx, |manager, _| manager.binding.forget(TabId::new(1)));
        cx.simulate_mouse_up(between, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        finish_slides(cx);

        assert_eq!(
            (
                cx.debug_bounds("tab-bar-incoming-landing"),
                tab_widths(&manager, cx)
            ),
            (None, widths),
            "a release that lands no Tab must close the gap and give the Tabs back their width"
        );
    }

    #[gpui::test]
    fn a_pane_landing_early_in_a_scrolled_bar_should_keep_its_new_tab_in_view(
        cx: &mut TestAppContext,
    ) {
        let (manager, _records, cx) = tab_manager(cx);
        narrow_window(cx);
        for _ in 0..12 {
            click("create-tab-button", cx);
        }
        cx.dispatch_action(SplitRight);
        cx.run_until_parked();
        finish_slides(cx);
        // The person scrolls back to the first Tabs, leaving the Active Tab out of view.
        manager.update(cx, |manager, _| {
            manager
                .tab_bar_scroll_handle
                .set_offset(point(px(0.0), px(0.0)));
        });
        cx.update(|window, cx| window.simulate_next_frame(cx));
        cx.run_until_parked();
        let first = cx.debug_bounds("tab-item-1-inactive").unwrap();
        let between = point(first.right(), first.center().y);

        drag_focused_pane(2, &[between, between + point(px(1.0), px(0.0))], cx);
        finish_slides(cx);
        cx.simulate_mouse_up(between, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        finish_slides(cx);
        let strip = cx.debug_bounds("tab-items").unwrap();
        let landed = cx.debug_bounds("tab-item-14-active").unwrap();

        assert_eq!(tab_order(&manager, cx)[..3], [1, 14, 2]);
        assert!(
            strip.left() <= landed.left() && landed.right() <= strip.right(),
            "the new Active Tab must end in view where it landed, got {landed:?} in {strip:?}"
        );
    }

    #[gpui::test]
    fn a_pane_held_past_the_last_tab_of_a_full_bar_should_show_its_place_only_in_the_strip(
        cx: &mut TestAppContext,
    ) {
        let (manager, _records, cx) = tab_manager(cx);
        narrow_window(cx);
        for _ in 0..12 {
            click("create-tab-button", cx);
        }
        cx.dispatch_action(SplitRight);
        cx.run_until_parked();
        finish_slides(cx);
        let strip = cx.debug_bounds("tab-items").unwrap();
        let create = cx.debug_bounds("create-tab-area").unwrap();
        // Just inside the strip's end, past the middle of the last Tab it shows, so the place
        // opens after the last Tab, beyond the strip's visible end.
        let held = point(strip.right() - px(4.0), strip.center().y);

        drag_focused_pane(2, &[held, held + point(px(1.0), px(0.0))], cx);
        let mut places = Vec::new();
        for _ in 0..12 {
            next_frame_after(50, cx);
            places.extend(cx.debug_bounds("tab-bar-incoming-landing"));
        }
        cx.simulate_mouse_up(held, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();

        assert!(
            places
                .iter()
                .all(|place| place.right() <= strip.right() + px(0.5)
                    && place.right() <= create.left() + px(0.5)),
            "the held place must show only inside the strip, never over New Tab, got {places:?} \
             in {strip:?}"
        );
        assert_eq!(
            tab_order(&manager, cx).last(),
            Some(&14),
            "the release still lands the new Tab after the last Tab"
        );
    }

    #[gpui::test]
    fn a_pane_dropped_between_narrowed_tabs_should_land_where_its_place_was_held(
        cx: &mut TestAppContext,
    ) {
        let (manager, _records, cx) = tab_manager(cx);
        // The bar has room for about two and a half Tabs at the roomy width.
        cx.simulate_resize(gpui::size(px(724.0), px(600.0)));
        cx.run_until_parked();
        click("create-tab-button", cx);
        click("create-tab-button", cx);
        cx.dispatch_action(SplitRight);
        cx.run_until_parked();
        finish_slides(cx);
        cx.update(|_, cx| cx.set_global(AnimatePresence));
        let first = cx.debug_bounds("tab-item-1-inactive").unwrap();
        let between = point(first.right(), first.center().y);

        drag_focused_pane(2, &[between, between + point(px(1.0), px(0.0))], cx);
        for _ in 0..12 {
            next_frame_after(50, cx);
        }
        let held = cx
            .debug_bounds("tab-bar-incoming-landing")
            .expect("the place the new Tab lands must show");
        let beside = cx.debug_bounds("tab-item-2-inactive").unwrap();
        cx.simulate_mouse_up(between, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        let landed = cx.debug_bounds("tab-item-4-active").unwrap();

        assert!(
            (held.size.width - beside.size.width).abs() <= px(1.0),
            "the Tabs must narrow for the held place as they will for the new Tab, got {held:?} \
             beside {beside:?}"
        );
        assert!(
            (landed.left() - held.left()).abs() <= px(1.0)
                && (landed.size.width - held.size.width).abs() <= px(1.0),
            "the new Tab must land where its place was held, got {landed:?} for {held:?}"
        );
        assert_eq!(tab_order(&manager, cx), vec![1, 4, 2, 3]);
    }

    #[gpui::test]
    fn dropping_a_pane_on_another_tab_should_move_it_there_and_open_that_tab(
        cx: &mut TestAppContext,
    ) {
        let (manager, _records, cx) = tab_manager(cx);
        click("create-tab-button", cx);
        cx.dispatch_action(SplitRight);
        cx.run_until_parked();
        let (_, moved) = active_focus(&manager, cx);
        let own_tab = cx.debug_bounds("tab-item-2-active").unwrap().center();
        let other_tab = cx.debug_bounds("tab-item-1-inactive").unwrap().center();

        drag_focused_pane(2, &[own_tab, own_tab + point(px(1.0), px(0.0))], cx);
        let over_own_tab = lit_tab(&manager, cx);
        for position in [other_tab, other_tab + point(px(1.0), px(0.0))] {
            cx.simulate_mouse_move(position, Some(MouseButton::Left), Modifiers::none());
            cx.run_until_parked();
        }
        finish_slides(cx);
        let bar = cx.debug_bounds("tab-bar").unwrap();
        let over_other_tab = (
            lit_tab(&manager, cx),
            cx.debug_bounds("tab-item-2-inactive").is_some(),
            cx.debug_bounds("drag-stand-in")
                .is_some_and(|picture| picture.top() >= bar.bottom()),
        );
        cx.simulate_mouse_up(other_tab, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();

        assert_eq!(
            (
                over_own_tab,
                over_other_tab,
                pane_counts(&manager, cx),
                active_focus(&manager, cx),
            ),
            (
                None,
                (Some(1), true, true),
                vec![2, 1],
                (TabId::new(1), moved)
            ),
            "Tab 1 takes the selected chip from Tab 2 while the drop would join it, and the Pane \
             joins Tab 1 beside its Focused Pane"
        );
    }

    #[gpui::test]
    fn a_tab_without_room_beside_its_focused_pane_should_not_take_a_dropped_pane(
        cx: &mut TestAppContext,
    ) {
        let (manager, _records, cx) = tab_manager(cx);
        cx.dispatch_action(SplitRight);
        cx.run_until_parked();
        click("create-tab-button", cx);
        cx.dispatch_action(SplitDown);
        cx.run_until_parked();
        // Tab 1 holds two Panes side by side. The stage leaves room for two, not three.
        let (pane_width, two_wide, stage) = manager.read_with(cx, |manager, cx| {
            let active = manager.tabs.active_tab().read(cx);
            let pane_width = active.minimum_pane_size().width();
            (
                pane_width,
                2.0 * pane_width + super::super::tab_view::pane_gap(cx),
                active.pane_layout_size().unwrap(),
            )
        });
        let window = cx.update(|window, _| window.viewport_size());
        let chrome = f32::from(window.width) - stage.width();
        cx.simulate_resize(gpui::size(
            px(chrome + two_wide + pane_width / 2.0),
            window.height,
        ));
        cx.run_until_parked();
        let other_tab = cx.debug_bounds("tab-item-1-inactive").unwrap().center();

        drag_focused_pane(2, &[other_tab, other_tab + point(px(1.0), px(0.0))], cx);
        let offered = lit_tab(&manager, cx) == Some(1);
        cx.simulate_mouse_up(other_tab, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();

        assert_eq!(
            (offered, pane_counts(&manager, cx)),
            (false, vec![2, 2]),
            "a third Pane beside Tab 1's Focused Pane would be narrower than a Pane can be"
        );
    }

    #[gpui::test]
    fn dropping_a_single_pane_tab_on_another_tabs_middle_should_join_that_tab(
        cx: &mut TestAppContext,
    ) {
        let (manager, _records, cx) = tab_manager(cx);
        click("create-tab-button", cx);
        let (_, merged) = active_focus(&manager, cx);
        let dragged = cx.debug_bounds("tab-item-2-active").unwrap();
        let target = cx.debug_bounds("tab-item-1-inactive").unwrap();

        drag_tab(
            dragged.center(),
            &[
                dragged.center() - point(px(8.0), px(0.0)),
                target.center(),
                target.center() + point(px(1.0), px(0.0)),
            ],
            cx,
        );
        finish_slides(cx);
        let bar = cx.debug_bounds("tab-bar").unwrap();
        // The lit Tab keeps its label readable: the picture hangs below the Tab bar as the Panes
        // the merge makes.
        let offered = lit_tab(&manager, cx) == Some(1)
            && cx
                .debug_bounds("drag-stand-in")
                .is_some_and(|picture| picture.top() >= bar.bottom());
        cx.simulate_mouse_up(target.center(), MouseButton::Left, Modifiers::none());
        cx.run_until_parked();

        assert_eq!(
            (
                offered,
                tab_order(&manager, cx),
                pane_counts(&manager, cx),
                active_focus(&manager, cx)
            ),
            (true, vec![1], vec![2], (TabId::new(1), merged)),
            "Tab 2's only Pane joins Tab 1 beside its Focused Pane, and Tab 1 opens on it"
        );
    }

    /// Opens Tabs until the strip overflows, leaving the last one active and scrolled into view.
    /// Narrows the window so the Tab bar runs out of room for its Tabs at their readable minimum
    /// with fewer than ten of them.
    fn narrow_window(cx: &mut VisualTestContext) {
        cx.simulate_resize(gpui::size(px(1200.0), px(800.0)));
        cx.run_until_parked();
    }

    fn overflowing_strip(cx: &mut VisualTestContext) {
        narrow_window(cx);
        for _ in 0..12 {
            click("create-tab-button", cx);
        }
        finish_slides(cx);
    }

    /// The Tab a drop would join, which the strip draws with the selected chip in place of the
    /// Active Tab, if any.
    fn lit_tab(manager: &Entity<TabManager>, cx: &mut VisualTestContext) -> Option<u64> {
        let active = manager.read_with(cx, |manager, _| manager.tabs.active_tab_id().get());
        (1..=13)
            .find(|tab| {
                cx.debug_bounds(format!("tab-item-{tab}-active").leak())
                    .is_some()
            })
            .filter(|tab| *tab != active)
    }

    #[gpui::test]
    fn dropping_a_pane_on_a_tab_in_a_scrolled_strip_should_move_it_to_that_tab(
        cx: &mut TestAppContext,
    ) {
        let (manager, _records, cx) = tab_manager(cx);
        overflowing_strip(cx);
        cx.dispatch_action(SplitRight);
        cx.run_until_parked();
        assert!(
            manager.read_with(cx, |manager, _| manager.tab_bar_scroll_handle.offset().x) < px(0.0),
            "the strip scrolled to show the last Tab"
        );
        let target = cx.debug_bounds("tab-item-12-inactive").unwrap().center();

        drag_focused_pane(2, &[target, target + point(px(1.0), px(0.0))], cx);
        let lit = lit_tab(&manager, cx);
        cx.simulate_mouse_up(target, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();

        let counts = pane_counts(&manager, cx);
        assert_eq!((lit, counts[11], counts[12]), (Some(12), 2, 1));
    }

    #[gpui::test]
    fn a_pane_released_after_the_strip_scrolled_its_lit_tab_away_should_not_join_it(
        cx: &mut TestAppContext,
    ) {
        let (manager, _records, cx) = tab_manager(cx);
        overflowing_strip(cx);
        cx.dispatch_action(SplitRight);
        cx.run_until_parked();
        let target = cx.debug_bounds("tab-item-12-inactive").unwrap().center();

        drag_focused_pane(2, &[target, target + point(px(1.0), px(0.0))], cx);
        let lit = lit_tab(&manager, cx);
        // The strip moves beneath the still pointer, as a scroll moves it.
        manager.update(cx, |manager, cx| {
            let offset = manager.tab_bar_scroll_handle.offset();
            manager
                .tab_bar_scroll_handle
                .set_offset(offset + point(px(400.0), px(0.0)));
            cx.notify();
        });
        cx.run_until_parked();
        let relit = lit_tab(&manager, cx);
        cx.simulate_mouse_up(
            target + point(px(1.0), px(0.0)),
            MouseButton::Left,
            Modifiers::none(),
        );
        cx.run_until_parked();

        assert_eq!(
            (lit, relit == Some(12), pane_counts(&manager, cx)[11]),
            (Some(12), false, 1),
            "Tab 12 moved out from under the pointer, so it no longer lights up or takes the Pane"
        );
    }

    #[gpui::test]
    fn a_tab_released_after_the_strip_scrolled_its_lit_tab_away_should_not_join_it(
        cx: &mut TestAppContext,
    ) {
        let (manager, _records, cx) = tab_manager(cx);
        overflowing_strip(cx);
        let dragged = cx.debug_bounds("tab-item-13-active").unwrap().center();
        let target = cx.debug_bounds("tab-item-11-inactive").unwrap().center();

        drag_tab(
            dragged,
            &[
                dragged - point(px(8.0), px(0.0)),
                target,
                target + point(px(1.0), px(0.0)),
            ],
            cx,
        );
        let lit = lit_tab(&manager, cx);
        // The strip moves beneath the still pointer, as autoscroll moves it.
        manager.update(cx, |manager, cx| {
            let offset = manager.tab_bar_scroll_handle.offset();
            manager
                .tab_bar_scroll_handle
                .set_offset(offset + point(px(400.0), px(0.0)));
            cx.notify();
        });
        cx.run_until_parked();
        cx.simulate_mouse_up(
            target + point(px(1.0), px(0.0)),
            MouseButton::Left,
            Modifiers::none(),
        );
        cx.run_until_parked();

        assert_eq!(
            (lit, pane_counts(&manager, cx)[10]),
            (Some(11), 1),
            "Tab 11 moved out from under the pointer, so the release must not join it"
        );
    }

    #[gpui::test]
    fn a_tab_dragged_over_the_new_tab_button_should_not_join_a_tab_scrolled_beneath_it(
        cx: &mut TestAppContext,
    ) {
        let (manager, _records, cx) = tab_manager(cx);
        overflowing_strip(cx);
        cx.update(|window, cx| {
            manager.update(cx, |manager, cx| manager.activate_tab_at(0, window, cx));
        });
        finish_slides(cx);
        let dragged = cx.debug_bounds("tab-item-1-active").unwrap().center();
        let button = cx.debug_bounds("create-tab-area").unwrap().center();

        drag_tab(
            dragged,
            &[
                dragged + point(px(8.0), px(0.0)),
                button,
                button + point(px(1.0), px(0.0)),
            ],
            cx,
        );
        let lit = manager.read_with(cx, |manager, _| manager.tab_strip_merge);
        cx.simulate_mouse_up(button, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();

        assert_eq!(
            (lit, tab_order(&manager, cx).len()),
            (None, 13),
            "a Tab the strip clips is not there to join"
        );
    }

    #[gpui::test]
    fn a_tab_should_join_another_only_when_the_arrangement_the_merge_builds_fits(
        cx: &mut TestAppContext,
    ) {
        let (manager, _records, cx) = tab_manager(cx);
        cx.dispatch_action(SplitDown);
        cx.run_until_parked();
        // Tab 1's two Panes were split one above the other, then set side by side by a drag.
        let first = cx.debug_bounds("pane-surface-1").unwrap();
        let right = point(first.right() - first.size.width * 0.1, first.center().y);
        drag_focused_pane(2, &[right, right - point(px(1.0), px(0.0))], cx);
        cx.simulate_mouse_up(right, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        click("create-tab-button", cx);
        // The stage holds one Pane's height, not two.
        let (pane_height, stage) = manager.read_with(cx, |manager, cx| {
            let active = manager.tabs.active_tab().read(cx);
            (
                active.minimum_pane_size().height(),
                active.pane_layout_size().unwrap(),
            )
        });
        let window = cx.update(|window, _| window.viewport_size());
        let chrome = f32::from(window.height) - stage.height();
        cx.simulate_resize(gpui::size(window.width, px(chrome + pane_height * 1.5)));
        cx.run_until_parked();
        let dragged = cx.debug_bounds("tab-item-1-inactive").unwrap().center();
        let tab = cx.debug_bounds("tab-item-2-active").unwrap();
        let target = point(tab.left() + tab.size.width * 0.4, tab.center().y);

        // Into Tab 2's middle from its leading side, before the pointer passes its center.
        drag_tab(
            dragged,
            &[
                dragged + point(px(8.0), px(0.0)),
                target,
                target + point(px(1.0), px(0.0)),
            ],
            cx,
        );
        let lit = lit_tab(&manager, cx);
        cx.simulate_mouse_up(target, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();

        assert_eq!(
            (lit, pane_counts(&manager, cx)),
            (None, vec![2, 1]),
            "the merge stacks Tab 1's Panes again, two Panes tall, where the stage holds one"
        );
    }

    #[gpui::test]
    fn dropping_a_tab_on_a_pane_edge_should_merge_its_panes_into_the_active_tab(
        cx: &mut TestAppContext,
    ) {
        let (manager, _records, cx) = tab_manager(cx);
        click("create-tab-button", cx);
        let merged = manager.read_with(cx, |manager, cx| {
            let view = manager.tabs.tab(TabId::new(1)).unwrap().read(cx);
            view.core_pane(view.focused_pane_id())
        });
        let tab = cx.debug_bounds("tab-item-1-inactive").unwrap();
        let pane = cx.debug_bounds("pane-surface-1").unwrap();
        let left_edge = point(pane.left() + pane.size.width * 0.1, pane.center().y);

        drag_tab(
            tab.center(),
            &[
                tab.center() + point(px(8.0), px(0.0)),
                left_edge,
                left_edge + point(px(1.0), px(0.0)),
            ],
            cx,
        );
        // The lifted Tab has turned into the Pane rectangle.
        finish_slides(cx);
        let during = (
            cx.debug_bounds("pane-drop-target-1-left").is_some(),
            cx.debug_bounds("drag-stand-in").is_some(),
            cx.debug_bounds("tab-preview-1-inactive").is_some(),
        );
        cx.simulate_mouse_up(left_edge, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();

        let (active, focused) = active_focus(&manager, cx);
        assert_eq!(
            (
                during,
                tab_order(&manager, cx),
                pane_counts(&manager, cx),
                active,
                focused
            ),
            ((true, true, false), vec![2], vec![2], TabId::new(2), merged),
            "Tab 1's Pane lands on the left of Tab 2's Pane, keeping its Terminal Session"
        );
        assert!(cx.debug_bounds("pane-drop-target-1-left").is_none());
    }

    #[gpui::test]
    fn tab_menu_split_should_activate_the_clicked_tab_and_split_its_focused_pane(
        cx: &mut TestAppContext,
    ) {
        let (manager, _records, cx) = tab_manager(cx);
        click("create-tab-button", cx);
        right_click("tab-item-1-inactive", cx);
        click("tab-menu-row-split-right", cx);

        assert_eq!(
            manager.read_with(cx, |manager, _| manager.tabs.active_tab_id()),
            TabId::new(1)
        );
        assert_eq!(pane_counts(&manager, cx), vec![2, 1]);

        right_click("tab-item-2-inactive", cx);
        click("tab-menu-row-split-down", cx);

        assert_eq!(
            manager.read_with(cx, |manager, _| manager.tabs.active_tab_id()),
            TabId::new(2)
        );
        assert_eq!(pane_counts(&manager, cx), vec![2, 2]);
        assert!(cx.update(|window, cx| {
            manager
                .read(cx)
                .focused_terminal_has_input_focus(window, cx)
        }));
    }

    #[gpui::test]
    fn tab_menu_move_should_reorder_only_the_clicked_tab_and_stop_at_the_ends(
        cx: &mut TestAppContext,
    ) {
        let (manager, _records, cx) = tab_manager(cx);
        click("create-tab-button", cx);
        click("create-tab-button", cx);

        right_click("tab-item-1-inactive", cx);
        click("tab-menu-row-move-right", cx);
        assert_eq!(tab_order(&manager, cx), vec![2, 1, 3]);

        right_click("tab-item-1-inactive", cx);
        click("tab-menu-row-move-left", cx);
        assert_eq!(tab_order(&manager, cx), vec![1, 2, 3]);

        // The first Tab cannot move left, and the last Tab cannot move right.
        for (tab, row) in [
            ("tab-item-1-inactive", "tab-menu-row-move-left"),
            ("tab-item-3-active", "tab-menu-row-move-right"),
        ] {
            right_click(tab, cx);
            click(row, cx);
            cx.simulate_keystrokes("escape");
            cx.run_until_parked();
        }
        assert_eq!(tab_order(&manager, cx), vec![1, 2, 3]);
        assert_eq!(
            manager.read_with(cx, |manager, _| manager.tabs.active_tab_id()),
            TabId::new(3)
        );
    }

    #[gpui::test]
    fn a_secondary_click_during_a_tab_drag_should_open_no_menu(cx: &mut TestAppContext) {
        let (_manager, _records, cx) = tab_manager(cx);
        click("create-tab-button", cx);
        let first = cx.debug_bounds("tab-item-1-inactive").unwrap().center();
        let second = cx.debug_bounds("tab-item-2-active").unwrap().center();
        drag_tab(first, &[second], cx);

        cx.simulate_mouse_down(second, MouseButton::Right, Modifiers::none());
        cx.run_until_parked();

        assert!(cx.debug_bounds("menu-panel-0").is_none());
    }

    #[gpui::test]
    fn every_tab_should_float_as_an_inset_chip_without_a_bar_seam(cx: &mut TestAppContext) {
        let (_manager, _records, cx) = tab_manager(cx);
        click("create-tab-button", cx);

        let bar = cx
            .debug_bounds("tab-bar")
            .expect("the Tab bar was not rendered");
        let active_item = cx
            .debug_bounds("tab-item-2-active")
            .expect("the Active Tab item was not rendered");
        let inactive_chip = cx
            .debug_bounds("tab-item-1-chip")
            .expect("the inactive Tab chip was not rendered");
        let active_chip = cx
            .debug_bounds("tab-item-2-chip")
            .expect("the Active Tab chip was not rendered");

        // The bar carries the window's own edge above a band, and a Tab fills that band.
        let (bar_height, band_height) = cx.update(|_, cx| {
            let appearance = crate::ui::appearance::chrome(cx);
            let frame = crate::ui::workspace_frame::WorkspaceFrame::for_appearance(appearance, cx);
            (
                frame.top_chrome_height(appearance.top_height()),
                frame.top_band_height(appearance.top_height()),
            )
        });
        assert_eq!(
            (active_item.size.height, bar.size.height),
            (band_height, bar_height),
            "a Tab should keep the full height of the bar's band as its hit target"
        );
        let (space, leading, trailing, window_edge) = cx.update(|_, cx| {
            let frame = crate::ui::workspace_frame::WorkspaceFrame::for_appearance(
                crate::ui::appearance::chrome(cx),
                cx,
            );
            (
                frame.space(),
                frame.strip_chip_leading_inset(),
                frame.strip_chip_trailing_inset(),
                frame.window_edge(),
            )
        });
        assert_eq!(
            active_chip,
            gpui::bounds(
                gpui::point(active_item.origin.x + leading, active_item.origin.y + space,),
                gpui::size(
                    active_item.size.width - leading - trailing,
                    active_item.size.height - space - space,
                ),
            ),
            "the Active Tab material should float inside its item"
        );
        // The visible distance between two Tabs, and between a Tab and the strip's own edges, is
        // the frame's one space. Above the chip, the window paints its own edge first.
        assert_eq!(
            (
                active_chip.left() - inactive_chip.right(),
                active_chip.top() - bar.top() - window_edge,
                bar.bottom() - active_chip.bottom(),
            ),
            (space, space, space),
            "every gap around a Tab should be one visible space"
        );
        assert!(
            active_chip.bottom() < bar.bottom(),
            "the Active Tab should clear the bar's lower edge, got {active_chip:?} against {bar:?}"
        );
    }

    /// The part of the Tab bar beneath the window's own edge, where every top control centres.
    fn top_band_height(cx: &mut VisualTestContext) -> Pixels {
        cx.update(|_, cx| {
            let appearance = crate::ui::appearance::chrome(cx);
            crate::ui::workspace_frame::WorkspaceFrame::for_appearance(appearance, cx)
                .top_band_height(appearance.top_height())
        })
    }

    fn leaked_selector(selector: String) -> &'static str {
        Box::leak(selector.into_boxed_str())
    }

    /// Opens a fresh four-Tab row for each density, sidebar visibility, and selected position. Each
    /// position gets its own window because rendered debug bounds outlive the frame that drew them.
    fn assert_separators_mark_only_inactive_neighbours(
        cx: &mut TestAppContext,
        direction: spaceterm_ui::TextDirection,
    ) {
        use crate::appearance::ChromeDensity;

        cx.update(|cx| crate::ui::init_with_text_direction(cx, direction))
            .expect("UI initialization should succeed");
        let within = |inner: gpui::Bounds<Pixels>, outer: gpui::Bounds<Pixels>| {
            inner.left() >= outer.left()
                && inner.right() <= outer.right()
                && inner.top() >= outer.top()
                && inner.bottom() <= outer.bottom()
        };
        let overlaps = |a: gpui::Bounds<Pixels>, b: gpui::Bounds<Pixels>| {
            a.left() < b.right()
                && b.left() < a.right()
                && a.top() < b.bottom()
                && b.top() < a.bottom()
        };
        for density in [ChromeDensity::Compact, ChromeDensity::Comfortable] {
            let expected_length = match density {
                ChromeDensity::Compact => px(18.0),
                ChromeDensity::Comfortable => px(22.5),
            };
            cx.update(|cx| {
                let mut appearance = crate::ui::appearance::chrome(cx).clone();
                appearance.spacing_scale =
                    crate::ui::appearance::ChromeAppearance::density_spacing_scale(density);
                cx.set_global(crate::ui::appearance::InstalledChrome::single(Arc::new(
                    appearance,
                )));
            });
            let positions = [true, false].into_iter().flat_map(|sidebar_visible| {
                (1..=4_u64).map(move |selected| (sidebar_visible, selected))
            });
            for (sidebar_visible, selected) in positions {
                let (manager, cx) = standalone_tab_manager(cx);
                cx.update(|window, cx| {
                    manager.update(cx, |manager, cx| {
                        let top_chrome_width = if sidebar_visible {
                            WORKSPACE_SIDEBAR_DEFAULT_WIDTH
                        } else {
                            WORKSPACE_SIDEBAR_MINIMUM_WIDTH
                        };
                        manager.set_sidebar_layout(
                            sidebar_visible,
                            px(WORKSPACE_SIDEBAR_DEFAULT_WIDTH),
                            px(top_chrome_width),
                            cx,
                        );
                        for _ in 1..4 {
                            manager.create_tab(window, cx);
                        }
                        manager.activate_tab_at(selected as usize - 1, window, cx);
                    });
                });
                cx.run_until_parked();
                assert_eq!(
                    manager.read_with(cx, |manager, _| manager.tabs.active_tab_id()),
                    TabId::new(selected)
                );
                let scale_factor = cx.update(|window, _| window.scale_factor());
                let on_device_pixels = |value: Pixels| {
                    let device = f32::from(value) * scale_factor;
                    (device - device.round()).abs() < 1e-3
                };
                let item = |tab: u64, cx: &mut VisualTestContext| {
                    let state = if tab == selected {
                        "active"
                    } else {
                        "inactive"
                    };
                    cx.debug_bounds(leaked_selector(format!("tab-item-{tab}-{state}")))
                        .unwrap_or_else(|| panic!("Tab {tab} was not rendered"))
                };
                let chip = |tab: u64, cx: &mut VisualTestContext| {
                    cx.debug_bounds(leaked_selector(format!("tab-item-{tab}-chip")))
                        .unwrap_or_else(|| panic!("Tab {tab} chip was not rendered"))
                };

                let items = (1..=4_u64).map(|tab| item(tab, cx)).collect::<Vec<_>>();
                let item_bounds = |tab: u64| items[tab as usize - 1];
                let strip = cx
                    .debug_bounds("tab-items")
                    .expect("the Tab item strip was not rendered");
                let forward = item_bounds(1).right() == item_bounds(2).left();
                let leading_edge = |bounds: gpui::Bounds<Pixels>| {
                    if forward {
                        bounds.left()
                    } else {
                        bounds.right()
                    }
                };
                let trailing_edge = |bounds: gpui::Bounds<Pixels>| {
                    if forward {
                        bounds.right()
                    } else {
                        bounds.left()
                    }
                };
                let mut boundaries = vec![(
                    "tab-separator-start-1".to_owned(),
                    vec![1_u64],
                    leading_edge(item_bounds(1)),
                    sidebar_visible && selected != 1,
                )];
                for leading in 1..4_u64 {
                    let trailing = leading + 1;
                    let shared_edge = trailing_edge(item_bounds(leading));
                    assert_eq!(
                        shared_edge,
                        leading_edge(item_bounds(trailing)),
                        "neighbouring Tabs {leading} and {trailing} should keep contiguous hit \
                         targets with Tab {selected} selected"
                    );
                    boundaries.push((
                        format!("tab-separator-{leading}-{trailing}"),
                        vec![leading, trailing],
                        shared_edge,
                        leading != selected && trailing != selected,
                    ));
                }
                boundaries.push((
                    "tab-separator-4-end".to_owned(),
                    vec![4],
                    trailing_edge(item_bounds(4)),
                    selected != 4,
                ));

                for (selector, tabs, edge, expected) in boundaries {
                    let separator = cx.debug_bounds(leaked_selector(selector.clone()));
                    match (separator, expected) {
                        (Some(separator), true) => {
                            assert_eq!(
                                separator.size.width,
                                px(TAB_SEPARATOR_WIDTH),
                                "{selector} should stay a one-point hairline at {density:?} \
                                 density, got {separator:?}"
                            );
                            assert!(
                                on_device_pixels(separator.left())
                                    && on_device_pixels(separator.size.width),
                                "{selector} should be laid out on whole device pixels at scale \
                                 {scale_factor}, got {separator:?}"
                            );
                            let owner = item_bounds(tabs[0]);
                            assert!(
                                separator.size.height == expected_length
                                    && separator.size.height < owner.size.height,
                                "{selector} should scale to {expected_length:?} at {density:?} \
                                 density and stay shorter than the Tab, got {separator:?}"
                            );
                            assert!(
                                (separator.center().y - owner.center().y).abs() <= px(0.5),
                                "{selector} should be centred on the bar, got {separator:?}"
                            );
                            // A strip end belongs to the strip; a mark between Tabs belongs to a Tab.
                            assert!(
                                if tabs.len() == 1 {
                                    within(separator, strip)
                                } else {
                                    tabs.iter().any(|&tab| within(separator, item_bounds(tab)))
                                },
                                "{selector} should paint inside its strip or one of Tabs {tabs:?} \
                                 rather than across their edge, got {separator:?}"
                            );
                            assert!(
                                separator.left() == edge || separator.right() == edge,
                                "{selector} should rest against its boundary at {edge:?}, got \
                                 {separator:?}"
                            );
                            for &tab in &tabs {
                                let chip = chip(tab, cx);
                                assert!(
                                    !overlaps(separator, chip),
                                    "{selector} should stay clear of Tab {tab}'s chip, got \
                                     {separator:?} and {chip:?}"
                                );
                            }
                        }
                        (None, false) => {}
                        (Some(_), false) => panic!(
                            "{selector} should not be drawn with Tab {selected} selected and \
                             sidebar_visible={sidebar_visible}"
                        ),
                        (None, true) => panic!(
                            "{selector} should be drawn with Tab {selected} selected and \
                             sidebar_visible={sidebar_visible}"
                        ),
                    }
                }

                // The mark is paint only: a press on it lands on the Tab that contains it, and a press
                // just across the shared edge lands on the neighbour.
                let (leading, trailing, across) = match selected {
                    4 => (1, 2, false),
                    1 => (3, 4, true),
                    _ => continue,
                };
                let separator = cx
                    .debug_bounds(leaked_selector(format!(
                        "tab-separator-{leading}-{trailing}"
                    )))
                    .expect("the boundary between two inactive Tabs should be marked");
                let leading_item = item(leading, cx);
                let (owner, neighbour) = if within(separator, leading_item) {
                    (leading, trailing)
                } else {
                    (trailing, leading)
                };
                let position = if across {
                    let owner_item = item(owner, cx);
                    let x = if separator.center().x > owner_item.center().x {
                        separator.right() + px(1.0)
                    } else {
                        separator.left() - px(1.0)
                    };
                    point(x, separator.center().y)
                } else {
                    separator.center()
                };
                cx.simulate_mouse_move(position, None, Modifiers::none());
                cx.simulate_click(position, Modifiers::none());
                cx.run_until_parked();
                assert_eq!(
                    manager.read_with(cx, |manager, _| manager.tabs.active_tab_id()),
                    TabId::new(if across { neighbour } else { owner })
                );
            }
        }
    }

    #[gpui::test]
    fn separators_should_mark_only_boundaries_between_inactive_tabs(cx: &mut TestAppContext) {
        assert_separators_mark_only_inactive_neighbours(
            cx,
            spaceterm_ui::TextDirection::LeftToRight,
        );
    }

    #[gpui::test]
    fn separators_should_follow_tab_boundaries_under_right_to_left_text(cx: &mut TestAppContext) {
        assert_separators_mark_only_inactive_neighbours(
            cx,
            spaceterm_ui::TextDirection::RightToLeft,
        );
    }

    #[gpui::test]
    fn tabs_publish_a_tab_list_that_selects_on_press(cx: &mut TestAppContext) {
        use gpui::accesskit::Action;
        use spaceterm_ui::a11y_testing::{A11yTree, perform};

        let (manager, _records, cx) = tab_manager(cx);
        cx.update(|window, cx| {
            manager.update(cx, |manager, cx| manager.create_tab(window, cx));
        });
        cx.run_until_parked();

        let tree = A11yTree::read(cx);
        let list = tree.node("Tabs");
        assert_eq!(list["aria"]["role"], "TabList");
        let tabs = tree.children(list);
        let tabs = tabs
            .iter()
            .filter(|node| node["aria"]["role"] == "Tab")
            .collect::<Vec<_>>();
        assert_eq!(tabs.len(), 2);
        assert!(tabs.iter().all(|tab| tab["aria"]["label"] == "Terminal"));
        assert_eq!(
            tabs.iter()
                .map(|tab| tab["aria"]["selected"] == true)
                .collect::<Vec<_>>(),
            [false, true]
        );

        perform(cx, tabs[0], Action::Click);
        let (first, active) = manager.read_with(cx, |manager, _| {
            let first = manager.tabs.iter().next().map(|(tab_id, _)| tab_id);
            (first, manager.tabs.active_tab_id())
        });
        assert_eq!(first, Some(active));
        let tree = A11yTree::read(cx);
        let selected = tree
            .with_role("Tab")
            .iter()
            .map(|tab| tab["aria"]["selected"] == true)
            .collect::<Vec<_>>();
        assert_eq!(selected, [true, false]);

        perform(cx, tree.with_role("Tab")[1], Action::ShowContextMenu);
        assert_eq!(A11yTree::read(cx).with_role("Menu").len(), 1);
    }

    /// Chooses an item of the open menu, which may share its name with a Tab bar control.
    fn perform_menu_item(cx: &mut VisualTestContext, label: &str) {
        use spaceterm_ui::a11y_testing::{A11yTree, perform};

        let tree = A11yTree::read(cx);
        let menu = tree.with_role("Menu")[0];
        let item = tree
            .children(menu)
            .into_iter()
            .find(|item| item["aria"]["label"] == label)
            .unwrap_or_else(|| panic!("the open menu has no {label:?} item"));
        perform(cx, item, gpui::accesskit::Action::Click);
    }

    #[gpui::test]
    fn a_focused_tab_opens_its_menu_from_the_keyboard_and_takes_focus_back(
        cx: &mut TestAppContext,
    ) {
        use gpui::accesskit::Action;
        use spaceterm_ui::a11y_testing::{A11yTree, node_id, perform, supports};

        let (manager, _records, cx) = tab_manager(cx);
        click("create-tab-button", cx);
        let tree = A11yTree::read(cx);
        let first = tree.with_role("Tab")[0];
        assert!(supports(first, Action::Focus));
        let tab = node_id(first);
        perform(cx, first, Action::Focus);
        assert_eq!(A11yTree::read(cx).focused().map(node_id), Some(tab));

        cx.simulate_keystrokes("shift-f10");
        assert_eq!(A11yTree::read(cx).with_role("Menu").len(), 1);
        cx.simulate_keystrokes("escape");
        let tree = A11yTree::read(cx);
        assert!(tree.with_role("Menu").is_empty());
        assert_eq!(tree.focused().map(node_id), Some(tab));

        // Moving the Tab keeps focus on it in its new place.
        cx.simulate_keystrokes("shift-f10");
        perform_menu_item(cx, "Move Tab Right");
        assert_eq!(tab_order(&manager, cx), vec![2, 1]);
        let tree = A11yTree::read(cx);
        assert_eq!(tree.focused().map(node_id), Some(tab));
        assert_eq!(node_id(tree.with_role("Tab")[1]), tab);

        // New Tab moves focus to the new Tab's terminal on purpose.
        cx.simulate_keystrokes("shift-f10");
        perform_menu_item(cx, "New Tab");
        assert!(cx.update(|window, cx| {
            manager
                .read(cx)
                .focused_terminal_has_input_focus(window, cx)
        }));
    }

    #[gpui::test]
    fn closing_a_focused_inactive_tab_returns_focus_to_the_active_terminal(
        cx: &mut TestAppContext,
    ) {
        use gpui::accesskit::Action;
        use spaceterm_ui::a11y_testing::{A11yTree, perform};

        let (manager, _records, cx) = tab_manager(cx);
        click("create-tab-button", cx);
        let tree = A11yTree::read(cx);
        perform(cx, tree.with_role("Tab")[0], Action::Focus);
        cx.simulate_keystrokes("shift-f10");
        perform_menu_item(cx, "Close Tab");

        assert_eq!(tab_order(&manager, cx), vec![2]);
        assert!(cx.update(|window, cx| {
            manager
                .read(cx)
                .focused_terminal_has_input_focus(window, cx)
        }));
    }

    #[gpui::test]
    fn tab_bar_should_start_after_the_persistent_sidebar_chrome(cx: &mut TestAppContext) {
        let (_manager, _records, cx) = tab_manager(cx);
        let root = cx
            .debug_bounds("tab-manager")
            .expect("the Tab manager was not rendered");
        let spacer = cx
            .debug_bounds("tab-manager-top-spacer")
            .expect("the persistent top-left spacer was not rendered");
        let bar = cx
            .debug_bounds("tab-bar")
            .expect("the Tab bar was not rendered");

        let chrome_height = cx.update(|_, cx| {
            let appearance = crate::ui::appearance::chrome(cx);
            crate::ui::workspace_frame::WorkspaceFrame::for_appearance(appearance, cx)
                .top_chrome_height(appearance.top_height())
        });
        assert_eq!(
            (spacer.origin, spacer.size, bar.origin.x),
            (
                root.origin,
                gpui::size(px(WORKSPACE_SIDEBAR_DEFAULT_WIDTH), chrome_height),
                root.origin.x + px(WORKSPACE_SIDEBAR_DEFAULT_WIDTH),
            )
        );
    }

    #[gpui::test]
    fn hiding_sidebar_should_expand_content_and_use_the_supplied_top_chrome_width(
        cx: &mut TestAppContext,
    ) {
        cx.update(crate::ui::init)
            .expect("UI initialization should succeed");
        let (manager, cx) = standalone_tab_manager(cx);
        let root = cx
            .debug_bounds("tab-manager")
            .expect("the Tab manager was not rendered");
        let visible_content = cx
            .debug_bounds("tab-manager-content")
            .expect("the Tab content was not rendered");
        let visible_bar = cx
            .debug_bounds("tab-bar")
            .expect("the Tab bar was not rendered");

        manager.update(cx, |manager, cx| {
            manager.set_sidebar_layout(
                false,
                px(WORKSPACE_SIDEBAR_DEFAULT_WIDTH),
                px(WORKSPACE_SIDEBAR_MINIMUM_WIDTH),
                cx,
            );
        });
        cx.run_until_parked();

        let hidden_content = cx
            .debug_bounds("tab-manager-content")
            .expect("the expanded Tab content was not rendered");
        let hidden_bar = cx
            .debug_bounds("tab-bar")
            .expect("the Tab bar was not rendered");
        assert_eq!(
            (
                visible_content.origin.x,
                hidden_content.origin.x,
                visible_bar.origin.x,
                hidden_bar.origin.x,
            ),
            (
                root.origin.x + px(WORKSPACE_SIDEBAR_DEFAULT_WIDTH),
                root.origin.x,
                root.origin.x + px(WORKSPACE_SIDEBAR_DEFAULT_WIDTH),
                root.origin.x + px(WORKSPACE_SIDEBAR_MINIMUM_WIDTH),
            )
        );
    }

    #[gpui::test]
    fn command_number_shortcuts_should_activate_tabs_by_position(cx: &mut TestAppContext) {
        let (manager, _records, cx) = tab_manager(cx);
        for _ in 1..9 {
            cx.simulate_keystrokes("cmd-t");
            cx.run_until_parked();
        }

        let mut active_tab_ids = Vec::new();
        for shortcut in [
            "cmd-1", "cmd-2", "cmd-3", "cmd-4", "cmd-5", "cmd-6", "cmd-7", "cmd-8", "cmd-9",
        ] {
            cx.simulate_keystrokes(shortcut);
            cx.run_until_parked();
            active_tab_ids.push(manager.read_with(cx, |manager, _| manager.tabs.active_tab_id()));
        }

        assert_eq!(active_tab_ids, (1..=9).map(TabId::new).collect::<Vec<_>>());
    }

    #[gpui::test]
    fn next_and_previous_tab_should_wrap_around_the_workspace(cx: &mut TestAppContext) {
        let (manager, _records, cx) = tab_manager(cx);
        for _ in 1..3 {
            cx.simulate_keystrokes("cmd-t");
            cx.run_until_parked();
        }

        let mut active_tab_ids = Vec::new();
        for shortcut in ["cmd-}", "cmd-}", "cmd-{", "cmd-{", "cmd-{"] {
            cx.simulate_keystrokes(shortcut);
            cx.run_until_parked();
            active_tab_ids.push(manager.read_with(cx, |manager, _| manager.tabs.active_tab_id()));
        }

        assert_eq!(
            active_tab_ids,
            [1, 2, 1, 3, 2].map(TabId::new),
            "Next Tab and Previous Tab should step through the Tab order and wrap at both ends"
        );
    }

    #[gpui::test]
    fn command_key_profile_should_leave_control_tab_to_the_terminal(cx: &mut TestAppContext) {
        let (manager, records, cx) = tab_manager(cx);
        for _ in 1..3 {
            cx.simulate_keystrokes("cmd-t");
            cx.run_until_parked();
        }
        let active_tab_id = manager.read_with(cx, |manager, _| manager.tabs.active_tab_id());
        let key_inputs = |records: &TestTerminalSessionRecords| {
            records
                .commands()
                .into_iter()
                .filter(|call| matches!(call.command, RecordedCommand::Key(_)))
                .count()
        };
        let before = key_inputs(&records);

        let mut active_tab_ids = Vec::new();
        for shortcut in ["ctrl-tab", "ctrl-shift-tab"] {
            cx.simulate_keystrokes(shortcut);
            cx.run_until_parked();
            active_tab_ids.push(manager.read_with(cx, |manager, _| manager.tabs.active_tab_id()));
        }

        assert_eq!(
            active_tab_ids, [active_tab_id; 2],
            "Control-Tab is not a Tab navigation Shortcut in the Command-key profile"
        );
        assert_eq!(
            key_inputs(&records) - before,
            2,
            "Control-Tab and Control-Shift-Tab should reach the focused terminal session"
        );
    }

    #[gpui::test]
    fn move_tab_should_reorder_the_active_tab_and_stop_at_the_ends(cx: &mut TestAppContext) {
        let (manager, _records, cx) = tab_manager(cx);
        for _ in 1..3 {
            cx.simulate_keystrokes("cmd-t");
            cx.run_until_parked();
        }
        let order =
            |cx: &mut VisualTestContext| manager.read_with(cx, |manager, _| manager.tab_ids());

        let mut orders = Vec::new();
        for right in [true, false, false, false] {
            if right {
                cx.dispatch_action(MoveTabRight);
            } else {
                cx.dispatch_action(MoveTabLeft);
            }
            cx.run_until_parked();
            orders.push(order(cx));
        }

        assert_eq!(
            orders,
            [[1, 2, 3], [1, 3, 2], [3, 1, 2], [3, 1, 2]]
                .map(|order| order.map(TabId::new).to_vec()),
        );
        assert_eq!(
            manager.read_with(cx, |manager, _| manager.tabs.active_tab_id()),
            TabId::new(3),
            "moving a Tab should keep it active"
        );
    }

    #[gpui::test]
    fn the_desktop_moves_shared_tabs_and_follows_published_order(cx: &mut TestAppContext) {
        use spaceterm_core::hierarchy::{Mutation, TabPosition};

        cx.update(crate::ui::init).unwrap();
        let (manager, edits, cx) = standalone_tab_manager_with_edits(cx);
        edits.set_shared_tab_order();
        cx.dispatch_action(NewTab);
        cx.run_until_parked();
        let workspace = &edits.applied_inventory().workspaces[0];
        let active = workspace.tabs[1].id;
        cx.dispatch_action(MoveTabLeft);
        cx.run_until_parked();

        assert!(matches!(
            edits.submitted().last(),
            Some(Mutation::ReorderTab { workspace: id, tab, position: TabPosition::Before(anchor) })
                if *id == workspace.id && *tab == active && *anchor == workspace.tabs[0].id
        ));
        assert_eq!(tab_order(&manager, cx), vec![2, 1]);

        let mut next = edits.applied_inventory();
        let workspace = &mut next.workspaces[0];
        assert_eq!(workspace.tabs[0].id, active);
        workspace
            .reorder_tab(active, TabPosition::Index(1))
            .unwrap();
        next.revision += 1;
        edits.set_inventory(next.clone());
        cx.update(|window, cx| {
            manager.update(cx, |manager, cx| {
                manager.reconcile(
                    &next.workspaces[0],
                    super::super::workspaces::WorkspaceRemoval::Published,
                    window,
                    cx,
                );
            });
        });
        assert_eq!(tab_order(&manager, cx), vec![1, 2]);
        assert_eq!(
            manager.read_with(cx, |manager, _| manager.tabs.active_tab_id()),
            TabId::new(2)
        );
    }

    #[gpui::test]
    fn unavailable_command_number_shortcut_should_preserve_the_active_tab(cx: &mut TestAppContext) {
        let (manager, _records, cx) = tab_manager(cx);
        for _ in 1..3 {
            cx.simulate_keystrokes("cmd-t");
            cx.run_until_parked();
        }
        // The middle Tab is neither the first nor the last, so no other position reads as it.
        cx.simulate_keystrokes("cmd-2");
        cx.run_until_parked();
        let active_tab_id = |cx: &mut VisualTestContext| {
            manager.read_with(cx, |manager, _| manager.tabs.active_tab_id())
        };
        assert_eq!(active_tab_id(cx), TabId::new(2));

        for shortcut in ["cmd-4", "cmd-9"] {
            cx.simulate_keystrokes(shortcut);
            cx.run_until_parked();

            assert_eq!(active_tab_id(cx), TabId::new(2), "{shortcut}");
        }
    }

    /// The Tab's activity prefers an explicit Terminal title, then the running command, then the
    /// host shell name, and is followed by the Current Directory leaf.
    #[gpui::test]
    fn tab_title_should_present_the_terminal_title_or_running_command_then_the_directory_leaf(
        cx: &mut TestAppContext,
    ) {
        use crate::terminal::metadata::{CommandMetadata, CommandState, TitleProvenance};
        let (manager, _records, cx) = tab_manager(cx);
        let tab_title = |cx: &mut VisualTestContext| {
            manager.read_with(cx, |manager, cx| {
                manager.tabs.active_tab().read(cx).tab_title()
            })
        };

        report_metadata(cx, 1, 1, |metadata| {
            metadata.shell_name = Arc::from("fish");
            metadata.directory.path = Arc::from("/tmp/api");
            metadata.command = Some(CommandMetadata {
                line: Arc::from("cargo test"),
                state: CommandState::Running,
            });
        });
        cx.run_until_parked();
        assert_eq!(tab_title(cx).as_ref(), "cargo test · api");

        report_metadata(cx, 1, 2, |metadata| {
            metadata.shell_name = Arc::from("fish");
            metadata.directory.path = Arc::from("/tmp/api");
            metadata.title.value = Arc::from("✳ Opaque ⠋ title");
            metadata.title.provenance = TitleProvenance::TerminalControl;
            metadata.command = Some(CommandMetadata {
                line: Arc::from("cargo test"),
                state: CommandState::Running,
            });
        });
        cx.run_until_parked();
        // The glyph the program draws at the front goes; the rest of its title stays opaque.
        assert_eq!(tab_title(cx).as_ref(), "Opaque ⠋ title · api");

        report_metadata(cx, 1, 3, |metadata| {
            metadata.shell_name = Arc::from("fish");
            metadata.directory.path = Arc::from("/tmp/api");
        });
        cx.run_until_parked();
        assert_eq!(tab_title(cx).as_ref(), "fish · api");
    }

    #[gpui::test]
    fn split_tab_title_should_follow_the_focused_pane_without_a_pane_count(
        cx: &mut TestAppContext,
    ) {
        use crate::terminal::metadata::TitleProvenance;
        let (manager, records, cx) = tab_manager(cx);
        // A command runs in each Pane, so closing one asks first.
        records.set_foreground_job(Some(true));
        let tab_title = |cx: &mut VisualTestContext| {
            manager.read_with(cx, |manager, cx| {
                manager.tabs.active_tab().read(cx).tab_title()
            })
        };
        // A reported directory would become the split's inherited, locally validated directory.
        report_metadata(cx, 1, 1, |metadata| {
            metadata.title.value = Arc::from("editor");
            metadata.title.provenance = TitleProvenance::TerminalControl;
        });
        cx.run_until_parked();

        cx.simulate_keystrokes("cmd-d");
        cx.run_until_parked();
        report_metadata(cx, 2, 1, |metadata| {
            metadata.directory.path = Arc::from("/tmp/second");
        });
        cx.run_until_parked();
        let split_title = tab_title(cx);
        cx.simulate_keystrokes("cmd-w");
        cx.run_until_parked();
        // Closing a Pane whose shell runs asks first.
        click("modal-action-close-confirm", cx);
        let restored_title = tab_title(cx);

        assert_eq!(
            (split_title.as_ref(), restored_title.as_ref()),
            ("Terminal · second", "editor")
        );
    }

    #[gpui::test]
    fn split_tab_should_refresh_rendered_identity_for_focused_pane_changes(
        cx: &mut TestAppContext,
    ) {
        let (_manager, _records, cx) = tab_manager(cx);
        // A Pane's place is the directory its server reports, which the first Pane reports now.
        report_current_directory(cx, 1, 1, "/tmp/first", false);
        cx.simulate_keystrokes("cmd-d");
        cx.run_until_parked();
        report_current_directory(cx, 2, 1, "/tmp/second-pane-with-a-long-name", false);
        cx.run_until_parked();
        let focused_second_before_caption_change = cx
            .debug_bounds("tab-place-1")
            .expect("the focused second Pane's initial place should render");

        report_current_directory(cx, 2, 2, "/tmp/x", false);
        cx.run_until_parked();
        let focused_second = cx
            .debug_bounds("tab-place-1")
            .expect("the focused second Pane's changed place should render");
        assert!(
            focused_second_before_caption_change.size.width > focused_second.size.width,
            "the rendered Tab should replace the focused Pane's changed place: \
             {focused_second_before_caption_change:?} {focused_second:?}"
        );

        cx.simulate_keystrokes("cmd-alt-left");
        cx.run_until_parked();
        let focused_first = cx
            .debug_bounds("tab-place-1")
            .expect("the focused first Pane's place should render");

        assert!(
            focused_first.size.width > focused_second.size.width,
            "the rendered Tab should replace the second Pane's short place after focus changes: \
             {focused_second:?} {focused_first:?}"
        );
    }

    #[gpui::test]
    fn tab_activity_without_a_place_should_use_the_full_identity_width(cx: &mut TestAppContext) {
        use crate::terminal::metadata::TitleProvenance;
        let (manager, _records, cx) = tab_manager(cx);
        let activity = "long-activity-name-that-needs-the-full-tab-identity-width";
        report_metadata(cx, 1, 1, |metadata| {
            metadata.directory.path = Arc::from(format!("/tmp/{activity}"));
            metadata.title.value = Arc::from(activity);
            metadata.title.provenance = TitleProvenance::TerminalControl;
        });
        cx.run_until_parked();

        let place = manager.read_with(cx, |manager, cx| {
            manager
                .tabs
                .active_tab()
                .read(cx)
                .tab_identity()
                .place
                .clone()
        });
        let identity = cx.debug_bounds("tab-identity-1").unwrap();
        let activity = cx.debug_bounds("tab-activity-1").unwrap();
        assert!(place.is_empty(), "expected no place, got {place:?}");
        assert!(
            activity.size.width > identity.size.width * 0.9,
            "place-less activity should fill its identity: {activity:?} {identity:?}"
        );
    }

    /// A Tab reads `<status glyph> <activity> · <place>`.
    #[gpui::test]
    fn tab_should_present_status_glyph_activity_and_place_in_order(cx: &mut TestAppContext) {
        use crate::terminal::metadata::{ProgressMetadata, TitleProvenance};
        let (manager, _records, cx) = tab_manager(cx);
        report_metadata(cx, 1, 1, |metadata| {
            metadata.directory.path = Arc::from("/tmp/api");
            metadata.title.value = Arc::from("agent");
            metadata.title.provenance = TitleProvenance::TerminalControl;
            metadata.progress = ProgressMetadata::Normal(40);
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("cmd-d");
        cx.run_until_parked();
        cx.simulate_keystrokes("cmd-alt-left");
        cx.run_until_parked();
        manager.update(cx, |manager, cx| {
            manager.tabs.active_tab().update(cx, |view, cx| {
                view.set_test_attention(PaneId::new(2), 1, cx);
            });
        });
        cx.run_until_parked();

        let attention = cx
            .debug_bounds("tab-status-1-attention")
            .expect("a Tab whose Pane has unread attention should blink its glyph");
        let progress = cx
            .debug_bounds("tab-status-1-normal")
            .expect("the Tab should present its reported progress");
        let origin = cx
            .debug_bounds("tab-origin-1-local")
            .expect("the Tab should carry its terminal glyph");
        let activity = cx.debug_bounds("tab-activity-1").unwrap();
        let place = cx.debug_bounds("tab-place-1").unwrap();
        let glyph = cx.update(|_, cx| {
            crate::ui::appearance::chrome(cx)
                .icons
                .metrics(IconRole::Status)
                .glyph_size
        });
        // Attention and progress are the terminal glyph itself, not separate marks beside it.
        for status in [attention, progress] {
            assert_eq!(status.size, gpui::size(glyph, glyph));
            assert!(
                status.left() >= origin.left() && status.right() <= origin.right(),
                "{status:?} should sit on the glyph {origin:?}"
            );
        }
        for (leading, trailing) in [(origin, activity), (activity, place)] {
            assert!(
                leading.right() <= trailing.left(),
                "{leading:?} should precede {trailing:?}"
            );
        }

        // A single-Pane Tab carries the same mark as the Pane Caption under it.
        cx.simulate_keystrokes("cmd-w");
        cx.run_until_parked();
        let remaining = manager.read_with(cx, |manager, cx| {
            manager.tabs.active_tab().read(cx).focused_pane_id()
        });
        manager.update(cx, |manager, cx| {
            manager.tabs.active_tab().update(cx, |view, cx| {
                view.set_test_attention(remaining, 1, cx);
            });
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("tab-status-1-attention").is_some());
        assert!(
            cx.debug_bounds(format!("pane-status-{}-attention", remaining.get()).leak())
                .is_some()
        );
    }

    /// A program's own glyph takes the Terminal Session's slot rather than sitting beside it.
    #[gpui::test]
    fn local_reported_glyph_should_take_the_terminal_session_glyph(cx: &mut TestAppContext) {
        let (manager, records, cx) = tab_manager(cx);
        assert_reported_glyph(&manager, &records, false, cx);
    }

    fn assert_reported_glyph(
        manager: &Entity<TabManager>,
        records: &TestTerminalSessionRecords,
        remote: bool,
        cx: &mut VisualTestContext,
    ) {
        use crate::terminal::metadata::TitleProvenance;
        let identity = |cx: &mut VisualTestContext| {
            manager.read_with(cx, |manager, cx| {
                manager.tabs.active_tab().read(cx).tab_identity()
            })
        };
        let report = |_records: &TestTerminalSessionRecords,
                      generation: u64,
                      title: &'static str,
                      cx: &mut VisualTestContext| {
            report_metadata(cx, 1, generation, move |metadata| {
                metadata.directory.path = Arc::from("/srv/app");
                if remote {
                    metadata.context = remote_metadata_context("/srv/app");
                }
                metadata.title.value = Arc::from(title);
                metadata.title.provenance = TitleProvenance::TerminalControl;
            });
            cx.run_until_parked();
        };

        report(records, 1, "\u{2733} Claude Code", cx);
        let reported = identity(cx);
        assert_eq!(
            (
                reported.remote,
                reported.glyph.as_ref().map(|glyph| glyph.as_ref()),
                reported.activity.as_ref()
            ),
            (remote, Some("\u{2733}"), "Claude Code")
        );
        // The Tab carries one glyph, in the slot the Terminal Session's own glyph would have taken.
        let origin = if remote {
            "tab-origin-1-remote"
        } else {
            "tab-origin-1-local"
        };
        let glyph = cx.update(|_, cx| {
            crate::ui::appearance::chrome(cx)
                .icons
                .metrics(IconRole::Status)
                .glyph_size
        });
        assert_eq!(
            cx.debug_bounds(origin)
                .expect("the Tab lost its glyph")
                .size,
            gpui::size(glyph, glyph)
        );

        // A title without a glyph leaves the Terminal Session with its own.
        report(records, 2, "cargo test", cx);
        let plain = identity(cx);
        assert_eq!(
            (
                plain.glyph.as_ref().map(|glyph| glyph.as_ref()),
                plain.activity.as_ref()
            ),
            (None, "cargo test")
        );
    }

    /// Local and Remote Terminal Sessions present every OSC 9;4 state the same way in the Tab and
    /// the Pane Caption, independently of the title, and removing the status leaves no mark.
    #[gpui::test]
    fn local_progress_should_present_each_state_in_tab_and_caption(cx: &mut TestAppContext) {
        let (manager, records, cx) = tab_manager(cx);
        assert_progress_states(&manager, &records, false, cx);
    }

    fn assert_progress_states(
        manager: &Entity<TabManager>,
        _records: &TestTerminalSessionRecords,
        remote: bool,
        cx: &mut VisualTestContext,
    ) {
        use super::super::terminal_status::TerminalProgress;
        use crate::terminal::metadata::{ProgressMetadata, TitleProvenance};
        let states = [
            (
                ProgressMetadata::Normal(55),
                TerminalProgress::Normal(55),
                Some(["tab-status-1-normal", "pane-status-1-normal"]),
            ),
            (
                ProgressMetadata::Indeterminate,
                TerminalProgress::Indeterminate,
                Some(["tab-status-1-indeterminate", "pane-status-1-indeterminate"]),
            ),
            (
                ProgressMetadata::Error(10),
                TerminalProgress::Error(10),
                Some(["tab-status-1-error", "pane-status-1-error"]),
            ),
            (
                ProgressMetadata::Paused(20),
                TerminalProgress::Paused(20),
                Some(["tab-status-1-paused", "pane-status-1-paused"]),
            ),
            (ProgressMetadata::None, TerminalProgress::None, None),
        ];
        for (generation, (progress, presented, selectors)) in (1..).zip(states) {
            report_metadata(cx, 1, generation, |metadata| {
                metadata.directory.path = Arc::from("/srv/app");
                if remote {
                    metadata.context = remote_metadata_context("/srv/app");
                }
                metadata.title.value = Arc::from("build");
                metadata.title.provenance = TitleProvenance::TerminalControl;
                metadata.progress = progress;
            });
            cx.run_until_parked();
            // Progress is presented in the glyph and never replaces the title.
            let identity = manager.read_with(cx, |manager, cx| {
                manager.tabs.active_tab().read(cx).tab_identity()
            });
            assert_eq!(
                (
                    identity.remote,
                    identity.progress,
                    identity.activity.as_ref()
                ),
                (remote, presented, "build")
            );
            // A rendered frame keeps no record of what it stopped drawing, so rendering is checked
            // for presence only; the typed identity above covers removal.
            for selector in selectors.into_iter().flatten() {
                assert!(
                    cx.debug_bounds(selector).is_some(),
                    "remote={remote} {selector} {progress:?}"
                );
            }
            if progress == ProgressMetadata::Indeterminate {
                for selector in [
                    "tab-status-1-progress-frame",
                    "pane-status-1-progress-frame",
                ] {
                    assert!(
                        cx.debug_bounds(selector).is_some(),
                        "remote={remote} {selector}"
                    );
                }
            }
        }
    }

    #[gpui::test]
    fn local_status_follows_reported_activity_and_command_lifetime(cx: &mut TestAppContext) {
        let (manager, records, cx) = tab_manager(cx);
        assert_reported_activity_lifecycle(&manager, &records, false, cx);
    }

    fn assert_reported_activity_lifecycle(
        manager: &Entity<TabManager>,
        _records: &TestTerminalSessionRecords,
        remote: bool,
        cx: &mut VisualTestContext,
    ) {
        use super::super::terminal_status::TerminalProgress;
        use crate::terminal::metadata::{MetadataTracker, TerminalMetadataContext};
        use std::time::{Duration, Instant};

        let epoch = Instant::now();
        let context = if remote {
            remote_metadata_context("/srv/app")
        } else {
            TerminalMetadataContext::local(
                crate::local_path::LocalPathSemantics::Posix,
                "/tmp/app",
                Default::default(),
            )
        };
        let mut tracker = MetadataTracker::new_with_context(context, "zsh", epoch);
        let generation = std::cell::Cell::new(0);
        let publish = |tracker: &MetadataTracker, cx: &mut VisualTestContext| {
            generation.set(generation.get() + 1);
            report_metadata(cx, 1, generation.get(), |metadata| {
                let revision = metadata.revision;
                *metadata = (*tracker.snapshot()).clone();
                metadata.revision = revision;
            });
            cx.run_until_parked();
            manager.read_with(cx, |manager, cx| {
                manager.tabs.active_tab().read(cx).tab_identity()
            })
        };

        tracker.apply_semantic_prompt("C;cmdline=interactive", epoch);
        tracker.set_reported_title("✳ agent", epoch);
        tracker.advance_status(epoch + Duration::from_secs(60));
        assert_eq!(publish(&tracker, cx).progress, TerminalProgress::None);
        assert!(cx.debug_bounds("tab-status-1-progress-frame").is_none());
        assert!(cx.debug_bounds("pane-status-1-progress-frame").is_none());

        let started = epoch + Duration::from_secs(61);
        tracker.set_reported_title("◐ agent", started);
        let pending = publish(&tracker, cx);
        assert_eq!(
            pending.glyph.as_ref().map(|glyph| glyph.as_ref()),
            Some("✳")
        );
        assert_eq!(pending.progress, TerminalProgress::None);
        // Claude holds its first title frame for roughly a second. A title rename during that
        // interval must update the words without exposing the program's temporary loader.
        tracker.advance_status(started + Duration::from_millis(700));
        tracker.set_reported_title("◐ renamed", started + Duration::from_millis(800));
        let pending = publish(&tracker, cx);
        assert_eq!(pending.activity.as_ref(), "renamed");
        assert_eq!(
            pending.glyph.as_ref().map(|glyph| glyph.as_ref()),
            Some("✳")
        );
        assert_eq!(pending.progress, TerminalProgress::None);
        tracker.set_reported_title("◑ renamed", started + Duration::from_millis(1000));
        assert_eq!(
            publish(&tracker, cx).progress,
            TerminalProgress::TitleActivity
        );
        assert!(cx.debug_bounds("tab-status-1-progress-frame").is_some());
        assert!(cx.debug_bounds("pane-status-1-progress-frame").is_some());

        tracker.set_reported_title("π - agent", started + Duration::from_secs(1));
        let ready = publish(&tracker, cx);
        assert_eq!(ready.glyph.as_ref().map(|glyph| glyph.as_ref()), Some("π"));
        assert_eq!(ready.progress, TerminalProgress::None);
        assert!(cx.debug_bounds("tab-status-1-progress-frame").is_none());
        assert!(cx.debug_bounds("pane-status-1-progress-frame").is_none());

        tracker.apply_progress_report(3, None, started + Duration::from_secs(2));
        assert_eq!(
            publish(&tracker, cx).progress,
            TerminalProgress::Indeterminate
        );
        assert!(cx.debug_bounds("tab-status-1-progress-frame").is_some());
        assert!(cx.debug_bounds("pane-status-1-progress-frame").is_some());
        tracker.apply_progress_report(0, None, started + Duration::from_secs(3));
        assert_eq!(publish(&tracker, cx).progress, TerminalProgress::None);

        tracker.apply_semantic_prompt("D;0", started + Duration::from_secs(4));
        let finished = publish(&tracker, cx);
        assert_eq!(finished.glyph, None);
        assert_eq!(finished.progress, TerminalProgress::None);
        tracker.apply_semantic_prompt("C;cmdline=ls", started + Duration::from_secs(5));
        let next = publish(&tracker, cx);
        assert_eq!(next.activity.as_ref(), "ls");
        assert_eq!(next.glyph, None);
        assert_eq!(next.progress, TerminalProgress::None);
    }

    /// A hidden Tab gets no Screens, yet its item tracks the Terminal Session's title and progress.
    #[gpui::test]
    fn background_tab_should_follow_retained_title_and_progress(cx: &mut TestAppContext) {
        use super::super::terminal_status::TerminalProgress;
        use crate::terminal::metadata::{ProgressMetadata, TitleProvenance};
        let (manager, _records, cx) = tab_manager(cx);
        click("create-tab-button", cx);
        report_metadata(cx, 1, 1, |metadata| {
            metadata.title.value = Arc::from("agent");
            metadata.title.provenance = TitleProvenance::TerminalControl;
            metadata.progress = ProgressMetadata::Error(0);
        });
        cx.run_until_parked();

        let identity = manager.read_with(cx, |manager, cx| {
            manager
                .tabs
                .iter()
                .find(|(tab_id, _)| *tab_id == TabId::new(1))
                .map(|(_, view)| view.read(cx).tab_identity())
                .unwrap()
        });
        assert_eq!(
            (identity.activity.as_ref(), identity.progress),
            ("agent", TerminalProgress::Error(0))
        );
        assert!(cx.debug_bounds("tab-item-1-inactive").is_some());
        assert!(cx.debug_bounds("tab-status-1-error").is_some());
    }

    /// A narrow Tab gives up its words before it gives up its status glyph or its close control,
    /// keeping both controls inside the item bounds at the narrowest width.
    #[gpui::test]
    fn narrow_tabs_should_keep_status_glyph_and_close_within_item_bounds(cx: &mut TestAppContext) {
        use crate::terminal::metadata::{ProgressMetadata, TitleProvenance};
        let (_manager, _records, cx) = tab_manager(cx);
        report_metadata(cx, 1, 1, |metadata| {
            metadata.title.value =
                Arc::from("a terminal title long enough to need truncating in a narrow Tab");
            metadata.title.provenance = TitleProvenance::TerminalControl;
            metadata.progress = ProgressMetadata::Indeterminate;
        });
        cx.run_until_parked();
        for _ in 0..6 {
            click("create-tab-button", cx);
        }
        cx.run_until_parked();

        let item = cx
            .debug_bounds("tab-item-1-inactive")
            .expect("the first Tab was not rendered");
        let origin = cx
            .debug_bounds("tab-origin-1-local")
            .expect("a narrowed Tab should keep its origin glyph");
        let progress = cx
            .debug_bounds("tab-status-1-indeterminate")
            .expect("a narrowed Tab should keep its status");
        let close = cx
            .debug_bounds("tab-close-button-1")
            .expect("a narrowed Tab should keep its close control");
        let minimum =
            cx.update(|_, cx| crate::ui::appearance::chrome(cx).spacing(TAB_ITEM_MINIMUM_WIDTH));

        assert!(
            item.size.width >= minimum,
            "got {item:?} against {minimum:?}"
        );
        for segment in [origin, progress, close] {
            assert!(
                segment.left() >= item.left() && segment.right() <= item.right(),
                "{segment:?} should stay inside its Tab {item:?}"
            );
        }
    }

    #[gpui::test]
    fn hover_close_button_should_close_its_tab_without_activating_it(cx: &mut TestAppContext) {
        let (manager, records, cx) = tab_manager(cx);
        click("create-tab-button", cx);

        click("tab-close-button-1", cx);

        let state = manager.read_with(cx, |manager, _| {
            (
                manager.tabs.len(),
                manager.tabs.active_tab_id(),
                records.dropped_session_ids(),
            )
        });
        assert_eq!(state, (1, TabId::new(2), vec![1]));
    }

    #[gpui::test]
    fn inactive_first_mouse_on_hidden_tab_close_does_not_close_the_tab(cx: &mut TestAppContext) {
        let (manager, records, cx) = tab_manager(cx);
        click("create-tab-button", cx);
        let close = cx
            .debug_bounds("tab-close-button-1")
            .expect("the inactive Tab close button was not rendered")
            .center();
        cx.deactivate_window();
        cx.run_until_parked();

        cx.simulate_event(MouseDownEvent {
            button: MouseButton::Left,
            position: close,
            modifiers: Modifiers::none(),
            click_count: 1,
            first_mouse: true,
        });
        cx.simulate_event(MouseUpEvent {
            button: MouseButton::Left,
            position: close,
            modifiers: Modifiers::none(),
            click_count: 1,
        });
        cx.run_until_parked();

        assert_eq!(
            manager.read_with(cx, |manager, _| manager.tabs.len()),
            2,
            "the activation click must not invoke an opacity-zero close action"
        );
        assert!(records.dropped_session_ids().is_empty());
    }

    #[gpui::test]
    fn inactive_first_mouse_can_close_the_visible_active_tab(cx: &mut TestAppContext) {
        let (manager, records, cx) = tab_manager(cx);
        click("create-tab-button", cx);
        let close = cx
            .debug_bounds("tab-close-button-2")
            .expect("the Active Tab close button was not rendered")
            .center();
        cx.deactivate_window();
        cx.run_until_parked();

        cx.simulate_event(MouseDownEvent {
            button: MouseButton::Left,
            position: close,
            modifiers: Modifiers::none(),
            click_count: 1,
            first_mouse: true,
        });
        cx.simulate_event(MouseUpEvent {
            button: MouseButton::Left,
            position: close,
            modifiers: Modifiers::none(),
            click_count: 1,
        });
        cx.run_until_parked();

        assert_eq!(
            manager.read_with(cx, |manager, _| manager.tabs.len()),
            1,
            "the visible active-Tab action remains available on the activation click"
        );
        assert_eq!(records.dropped_session_ids(), vec![2]);
    }

    #[gpui::test]
    fn active_tab_close_button_should_close_the_active_tab(cx: &mut TestAppContext) {
        let (manager, records, cx) = tab_manager(cx);
        click("create-tab-button", cx);

        click("tab-close-button-2", cx);

        let state = manager.read_with(cx, |manager, _| {
            (
                manager.tabs.len(),
                manager.tabs.active_tab_id(),
                records.dropped_session_ids(),
            )
        });
        assert_eq!(state, (1, TabId::new(1), vec![2]));
    }

    #[gpui::test]
    fn tab_close_button_should_use_a_compact_right_inset(cx: &mut TestAppContext) {
        let (_manager, _records, cx) = tab_manager(cx);
        let item = cx
            .debug_bounds("tab-item-1-active")
            .expect("the Active Tab item was not rendered");
        let close_button = cx
            .debug_bounds("tab-close-button-1")
            .expect("the Active Tab close button was not rendered");
        let identity = cx
            .debug_bounds("tab-identity-1")
            .expect("the Active Tab identity was not rendered");

        assert_eq!(
            (
                item.origin.x + item.size.width - (close_button.origin.x + close_button.size.width),
                close_button.size,
            ),
            (px(TAB_ITEM_RIGHT_PADDING), gpui::size(px(20.0), px(20.0)),)
        );
        assert!(
            identity.right() + px(TAB_TRAILING_GAP) <= close_button.left(),
            "the visible Active Tab identity {identity:?} should stop before its floating Close control {close_button:?}"
        );
    }

    #[gpui::test]
    fn inactive_tab_identity_should_reserve_close_width_before_reveal(cx: &mut TestAppContext) {
        let (_manager, _records, cx) = tab_manager(cx);
        click("create-tab-button", cx);

        let item = cx
            .debug_bounds("tab-item-1-inactive")
            .expect("the inactive Tab item was not rendered");
        let title = cx
            .debug_bounds("tab-title-1")
            .expect("the inactive Tab title was not rendered");
        let close_button = cx
            .debug_bounds("tab-close-button-1")
            .expect("the inactive Tab close button was not rendered");

        assert_eq!(item.right() - title.right(), px(TAB_ITEM_RIGHT_PADDING));
        let resting_identity = cx
            .debug_bounds("tab-identity-1")
            .expect("the inactive Tab identity was not rendered");
        assert!(
            resting_identity.right() + px(TAB_TRAILING_GAP) <= close_button.left(),
            "the resting identity {resting_identity:?} should reserve the hidden Close slot {close_button:?}"
        );

        cx.simulate_mouse_move(item.center(), None, Modifiers::none());
        cx.run_until_parked();
        let hovered_identity = cx
            .debug_bounds("tab-identity-1")
            .expect("the hovered inactive Tab title was not rendered");
        assert_eq!(
            hovered_identity, resting_identity,
            "revealing Close must not change the identity's available width or truncation point"
        );
    }

    #[gpui::test]
    fn create_button_should_follow_fitting_tabs_and_move_back_after_closing(
        cx: &mut TestAppContext,
    ) {
        let (manager, _, cx) = tab_manager(cx);
        for (index, selector) in [
            "tab-item-1-active",
            "tab-item-2-active",
            "tab-item-3-active",
        ]
        .into_iter()
        .enumerate()
        {
            let tab = cx.debug_bounds(selector).unwrap();
            let button = cx.debug_bounds("create-tab-button").unwrap();
            let area = cx.debug_bounds("create-tab-area").unwrap();
            assert_eq!(area.left(), tab.right());
            assert_eq!(area.size, gpui::size(px(TAB_BAR_HEIGHT), tab.size.height));
            assert_eq!(button.center(), area.center());
            assert_eq!(button.center().y, tab.center().y);
            if index < 2 {
                click("create-tab-button", cx);
            }
        }
        cx.update(|window, cx| {
            manager.update(cx, |manager, cx| {
                manager.close_tab(TabId::new(3), window, cx);
            })
        });
        cx.run_until_parked();
        assert_eq!(
            cx.debug_bounds("create-tab-area").unwrap().left(),
            cx.debug_bounds("tab-item-2-active").unwrap().right(),
        );
    }

    #[gpui::test]
    fn create_button_should_stay_reachable_across_resize_and_sidebar_changes(
        cx: &mut TestAppContext,
    ) {
        let (manager, _, cx) = tab_manager(cx);
        click("create-tab-button", cx);
        click("create-tab-button", cx);
        for width in [600.0, 1200.0] {
            cx.simulate_resize(gpui::size(px(width), px(600.0)));
            cx.run_until_parked();
            for visible in [false, true] {
                manager.update(cx, |manager, cx| {
                    manager.set_sidebar_layout(
                        visible,
                        px(WORKSPACE_SIDEBAR_DEFAULT_WIDTH),
                        px(WORKSPACE_SIDEBAR_MINIMUM_WIDTH),
                        cx,
                    )
                });
                cx.run_until_parked();
                let strip = cx.debug_bounds("tab-items").unwrap();
                let button = cx.debug_bounds("create-tab-button").unwrap();
                let area = cx.debug_bounds("create-tab-area").unwrap();
                let bar = cx.debug_bounds("tab-bar").unwrap();
                assert_eq!(area.left(), strip.right());
                assert!(area.right() <= bar.right());
                // The create control fills the band beneath the window's own edge.
                assert_eq!(
                    area.size,
                    gpui::size(px(TAB_BAR_HEIGHT), top_band_height(cx))
                );
                assert_eq!(area.bottom(), bar.bottom());
                assert_eq!(button.center(), area.center());
                assert_eq!(button.size, gpui::size(px(28.0), px(28.0)));
                if width == 1200.0 {
                    assert_eq!(
                        area.left(),
                        cx.debug_bounds("tab-item-3-active").unwrap().right()
                    );
                }
            }
        }
        click("create-tab-button", cx);
        assert_eq!(manager.read_with(cx, |manager, _| manager.tabs.len()), 4);
    }

    #[gpui::test]
    fn creating_tabs_should_scroll_the_active_tab_into_view(cx: &mut TestAppContext) {
        let (manager, _records, cx) = tab_manager(cx);

        for _ in 0..20 {
            click("create-tab-button", cx);
        }

        let state = manager.read_with(cx, |manager, _| {
            (
                manager.tabs.len(),
                manager.tabs.active_tab_id(),
                manager.tab_bar_scroll_handle.offset().x,
            )
        });
        assert_eq!((state.0, state.1), (21, TabId::new(21)));
        assert!(
            state.2 < px(0.0),
            "the Tab bar did not scroll; offset was {:?}",
            state.2
        );
        let strip = cx.debug_bounds("tab-items").unwrap();
        let button = cx.debug_bounds("create-tab-button").unwrap();
        let area = cx.debug_bounds("create-tab-area").unwrap();
        let bar = cx.debug_bounds("tab-bar").unwrap();
        assert_eq!(area.left(), strip.right());
        assert!(area.right() <= bar.right());
        // The create control fills the band beneath the window's own edge.
        assert_eq!(
            area.size,
            gpui::size(px(TAB_BAR_HEIGHT), top_band_height(cx))
        );
        assert_eq!(area.bottom(), bar.bottom());
        assert_eq!(button.center(), area.center());
        let active = cx.debug_bounds("tab-item-21-active").unwrap();
        assert!(active.left() >= strip.left());
        assert!(active.right() <= strip.right());
    }

    use crate::ui::drag_and_drop::{AnimatePresence, finish_slides, painted_quad, within};

    fn tab_order(manager: &Entity<TabManager>, cx: &mut VisualTestContext) -> Vec<u64> {
        manager.read_with(cx, |manager, _| {
            manager
                .tabs
                .iter()
                .map(|(tab_id, _)| tab_id.get())
                .collect()
        })
    }

    fn drag_tab(
        from: gpui::Point<Pixels>,
        path: &[gpui::Point<Pixels>],
        cx: &mut VisualTestContext,
    ) {
        cx.simulate_mouse_move(from, None, Modifiers::none());
        cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
        for position in path {
            cx.simulate_mouse_move(*position, Some(MouseButton::Left), Modifiers::none());
            cx.run_until_parked();
        }
    }

    #[gpui::test]
    fn a_tab_held_still_while_it_grows_should_open_a_gap_as_wide_as_it_grows(
        cx: &mut TestAppContext,
    ) {
        let (_manager, _records, cx) = tab_manager(cx);
        click("create-tab-button", cx);
        click("create-tab-button", cx);
        click("create-tab-button", cx);
        finish_slides(cx);
        let first = cx.debug_bounds("tab-item-1-inactive").unwrap().origin;
        let rest = [
            "tab-item-2-inactive",
            "tab-item-3-inactive",
            "tab-item-4-active",
        ]
        .map(|selector| cx.debug_bounds(selector).unwrap().origin);
        click("tab-close-button-4", cx);
        finish_slides(cx);
        cx.update(|_, cx| cx.set_global(AnimatePresence));
        click("create-tab-button", cx);
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(60));
        cx.update(|window, cx| window.simulate_next_frame(cx));
        cx.run_until_parked();
        let grabbed = cx.debug_bounds("tab-item-5-active").unwrap().center();
        let held = first + point(px(4.0), px(10.0));

        drag_tab(grabbed, &[grabbed - point(px(8.0), px(0.0)), held], cx);
        for _ in 0..60 {
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(16));
            cx.update(|window, cx| window.simulate_next_frame(cx));
            cx.run_until_parked();
        }

        assert_eq!(
            [
                "tab-item-1-inactive",
                "tab-item-2-inactive",
                "tab-item-3-inactive",
            ]
            .map(|selector| cx.debug_bounds(selector).map(|tab| tab.origin)),
            rest.map(Some),
            "Tabs must make room for the whole lifted Tab once it has grown, while the pointer \
             holds still"
        );
    }

    #[gpui::test]
    fn a_tab_dragged_while_it_grows_should_leave_every_tab_at_rest(cx: &mut TestAppContext) {
        let (manager, _records, cx) = tab_manager(cx);
        click("create-tab-button", cx);
        click("create-tab-button", cx);
        click("create-tab-button", cx);
        finish_slides(cx);
        let rest = [1, 2, 3, 4].map(|tab| {
            cx.debug_bounds(if tab == 4 {
                "tab-item-4-active"
            } else {
                [
                    "",
                    "tab-item-1-inactive",
                    "tab-item-2-inactive",
                    "tab-item-3-inactive",
                ][tab]
            })
            .unwrap()
            .origin
        });
        click("tab-close-button-4", cx);
        finish_slides(cx);
        cx.update(|_, cx| cx.set_global(AnimatePresence));
        click("create-tab-button", cx);
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(60));
        cx.update(|window, cx| window.simulate_next_frame(cx));
        cx.run_until_parked();
        let grabbed = cx.debug_bounds("tab-item-5-active").unwrap().center();
        let release = rest[0] + point(px(4.0), px(10.0));

        drag_tab(grabbed, &[grabbed - point(px(8.0), px(0.0)), release], cx);
        finish_slides(cx);
        cx.simulate_mouse_up(release, MouseButton::Left, Modifiers::none());
        finish_slides(cx);

        assert_eq!(
            (
                tab_order(&manager, cx),
                [
                    "tab-item-5-active",
                    "tab-item-1-inactive",
                    "tab-item-2-inactive",
                    "tab-item-3-inactive",
                ]
                .map(|selector| cx.debug_bounds(selector).map(|tab| tab.origin)),
            ),
            (vec![5, 1, 2, 3], rest.map(Some)),
            "a Tab dropped after it finished growing must leave every Tab in its own place"
        );
    }

    #[gpui::test]
    fn switching_tabs_while_a_gap_closes_should_move_the_selection_from_where_it_was_drawn(
        cx: &mut TestAppContext,
    ) {
        let (manager, _records, cx) = tab_manager(cx);
        click("create-tab-button", cx);
        click("create-tab-button", cx);
        cx.update(|window, cx| {
            manager.update(cx, |manager, cx| manager.activate_tab_at(1, window, cx));
        });
        finish_slides(cx);
        cx.update(|_, cx| cx.set_global(AnimatePresence));
        click("tab-close-button-2", cx);
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(60));
        cx.update(|window, cx| window.simulate_next_frame(cx));
        cx.run_until_parked();
        let drawn = cx.debug_bounds("tab-item-3-chip").unwrap().origin;

        click("tab-item-1-inactive", cx);
        let leaving = cx.debug_bounds("tab-item-1-chip").unwrap().origin;

        assert_eq!(
            leaving, drawn,
            "the selection must leave from where it was drawn while the closed Tab's gap closes"
        );
    }

    #[gpui::test]
    fn a_tab_dragged_while_it_grows_should_lift_at_its_full_size(cx: &mut TestAppContext) {
        let (_manager, _records, cx) = tab_manager(cx);
        let full = cx.debug_bounds("tab-item-1-active").unwrap().size;
        cx.update(|_, cx| cx.set_global(AnimatePresence));
        click("create-tab-button", cx);
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(60));
        cx.update(|window, cx| window.simulate_next_frame(cx));
        cx.run_until_parked();
        let grabbed = cx.debug_bounds("tab-item-2-active").unwrap().center();

        drag_tab(grabbed, &[grabbed - point(px(8.0), px(0.0))], cx);
        let lifted = cx
            .debug_bounds("tab-preview-2-active")
            .map(|preview| preview.size);
        cx.simulate_mouse_up(
            grabbed - point(px(8.0), px(0.0)),
            MouseButton::Left,
            Modifiers::none(),
        );
        cx.run_until_parked();

        assert_eq!(
            lifted,
            Some(full),
            "a Tab lifted while it grows must lift at its full size"
        );
    }

    #[gpui::test]
    fn a_tab_lifted_while_it_grows_into_a_full_bar_should_lift_as_wide_as_the_tabs_beside_it(
        cx: &mut TestAppContext,
    ) {
        let (_manager, _records, cx) = tab_manager(cx);
        narrow_window(cx);
        for _ in 0..10 {
            click("create-tab-button", cx);
        }
        finish_slides(cx);
        let resting = cx.debug_bounds("tab-item-10-inactive").unwrap().size;
        cx.update(|_, cx| cx.set_global(AnimatePresence));
        click("create-tab-button", cx);
        next_frame_after(60, cx);
        let strip = cx.debug_bounds("tab-items").unwrap();
        let grabbed = cx
            .debug_bounds("tab-item-12-active")
            .unwrap()
            .intersect(&strip)
            .center();

        drag_tab(grabbed, &[grabbed - point(px(8.0), px(0.0))], cx);
        let lifted = cx
            .debug_bounds("tab-preview-12-active")
            .map(|preview| preview.size);
        cx.simulate_mouse_up(
            grabbed - point(px(8.0), px(0.0)),
            MouseButton::Left,
            Modifiers::none(),
        );
        finish_slides(cx);
        let landed = cx.debug_bounds("tab-item-12-active").unwrap().size;

        assert_eq!(
            (lifted, landed),
            (Some(resting), resting),
            "a Tab lifted while it grows into a bar of Tabs at their readable minimum must lift \
             as wide as the Tabs beside it, which it ends as"
        );
    }

    #[gpui::test]
    fn a_tab_dropped_while_a_gap_closes_should_land_without_a_jump(cx: &mut TestAppContext) {
        let (manager, _records, cx) = tab_manager(cx);
        for _ in 0..3 {
            click("create-tab-button", cx);
        }
        finish_slides(cx);
        let rest = [
            "tab-item-1-inactive",
            "tab-item-3-inactive",
            "tab-item-4-active",
        ]
        .map(|selector| cx.debug_bounds(selector).unwrap());
        cx.update(|_, cx| cx.set_global(AnimatePresence));
        cx.update(|window, cx| {
            manager.update(cx, |manager, cx| {
                manager.close_tab(TabId::new(2), window, cx);
            })
        });
        cx.run_until_parked();
        let grabbed = rest[0].center();
        // Past the middle of the Tab it passes, where a release reorders rather than joins it.
        let release = rest[2].center() + point(px(60.0), px(0.0));
        drag_tab(grabbed, &[grabbed + point(px(8.0), px(0.0)), release], cx);
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(60));
        cx.update(|window, cx| window.simulate_next_frame(cx));
        cx.run_until_parked();
        let drawn = ["tab-item-3-inactive", "tab-item-4-active"]
            .map(|selector| cx.debug_bounds(selector).unwrap().origin);

        cx.simulate_mouse_up(release, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        let dropped = ["tab-item-3-inactive", "tab-item-4-active"]
            .map(|selector| cx.debug_bounds(selector).unwrap().origin);

        assert_eq!(tab_order(&manager, cx), vec![3, 4, 1]);
        assert_eq!(
            dropped, drawn,
            "the Tabs a drop passes must stay where they were drawn as it lands"
        );
    }

    #[gpui::test]
    fn a_tab_drag_released_on_its_first_move_should_land(cx: &mut TestAppContext) {
        let (manager, _records, cx) = tab_manager(cx);
        click("create-tab-button", cx);
        click("create-tab-button", cx);
        let first = cx.debug_bounds("tab-item-1-inactive").unwrap();
        let third = cx.debug_bounds("tab-item-3-active").unwrap();
        // Past the middle of the Tab it passes, where a release reorders rather than joins it.
        let release = point(third.right() - px(4.0), third.center().y);

        drag_tab(first.center(), &[release], cx);
        cx.simulate_mouse_up(release, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();

        assert_eq!(tab_order(&manager, cx), vec![2, 3, 1]);
    }

    #[gpui::test]
    fn a_tab_released_beside_the_tab_bar_should_land_at_its_end(cx: &mut TestAppContext) {
        let (manager, _records, cx) = tab_manager(cx);
        click("create-tab-button", cx);
        click("create-tab-button", cx);
        let strip = cx.debug_bounds("tab-items").unwrap();
        let first = cx.debug_bounds("tab-item-1-inactive").unwrap();
        let last = cx.debug_bounds("tab-item-3-active").unwrap();
        // Level with the Tabs, a little past the strip's trailing end.
        let beside = point(strip.right() + px(12.0), last.center().y);

        drag_tab(
            first.center(),
            &[first.center() + point(px(8.0), px(0.0)), beside],
            cx,
        );
        cx.simulate_mouse_up(beside, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();

        assert_eq!(tab_order(&manager, cx), vec![2, 3, 1]);
    }

    #[gpui::test]
    fn a_new_tab_should_grow_in_and_a_closed_one_should_close_its_gap(cx: &mut TestAppContext) {
        let (_manager, _records, cx) = tab_manager(cx);
        cx.update(|_, cx| cx.set_global(AnimatePresence));
        let create = |cx: &mut VisualTestContext| {
            cx.debug_bounds("create-tab-area")
                .expect("the Create Tab control was not rendered")
                .left()
        };
        let width = cx.debug_bounds("tab-item-1-active").unwrap().size.width;
        let before = create(cx);
        let selection = cx.debug_bounds("tab-item-1-chip").unwrap().origin;

        click("create-tab-button", cx);
        let entering = create(cx);
        let leaving = cx.debug_bounds("tab-item-2-chip").map(|chip| chip.origin);
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(30));
        cx.update(|window, cx| window.simulate_next_frame(cx));
        cx.run_until_parked();
        let growing = create(cx);
        finish_slides(cx);
        let entered = create(cx);
        let landed = cx.debug_bounds("tab-item-2-chip").map(|chip| chip.origin);
        click("tab-close-button-2", cx);
        let closing = create(cx);
        finish_slides(cx);
        let closed = create(cx);

        assert_eq!(
            (entering, entered, closing, closed),
            (before, before + width, before + width, before),
            "a new Tab must grow from nothing, and a closed Tab's place must close from its full \
             width"
        );
        assert!(
            before < growing && growing < before + width,
            "a new Tab must be part way in shortly after it opens, got {growing:?}"
        );
        assert_eq!(
            (leaving, landed),
            (Some(selection), Some(selection + point(width, px(0.0)))),
            "the selection must move from the old Tab to the new one"
        );
    }

    #[gpui::test]
    fn switching_tabs_should_move_the_selection_from_the_old_tab(cx: &mut TestAppContext) {
        let (_manager, _records, cx) = tab_manager(cx);
        click("create-tab-button", cx);
        finish_slides(cx);
        cx.update(|_, cx| cx.set_global(AnimatePresence));
        let first = cx.debug_bounds("tab-item-1-inactive").unwrap();
        let second = cx.debug_bounds("tab-item-2-active").unwrap();
        let selection = cx.debug_bounds("tab-item-2-chip").unwrap();
        let chip = |cx: &mut VisualTestContext| {
            cx.debug_bounds("tab-item-1-chip")
                .expect("the selected Tab's chip was not rendered")
                .origin
        };

        click("tab-item-1-inactive", cx);
        let leaving = chip(cx);
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(30));
        cx.update(|window, cx| window.simulate_next_frame(cx));
        cx.run_until_parked();
        let moving = chip(cx);
        finish_slides(cx);
        let landed = chip(cx);

        let home = selection.origin + (first.origin - second.origin);
        assert_eq!(
            (leaving, landed),
            (selection.origin, home),
            "the selection must leave from the old Tab and land on the new one"
        );
        assert!(
            home.x < moving.x && moving.x < selection.origin.x,
            "the selection must be on its way shortly after the switch, got {moving:?}"
        );
    }

    /// Moves the test clock on by `ms` and draws the next frame.
    fn next_frame_after(ms: u64, cx: &mut VisualTestContext) {
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(ms));
        cx.update(|window, cx| window.simulate_next_frame(cx));
        cx.run_until_parked();
    }

    #[gpui::test]
    fn closing_the_active_tab_should_hand_the_selection_to_the_next_tab_where_it_stands(
        cx: &mut TestAppContext,
    ) {
        let (manager, _records, cx) = tab_manager(cx);
        click("create-tab-button", cx);
        click("create-tab-button", cx);
        cx.update(|window, cx| {
            manager.update(cx, |manager, cx| manager.activate_tab_at(1, window, cx));
        });
        finish_slides(cx);
        cx.update(|_, cx| cx.set_global(AnimatePresence));
        let second = cx.debug_bounds("tab-item-2-active").unwrap();
        let selection = cx.debug_bounds("tab-item-2-chip").unwrap();
        let third = cx.debug_bounds("tab-item-3-inactive").unwrap();
        let frame = |cx: &mut VisualTestContext| {
            (
                cx.debug_bounds("tab-item-3-active")
                    .expect("the next Tab was not rendered")
                    .origin,
                cx.debug_bounds("tab-item-3-chip")
                    .expect("the selection was not rendered")
                    .origin,
            )
        };

        click("tab-close-button-2", cx);
        let closing = frame(cx);
        let fading = (
            cx.debug_bounds("tab-leaving-2-active")
                .map(|face| face.origin),
            cx.debug_bounds("tab-departing-selection-chip")
                .map(|chip| chip.origin),
        );
        // The closed Tab fades where it stood while the next Tab slides over it into its place.
        next_frame_after(48, cx);
        let (moving, moving_selection) = frame(cx);
        let face = cx
            .debug_bounds("tab-leaving-2-active")
            .map(|face| face.origin);
        finish_slides(cx);
        let closed = frame(cx);

        let on_third = selection.origin + (third.origin - second.origin);
        let slot = third.origin.x - second.origin.x;
        assert_eq!(
            (closing, fading, face),
            (
                (third.origin, on_third),
                (Some(second.origin), Some(selection.origin)),
                Some(second.origin),
            ),
            "the closed Tab must fade with its selection where it stood, while the next Tab takes \
             the selection where it stands"
        );
        assert!(
            moving.x > second.origin.x && third.origin.x - moving.x > slot * 0.3,
            "the next Tab must slide most of the way into the closed Tab's place while it fades, \
             got {moving:?}"
        );
        assert_eq!(
            (moving_selection - moving, closed),
            (
                selection.origin - second.origin,
                (second.origin, selection.origin)
            ),
            "the selection must stay on the next Tab as it slides into the closed Tab's place"
        );
        assert!(
            cx.debug_bounds("tab-leaving-2-active").is_none(),
            "the closed Tab's face must leave with its place"
        );
    }

    #[gpui::test]
    fn a_trailing_close_with_room_should_leave_little_of_its_place_once_the_tab_has_faded(
        cx: &mut TestAppContext,
    ) {
        let (manager, _records, cx) = tab_manager(cx);
        click("create-tab-button", cx);
        click("create-tab-button", cx);
        finish_slides(cx);
        cx.update(|_, cx| cx.set_global(AnimatePresence));

        let closes = [16];
        let frames = record_trailing_closes(&manager, &closes, 400, cx);

        assert_closed_places_close_as_their_tabs_fade(&frames, &closes);
    }

    /// One frame of the Tab bar while Tabs close: when, in ms from the first close, where New
    /// Tab stands, where the strip ends, each Tab it draws by Tab, and the faces of the Tabs
    /// that closed which it still draws.
    struct ClosingFrame {
        at: u64,
        create: Pixels,
        strip_end: Pixels,
        tabs: Vec<(u64, gpui::Bounds<Pixels>)>,
        closed: Vec<(u64, gpui::Bounds<Pixels>)>,
        /// What clips each closed Tab's face, by Tab.
        clips: Vec<(u64, gpui::Bounds<Pixels>)>,
    }

    impl ClosingFrame {
        /// The place the closed Tabs leave, between the last Tab that stays and New Tab.
        fn gap(&self) -> Pixels {
            self.create
                - self
                    .tabs
                    .last()
                    .map_or(px(0.0), |(_, bounds)| bounds.right())
        }
    }

    /// Records a frame, then closes the Active Tab at each of `closes`, in ms from that frame,
    /// recording a frame every 16ms until `until`.
    fn record_trailing_closes(
        manager: &Entity<TabManager>,
        closes: &[u64],
        until: u64,
        cx: &mut VisualTestContext,
    ) -> Vec<ClosingFrame> {
        let mut frames = Vec::new();
        let mut closed = Vec::new();
        let mut at = 0;
        while at <= until {
            if closes.contains(&at) {
                // Closes in quick succession, as a person's repeated Close presses do; clicks this
                // close together would read as a double click.
                cx.update(|window, cx| {
                    manager.update(cx, |manager, cx| {
                        let active = manager.tabs.active_tab_id();
                        closed.push(active.get());
                        manager.close_tab(active, window, cx);
                    });
                });
                cx.run_until_parked();
            }
            let drawn = |tab: u64, role: &str, cx: &mut VisualTestContext| {
                ["active", "inactive"].into_iter().find_map(|state| {
                    cx.debug_bounds(leaked_selector(format!("{role}-{tab}-{state}")))
                        .map(|bounds| (tab, bounds))
                })
            };
            let tabs = tab_order(manager, cx)
                .into_iter()
                .filter_map(|tab| drawn(tab, "tab-item", cx))
                .collect();
            let faces = closed
                .iter()
                .filter_map(|tab| drawn(*tab, "tab-leaving", cx))
                .collect::<Vec<_>>();
            let clips = closed
                .iter()
                .filter_map(|tab| {
                    cx.debug_bounds(leaked_selector(format!("tab-closed-shown-{tab}")))
                        .map(|clip| (*tab, clip))
                })
                .collect();
            frames.push(ClosingFrame {
                at,
                create: cx.debug_bounds("create-tab-area").unwrap().left(),
                strip_end: cx.debug_bounds("tab-items").unwrap().right(),
                tabs,
                closed: faces,
                clips,
            });
            next_frame_after(16, cx);
            at += 16;
        }
        frames
    }

    /// Checks what every repeated close shows, from `frames`. New Tab stays beside the strip's
    /// end and moves only toward the Tabs, never a whole Tab's width in a frame. Each closed
    /// Tab's place does most of its closing while the Tab still shows whole where it stood, and
    /// little of it is left once the Tab has faded.
    fn assert_closed_places_close_as_their_tabs_fade(frames: &[ClosingFrame], closes: &[u64]) {
        let frame = |ms: u64| frames.iter().find(|frame| frame.at == ms).unwrap();
        for frame in frames {
            assert!(
                (frame.create - frame.strip_end).abs() <= px(1.0),
                "New Tab must stand beside the strip's end at {}ms, got {:?} beside {:?}",
                frame.at,
                frame.create,
                frame.strip_end
            );
        }
        for close in closes {
            let before = frame(close - 16);
            let (closed, slot) = *before.tabs.last().unwrap();
            for pair in frames.windows(2).filter(|pair| pair[1].at > *close) {
                let step = pair[0].create - pair[1].create;
                assert!(
                    step >= px(-0.5) && step < slot.size.width * 0.6,
                    "New Tab must move only toward the Tabs, without a jump, got {step:?} at {}ms",
                    pair[1].at
                );
            }
            let (closing, fading, faded) = (frame(*close), frame(close + 48), frame(close + 112));
            let width = slot.size.width;
            assert!(
                closing.gap() - fading.gap() > width * 0.3,
                "most of Tab {closed}'s place must close while it fades, got {:?} of {width:?} \
                 by {}ms",
                closing.gap() - fading.gap(),
                fading.at
            );
            assert!(
                fading.closed.iter().all(|(tab, face)| {
                    fading.clips.iter().any(|(clipped, clip)| {
                        clipped == tab
                            && face.left() >= clip.left() - px(0.5)
                            && face.right() <= clip.right() + px(0.5)
                    })
                }),
                "Tab {closed}'s face must paint whole behind the Tabs, not cut by its closing \
                 place, got {:?} in {:?}",
                fading.closed,
                fading.clips
            );
            assert!(
                fading.closed.iter().any(|(tab, face)| *tab == closed
                    && (face.left() - slot.left()).abs() <= px(1.0)
                    && (face.size.width - slot.size.width).abs() <= px(1.0)),
                "Tab {closed} must fade whole where it stood, got {:?} for {slot:?}",
                fading.closed
            );
            assert!(
                faded.closed.iter().all(|(tab, _)| *tab != closed) && faded.gap() <= width * 0.15,
                "little of Tab {closed}'s place may be left once it has faded, got {:?} of \
                 {width:?} at {}ms",
                faded.gap(),
                faded.at
            );
        }
        assert!(
            frames.last().unwrap().gap().abs() <= px(1.0),
            "every place must have closed, leaving New Tab beside the last Tab"
        );
    }

    #[gpui::test]
    fn repeated_trailing_closes_with_room_should_move_new_tab_with_the_strips_end(
        cx: &mut TestAppContext,
    ) {
        let (manager, _records, cx) = tab_manager(cx);
        for _ in 0..3 {
            click("create-tab-button", cx);
        }
        finish_slides(cx);
        let first = cx.debug_bounds("tab-item-1-inactive").unwrap();
        cx.update(|_, cx| cx.set_global(AnimatePresence));

        // The last Tab closes, then the next one while the first place still closes.
        let closes = [16, 176];
        let frames = record_trailing_closes(&manager, &closes, 640, cx);
        finish_slides(cx);
        let second = cx.debug_bounds("tab-item-2-active").unwrap();
        let create = cx.debug_bounds("create-tab-area").unwrap().left();

        assert_closed_places_close_as_their_tabs_fade(&frames, &closes);
        assert!(
            frames.iter().all(|frame| frame
                .tabs
                .iter()
                .all(|(_, bounds)| (bounds.size.width - first.size.width).abs() <= px(0.5))),
            "Tabs with room keep their width as others close"
        );
        assert!(
            (create - second.right()).abs() <= px(1.0),
            "New Tab must rest beside the last Tab, got {create:?} beside {second:?}"
        );
    }

    #[gpui::test]
    fn repeated_trailing_closes_in_a_full_bar_should_widen_the_tabs_and_free_new_tab_smoothly(
        cx: &mut TestAppContext,
    ) {
        let (manager, _records, cx) = tab_manager(cx);
        narrow_window(cx);
        for _ in 0..9 {
            click("create-tab-button", cx);
        }
        finish_slides(cx);
        let strip = cx.debug_bounds("tab-items").unwrap();
        let full_end = cx.debug_bounds("create-tab-area").unwrap().left();
        cx.update(|_, cx| cx.set_global(AnimatePresence));

        // Ten Tabs overflow the bar; five closes in quick succession leave room for the rest.
        let closes = [16, 208, 400, 592, 784];
        let frames = record_trailing_closes(&manager, &closes, 1200, cx);
        finish_slides(cx);
        let widths = tab_widths(&manager, cx);
        let last = cx.debug_bounds("tab-item-5-active").unwrap();
        let create = cx.debug_bounds("create-tab-area").unwrap().left();

        assert_closed_places_close_as_their_tabs_fade(&frames, &closes);
        // New Tab holds still at the bar's end while the Tabs fill it.
        assert!(
            frames[..3]
                .iter()
                .all(|frame| (frame.create - full_end).abs() <= px(0.5)),
            "New Tab must stay at the full bar's end while the Tabs overflow it"
        );
        // The Tabs that stay share the bar alike, the one beside a closing place included, and
        // move and widen without a jump.
        for frame in &frames {
            let shown = frame
                .tabs
                .iter()
                .filter(|(_, bounds)| {
                    bounds.left() >= strip.left() && bounds.right() <= frame.strip_end
                })
                .map(|(_, bounds)| bounds.size.width)
                .collect::<Vec<_>>();
            let narrowest = shown.iter().copied().fold(px(f32::MAX), Pixels::min);
            let widest = shown.iter().copied().fold(px(0.0), Pixels::max);
            assert!(
                widest - narrowest <= px(1.0),
                "the Tabs must share the bar alike at {}ms, got {shown:?}",
                frame.at
            );
        }
        for pair in frames.windows(2) {
            for (tab, bounds) in &pair[1].tabs {
                if let Some((_, before)) = pair[0].tabs.iter().find(|(other, _)| other == tab) {
                    let (moved, widened) = (
                        (bounds.left() - before.left()).abs(),
                        (bounds.size.width - before.size.width).abs(),
                    );
                    assert!(
                        moved < before.size.width * 0.6 && widened < px(10.0),
                        "Tab {tab} must move and widen without a jump at {}ms, moved {moved:?} \
                         and widened {widened:?}",
                        pair[1].at
                    );
                }
            }
        }
        assert!(
            widths
                .iter()
                .all(|width| (*width - px(TAB_ITEM_WIDTH)).abs() <= px(1.0))
                && (create - last.right()).abs() <= px(1.0)
                && create < full_end,
            "the Tabs must rest at their roomy width with New Tab beside the last, got {widths:?} \
             and {create:?} beside {last:?}"
        );
    }

    #[gpui::test]
    fn closing_the_active_tab_with_reduced_motion_should_land_the_selection_at_once(
        cx: &mut TestAppContext,
    ) {
        let (_manager, _records, cx) = tab_manager(cx);
        click("create-tab-button", cx);
        finish_slides(cx);
        let first = cx.debug_bounds("tab-item-1-inactive").unwrap();
        let second = cx.debug_bounds("tab-item-2-active").unwrap();
        let selection = cx.debug_bounds("tab-item-2-chip").unwrap();

        // Tests see reduced motion unless they opt into presence motion.
        click("tab-close-button-2", cx);

        assert_eq!(
            (
                cx.debug_bounds("tab-item-1-chip").map(|chip| chip.origin),
                cx.debug_bounds("tab-leaving-2-active"),
                cx.debug_bounds("create-tab-area").map(|area| area.left()),
            ),
            (
                Some(selection.origin + (first.origin - second.origin)),
                None,
                Some(first.right()),
            ),
            "with reduced motion a closed Tab leaves at once and the selection lands at once"
        );
    }

    #[gpui::test]
    fn selecting_a_tab_while_a_closed_tab_closes_its_gap_should_leave_from_the_selection(
        cx: &mut TestAppContext,
    ) {
        let (manager, _records, cx) = tab_manager(cx);
        click("create-tab-button", cx);
        click("create-tab-button", cx);
        finish_slides(cx);
        cx.update(|_, cx| cx.set_global(AnimatePresence));

        click("tab-close-button-2", cx);
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(100));
        cx.update(|window, cx| window.simulate_next_frame(cx));
        cx.run_until_parked();
        let closing = cx.debug_bounds("tab-item-3-chip").unwrap().origin;
        cx.update(|window, cx| {
            manager.update(cx, |manager, cx| manager.activate_tab_at(0, window, cx));
        });
        cx.run_until_parked();
        let leaving = cx.debug_bounds("tab-item-1-chip").unwrap().origin;

        assert!(
            (leaving.x - closing.x).abs() <= px(1.0),
            "the selection must leave from where it stood at {closing:?}, got {leaving:?}"
        );
    }

    #[gpui::test]
    fn closing_an_inactive_tab_should_keep_the_bar_where_it_was_scrolled(cx: &mut TestAppContext) {
        let (manager, _records, cx) = tab_manager(cx);
        narrow_window(cx);
        for _ in 0..13 {
            click("create-tab-button", cx);
        }
        finish_slides(cx);
        manager.update(cx, |manager, _| {
            manager
                .tab_bar_scroll_handle
                .set_offset(point(px(0.0), px(0.0)));
        });
        cx.update(|window, cx| window.simulate_next_frame(cx));
        cx.run_until_parked();

        click("tab-close-button-2", cx);
        finish_slides(cx);

        assert_eq!(
            manager.read_with(cx, |manager, _| manager.tab_bar_scroll_handle.offset().x),
            px(0.0),
            "closing an inactive Tab must not scroll the bar back to the active one"
        );
    }

    #[gpui::test]
    fn closing_the_first_tab_of_a_bar_scrolled_to_its_end_should_slide_the_others_smoothly(
        cx: &mut TestAppContext,
    ) {
        let (manager, _records, cx) = tab_manager(cx);
        narrow_window(cx);
        for _ in 0..13 {
            click("create-tab-button", cx);
        }
        finish_slides(cx);
        cx.update(|_, cx| cx.set_global(AnimatePresence));
        let last = cx.debug_bounds("tab-item-14-active").unwrap().origin;
        let tab = |cx: &mut VisualTestContext| {
            cx.debug_bounds("tab-item-14-active")
                .expect("the active Tab was not rendered")
                .origin
        };
        cx.update(|window, cx| {
            manager.update(cx, |manager, cx| {
                let first = manager
                    .tabs
                    .iter()
                    .next()
                    .map(|(tab_id, _)| tab_id)
                    .unwrap();
                manager.close_tab(first, window, cx);
            })
        });
        cx.run_until_parked();
        let closing = tab(cx);
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(60));
        cx.update(|window, cx| window.simulate_next_frame(cx));
        cx.run_until_parked();
        let moving = tab(cx);
        finish_slides(cx);
        let closed = tab(cx);

        assert_eq!(
            (closing, closed),
            (last, last),
            "the active Tab at the end must hold its place while the first Tab's gap closes"
        );
        assert_eq!(
            moving, last,
            "the active Tab must not move while the gap closes"
        );
    }

    #[gpui::test]
    fn closing_the_last_tab_of_a_bar_scrolled_to_its_end_should_slide_the_others_with_the_selection(
        cx: &mut TestAppContext,
    ) {
        let (_manager, _records, cx) = tab_manager(cx);
        narrow_window(cx);
        for _ in 0..13 {
            click("create-tab-button", cx);
        }
        finish_slides(cx);
        cx.update(|_, cx| cx.set_global(AnimatePresence));
        let selection = cx.debug_bounds("tab-item-14-chip").unwrap().origin;
        let last = cx.debug_bounds("tab-item-14-active").unwrap().origin;
        let before = cx.debug_bounds("tab-item-13-inactive").unwrap().origin;
        let frame = |cx: &mut VisualTestContext| {
            let tab = cx
                .debug_bounds("tab-item-13-active")
                .expect("the newly active Tab was not rendered")
                .origin;
            let chip = cx
                .debug_bounds("tab-item-13-chip")
                .expect("the selection was not rendered")
                .origin;
            (tab, chip - tab)
        };

        click("tab-close-button-14", cx);
        let closing = frame(cx);
        next_frame_after(160, cx);
        let (moving, held) = frame(cx);
        finish_slides(cx);
        let closed = frame(cx);

        let inset = selection - last;
        assert_eq!(
            (closing, held, closed),
            ((before, inset), inset, (last, inset)),
            "the Tab before the closed one must take the selection where it stands and carry it \
             as the Tabs slide over to fill the closed Tab's place"
        );
        assert!(
            before.x < moving.x && moving.x < last.x,
            "the Tabs must be on their way once the closed Tab faded, got {moving:?}"
        );
    }

    #[gpui::test]
    fn a_new_tab_in_an_overflowing_bar_should_show_whole_while_it_grows(cx: &mut TestAppContext) {
        let (_manager, _records, cx) = tab_manager(cx);
        narrow_window(cx);
        for _ in 0..12 {
            click("create-tab-button", cx);
        }
        finish_slides(cx);
        cx.update(|_, cx| cx.set_global(AnimatePresence));

        click("create-tab-button", cx);
        let mut frames = Vec::new();
        for _ in 0..4 {
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(30));
            cx.update(|window, cx| window.simulate_next_frame(cx));
            cx.run_until_parked();
            frames.push(cx.debug_bounds("tab-item-14-active").unwrap());
        }
        let strip = cx.debug_bounds("tab-items").unwrap();

        for created in frames {
            assert!(
                strip.left() <= created.left() && created.right() <= strip.right(),
                "a growing Tab must show whole inside the strip {strip:?}, got {created:?}"
            );
        }
    }

    #[gpui::test]
    fn a_new_tab_in_an_overflowing_bar_should_keep_the_selection_at_the_bar_end(
        cx: &mut TestAppContext,
    ) {
        let (_manager, _records, cx) = tab_manager(cx);
        narrow_window(cx);
        for _ in 0..12 {
            click("create-tab-button", cx);
        }
        finish_slides(cx);
        cx.update(|_, cx| cx.set_global(AnimatePresence));
        let selection = cx.debug_bounds("tab-item-13-chip").unwrap().origin;

        click("create-tab-button", cx);
        let mut frames = vec![cx.debug_bounds("tab-item-14-chip").unwrap().origin];
        for _ in 0..4 {
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(30));
            cx.update(|window, cx| window.simulate_next_frame(cx));
            cx.run_until_parked();
            frames.push(cx.debug_bounds("tab-item-14-chip").unwrap().origin);
        }

        assert_eq!(
            frames,
            vec![selection; 5],
            "a new Tab grows in where the old selection stood, so the selection must hold still"
        );
    }

    #[gpui::test]
    fn new_tabs_opened_in_quick_succession_should_keep_the_selection_at_the_bar_end(
        cx: &mut TestAppContext,
    ) {
        let (_manager, _records, cx) = tab_manager(cx);
        narrow_window(cx);
        for _ in 0..12 {
            click("create-tab-button", cx);
        }
        finish_slides(cx);
        cx.update(|_, cx| cx.set_global(AnimatePresence));
        let selection = cx.debug_bounds("tab-item-13-chip").unwrap().origin;
        let next_frame = |cx: &mut VisualTestContext| {
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(16));
            cx.update(|window, cx| window.simulate_next_frame(cx));
            cx.run_until_parked();
        };

        let mut frames = Vec::new();
        for chip in [
            "tab-item-14-chip",
            "tab-item-15-chip",
            "tab-item-16-chip",
            "tab-item-17-chip",
        ] {
            // A Tab opens from the keyboard part way between two frames.
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(10));
            cx.dispatch_action(crate::ui::NewTab);
            frames.push(cx.debug_bounds(chip).unwrap().origin.x);
            for _ in 0..2 {
                next_frame(cx);
                frames.push(cx.debug_bounds(chip).unwrap().origin.x);
            }
        }

        assert!(
            frames.iter().all(|x| (*x - selection.x).abs() <= px(1.0)),
            "a Tab opened while the one before it still grows must hold the selection still at \
             {selection:?}, got {frames:?}"
        );
    }

    #[gpui::test]
    fn selecting_a_tab_scrolled_out_of_view_should_leave_from_where_the_selection_stood(
        cx: &mut TestAppContext,
    ) {
        let (manager, _records, cx) = tab_manager(cx);
        narrow_window(cx);
        for _ in 0..12 {
            click("create-tab-button", cx);
        }
        cx.update(|window, cx| {
            manager.update(cx, |manager, cx| manager.activate_tab_at(0, window, cx));
        });
        finish_slides(cx);
        let strip = cx.debug_bounds("tab-items").unwrap();
        let stood = cx.debug_bounds("tab-item-1-chip").unwrap().origin.x;
        assert!(
            cx.debug_bounds("tab-item-13-inactive")
                .is_none_or(|tab| tab.left() >= strip.right()),
            "the last Tab is out of view"
        );
        cx.update(|_, cx| cx.set_global(AnimatePresence));

        cx.update(|window, cx| {
            manager.update(cx, |manager, cx| manager.activate_tab_at(12, window, cx));
        });
        cx.run_until_parked();
        let mut frames = Vec::new();
        for _ in 0..3 {
            cx.update(|window, cx| window.simulate_next_frame(cx));
            cx.run_until_parked();
            frames.push(cx.debug_bounds("tab-item-13-chip").unwrap().origin.x);
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(16));
        }

        assert!(
            (frames[0] - stood).abs() <= px(1.0)
                && frames
                    .iter()
                    .all(|x| strip.left() - px(1.0) <= *x && *x <= strip.right()),
            "the selection must leave from {stood:?} inside the strip {strip:?}, got {frames:?}"
        );
    }

    #[gpui::test]
    fn a_new_tab_in_an_overflowing_bar_should_end_fully_in_view(cx: &mut TestAppContext) {
        let (_manager, _records, cx) = tab_manager(cx);
        narrow_window(cx);
        for _ in 0..12 {
            click("create-tab-button", cx);
        }
        cx.update(|_, cx| cx.set_global(AnimatePresence));

        click("create-tab-button", cx);
        finish_slides(cx);
        let strip = cx.debug_bounds("tab-items").unwrap();
        let created = cx.debug_bounds("tab-item-14-active").unwrap();

        assert!(
            strip.left() <= created.left() && created.right() <= strip.right(),
            "a new active Tab must end inside the strip {strip:?}, got {created:?}"
        );
    }

    /// The width of each Tab the bar draws, in order, by its Tab's position among the open Tabs.
    fn tab_widths(manager: &Entity<TabManager>, cx: &mut VisualTestContext) -> Vec<Pixels> {
        let active = manager.read_with(cx, |manager, _| manager.tabs.active_tab_id().get());
        tab_order(manager, cx)
            .into_iter()
            .filter_map(|tab| {
                let state = if tab == active { "active" } else { "inactive" };
                cx.debug_bounds(leaked_selector(format!("tab-item-{tab}-{state}")))
                    .map(|item| item.size.width)
            })
            .collect()
    }

    #[gpui::test]
    fn tabs_should_narrow_together_as_the_bar_fills_then_scroll_at_their_readable_minimum(
        cx: &mut TestAppContext,
    ) {
        let (manager, _records, cx) = tab_manager(cx);
        let (roomy, minimum) = cx.update(|_, cx| {
            let appearance = crate::ui::appearance::chrome(cx);
            (
                appearance.spacing(TAB_ITEM_WIDTH),
                appearance.spacing(TAB_ITEM_MINIMUM_WIDTH),
            )
        });
        let mut previous = roomy;
        let mut narrowed = false;
        for _ in 0..20 {
            click("create-tab-button", cx);
            finish_slides(cx);
            let widths = tab_widths(&manager, cx);
            let strip = cx.debug_bounds("tab-items").unwrap();
            let offset =
                manager.read_with(cx, |manager, _| manager.tab_bar_scroll_handle.offset().x);
            let (narrowest, widest) = widths.iter().fold((roomy, px(0.0)), |(low, high), width| {
                (low.min(*width), high.max(*width))
            });
            assert!(
                widest - narrowest <= px(1.0),
                "the Tabs must share one width, got {widths:?}"
            );
            assert!(
                narrowest <= previous + px(1.0) && narrowest >= minimum - px(0.5),
                "the Tabs must only narrow, and never past their readable minimum, got {widths:?}"
            );
            if narrowest < roomy - px(1.0) {
                narrowed = true;
                let sum = widths.iter().fold(px(0.0), |sum, width| sum + *width);
                if narrowest > minimum + px(0.5) {
                    assert!(
                        (sum - strip.size.width).abs() <= px(1.0) && offset == px(0.0),
                        "narrowed Tabs must fill the bar without scrolling it, got {sum:?} in \
                         {strip:?} at {offset:?}"
                    );
                }
            }
            previous = narrowest;
        }
        let active = manager.read_with(cx, |manager, _| manager.tabs.active_tab_id().get());
        let active = cx
            .debug_bounds(leaked_selector(format!("tab-item-{active}-active")))
            .unwrap();
        let strip = cx.debug_bounds("tab-items").unwrap();
        assert!(
            narrowed,
            "twenty-one Tabs must not fit the bar at the roomy width"
        );
        assert_eq!(
            previous, minimum,
            "Tabs that do not fit at their readable minimum must stay at it"
        );
        assert!(
            manager.read_with(cx, |manager, _| manager.tab_bar_scroll_handle.offset().x) < px(0.0)
                && strip.left() <= active.left()
                && active.right() <= strip.right(),
            "past the readable minimum the bar must scroll to keep the active Tab whole in view"
        );
    }

    #[gpui::test]
    fn a_new_tab_in_a_full_bar_should_hold_the_selection_at_the_bar_end_as_the_tabs_narrow(
        cx: &mut TestAppContext,
    ) {
        let (manager, _records, cx) = tab_manager(cx);
        for _ in 0..9 {
            click("create-tab-button", cx);
        }
        finish_slides(cx);
        cx.update(|_, cx| cx.set_global(AnimatePresence));
        let strip = cx.debug_bounds("tab-items").unwrap();
        let before = tab_widths(&manager, cx)[0];

        click("create-tab-button", cx);
        let mut frames = vec![cx.debug_bounds("tab-item-11-chip").unwrap()];
        let mut widths = Vec::new();
        for _ in 0..6 {
            next_frame_after(30, cx);
            frames.push(cx.debug_bounds("tab-item-11-chip").unwrap());
            widths.push(tab_widths(&manager, cx)[0]);
        }
        finish_slides(cx);
        let after = tab_widths(&manager, cx)[0];
        let inset = strip.right() - frames[0].right();

        assert!(
            frames
                .iter()
                .all(|chip| (strip.right() - chip.right() - inset).abs() <= px(1.0)),
            "the selection must hold its trailing edge at the bar's end, got {frames:?} in \
             {strip:?}"
        );
        assert!(
            widths.windows(2).all(|pair| pair[1] <= pair[0])
                && before > widths[0]
                && widths[widths.len() - 1] > after - px(1.0),
            "the other Tabs must narrow smoothly from {before:?} to {after:?}, got {widths:?}"
        );
    }

    #[gpui::test]
    fn tabs_opened_in_quick_succession_as_the_bar_fills_should_hold_the_selection_at_its_end(
        cx: &mut TestAppContext,
    ) {
        let (manager, _records, cx) = tab_manager(cx);
        for _ in 0..9 {
            click("create-tab-button", cx);
        }
        finish_slides(cx);
        cx.update(|_, cx| cx.set_global(AnimatePresence));

        let mut frames = Vec::new();
        for tab in 11..=19 {
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(10));
            cx.dispatch_action(crate::ui::NewTab);
            let chip = leaked_selector(format!("tab-item-{tab}-chip"));
            for _ in 0..3 {
                next_frame_after(16, cx);
                let strip = cx.debug_bounds("tab-items").unwrap();
                frames.push((strip.right(), cx.debug_bounds(chip).unwrap().right()));
            }
        }
        finish_slides(cx);
        let strip = cx.debug_bounds("tab-items").unwrap();
        let active = cx.debug_bounds("tab-item-19-active").unwrap();
        let (bar_end, chip_end) = frames[frames.len() - 1];
        let inset = bar_end - chip_end;

        assert!(
            frames
                .iter()
                .all(|(bar_end, chip_end)| (*bar_end - *chip_end - inset).abs() <= px(1.0)),
            "the selection must hold at the bar's end while the Tabs narrow and then scroll, got \
             {frames:?}"
        );
        assert!(
            manager.read_with(cx, |manager, _| manager.tab_bar_scroll_handle.offset().x) < px(0.0)
                && strip.left() <= active.left()
                && active.right() <= strip.right(),
            "the bar must end scrolled with the newest Tab whole in view"
        );
    }

    #[gpui::test]
    fn closing_the_active_tab_mid_glide_should_fade_its_selection_from_where_it_was_drawn(
        cx: &mut TestAppContext,
    ) {
        let (manager, _records, cx) = tab_manager(cx);
        click("create-tab-button", cx);
        click("create-tab-button", cx);
        finish_slides(cx);
        cx.update(|_, cx| cx.set_global(AnimatePresence));
        let first = cx.debug_bounds("tab-item-1-inactive").unwrap();

        cx.update(|window, cx| {
            manager.update(cx, |manager, cx| manager.activate_tab_at(0, window, cx));
        });
        cx.run_until_parked();
        next_frame_after(40, cx);
        let (drawn, _, _) = painted_quad("tab-item-1-chip", cx).unwrap();
        click("tab-close-button-1", cx);
        let mut departing = Vec::new();
        for _ in 0..4 {
            departing.push(
                painted_quad("tab-departing-selection-chip", cx)
                    .map(|(bounds, _, opacity)| (bounds.origin, opacity)),
            );
            next_frame_after(20, cx);
        }

        assert!(
            drawn.origin.x > first.origin.x + px(10.0),
            "the selection must still be on its way to the first Tab, got {drawn:?}"
        );
        let Some((origin, _)) = departing[0] else {
            panic!("the closed Tab's selection must draw, got {departing:?}");
        };
        assert_eq!(
            origin, drawn.origin,
            "the closed Tab's selection must fade from where it was drawn on its way"
        );
        let opacities = departing
            .iter()
            .flatten()
            .map(|(_, opacity)| *opacity)
            .collect::<Vec<_>>();
        assert!(
            departing.iter().flatten().all(|(at, _)| *at == origin)
                && opacities.windows(2).all(|pair| pair[1] < pair[0]),
            "the closed Tab's selection must hold still as it fades, got {departing:?}"
        );
    }

    #[gpui::test]
    fn a_tab_closed_while_it_grows_should_fade_only_what_it_showed(cx: &mut TestAppContext) {
        let (manager, _records, cx) = tab_manager(cx);
        finish_slides(cx);
        cx.update(|_, cx| cx.set_global(AnimatePresence));

        click("create-tab-button", cx);
        next_frame_after(10, cx);
        let growing = (
            cx.debug_bounds("tab-item-2-active").unwrap(),
            cx.debug_bounds("tab-title-2").unwrap(),
        );
        // The Tab closes before its close control even shows, as another client's close can.
        cx.update(|window, cx| {
            manager.update(cx, |manager, cx| {
                manager.close_tab(TabId::new(2), window, cx)
            });
        });
        cx.run_until_parked();
        let leaving = (
            cx.debug_bounds("tab-leaving-2-active")
                .expect("the closed Tab's face must fade where it stood"),
            cx.debug_bounds("tab-title-2").unwrap(),
        );

        assert!(
            growing.0.size.width < px(60.0),
            "the Tab must have barely grown in, got {growing:?}"
        );
        // Each part shows by how much of its whole width the face holds, so a face that keeps
        // its parts where they stood shows exactly the parts that showed.
        assert_eq!(
            (leaving.0.origin, leaving.1),
            (growing.0.origin, growing.1),
            "the closed Tab must keep its parts laid out as they were while it grew"
        );
    }

    #[gpui::test]
    fn a_tab_growing_in_should_take_no_close_press_until_its_close_control_shows_whole(
        cx: &mut TestAppContext,
    ) {
        let (manager, records, cx) = tab_manager(cx);
        for _ in 0..10 {
            click("create-tab-button", cx);
        }
        finish_slides(cx);
        let close_controls = |cx: &mut VisualTestContext| {
            spaceterm_ui::a11y_testing::A11yTree::read(cx)
                .with_role("Button")
                .iter()
                .filter(|button| button["aria"]["label"] == "Close Tab")
                .count()
        };
        let before = close_controls(cx);
        cx.update(|_, cx| cx.set_global(AnimatePresence));

        // In a full bar a new Tab grows from the bar's end, where its close control shows first.
        click("create-tab-button", cx);
        next_frame_after(8, cx);
        let growing = cx.debug_bounds("tab-item-12-active").unwrap();
        let control = cx.debug_bounds("tab-close-button-12");
        let published = close_controls(cx);
        // Where the close control's middle stands at the Tab's trailing edge.
        let edge = point(
            growing.right() - px(TAB_ITEM_RIGHT_PADDING) - px(10.0),
            growing.center().y,
        );
        cx.simulate_mouse_move(edge, None, Modifiers::none());
        cx.simulate_click(edge, Modifiers::none());
        cx.run_until_parked();
        let pressed = (
            manager.read_with(cx, |manager, _| manager.tabs.len()),
            records.dropped_session_ids(),
        );
        finish_slides(cx);

        assert!(
            growing.size.width < px(20.0),
            "the Tab must have barely grown in, got {growing:?}"
        );
        assert_eq!(
            (control, published, pressed),
            (None, before, (12, Vec::new())),
            "a close control cut off by its Tab's slot must offer nothing to press or announce"
        );
        assert!(
            cx.debug_bounds("tab-close-button-12").is_some(),
            "the close control must offer itself once the Tab has grown in"
        );
    }

    #[gpui::test]
    fn a_tab_lifted_while_the_tabs_narrow_should_lift_and_land_at_its_place_s_width(
        cx: &mut TestAppContext,
    ) {
        let (manager, _records, cx) = tab_manager(cx);
        for _ in 0..8 {
            click("create-tab-button", cx);
        }
        finish_slides(cx);
        cx.update(|_, cx| cx.set_global(AnimatePresence));

        // A tenth Tab grows in and narrows the others while the first is held.
        click("create-tab-button", cx);
        let first = cx.debug_bounds("tab-item-1-inactive").unwrap();
        let grabbed = first.center();
        drag_tab(grabbed, &[grabbed + point(px(8.0), px(0.0))], cx);
        let mut lifted = Vec::new();
        for _ in 0..8 {
            next_frame_after(40, cx);
            let place = cx
                .debug_bounds("tab-item-1-inactive")
                .map(|tab| tab.size.width);
            let preview = cx
                .debug_bounds("tab-preview-1-inactive")
                .map(|preview| preview.size.width);
            lifted.push((place, preview));
        }
        cx.simulate_mouse_up(
            grabbed + point(px(8.0), px(0.0)),
            MouseButton::Left,
            Modifiers::none(),
        );
        cx.run_until_parked();
        let (_, last) = lifted[lifted.len() - 1];
        let landed = cx
            .debug_bounds("tab-item-1-inactive")
            .map(|tab| tab.size.width);
        finish_slides(cx);

        assert!(
            lifted
                .first()
                .is_some_and(|(place, _)| *place > lifted[lifted.len() - 1].0),
            "the Tabs must narrow while the first is held, got {lifted:?}"
        );
        assert!(
            lifted
                .iter()
                .all(|(place, preview)| match (place, preview) {
                    (Some(place), Some(preview)) => (*place - *preview).abs() <= px(0.5),
                    _ => false,
                }),
            "the lifted Tab must keep its place's width as the Tabs narrow, got {lifted:?}"
        );
        assert_eq!(
            landed, last,
            "the Tab must land at the width it was lifted at, got {landed:?} after {lifted:?}"
        );
        assert_eq!(tab_order(&manager, cx)[0], 1);
    }

    #[gpui::test]
    fn a_new_tab_should_wait_for_its_name_without_motion_and_say_terminal_if_none_comes(
        cx: &mut TestAppContext,
    ) {
        use crate::terminal::metadata::TitleProvenance;
        // Tests see reduced motion unless they opt into presence motion, so the Tab shows at once.
        let (_manager, _records, cx) = tab_manager(cx);
        let started = cx.debug_bounds("tab-name-pending-1");

        click("create-tab-button", cx);
        let waiting = cx.debug_bounds("tab-name-pending-2").is_some();
        report_metadata(cx, 2, 1, |metadata| {
            metadata.title.value = Arc::from("zsh");
            metadata.title.provenance = TitleProvenance::TerminalControl;
        });
        cx.run_until_parked();
        let named = cx.debug_bounds("tab-name-pending-2").is_none();
        click("create-tab-button", cx);
        let unnamed = cx.debug_bounds("tab-name-pending-3").is_some();
        cx.executor().advance_clock(TAB_NAME_WAIT);
        cx.run_until_parked();
        let fallback = cx.debug_bounds("tab-name-pending-3").is_none();

        assert_eq!(
            (started, waiting, named, unnamed, fallback),
            (None, true, true, true, true),
            "the first Tab says what it is at once; a new Tab says nothing until it is named, \
             and says Terminal once its wait ends without a name"
        );
    }

    /// A new Tab whose shell is starting has a provisional name, the shell's executable and the
    /// directory it reported before its first prompt. The Tab says only that directory, and its
    /// accessible name says the shell is starting, until the Session's startup ends, and then
    /// says the name.
    #[gpui::test]
    fn a_starting_shells_provisional_activity_stays_off_its_tab_until_startup_ends(
        cx: &mut TestAppContext,
    ) {
        use crate::terminal::metadata::TitleProvenance;
        let (manager, _records, cx) = tab_manager(cx);
        click("create-tab-button", cx);
        let core = cx.update(|_, cx| {
            cx.global::<crate::ui::workspace_manager::tests::LocalCore>()
                .clone()
        });
        let pane = core.panes.pane(core.panes.opened_at(1));
        pane.attach_quietly();
        cx.run_until_parked();
        for (generation, provenance) in [
            (1, TitleProvenance::Fallback),
            (2, TitleProvenance::WorkingDirectory),
        ] {
            report_metadata(cx, 2, generation, |metadata| {
                metadata.directory.path = Arc::from("/srv/app");
                metadata.title.value = Arc::from("zsh");
                metadata.title.provenance = provenance;
            });
            // A slow start outlasts the Tab's own wait for a name.
            cx.executor().advance_clock(TAB_NAME_WAIT * 2);
            cx.run_until_parked();
            assert!(
                cx.debug_bounds("tab-activity-2").is_none()
                    && cx.debug_bounds("tab-place-2").is_some(),
                "a provisional activity stays off the Tab while the shell starts"
            );
            let identity = manager.read_with(cx, |manager, cx| {
                manager.tabs.active_tab().read(cx).tab_identity()
            });
            assert_eq!(
                (identity.pending, identity.one_line().to_string()),
                (true, "app".to_owned()),
                "the Tab waits for the shell and says the directory it reported"
            );
            spaceterm_ui::a11y_testing::A11yTree::read(cx).node("Starting shell");
        }

        pane.end_startup();
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("tab-activity-2").is_some(),
            "the Tab says its name once the shell's startup ends"
        );
        let identity = manager.read_with(cx, |manager, cx| {
            manager.tabs.active_tab().read(cx).tab_identity()
        });
        assert_eq!(
            (identity.pending, identity.one_line().to_string()),
            (false, "Terminal \u{b7} app".to_owned())
        );
    }

    /// A Split's new Pane takes the focus, and its Tab names it on the keypress: the shell its
    /// Machine starts, and where the Pane starts. The shell name stays quiet until the shell
    /// reports, and only then counts as the Pane's own.
    #[gpui::test]
    fn a_split_should_name_its_tab_for_the_new_pane_at_once(cx: &mut TestAppContext) {
        use crate::terminal::metadata::TitleProvenance;
        let (manager, _records, cx) = tab_manager(cx);
        let identity = |cx: &mut VisualTestContext| {
            manager.read_with(cx, |manager, cx| {
                let identity = manager.tabs.active_tab().read(cx).tab_identity();
                (identity.pending, identity.one_line().to_string())
            })
        };
        report_metadata(cx, 1, 1, |metadata| {
            metadata.shell_name = Arc::from("zsh");
            metadata.directory.path = Arc::from("/srv/app");
            metadata.title.value = Arc::from("sleep 7");
            metadata.title.provenance = TitleProvenance::TerminalControl;
        });
        cx.run_until_parked();
        assert_eq!(identity(cx), (false, "sleep 7 \u{b7} app".to_owned()));
        let core = cx.update(|_, cx| {
            cx.global::<crate::ui::workspace_manager::tests::LocalCore>()
                .clone()
        });
        // A Pane a person creates starts its shell as it opens.
        core.panes.start_opened_panes_quietly();

        cx.dispatch_action(SplitRight);
        cx.run_until_parked();

        let second = core.panes.opened_at(1);
        let place = core
            .edits
            .applied_inventory()
            .workspaces
            .iter()
            .flat_map(|workspace| &workspace.tabs)
            .flat_map(|tab| &tab.panes)
            .find(|pane| pane.id == second)
            .and_then(|pane| pane.starting_directory.file_name())
            .expect("the second Pane starts in a named folder")
            .to_string_lossy()
            .into_owned();
        assert_eq!(
            identity(cx),
            (true, format!("zsh \u{b7} {place}")),
            "the Tab names the new Pane before its shell reports anything"
        );
        assert!(
            cx.debug_bounds("tab-activity-predicted-1").is_some(),
            "the predicted shell name is drawn quietly"
        );

        report_metadata(cx, 2, 1, |metadata| {
            metadata.shell_name = Arc::from("zsh");
            metadata.directory.path = Arc::from("/srv/api");
            metadata.title.value = Arc::from("zsh");
            metadata.title.provenance = TitleProvenance::TerminalControl;
        });
        core.panes.pane(second).end_startup();
        cx.run_until_parked();
        assert_eq!(identity(cx), (false, "zsh \u{b7} api".to_owned()));
        assert!(cx.debug_bounds("tab-activity-predicted-1").is_none());
    }

    /// A Pane growing in lays its caption out for the width it reaches, so its name never loses
    /// room to controls that join part of the way, and only its far end is still out of view.
    #[gpui::test]
    fn a_growing_panes_caption_name_should_never_shrink(cx: &mut TestAppContext) {
        use crate::terminal::metadata::TitleProvenance;
        cx.update(|cx| cx.set_global(crate::ui::drag_and_drop::AnimatePresence));
        let (manager, _records, cx) = tab_manager(cx);
        report_metadata(cx, 1, 1, |metadata| {
            metadata.shell_name = Arc::from("zsh");
            metadata.directory.path = Arc::from("/srv/app");
            metadata.title.value = Arc::from("zsh");
            metadata.title.provenance = TitleProvenance::TerminalControl;
        });
        cx.run_until_parked();
        finish_slides(cx);
        let core = cx.update(|_, cx| {
            cx.global::<crate::ui::workspace_manager::tests::LocalCore>()
                .clone()
        });
        core.panes.start_opened_panes_quietly();

        cx.dispatch_action(SplitRight);
        cx.run_until_parked();
        let pane = manager.read_with(cx, |manager, cx| {
            manager.tabs.active_tab().read(cx).focused_pane_id().get()
        });
        let name: &'static str = format!("pane-caption-name-{pane}").leak();
        let mut drawn = Vec::new();
        // Short steps, so some frames fall where the Split controls join a Pane this narrow.
        for _ in 0..90 {
            if let Some(bounds) = cx.debug_bounds(name) {
                drawn.push((bounds.origin.x, bounds.size.width));
            }
            next_frame_after(3, cx);
        }

        assert!(
            drawn.first().map(|(x, _)| *x) != drawn.last().map(|(x, _)| *x),
            "the new Pane must move as it grows in, got {drawn:?}"
        );
        assert!(
            drawn
                .windows(2)
                .all(|pair| pair[1].1 >= pair[0].1 - px(0.5)),
            "the name must never get narrower while its Pane grows, got {drawn:?}"
        );
    }

    /// A Pane growing in shows a part of its caption only once the Pane as drawn holds all of
    /// it, so its edge never cuts through a word, a separator or a control.
    #[gpui::test]
    fn a_growing_panes_caption_should_show_each_part_whole(cx: &mut TestAppContext) {
        use crate::terminal::metadata::TitleProvenance;
        cx.update(|cx| cx.set_global(crate::ui::drag_and_drop::AnimatePresence));
        let (manager, _records, cx) = tab_manager(cx);
        report_metadata(cx, 1, 1, |metadata| {
            metadata.shell_name = Arc::from("zsh");
            metadata.directory.path = Arc::from("/srv/app");
            metadata.title.value = Arc::from("zsh");
            metadata.title.provenance = TitleProvenance::TerminalControl;
        });
        cx.run_until_parked();
        finish_slides(cx);
        let core = cx.update(|_, cx| {
            cx.global::<crate::ui::workspace_manager::tests::LocalCore>()
                .clone()
        });
        core.panes.start_opened_panes_quietly();

        cx.dispatch_action(SplitRight);
        cx.run_until_parked();
        let pane = manager.read_with(cx, |manager, cx| {
            manager.tabs.active_tab().read(cx).focused_pane_id().get()
        });
        let parts: Vec<&'static str> = [
            "pane-caption-name",
            "pane-caption-status-separator",
            "pane-caption-status",
            "pane-controls-clip",
        ]
        .into_iter()
        .map(|part| &*format!("{part}-{pane}").leak())
        .collect();
        let mut drawn = Vec::new();
        for _ in 0..90 {
            for part in &parts {
                if let Some(bounds) = cx.debug_bounds(part) {
                    drawn.push((*part, bounds.right()));
                }
            }
            next_frame_after(3, cx);
        }
        finish_slides(cx);
        for part in &parts {
            if let Some(bounds) = cx.debug_bounds(part) {
                drawn.push((*part, bounds.right()));
            }
        }
        // The new Pane grows from its far edge, which is where its caption ends at rest.
        let edge = cx
            .debug_bounds(parts[3])
            .expect("the settled Pane shows its controls")
            .right();

        assert!(
            parts
                .iter()
                .all(|part| drawn.iter().any(|(shown, _)| shown == part)),
            "every part must show by the time the Pane rests, got {drawn:?}"
        );
        let past: Vec<_> = drawn
            .iter()
            .filter(|(_, right)| *right > edge + px(0.5))
            .collect();
        assert!(
            past.is_empty(),
            "no part may reach past the Pane's edge at {edge:?}, got {past:?}"
        );
    }

    /// A Pane growing in from below shows no part of its caption until the Pane as drawn is
    /// tall enough to hold it, so its edge never cuts through the caption.
    #[gpui::test]
    fn a_pane_growing_downward_should_show_its_caption_only_once_it_holds_it(
        cx: &mut TestAppContext,
    ) {
        use crate::terminal::metadata::TitleProvenance;
        cx.update(|cx| cx.set_global(crate::ui::drag_and_drop::AnimatePresence));
        let (manager, _records, cx) = tab_manager(cx);
        report_metadata(cx, 1, 1, |metadata| {
            metadata.shell_name = Arc::from("zsh");
            metadata.directory.path = Arc::from("/srv/app");
            metadata.title.value = Arc::from("zsh");
            metadata.title.provenance = TitleProvenance::TerminalControl;
        });
        cx.run_until_parked();
        finish_slides(cx);
        let core = cx.update(|_, cx| {
            cx.global::<crate::ui::workspace_manager::tests::LocalCore>()
                .clone()
        });
        core.panes.start_opened_panes_quietly();

        cx.dispatch_action(SplitDown);
        cx.run_until_parked();
        let pane = manager.read_with(cx, |manager, cx| {
            manager.tabs.active_tab().read(cx).focused_pane_id().get()
        });
        let surface: &'static str = format!("pane-surface-{pane}").leak();
        let parts: Vec<&'static str> = [
            "pane-caption-name",
            "pane-caption-status",
            "pane-controls-clip",
        ]
        .into_iter()
        .map(|part| &*format!("{part}-{pane}").leak())
        .collect();
        let mut heights = Vec::new();
        let mut past = Vec::new();
        for _ in 0..90 {
            if let Some(surface) = cx.debug_bounds(surface) {
                heights.push(surface.size.height);
                for part in &parts {
                    if let Some(bounds) = cx.debug_bounds(part)
                        && bounds.bottom() > surface.bottom() + px(0.5)
                    {
                        past.push((*part, bounds.bottom(), surface.bottom()));
                    }
                }
            }
            next_frame_after(3, cx);
        }
        finish_slides(cx);

        assert!(
            heights.first() < heights.last(),
            "the new Pane must grow taller, got {heights:?}"
        );
        assert!(
            past.is_empty(),
            "no caption part may reach below the Pane as drawn, got {past:?}"
        );
        assert!(
            parts.iter().all(|part| cx.debug_bounds(part).is_some()),
            "the settled Pane shows its caption"
        );
    }

    /// A Focused Pane that says only Terminal, then starts a shell, never borrows the name of a
    /// Pane the Tab was not showing. The Tab says where the new shell starts.
    #[gpui::test]
    fn a_starting_pane_should_not_put_a_name_its_tab_was_not_showing_on_the_tab(
        cx: &mut TestAppContext,
    ) {
        use crate::terminal::metadata::TitleProvenance;
        let (manager, _records, cx) = tab_manager(cx);
        let title = |cx: &mut VisualTestContext| {
            manager.read_with(cx, |manager, cx| {
                manager.tabs.active_tab().read(cx).tab_title().to_string()
            })
        };
        report_metadata(cx, 1, 1, |metadata| {
            metadata.directory.path = Arc::from("/srv/app");
            metadata.title.value = Arc::from("vim");
            metadata.title.provenance = TitleProvenance::TerminalControl;
        });
        cx.run_until_parked();
        assert_eq!(title(cx), "vim \u{b7} app");
        cx.dispatch_action(SplitRight);
        cx.run_until_parked();
        // The second Pane never names itself, so its wait ends and the Tab says Terminal.
        cx.executor()
            .advance_clock(crate::ui::tab_view::NAME_WAIT * 2);
        cx.run_until_parked();
        assert_eq!(title(cx), "Terminal");
        let core = cx.update(|_, cx| {
            cx.global::<crate::ui::workspace_manager::tests::LocalCore>()
                .clone()
        });
        let second = core.panes.opened_at(1);
        let place = core
            .edits
            .applied_inventory()
            .workspaces
            .iter()
            .flat_map(|workspace| &workspace.tabs)
            .flat_map(|tab| &tab.panes)
            .find(|pane| pane.id == second)
            .and_then(|pane| pane.starting_directory.file_name())
            .expect("the second Pane starts in a named folder")
            .to_string_lossy()
            .into_owned();

        core.panes.pane(second).attach_quietly();
        cx.run_until_parked();

        assert_eq!(title(cx), place);
    }

    /// A directory the shell reports that is too long to present whole still names its own
    /// folder in the Tab.
    #[gpui::test]
    fn a_long_reported_directory_should_keep_its_folder_name_in_the_tab(cx: &mut TestAppContext) {
        use crate::terminal::metadata::TitleProvenance;
        let (manager, _records, cx) = tab_manager(cx);
        // Thirty ten-character folders put the last folder past the 256 characters a Tab shows.
        let directory = format!("{}/last-folder", "/abcdefghij".repeat(30));
        report_metadata(cx, 1, 1, |metadata| {
            metadata.directory.path = Arc::from(directory.as_str());
            metadata.title.value = Arc::from("vim");
            metadata.title.provenance = TitleProvenance::TerminalControl;
        });
        cx.run_until_parked();

        let title = manager.read_with(cx, |manager, cx| {
            manager.tabs.active_tab().read(cx).tab_title().to_string()
        });
        assert_eq!(title, "vim \u{b7} last-folder");
    }

    /// How opaque the window painted a chip whose bounds are `chip`, if it painted one there.
    fn chip_opacity_at(chip: gpui::Bounds<Pixels>, cx: &mut VisualTestContext) -> Option<f32> {
        cx.update(|window, _| {
            let scale = window.scale_factor();
            window
                .painted_quads()
                .into_iter()
                .filter(|quad| {
                    (px(quad.bounds.origin.x.0 / scale) - chip.origin.x).abs() < px(1.0)
                        && (px(quad.bounds.size.width.0 / scale) - chip.size.width).abs() < px(1.0)
                        && (px(quad.bounds.origin.y.0 / scale) - chip.origin.y).abs() < px(1.0)
                })
                .filter_map(|quad| quad.background.as_solid())
                .map(|fill| fill.a)
                .reduce(f32::max)
        })
    }

    #[gpui::test]
    fn fading_selections_should_keep_fading_from_where_they_stand_through_switches_and_closes(
        cx: &mut TestAppContext,
    ) {
        let (manager, _records, cx) = tab_manager(cx);
        for _ in 0..3 {
            click("create-tab-button", cx);
        }
        finish_slides(cx);
        let on_fourth = cx.debug_bounds("tab-item-4-chip").unwrap();
        let fourth = cx.debug_bounds("tab-item-4-active").unwrap();
        let third = cx.debug_bounds("tab-item-3-inactive").unwrap();
        let on_third = gpui::Bounds::new(
            on_fourth.origin - point(fourth.left() - third.left(), px(0.0)),
            on_fourth.size,
        );
        let opacity = |chip, cx: &mut VisualTestContext| chip_opacity_at(chip, cx).unwrap_or(0.0);
        cx.update(|_, cx| cx.set_global(AnimatePresence));

        // The active fourth Tab closes, and the third fades the selection in.
        click("tab-close-button-4", cx);
        next_frame_after(40, cx);
        let (departing, arriving) = (opacity(on_fourth, cx), opacity(on_third, cx));
        // The third Tab closes before its selection has fully faded in.
        click("tab-close-button-3", cx);
        next_frame_after(0, cx);
        let (first_departing, second_departing) = (opacity(on_fourth, cx), opacity(on_third, cx));
        // The person selects the first Tab while both still fade.
        cx.update(|window, cx| {
            manager.update(cx, |manager, cx| manager.activate_tab_at(0, window, cx));
        });
        next_frame_after(20, cx);
        let switched = manager.read_with(cx, |manager, _| manager.tabs.active_tab_id());
        let (first_after, second_after) = (opacity(on_fourth, cx), opacity(on_third, cx));
        finish_slides(cx);

        assert!(
            departing < 1.0 && departing > 0.0 && arriving > 0.0 && arriving < 1.0,
            "the closed Tab's selection fades out as the next fades in, got {departing} and \
             {arriving}"
        );
        assert!(
            (first_departing - departing).abs() < 0.05
                && (second_departing - arriving).abs() < 0.05,
            "a second close must leave the first selection fading and fade the second from how \
             far it had faded in, got {first_departing} and {second_departing}"
        );
        assert_eq!(switched, TabId::new(1), "the person selected the first Tab");
        assert!(
            first_after > 0.0
                && first_after < first_departing
                && second_after > 0.0
                && second_after < second_departing,
            "a new selection must leave both still fading, got {first_after} and {second_after}"
        );
    }

    #[gpui::test]
    fn tabs_waiting_for_names_should_each_say_terminal_when_their_own_wait_ends(
        cx: &mut TestAppContext,
    ) {
        let (_manager, _records, cx) = tab_manager(cx);
        let pending = |tab: u64, cx: &mut VisualTestContext| {
            cx.debug_bounds(format!("tab-name-pending-{tab}").leak())
                .is_some()
        };
        let wait = |ms: u64, cx: &mut VisualTestContext| {
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(ms));
            cx.run_until_parked();
        };
        // Three unnamed Tabs arrive 300ms and then 600ms apart, and nothing else draws.
        click("create-tab-button", cx);
        wait(300, cx);
        click("create-tab-button", cx);
        wait(600, cx);
        click("create-tab-button", cx);
        wait(100, cx);
        let at_first_deadline = [pending(2, cx), pending(3, cx), pending(4, cx)];
        wait(300, cx);
        let at_second_deadline = [pending(2, cx), pending(3, cx), pending(4, cx)];
        wait(600, cx);
        let at_third_deadline = [pending(2, cx), pending(3, cx), pending(4, cx)];

        assert_eq!(
            [at_first_deadline, at_second_deadline, at_third_deadline],
            [
                [false, true, true],
                [false, false, true],
                [false, false, false]
            ],
            "each Tab must say Terminal as its own wait ends"
        );
    }

    #[gpui::test]
    fn the_selection_should_paint_whole_while_a_new_tab_grows_in_or_fills_the_bar(
        cx: &mut TestAppContext,
    ) {
        let (_manager, _records, cx) = tab_manager(cx);
        cx.simulate_resize(gpui::size(px(900.0), px(580.0)));
        cx.run_until_parked();
        finish_slides(cx);
        cx.update(|_, cx| cx.set_global(AnimatePresence));
        let mut clipped = Vec::new();
        // The second Tab grows in with room; the fourth fills the bar as it grows.
        for tab in 2..=4 {
            click("create-tab-button", cx);
            let chip = leaked_selector(format!("tab-item-{tab}-chip"));
            for frame in 0..12 {
                next_frame_after(if frame == 0 { 0 } else { 16 }, cx);
                let (bounds, mask, _) =
                    painted_quad(chip, cx).expect("the selection was not painted");
                if !within(bounds, mask) {
                    clipped.push((tab, frame, bounds, mask));
                }
            }
            finish_slides(cx);
        }

        assert!(
            clipped.is_empty(),
            "the selection must paint whole inside its clip, got {clipped:?}"
        );
    }

    #[gpui::test]
    fn a_new_tab_with_room_should_glide_the_whole_selection_into_it(cx: &mut TestAppContext) {
        let (_manager, _records, cx) = tab_manager(cx);
        click("create-tab-button", cx);
        finish_slides(cx);
        cx.update(|_, cx| cx.set_global(AnimatePresence));
        let selection = cx.debug_bounds("tab-item-2-chip").unwrap();
        let width = cx.debug_bounds("tab-item-2-active").unwrap().size.width;

        click("create-tab-button", cx);
        let mut frames = vec![cx.debug_bounds("tab-item-3-chip").unwrap()];
        let mut strip_ends = Vec::new();
        for _ in 0..8 {
            next_frame_after(20, cx);
            frames.push(cx.debug_bounds("tab-item-3-chip").unwrap());
            strip_ends.push(cx.debug_bounds("tab-items").unwrap().right());
        }
        finish_slides(cx);
        let landed = cx.debug_bounds("tab-item-3-chip").unwrap();

        assert_eq!(
            (frames[0], landed.origin),
            (selection, selection.origin + point(width, px(0.0))),
            "the selection must leave from the old Tab and land on the new one"
        );
        assert!(
            frames
                .windows(2)
                .all(|pair| pair[0].left() < pair[1].left())
                && frames.iter().all(|chip| chip.size == selection.size),
            "the selection must glide over in one piece at its whole size, got {frames:?}"
        );
        assert!(
            frames[1..]
                .iter()
                .zip(&strip_ends)
                .all(|(chip, end)| chip.right() <= *end + px(0.5)),
            "the selection must keep pace with the growing Tab and stay inside the strip, got \
             {frames:?} against strip ends {strip_ends:?}"
        );
    }

    #[gpui::test]
    fn switching_tabs_again_mid_glide_should_turn_the_selection_from_where_it_is_drawn(
        cx: &mut TestAppContext,
    ) {
        let (manager, _records, cx) = tab_manager(cx);
        click("create-tab-button", cx);
        click("create-tab-button", cx);
        finish_slides(cx);
        cx.update(|_, cx| cx.set_global(AnimatePresence));

        cx.update(|window, cx| {
            manager.update(cx, |manager, cx| manager.activate_tab_at(0, window, cx));
        });
        cx.run_until_parked();
        next_frame_after(40, cx);
        let drawn = cx.debug_bounds("tab-item-1-chip").unwrap().origin;
        cx.update(|window, cx| {
            manager.update(cx, |manager, cx| manager.activate_tab_at(1, window, cx));
        });
        cx.run_until_parked();
        let turning = cx.debug_bounds("tab-item-2-chip").unwrap().origin;

        assert!(
            (turning.x - drawn.x).abs() <= px(1.0),
            "the selection must turn from where it was drawn at {drawn:?}, got {turning:?}"
        );
    }

    #[test]
    fn a_growing_tab_should_show_each_part_only_once_its_slot_holds_all_of_it() {
        let appearance = crate::ui::appearance::ChromeAppearance::prepare(
            &crate::appearance::ThemeCatalog::default()
                .resolve(
                    crate::appearance::AppearanceGeneration::INITIAL,
                    &crate::appearance::AppearancePreferences::default(),
                    crate::appearance::SystemAppearance::unavailable(),
                    &crate::appearance::AvailableFonts::default(),
                )
                .expect("the built-in appearance resolves")
                .chrome,
        );
        let close_button = px(20.0);
        let close_clearance = close_button + appearance.spacing(TAB_TRAILING_GAP);
        let leading = appearance.spacing(TAB_ITEM_LEFT_PADDING);
        let trailing = appearance.spacing(TAB_ITEM_RIGHT_PADDING);
        let glyph = appearance.icons.metrics(IconRole::Status).glyph_size;
        // Titles that fit the narrowest Tab, that fit only a wider one, and that fit none.
        let titles = [
            None,
            Some(px(32.0)),
            Some(px(81.0)),
            Some(px(99.0)),
            Some(px(400.0)),
        ];
        let cases = titles
            .into_iter()
            .flat_map(|title| [(false, title), (true, title)]);
        for (grows_from_end, title) in cases {
            for step in 0..=100 {
                let presence = step as f32 / 100.0;
                let motion = ItemMotion {
                    entering: Some(presence),
                    grows_from_end,
                    ..ItemMotion::default()
                };
                let reveal =
                    TabReveal::new(motion, close_button, close_clearance, title, &appearance);
                // Every width a Tab grows toward, from its readable minimum to its roomy width.
                let narrowest = f32::from(appearance.spacing(TAB_ITEM_MINIMUM_WIDTH));
                let roomy = f32::from(appearance.spacing(TAB_ITEM_WIDTH));
                let widths =
                    (0..=66).map(|step| px(narrowest + (roomy - narrowest) * step as f32 / 66.0));
                for width in widths {
                    // The part of a Tab `width` wide that its slot shows.
                    let shown = width * presence;
                    let (visible_start, visible_end) = if grows_from_end {
                        (width - shown, width)
                    } else {
                        (px(0.0), shown)
                    };
                    let words_start = leading + glyph + appearance.spacing(TAB_ORIGIN_GAP);
                    let words_room = width - trailing - close_clearance;
                    for (opacity, start, end) in [
                        (reveal.glyph, leading, leading + glyph),
                        (
                            reveal.words,
                            words_start,
                            title.map_or(words_room, |title| (words_start + title).min(words_room)),
                        ),
                        (
                            reveal.close,
                            width - trailing - close_button,
                            width - trailing,
                        ),
                    ] {
                        assert!(
                            opacity == 0.0
                                || (visible_start <= start + px(0.01)
                                    && end <= visible_end + px(0.01)),
                            "a part from {start:?} to {end:?} of a Tab {width:?} wide shows at \
                             {opacity} with only {visible_start:?} to {visible_end:?} in view"
                        );
                    }
                }
            }
            let rest = TabReveal::new(
                ItemMotion::default(),
                close_button,
                close_clearance,
                title,
                &appearance,
            );
            assert_eq!((rest.glyph, rest.words, rest.close), (1.0, 1.0, 1.0));
        }
    }

    /// A growing Tab says what it is before it shows anything else: neither its glyph nor its
    /// close control shows before its words, whichever end the Tab grows from, and the words
    /// show as soon as its slot holds them.
    #[test]
    fn a_growing_tab_should_show_nothing_before_its_words() {
        let appearance = crate::ui::appearance::ChromeAppearance::prepare(
            &crate::appearance::ThemeCatalog::default()
                .resolve(
                    crate::appearance::AppearanceGeneration::INITIAL,
                    &crate::appearance::AppearancePreferences::default(),
                    crate::appearance::SystemAppearance::unavailable(),
                    &crate::appearance::AvailableFonts::default(),
                )
                .expect("the built-in appearance resolves")
                .chrome,
        );
        let close_button = px(20.0);
        let close_clearance = close_button + appearance.spacing(TAB_TRAILING_GAP);
        for grows_from_end in [false, true] {
            for title in [None, Some(px(32.0)), Some(px(99.0))] {
                for step in 0..=100 {
                    let motion = ItemMotion {
                        entering: Some(step as f32 / 100.0),
                        grows_from_end,
                        ..ItemMotion::default()
                    };
                    let reveal =
                        TabReveal::new(motion, close_button, close_clearance, title, &appearance);
                    assert!(
                        reveal.glyph <= reveal.words && reveal.close <= reveal.words,
                        "nothing shows before the words at {step}%, from the end: \
                         {grows_from_end}, title {title:?}, got {reveal:?}"
                    );
                    if !grows_from_end {
                        assert_eq!(
                            reveal.glyph, reveal.words,
                            "a Tab growing from its start shows its glyph with its words at \
                             {step}%, title {title:?}"
                        );
                    }
                }
            }
        }
        // A Tab growing from its end uncovers its words before its glyph, and they do not wait.
        let from_end = TabReveal::new(
            ItemMotion {
                entering: Some(0.9),
                grows_from_end: true,
                ..ItemMotion::default()
            },
            close_button,
            close_clearance,
            Some(px(32.0)),
            &appearance,
        );
        assert!(
            from_end.words > 0.0 && from_end.glyph == 0.0 && from_end.close == from_end.words,
            "the words and the close control show while the glyph is still out of view, got \
             {from_end:?}"
        );
    }

    /// A Tab growing in shows its words once its slot holds the words it says, not only once it
    /// holds all the room words may take. A short title shows soon after the glyph.
    #[test]
    fn a_growing_tab_shows_a_short_title_before_its_slot_reaches_the_close_control() {
        let appearance = crate::ui::appearance::ChromeAppearance::prepare(
            &crate::appearance::ThemeCatalog::default()
                .resolve(
                    crate::appearance::AppearanceGeneration::INITIAL,
                    &crate::appearance::AppearancePreferences::default(),
                    crate::appearance::SystemAppearance::unavailable(),
                    &crate::appearance::AvailableFonts::default(),
                )
                .expect("the built-in appearance resolves")
                .chrome,
        );
        let close_button = px(20.0);
        let close_clearance = close_button + appearance.spacing(TAB_TRAILING_GAP);
        let width = appearance.spacing(TAB_ITEM_WIDTH);
        let narrowest = appearance.spacing(TAB_ITEM_MINIMUM_WIDTH);
        let words_start = appearance.spacing(TAB_ITEM_LEFT_PADDING)
            + appearance.icons.metrics(IconRole::Status).glyph_size
            + appearance.spacing(TAB_ORIGIN_GAP);
        let title = px(32.0);
        // A Tab grows toward any width down to its narrowest. This much of it holds the title
        // at every such width, with room to fade in, and is short of the close control.
        let presence = (words_start + title) / narrowest + 0.1;
        assert!(
            presence
                < (width - appearance.spacing(TAB_ITEM_RIGHT_PADDING) - close_clearance) / width
        );
        let motion = ItemMotion {
            entering: Some(presence),
            ..ItemMotion::default()
        };

        let whole_room = TabReveal::new(motion, close_button, close_clearance, None, &appearance);
        let titled = TabReveal::new(
            motion,
            close_button,
            close_clearance,
            Some(title),
            &appearance,
        );

        assert_eq!(
            whole_room.words, 0.0,
            "words of unknown width wait for all their room"
        );
        assert_eq!(titled.words, 1.0, "a title the slot holds whole shows");
    }

    #[gpui::test]
    fn dragging_a_tab_should_open_a_gap_and_settle_there_on_release(cx: &mut TestAppContext) {
        let (manager, _records, cx) = tab_manager(cx);
        click("create-tab-button", cx);
        click("create-tab-button", cx);
        let first = cx.debug_bounds("tab-item-1-inactive").unwrap();
        let second = cx.debug_bounds("tab-item-2-inactive").unwrap();
        let third = cx.debug_bounds("tab-item-3-active").unwrap();
        let lift = first.center() + point(px(8.0), px(0.0));
        // Past the last Tab and below the strip, where the lifted copy stays held at the strip's
        // end, level with the Tabs.
        let release = point(third.right() - px(4.0), third.center().y + px(10.0));

        drag_tab(first.center(), &[lift, release], cx);
        finish_slides(cx);
        let landing = cx.debug_bounds("tab-item-1-chip-landing").is_some();
        let during = (
            tab_order(&manager, cx),
            cx.debug_bounds("tab-item-1-inactive"),
            cx.debug_bounds("tab-item-2-inactive").map(|tab| tab.origin),
            cx.debug_bounds("tab-item-3-active").map(|tab| tab.origin),
            cx.debug_bounds("tab-preview-1-inactive"),
        );
        cx.simulate_mouse_up(release, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();

        assert_eq!(
            during,
            (
                vec![1, 2, 3],
                Some(gpui::Bounds::new(third.origin, first.size)),
                Some(first.origin),
                Some(second.origin),
                Some(gpui::Bounds::new(third.origin, first.size)),
            ),
            "a dragged Tab must show its faded face where it lands, open a gap there, and hold its \
             lifted copy inside the strip"
        );
        assert!(
            landing,
            "a dragged Tab's faded face must edge its chip with a dashed line"
        );
        assert_eq!(
            (
                tab_order(&manager, cx),
                manager.read_with(cx, |manager, _| (
                    manager.tabs.active_tab_id(),
                    manager.tab_reorder.dragged(),
                    manager.tab_selector_pressed,
                )),
            ),
            (vec![2, 3, 1], (TabId::new(3), None, None))
        );
        assert!(cx.debug_bounds("drag-preview").is_none());
        // The moved Tab starts where its copy was released, already its new place.
        assert_eq!(
            cx.debug_bounds("tab-item-1-inactive").map(|tab| tab.origin),
            Some(third.origin)
        );
        finish_slides(cx);
        assert_eq!(
            [
                "tab-item-2-inactive",
                "tab-item-3-active",
                "tab-item-1-inactive"
            ]
            .map(|selector| cx.debug_bounds(selector).map(|tab| tab.origin)),
            [Some(first.origin), Some(second.origin), Some(third.origin)]
        );
    }

    #[gpui::test]
    fn a_tab_grabbed_again_while_it_settles_should_lift_from_where_it_is_drawn(
        cx: &mut TestAppContext,
    ) {
        let (_manager, _records, cx) = tab_manager(cx);
        click("create-tab-button", cx);
        click("create-tab-button", cx);
        let first = cx.debug_bounds("tab-item-1-inactive").unwrap();
        let second = cx.debug_bounds("tab-item-2-inactive").unwrap();
        // Past the second Tab's midpoint, short of the third's, so the Tab lands second and
        // settles 80pt back.
        let release = second.center() + point(px(80.0), px(0.0));
        drag_tab(
            first.center(),
            &[first.center() + point(px(8.0), px(0.0)), release],
            cx,
        );
        cx.simulate_mouse_up(release, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(60));
        cx.update(|window, cx| window.simulate_next_frame(cx));
        cx.run_until_parked();
        let settling = cx.debug_bounds("tab-item-1-inactive").unwrap();
        assert_ne!(settling.origin, second.origin, "the Tab is still settling");

        let moved = point(px(8.0), px(0.0));
        drag_tab(settling.center(), &[settling.center() + moved], cx);
        let copy = cx
            .debug_bounds("tab-preview-1-inactive")
            .map(|tab| tab.origin);
        cx.simulate_mouse_up(
            settling.center() + moved,
            MouseButton::Left,
            Modifiers::none(),
        );
        cx.run_until_parked();

        assert_eq!(
            copy,
            Some(settling.origin + moved),
            "a Tab grabbed while it settles must lift from where it is drawn"
        );
    }

    #[gpui::test]
    fn the_gap_should_follow_the_lifted_tab_and_close_over_its_own_place(cx: &mut TestAppContext) {
        let (manager, _records, cx) = tab_manager(cx);
        click("create-tab-button", cx);
        click("create-tab-button", cx);
        let first = cx.debug_bounds("tab-item-1-inactive").unwrap();
        let second = cx.debug_bounds("tab-item-2-inactive").unwrap();
        let third = cx.debug_bounds("tab-item-3-active").unwrap();
        let shifts = |cx: &mut VisualTestContext| {
            finish_slides(cx);
            [
                ("tab-item-1-inactive", first),
                ("tab-item-2-inactive", second),
            ]
            .map(|(selector, rest)| cx.debug_bounds(selector).unwrap().left() - rest.left())
        };
        let move_to = |position: gpui::Point<Pixels>, cx: &mut VisualTestContext| {
            cx.simulate_mouse_move(position, Some(MouseButton::Left), Modifiers::none());
            shifts(cx)
        };

        drag_tab(
            third.center(),
            &[third.center() - point(px(8.0), px(0.0))],
            cx,
        );
        // Past the middle of each Tab it passes, where the gap follows rather than holds.
        let before_second = move_to(point(second.left() + px(4.0), second.center().y), cx);
        let before_first = move_to(point(first.left() + px(4.0), first.center().y), cx);
        let release = third.center() + point(px(4.0), px(0.0));
        let over_itself = move_to(release, cx);
        cx.simulate_mouse_up(release, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();

        let width = third.size.width;
        assert_eq!(
            (
                before_second,
                before_first,
                over_itself,
                tab_order(&manager, cx)
            ),
            (
                [px(0.0), width],
                [width, width],
                [px(0.0), px(0.0)],
                vec![1, 2, 3]
            )
        );
    }

    #[gpui::test]
    fn a_tab_released_where_no_pane_takes_it_should_return_to_its_place(cx: &mut TestAppContext) {
        let (manager, _records, cx) = tab_manager(cx);
        click("create-tab-button", cx);
        click("create-tab-button", cx);
        let first = cx.debug_bounds("tab-item-1-inactive").unwrap();
        let second = cx.debug_bounds("tab-item-2-inactive").unwrap();
        // The middle of a Pane takes nothing from another Tab.
        let middle = cx.debug_bounds("pane-surface-1").unwrap().center();

        drag_tab(
            first.center(),
            &[
                first.center() + point(px(8.0), px(0.0)),
                second.center(),
                middle,
            ],
            cx,
        );
        finish_slides(cx);
        let over_panes = (
            cx.debug_bounds("drag-stand-in").is_some(),
            cx.debug_bounds("tab-preview-1-inactive").is_some(),
        );
        cx.simulate_mouse_up(middle, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();

        assert_eq!(
            (
                over_panes,
                tab_order(&manager, cx),
                pane_counts(&manager, cx)
            ),
            ((true, false), vec![1, 2, 3], vec![1, 1, 1]),
            "over the Panes the lifted Tab becomes the drag's rectangle, and a release no Pane \
             takes leaves every Tab where it was"
        );
    }

    #[gpui::test]
    fn escape_should_cancel_a_tab_drag_and_return_every_tab_to_its_place(cx: &mut TestAppContext) {
        let (manager, _records, cx) = tab_manager(cx);
        click("create-tab-button", cx);
        click("create-tab-button", cx);
        let first = cx.debug_bounds("tab-item-1-inactive").unwrap();
        let third = cx.debug_bounds("tab-item-3-active").unwrap();
        // Past the middle of the Tab it passes, where a release reorders rather than joins it.
        let release = point(third.right() - px(4.0), third.center().y);

        drag_tab(
            first.center(),
            &[first.center() + point(px(8.0), px(0.0)), release],
            cx,
        );
        finish_slides(cx);
        let opened = cx.debug_bounds("tab-item-3-active").unwrap().origin != third.origin;
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        let cancelled = (
            manager.read_with(cx, |manager, _| manager.tab_reorder.dragged()),
            cx.debug_bounds("drag-preview").is_some(),
        );
        cx.simulate_mouse_up(release, MouseButton::Left, Modifiers::none());
        finish_slides(cx);

        assert_eq!(
            (
                opened,
                cancelled,
                tab_order(&manager, cx),
                ["tab-item-1-inactive", "tab-item-3-active"]
                    .map(|selector| cx.debug_bounds(selector).map(|tab| tab.origin)),
            ),
            (
                true,
                (None, false),
                vec![1, 2, 3],
                [Some(first.origin), Some(third.origin)]
            )
        );
    }

    #[gpui::test]
    fn a_tab_drag_should_end_on_a_release_of_any_button(cx: &mut TestAppContext) {
        let (manager, _records, cx) = tab_manager(cx);
        click("create-tab-button", cx);
        let first = cx.debug_bounds("tab-item-1-inactive").unwrap();
        let second = cx.debug_bounds("tab-item-2-active").unwrap();
        // Past the middle of the Tab it passes, where a release reorders rather than joins it.
        let release = point(second.right() - px(4.0), second.center().y);

        drag_tab(
            first.center(),
            &[first.center() + point(px(8.0), px(0.0)), release],
            cx,
        );
        // AppKit reports a left release with Control held as a right release.
        cx.simulate_mouse_up(release, MouseButton::Right, Modifiers::control());
        cx.run_until_parked();

        assert_eq!(
            (
                tab_order(&manager, cx),
                manager.read_with(cx, |manager, _| manager.tab_reorder.dragged()),
            ),
            (vec![2, 1], None)
        );
        cx.debug_bounds("tab-item-1-inactive")
            .expect("the released Tab must render in its new place");
    }

    #[gpui::test]
    fn holding_a_tab_at_the_end_of_the_tab_bar_should_scroll_it_and_land_the_tab_last(
        cx: &mut TestAppContext,
    ) {
        let (manager, _records, cx) = tab_manager(cx);
        narrow_window(cx);
        for _ in 0..12 {
            click("create-tab-button", cx);
        }
        manager.read_with(cx, |manager, _| {
            manager
                .tab_bar_scroll_handle
                .set_offset(point(px(0.0), px(0.0)));
        });
        manager.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        let strip = cx.debug_bounds("tab-items").unwrap();
        let first = cx.debug_bounds("tab-item-1-inactive").unwrap();
        let held = point(strip.right() - px(4.0), first.center().y);
        let scroll = |cx: &mut VisualTestContext| {
            manager.read_with(cx, |manager, _| {
                let handle = &manager.tab_bar_scroll_handle;
                (handle.offset().x, -handle.max_offset().x)
            })
        };

        drag_tab(
            first.center(),
            &[first.center() + point(px(8.0), px(0.0)), held],
            cx,
        );
        // Held still, the strip keeps scrolling one frame after another until its end shows.
        for _ in 0..240 {
            let (offset, end) = scroll(cx);
            if offset <= end {
                break;
            }
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(16));
            cx.update(|window, cx| window.simulate_next_frame(cx));
            cx.run_until_parked();
        }
        let (offset, end) = scroll(cx);
        cx.simulate_mouse_up(held, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();

        assert!(end < px(0.0), "twelve Tabs must overflow the Tab bar");
        assert_eq!(offset, end, "the Tab bar must scroll to its end");
        assert_eq!(tab_order(&manager, cx).last(), Some(&1));
    }

    #[gpui::test]
    fn the_strip_end_mark_should_stay_at_the_end_of_an_overflowing_tab_bar(
        cx: &mut TestAppContext,
    ) {
        let (manager, _records, cx) = tab_manager(cx);
        narrow_window(cx);
        for _ in 0..12 {
            click("create-tab-button", cx);
        }
        cx.update(|window, cx| {
            manager.update(cx, |manager, cx| manager.activate_tab_at(0, window, cx));
        });
        manager.read_with(cx, |manager, _| {
            manager
                .tab_bar_scroll_handle
                .set_offset(point(px(0.0), px(0.0)));
        });
        manager.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        let last = *tab_order(&manager, cx).last().unwrap();
        let strip = cx.debug_bounds("tab-items").unwrap();
        let mark = cx
            .debug_bounds(leaked_selector(format!("tab-separator-{last}-end")))
            .expect("the last Tab is inactive, so the strip end should be marked");

        assert_eq!(
            mark.right(),
            strip.right(),
            "the mark should rest at the strip end while the last Tab is scrolled out of view"
        );
    }

    #[gpui::test]
    fn the_strip_end_marks_should_show_once_the_active_tab_scrolls_out_past_them(
        cx: &mut TestAppContext,
    ) {
        let (manager, _records, cx) = tab_manager(cx);
        narrow_window(cx);
        for _ in 0..12 {
            click("create-tab-button", cx);
        }
        let activate = |position: usize, cx: &mut VisualTestContext| {
            cx.update(|window, cx| {
                manager.update(cx, |manager, cx| {
                    manager.set_sidebar_layout(
                        true,
                        px(WORKSPACE_SIDEBAR_DEFAULT_WIDTH),
                        px(WORKSPACE_SIDEBAR_DEFAULT_WIDTH),
                        cx,
                    );
                    manager.activate_tab_at(position, window, cx);
                });
            });
            cx.run_until_parked();
        };
        let wheel = |delta: f32, cx: &mut VisualTestContext| {
            let strip = cx.debug_bounds("tab-items").unwrap();
            cx.simulate_event(ScrollWheelEvent {
                position: strip.center(),
                delta: ScrollDelta::Pixels(point(px(0.0), px(delta))),
                modifiers: Modifiers::none(),
                touch_phase: TouchPhase::Moved,
            });
            cx.run_until_parked();
        };
        let order = tab_order(&manager, cx);
        let start = leaked_selector(format!("tab-separator-start-{}", order[0]));
        let end = leaked_selector(format!("tab-separator-{}-end", order[order.len() - 1]));

        activate(0, cx);
        assert!(
            cx.debug_bounds(start).is_none(),
            "the active first Tab at the strip start hides the start mark"
        );
        wheel(-10_000.0, cx);
        let strip = cx.debug_bounds("tab-items").unwrap();
        let mark = cx
            .debug_bounds(start)
            .expect("the active first Tab scrolled out past the start should show the start mark");
        assert_eq!(mark.left(), strip.left());

        activate(order.len() - 1, cx);
        assert!(
            cx.debug_bounds(end).is_none(),
            "the active last Tab scrolled into view at the strip end hides the end mark"
        );
        wheel(10_000.0, cx);
        let strip = cx.debug_bounds("tab-items").unwrap();
        let mark = cx
            .debug_bounds(end)
            .expect("the active last Tab scrolled out past the end should show the end mark");
        assert_eq!(mark.right(), strip.right());
    }

    #[gpui::test]
    fn activating_an_inactive_tab_should_restore_its_focused_pane(cx: &mut TestAppContext) {
        let (manager, _records, cx) = tab_manager(cx);
        cx.simulate_keystrokes("cmd-d");
        click("create-tab-button", cx);

        click("tab-item-1-inactive", cx);

        let first_tab = manager.read_with(cx, |manager, _| {
            manager
                .tabs
                .tab(TabId::new(1))
                .cloned()
                .expect("Tab 1 must remain owned")
        });
        let state = cx.update(|window, cx| {
            let view = first_tab.read(cx);
            (
                manager.read(cx).tabs.active_tab_id(),
                view.focused_pane_id(),
                view.focused_terminal_is_focused(window, cx),
            )
        });
        assert_eq!(state, (TabId::new(1), PaneId::new(2), true));
    }

    #[gpui::test]
    fn tab_chrome_should_forward_threshold_crossing_and_double_activation_to_platform_policy(
        cx: &mut TestAppContext,
    ) {
        let (_manager, platform, cx) = tab_manager_with_operating_system_window_drag_platform(cx);
        let chrome = cx
            .debug_bounds("tab-bar-drag-region")
            .expect("Window drag region must be rendered")
            .center();

        cx.simulate_mouse_down(chrome, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_move(
            point(chrome.x + px(2.0), chrome.y),
            MouseButton::Left,
            Modifiers::none(),
        );
        cx.simulate_mouse_move(
            point(chrome.x + px(8.0), chrome.y),
            MouseButton::Left,
            Modifiers::none(),
        );
        cx.simulate_mouse_move(
            point(chrome.x + px(16.0), chrome.y),
            MouseButton::Left,
            Modifiers::none(),
        );
        cx.simulate_mouse_up(chrome, MouseButton::Left, Modifiers::none());
        cx.simulate_event(MouseDownEvent {
            button: MouseButton::Left,
            position: chrome,
            modifiers: Modifiers::none(),
            click_count: 2,
            first_mouse: false,
        });
        cx.simulate_event(MouseUpEvent {
            button: MouseButton::Left,
            position: chrome,
            modifiers: Modifiers::none(),
            click_count: 2,
        });

        assert_eq!(platform.counts(), (1, 1, 1));
    }

    #[gpui::test]
    fn top_chrome_mouse_down_should_block_until_release_without_changing_focused_pane(
        cx: &mut TestAppContext,
    ) {
        let (manager, records, cx) = tab_manager(cx);
        let command_count = records.commands().len();
        let chrome = cx
            .debug_bounds("tab-bar")
            .expect("top chrome must be rendered")
            .center();
        let focused_pane_id = manager.read_with(cx, |manager, cx| {
            manager.tabs.active_tab().read(cx).focused_pane_id()
        });

        cx.simulate_mouse_down(chrome, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        let blocked = cx.update(|window, cx| {
            let manager = manager.read(cx);
            (
                manager.tabs.active_tab().read(cx).focused_pane_id(),
                manager.focused_terminal_is_focused(window, cx),
                manager.focused_terminal_has_input_focus(window, cx),
            )
        });
        assert_eq!(blocked, (focused_pane_id, true, false));

        let services_blocked = cx.update(|window, cx| {
            manager.update(cx, |manager, cx| {
                manager.native_service_status(WorkspaceId::new(1), window, cx)
            })
        });
        manager.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        let rerender_blocked = cx.update(|window, cx| {
            !manager
                .read(cx)
                .focused_terminal_has_input_focus(window, cx)
        });
        assert!(!services_blocked.capabilities.return_text);
        assert!(rerender_blocked);

        cx.simulate_mouse_move(chrome, None, Modifiers::none());
        cx.run_until_parked();
        assert!(cx.update(|window, cx| {
            manager
                .read(cx)
                .focused_terminal_has_input_focus(window, cx)
        }));

        let outside_chrome = cx
            .debug_bounds("tab-manager-content")
            .expect("Tab content must be rendered")
            .center();
        cx.simulate_mouse_up(outside_chrome, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        cx.simulate_mouse_down(chrome, MouseButton::Left, Modifiers::none());
        cx.simulate_event(MouseExitEvent {
            position: chrome,
            pressed_button: Some(MouseButton::Left),
            modifiers: Modifiers::none(),
        });
        let focus_edges = records
            .commands()
            .into_iter()
            .skip(command_count)
            .filter_map(|call| match call.command {
                RecordedCommand::Focus(focused) => Some((call.session_id, focused)),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(focus_edges, [(1, false), (1, true), (1, false), (1, true)]);
    }

    #[gpui::test]
    fn tab_selector_press_should_block_before_activation_and_restore_selected_terminal(
        cx: &mut TestAppContext,
    ) {
        let (manager, records, cx) = tab_manager(cx);
        click("create-tab-button", cx);
        let command_count = records.commands().len();
        let position = cx
            .debug_bounds("tab-item-1-inactive")
            .expect("inactive Tab selector must be rendered")
            .center();
        let focused_pane_id = manager.read_with(cx, |manager, cx| {
            manager.tabs.active_tab().read(cx).focused_pane_id()
        });

        cx.simulate_mouse_move(position, None, Modifiers::none());
        cx.simulate_mouse_down(position, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();

        let pressed = cx.update(|window, cx| {
            let manager = manager.read(cx);
            (
                manager.tabs.active_tab_id(),
                manager.tabs.active_tab().read(cx).focused_pane_id(),
                manager.focused_terminal_is_focused(window, cx),
                manager.focused_terminal_has_input_focus(window, cx),
            )
        });
        assert_eq!(pressed, (TabId::new(2), focused_pane_id, true, false));

        cx.simulate_mouse_up(position, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();

        let selected = cx.update(|window, cx| {
            let manager = manager.read(cx);
            (
                manager.tabs.active_tab_id(),
                manager.focused_terminal_is_focused(window, cx),
                manager.focused_terminal_has_input_focus(window, cx),
            )
        });
        let focus_edges = records
            .commands()
            .into_iter()
            .skip(command_count)
            .filter_map(|call| match call.command {
                RecordedCommand::Focus(focused) => Some((call.session_id, focused)),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(selected, (TabId::new(1), true, true));
        assert_eq!(focus_edges.last(), Some(&(1, true)));
        assert!(
            !focus_edges.contains(&(2, true)),
            "the Tab the person left never takes focus back: {focus_edges:?}"
        );
    }

    fn report_current_directory(
        cx: &mut VisualTestContext,
        session: usize,
        generation: u64,
        directory: &str,
        remote: bool,
    ) {
        report_metadata(cx, session, generation, |metadata| {
            metadata.directory.path = Arc::from(directory);
            if remote {
                metadata.context = remote_metadata_context(directory);
            }
        });
    }

    fn remote_metadata_context(
        directory: &str,
    ) -> crate::terminal::metadata::TerminalMetadataContext {
        crate::terminal::metadata::TerminalMetadataContext::Remote(
            crate::terminal::metadata::RemoteTerminalMetadataContext::new(
                "remote".to_owned(),
                crate::domain::RemoteDirectory::new(directory.into()).unwrap(),
            ),
        )
    }

    /// Publishes, as the server does, Terminal Metadata the caller shapes for the Pane whose
    /// Terminal Session started `session`th.
    fn report_metadata(
        cx: &mut VisualTestContext,
        session: usize,
        generation: u64,
        change: impl FnOnce(&mut crate::terminal::metadata::TerminalMetadataSnapshot),
    ) {
        let mut screen = crate::terminal::ScreenSnapshot::from_test_parts_at(
            Arc::from([]),
            crate::terminal::ScrollbarSnapshot::default(),
            "terminal",
            generation,
        );
        let metadata = Arc::make_mut(&mut Arc::make_mut(&mut screen).metadata);
        change(metadata);
        metadata.revision = generation;
        let snapshot = crate::runtime::encode_core_metadata(metadata);
        let core = cx.update(|_, cx| {
            cx.global::<crate::ui::workspace_manager::tests::LocalCore>()
                .clone()
        });
        // Only a running shell reports metadata.
        core.edits.run_shells();
        core.edits
            .present_metadata(core.panes.opened_at(session - 1), snapshot);
    }
}
