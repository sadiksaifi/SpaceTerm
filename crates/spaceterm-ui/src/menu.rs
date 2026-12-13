use std::{
    collections::HashMap,
    fmt,
    rc::Rc,
    time::{Duration, Instant},
};

use gpui::{
    Anchor, AnyElement, App, AppContext as _, BorrowAppContext as _, Bounds, ElementId, Entity,
    FocusHandle, Font, Global, HitboxBehavior, InteractiveElement as _, IntoElement, KeyBinding,
    KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement as _,
    Pixels, Point, RenderOnce, Rgba, ScrollHandle, SharedString, Size,
    StatefulInteractiveElement as _, Styled as _, Task, TextRun, WeakEntity, WeakFocusHandle,
    Window, WindowId, accesskit, actions, anchored, canvas, div, point,
    prelude::FluentBuilder as _, px, size,
};

pub use crate::anchored_placement::{
    AnchoredAlignment as MenuAlignment, AnchoredPlacement as MenuPlacement,
    AnchoredPlacementConfig as MenuPlacementConfig,
};
use crate::anchored_placement::{constrain_anchored_size, place_adjacent, place_anchored};
use crate::button::{ButtonStyle, JoinedEdge, resolve_button_style};
use crate::leading_columns::{LeadingColumnMetrics, LeadingColumns};
use crate::{
    Button, ButtonActivation, ButtonShape, ButtonSize, ButtonVariant, ButtonVariantStyle,
    FloatingRole, FloatingShell, Icon, IconName,
};

const KEY_CONTEXT: &str = "SpaceTermMenu";
/// A focused trigger binds its opening keys, so they outrank an enclosing context's bindings.
const TRIGGER_KEY_CONTEXT: &str = "SpaceTermMenuTrigger";
const TYPEAHEAD_RESET: Duration = Duration::from_millis(700);
const SUBMENU_OPEN_DELAY: Duration = Duration::from_millis(100);
const SUBMENU_CLOSE_GRACE: Duration = Duration::from_millis(150);
/// Menus, context menus, pickers, and their submenus are anchored popups.
const MENU_ROLE: FloatingRole = FloatingRole::Popover;

actions!(
    spaceterm_menu,
    [
        MoveUp, MoveDown, MoveHome, MoveEnd, MoveLeft, MoveRight, Activate, Dismiss, Open
    ]
);

/// Platform-specific Menu bindings layered over the portable bindings.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MenuKeybindingProfile {
    /// Conventional macOS Control-N and Control-P navigation. Selecting this profile is explicit
    /// and performs no operating-system detection.
    MacOs,
    /// The same Control-N and Control-P navigation on Linux desktops.
    Linux,
}

/// Installs the platform-specific bindings for `profile`.
pub fn install_menu_keybindings(cx: &mut App, profile: MenuKeybindingProfile) {
    match profile {
        MenuKeybindingProfile::MacOs | MenuKeybindingProfile::Linux => cx.bind_keys([
            KeyBinding::new("ctrl-p", MoveUp, Some(KEY_CONTEXT)),
            KeyBinding::new("ctrl-n", MoveDown, Some(KEY_CONTEXT)),
        ]),
    }
}

pub(crate) fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("up", MoveUp, Some(KEY_CONTEXT)),
        KeyBinding::new("down", MoveDown, Some(KEY_CONTEXT)),
        KeyBinding::new("home", MoveHome, Some(KEY_CONTEXT)),
        KeyBinding::new("end", MoveEnd, Some(KEY_CONTEXT)),
        KeyBinding::new("left", MoveLeft, Some(KEY_CONTEXT)),
        KeyBinding::new("right", MoveRight, Some(KEY_CONTEXT)),
        KeyBinding::new("enter", Activate, Some(KEY_CONTEXT)),
        KeyBinding::new("space", Activate, Some(KEY_CONTEXT)),
        KeyBinding::new("escape", Dismiss, Some(KEY_CONTEXT)),
        KeyBinding::new("space", Open, Some(TRIGGER_KEY_CONTEXT)),
        KeyBinding::new("enter", Open, Some(TRIGGER_KEY_CONTEXT)),
        KeyBinding::new("down", Open, Some(TRIGGER_KEY_CONTEXT)),
    ]);
    if !cx.has_global::<MenuCoordinator>() {
        cx.set_global(MenuCoordinator::default());
    }
}

/// The input path that selected a menu entry.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MenuActivationSource {
    /// A primary pointer release selected the entry.
    Pointer,
    /// Keyboard navigation selected the entry.
    Keyboard,
    /// An assistive technology press selected the entry, such as VoiceOver's activation.
    Accessibility,
}

/// A typed semantic menu selection.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum MenuActivation<A> {
    /// An ordinary action was selected.
    Action {
        /// Caller-owned action identity.
        action: A,
        /// Input path that selected the action.
        source: MenuActivationSource,
    },
    /// A checkbox was selected, proposing the opposite checked state.
    Checkbox {
        /// Caller-owned action identity.
        action: A,
        /// Proposed checked state.
        checked: bool,
        /// Input path that selected the action.
        source: MenuActivationSource,
    },
    /// An option in a radio group was selected.
    Radio {
        /// Caller-owned action identity.
        action: A,
        /// Zero-based index within the semantic radio group.
        index: usize,
        /// Input path that selected the action.
        source: MenuActivationSource,
    },
}

impl<A> MenuActivation<A> {
    /// Returns the caller-owned action identity.
    pub fn action(&self) -> &A {
        match self {
            Self::Action { action, .. }
            | Self::Checkbox { action, .. }
            | Self::Radio { action, .. } => action,
        }
    }

    /// Returns the input path that selected the action.
    pub fn source(&self) -> MenuActivationSource {
        match self {
            Self::Action { source, .. }
            | Self::Checkbox { source, .. }
            | Self::Radio { source, .. } => *source,
        }
    }
}

/// Why an open menu chain closed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MenuCloseReason {
    /// An action or value was selected.
    Activated,
    /// Escape dismissed the chain.
    Escape,
    /// A pointer press outside the complete chain dismissed it.
    Outside,
    /// The trigger toggled its open chain closed.
    Trigger,
    /// The operating-system window deactivated.
    Deactivated,
    /// Another menu chain in the same window replaced this chain.
    Replaced,
    /// The control disappeared while open.
    TargetDisappeared,
    /// Synchronization made the control unavailable while open.
    Disabled,
}

/// One exact menu-chain lifecycle transition.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MenuLifecycleEvent {
    /// The chain became open.
    Opened,
    /// The chain became closed for the supplied reason.
    Closed(MenuCloseReason),
}

/// A proposed context-menu opening at a window-relative pointer position.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ContextMenuOpenRequest {
    position: Point<Pixels>,
}

impl ContextMenuOpenRequest {
    pub fn position(self) -> Point<Pixels> {
        self.position
    }
}

/// A typed picker value change.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PickerChange<T> {
    value: T,
    source: MenuActivationSource,
}

impl<T> PickerChange<T> {
    pub fn value(&self) -> &T {
        &self.value
    }

    pub fn source(&self) -> MenuActivationSource {
        self.source
    }
}

/// Standard bounded menu widths.
///
/// The three widths are strictly increasing: a Wide menu is wider than a Regular one, which is
/// wider than a Small one.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum MenuSize {
    /// Narrow menus, conventionally 200 logical pixels.
    Small,
    /// Regular menus, conventionally 224 logical pixels.
    #[default]
    Regular,
    /// Wide menus, conventionally 264 logical pixels.
    Wide,
}

/// Bounded paint values shared by menus, context menus, and pickers.
///
/// The panel's material, edge, internal separator, corners, and elevation belong to the shared
/// floating surface. This catalog carries only what a menu itself states: its content, its row
/// states, and the trigger that opens it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MenuPaint {
    rows: Option<crate::ListRowPaints>,
    destructive_rows: Option<crate::ListRowPaints>,
    foreground: Rgba,
    muted: Rgba,
    disabled: Rgba,
    selected_background: Rgba,
    hover_background: Rgba,
    hover_foreground: Rgba,
    selected_foreground: Rgba,
    destructive: Rgba,
    trigger_background: Rgba,
    trigger_hover_background: Rgba,
    trigger_border: Rgba,
    focus_border: Rgba,
}

impl MenuPaint {
    /// Creates menu paint. A trigger initially states nothing of its own beyond its selection.
    pub fn new(
        foreground: Rgba,
        muted: Rgba,
        disabled: Rgba,
        selected_background: Rgba,
        selected_foreground: Rgba,
        destructive: Rgba,
    ) -> Self {
        Self {
            rows: None,
            destructive_rows: None,
            foreground,
            muted,
            disabled,
            selected_background,
            hover_background: selected_background,
            hover_foreground: selected_foreground,
            selected_foreground,
            destructive,
            trigger_background: gpui::rgba(0),
            trigger_hover_background: selected_background,
            trigger_border: gpui::rgba(0),
            focus_border: selected_background,
        }
    }

    pub fn rows(mut self, rows: crate::ListRowPaints) -> Self {
        self.rows = Some(rows);
        self
    }

    pub fn destructive_rows(mut self, rows: crate::ListRowPaints) -> Self {
        self.destructive_rows = Some(rows);
        self
    }

    pub fn hover_background(mut self, color: Rgba) -> Self {
        self.hover_background = color;
        self
    }

    pub fn hover_foreground(mut self, color: Rgba) -> Self {
        self.hover_foreground = color;
        self
    }

    /// Sets the trigger's normal, hovered, and border colors.
    pub fn trigger(mut self, background: Rgba, hovered: Rgba, border: Rgba) -> Self {
        self.trigger_background = background;
        self.trigger_hover_background = hovered;
        self.trigger_border = border;
        self
    }

    /// Sets the keyboard focus border color used by menu and picker triggers.
    /// A transparent border omits the focus ring.
    pub fn focus_border(mut self, color: Rgba) -> Self {
        self.focus_border = color;
        self
    }
}

/// Metrics for one standard menu density.
///
/// The panel's corner radius, content inset, and hairline are resolved by the shared floating
/// surface and cached here for the geometry this family computes. Only `trigger_corner_radius`
/// belongs to the menu, because a trigger rests on the window rather than floating over it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MenuMetrics {
    panel_width: Pixels,
    row_height: Pixels,
    section_height: Pixels,
    separator_height: Pixels,
    trigger_height: Pixels,
    horizontal_padding: Pixels,
    state_column_width: Pixels,
    icon_column_width: Pixels,
    column_gap: Pixels,
    gap: Pixels,
    trigger_corner_radius: Pixels,
    corner_radius: Pixels,
    border_width: Pixels,
    font_size: Pixels,
    shortcut_font_size: Pixels,
    section_font_size: Pixels,
    label_line_height: Pixels,
    shortcut_line_height: Pixels,
    section_line_height: Pixels,
    panel_padding: Pixels,
    submenu_gap: Pixels,
    icon_size: Pixels,
    trigger_icon_size: Pixels,
    icon_baseline_center: Pixels,
    separator_thickness: Pixels,
}

impl MenuMetrics {
    /// Creates metrics with compact desktop defaults around the supplied panel width and row height.
    pub fn new(panel_width: Pixels, row_height: Pixels) -> Self {
        let shell = crate::FloatingSurfaceTheme::default().shell(MENU_ROLE);
        Self {
            panel_width,
            row_height,
            section_height: px(22.0),
            separator_height: px(9.0),
            trigger_height: row_height,
            horizontal_padding: px(8.0),
            state_column_width: px(14.0),
            icon_column_width: px(16.0),
            column_gap: px(4.0),
            gap: px(6.0),
            trigger_corner_radius: px(6.0),
            corner_radius: shell.corner_radius(),
            border_width: shell.hairline(),
            font_size: px(12.0),
            shortcut_font_size: px(11.0),
            section_font_size: px(13.0),
            label_line_height: px(16.0),
            shortcut_line_height: px(15.0),
            section_line_height: px(17.0),
            panel_padding: shell.content_inset(),
            submenu_gap: px(2.0),
            icon_size: px(12.0),
            trigger_icon_size: px(12.0),
            icon_baseline_center: px(4.0),
            separator_thickness: px(1.0),
        }
    }

    pub fn trigger_height(mut self, height: Pixels) -> Self {
        self.trigger_height = height;
        self
    }

    pub fn horizontal_padding(mut self, padding: Pixels) -> Self {
        self.horizontal_padding = padding;
        self
    }

    /// Sets the checkmark column width, the icon column width, and the gap between them.
    ///
    /// Each panel reserves a column only when one of its entries uses it.
    pub fn leading_columns(
        mut self,
        state_width: Pixels,
        icon_width: Pixels,
        column_gap: Pixels,
    ) -> Self {
        self.state_column_width = state_width.max(px(0.0));
        self.icon_column_width = icon_width.max(px(0.0));
        self.column_gap = column_gap.max(px(0.0));
        self
    }

    pub fn gap(mut self, gap: Pixels) -> Self {
        self.gap = gap;
        self
    }

    pub fn trigger_corner_radius(mut self, radius: Pixels) -> Self {
        self.trigger_corner_radius = radius;
        self
    }

    pub fn font_sizes(mut self, label: Pixels, shortcut: Pixels) -> Self {
        self.font_size = label;
        self.shortcut_font_size = shortcut;
        self
    }

    pub fn section_font_size(mut self, size: Pixels) -> Self {
        self.section_font_size = size;
        self
    }

    pub fn submenu_gap(mut self, gap: Pixels) -> Self {
        self.submenu_gap = gap;
        self
    }

    pub fn decoration_metrics(mut self, icon_size: Pixels, separator_thickness: Pixels) -> Self {
        self.icon_size = icon_size;
        self.separator_thickness = separator_thickness;
        self
    }

    pub fn trigger_icon_size(mut self, size: Pixels) -> Self {
        self.trigger_icon_size = size.max(px(0.0));
        self
    }

    /// Sets each text role's line box and the cap-height alignment for row and leading icons.
    /// Trailing disclosures use the trigger's geometric center instead.
    pub fn text_geometry(
        mut self,
        label_line_height: Pixels,
        shortcut_line_height: Pixels,
        section_line_height: Pixels,
        baseline_center: Pixels,
    ) -> Self {
        self.label_line_height = label_line_height;
        self.shortcut_line_height = shortcut_line_height;
        self.section_line_height = section_line_height;
        self.icon_baseline_center = baseline_center;
        self
    }

    fn leading_column_metrics(self) -> LeadingColumnMetrics {
        LeadingColumnMetrics {
            state_width: self.state_column_width,
            icon_width: self.icon_column_width,
            column_gap: self.column_gap,
        }
    }

    fn scaled(self, spacing_scale: f32) -> Self {
        let width_scale = crate::appearance::normalized_scale(spacing_scale).max(1.0);
        Self {
            panel_width: self.panel_width * width_scale,
            row_height: crate::appearance::scale_line_box(
                self.row_height,
                self.label_line_height.max(self.shortcut_line_height),
                spacing_scale,
            ),
            section_height: crate::appearance::scale_line_box(
                self.section_height,
                self.section_line_height,
                spacing_scale,
            ),
            separator_height: crate::appearance::scale_metric(self.separator_height, spacing_scale),
            trigger_height: crate::appearance::scale_line_box(
                self.trigger_height,
                self.label_line_height,
                spacing_scale,
            ),
            horizontal_padding: crate::appearance::scale_metric(
                self.horizontal_padding,
                spacing_scale,
            ),
            state_column_width: crate::appearance::scale_metric(
                self.state_column_width,
                spacing_scale,
            )
            .max(self.icon_size),
            icon_column_width: crate::appearance::scale_metric(
                self.icon_column_width,
                spacing_scale,
            )
            .max(self.icon_size),
            column_gap: crate::appearance::scale_metric(self.column_gap, spacing_scale),
            gap: crate::appearance::scale_metric(self.gap, spacing_scale),
            submenu_gap: crate::appearance::scale_metric(self.submenu_gap, spacing_scale),
            ..self
        }
    }
}

/// Complete metric catalog for menu densities.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MenuSizes {
    small: MenuMetrics,
    regular: MenuMetrics,
    wide: MenuMetrics,
}

impl MenuSizes {
    /// Creates the complete three-width menu metric catalog.
    pub fn new(small: MenuMetrics, regular: MenuMetrics, wide: MenuMetrics) -> Self {
        Self {
            small,
            regular,
            wide,
        }
    }

    fn resolve(self, size: MenuSize) -> MenuMetrics {
        match size {
            MenuSize::Small => self.small,
            MenuSize::Regular => self.regular,
            MenuSize::Wide => self.wide,
        }
    }

    fn scaled(self, spacing_scale: f32) -> Self {
        Self {
            small: self.small.scaled(spacing_scale),
            regular: self.regular.scaled(spacing_scale),
            wide: self.wide.scaled(spacing_scale),
        }
    }
}

/// Application-owned menu colors and bounded metrics.
///
/// Panel material, edge, separator, corners, and elevation come from the shared floating surface,
/// so every anchored popup in the window reads as one family.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MenuTheme {
    paint: MenuPaint,
    sizes: MenuSizes,
}

impl MenuTheme {
    pub fn new(paint: MenuPaint, sizes: MenuSizes) -> Self {
        Self { paint, sizes }
    }

    pub(crate) fn scaled_spacing(self, spacing_scale: f32) -> Self {
        Self {
            sizes: self.sizes.scaled(spacing_scale),
            ..self
        }
    }

    fn resolve(self, size: MenuSize, shell: FloatingShell) -> MenuStyle {
        let mut metrics = self.sizes.resolve(size);
        metrics.corner_radius = shell.corner_radius();
        metrics.panel_padding = shell.content_inset();
        metrics.border_width = shell.hairline();
        MenuStyle {
            paint: self.paint,
            metrics,
            shell,
        }
    }
}

impl Global for MenuTheme {}

fn menu_trigger_paint(cx: &App) -> MenuPaint {
    crate::floating_surface::hosted_menu_theme(cx)
        .unwrap_or_else(|| {
            crate::control_theme_catalog(cx).map_or_else(|| cx.global::<MenuTheme>(), |c| &c.menu)
        })
        .paint
}

fn trigger_edges(paint: MenuPaint, enabled: bool, focused: bool) -> (Rgba, Option<Rgba>) {
    (
        paint.trigger_border,
        (enabled && focused && paint.focus_border.a > 0.0).then_some(paint.focus_border),
    )
}

fn menu_style(size: MenuSize, cx: &App) -> MenuStyle {
    crate::control_theme_catalog(cx)
        .map_or_else(|| cx.global::<MenuTheme>(), |catalog| &catalog.menu)
        .resolve(size, crate::floating_surface::shell(MENU_ROLE, cx))
}

fn menu_icon_offset(style: MenuStyle, window: &Window, cx: &App) -> Pixels {
    crate::icon::text_alignment_offset(
        crate::control_typography(cx).regular(),
        style.metrics.font_size,
        style.metrics.label_line_height,
        style.metrics.icon_baseline_center,
        window,
    )
}

fn menu_shortcut_font(typography: &crate::ControlTypography) -> &Font {
    typography.shortcut()
}

#[derive(Clone, Copy)]
struct MenuStyle {
    paint: MenuPaint,
    metrics: MenuMetrics,
    shell: FloatingShell,
}

type RowIconBuilder = Rc<dyn Fn(Rgba, Pixels) -> AnyElement>;
type TriggerIconBuilder = Rc<dyn Fn(Rgba) -> AnyElement>;
type InternalActivation = Rc<dyn Fn(MenuActivationSource, &mut Window, &mut App)>;
type PickerChangeHandler<T> = Rc<dyn Fn(&PickerChange<T>, &mut Window, &mut App)>;
type MenuLifecycleHandler = Rc<dyn Fn(&MenuLifecycleEvent, &mut App)>;
type ContextOpenHandler = Rc<dyn Fn(&ContextMenuOpenRequest, &mut Window, &mut App) -> bool>;
type TargetPressHandler = Rc<dyn Fn(&mut Window, &mut App)>;

/// One semantic entry in a menu tree.
#[derive(Clone)]
pub struct MenuEntry<A> {
    kind: MenuEntryKind<A>,
}

#[derive(Clone)]
enum MenuEntryKind<A> {
    Item(MenuItem<A>),
    Separator,
    Section {
        label: Option<SharedString>,
        entries: Vec<MenuEntry<A>>,
    },
    Submenu {
        item: MenuItem<()>,
        entries: Vec<MenuEntry<A>>,
    },
}

#[derive(Clone)]
struct MenuItem<A> {
    label: SharedString,
    action: A,
    disabled: bool,
    destructive: bool,
    shortcut: Option<SharedString>,
    icon: Option<RowIconBuilder>,
    mark: EntryMark,
    debug_selector: Option<String>,
    extra: RowExtra,
}

/// What a row says beyond its label.
#[derive(Clone, Debug, Default)]
struct RowExtra {
    /// Trailing secondary text, such as a status. Unlike a shortcut it names no keystroke.
    detail: Option<SharedString>,
    /// The full sentence, published as the row's accessibility description and shown as its
    /// tooltip.
    description: Option<SharedString>,
    /// The row can be reached and read but never activates.
    informational: bool,
    /// The label truncates before the detail, so the detail always reads whole.
    label_yields: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum EntryMark {
    #[default]
    None,
    Checkbox(bool),
    Radio {
        selected: bool,
        index: usize,
    },
}

impl<A> MenuEntry<A> {
    /// Creates an ordinary action entry. The label is its logical accessibility name.
    pub fn action(label: impl Into<SharedString>, action: A) -> Self {
        Self::item(label.into(), action, EntryMark::None)
    }

    pub fn checkbox(label: impl Into<SharedString>, checked: bool, action: A) -> Self {
        Self::item(label.into(), action, EntryMark::Checkbox(checked))
    }

    fn item(label: SharedString, action: A, mark: EntryMark) -> Self {
        Self {
            kind: MenuEntryKind::Item(MenuItem {
                label,
                action,
                disabled: false,
                destructive: false,
                shortcut: None,
                icon: None,
                mark,
                debug_selector: None,
                extra: RowExtra::default(),
            }),
        }
    }

    pub fn separator() -> Self {
        Self {
            kind: MenuEntryKind::Separator,
        }
    }

    /// Creates a labeled section group rendered in the current panel.
    pub fn section(label: impl Into<SharedString>, entries: Vec<Self>) -> Self {
        Self {
            kind: MenuEntryKind::Section {
                label: Some(label.into()),
                entries,
            },
        }
    }

    /// Creates an unlabeled semantic section group rendered in the current panel.
    pub fn group(entries: Vec<Self>) -> Self {
        Self {
            kind: MenuEntryKind::Section {
                label: None,
                entries,
            },
        }
    }

    /// Creates a submenu entry.
    pub fn submenu(label: impl Into<SharedString>, entries: Vec<Self>) -> Self {
        Self {
            kind: MenuEntryKind::Submenu {
                item: MenuItem {
                    label: label.into(),
                    action: (),
                    disabled: false,
                    destructive: false,
                    shortcut: None,
                    icon: None,
                    mark: EntryMark::None,
                    debug_selector: None,
                    extra: RowExtra::default(),
                },
                entries,
            },
        }
    }

    /// Controls whether an action or submenu can be reached or activated.
    pub fn disabled(mut self, disabled: bool) -> Self {
        match &mut self.kind {
            MenuEntryKind::Item(item) => item.disabled = disabled,
            MenuEntryKind::Submenu { item, .. } => item.disabled = disabled,
            MenuEntryKind::Separator | MenuEntryKind::Section { .. } => {}
        }
        self
    }

    /// Marks an action or submenu as destructive.
    pub fn destructive(mut self, destructive: bool) -> Self {
        match &mut self.kind {
            MenuEntryKind::Item(item) => item.destructive = destructive,
            MenuEntryKind::Submenu { item, .. } => item.destructive = destructive,
            MenuEntryKind::Separator | MenuEntryKind::Section { .. } => {}
        }
        self
    }

    /// Adds a display-only shortcut hint.
    pub fn shortcut(mut self, shortcut: impl Into<SharedString>) -> Self {
        match &mut self.kind {
            MenuEntryKind::Item(item) => item.shortcut = Some(shortcut.into()),
            MenuEntryKind::Submenu { item, .. } => item.shortcut = Some(shortcut.into()),
            MenuEntryKind::Separator | MenuEntryKind::Section { .. } => {}
        }
        self
    }

    /// Adds a leading icon built with the resolved row foreground color and live glyph size.
    ///
    /// The icon sits after any checkbox or radio mark. Every row in the panel reserves the icon
    /// column when one entry has an icon.
    pub fn icon(mut self, build: impl Fn(Rgba, Pixels) -> AnyElement + 'static) -> Self {
        match &mut self.kind {
            MenuEntryKind::Item(item) => item.icon = Some(Rc::new(build)),
            MenuEntryKind::Submenu { item, .. } => item.icon = Some(Rc::new(build)),
            MenuEntryKind::Separator | MenuEntryKind::Section { .. } => {}
        }
        self
    }

    /// Adds a stable selector used by GPUI interaction tests.
    pub fn debug_selector(mut self, selector: impl Into<String>) -> Self {
        match &mut self.kind {
            MenuEntryKind::Item(item) => item.debug_selector = Some(selector.into()),
            MenuEntryKind::Submenu { item, .. } => item.debug_selector = Some(selector.into()),
            MenuEntryKind::Separator | MenuEntryKind::Section { .. } => {}
        }
        self
    }

    fn extra(mut self, change: impl FnOnce(&mut RowExtra)) -> Self {
        match &mut self.kind {
            MenuEntryKind::Item(item) => change(&mut item.extra),
            MenuEntryKind::Submenu { item, .. } => change(&mut item.extra),
            MenuEntryKind::Separator | MenuEntryKind::Section { .. } => {}
        }
        self
    }

    /// Adds trailing secondary text, such as a status or the consequence of choosing the row.
    /// Unlike [`Self::shortcut`], it names no keystroke.
    pub fn detail(self, detail: impl Into<SharedString>) -> Self {
        self.extra(|extra| extra.detail = Some(detail.into()))
    }

    /// Adds the row's full sentence: its accessibility description and its tooltip.
    pub fn description(self, description: impl Into<SharedString>) -> Self {
        self.extra(|extra| extra.description = Some(description.into()))
    }

    /// Shows an action entry as readable information: keyboard and assistive technology reach
    /// it, its text keeps a readable color, and choosing it does nothing. It keeps its menu and
    /// submenu available, unlike a disabled entry.
    pub fn informational(self) -> Self {
        self.extra(|extra| extra.informational = true)
    }

    /// Truncates a long label before the detail, for a row whose detail is what choosing it
    /// does. Pair it with [`Self::description`], which keeps the whole label readable.
    pub fn label_yields(self) -> Self {
        self.extra(|extra| extra.label_yields = true)
    }
}

/// A button-triggered action menu.
#[derive(IntoElement)]
pub struct Menu<A: Clone + 'static> {
    core: MenuControl<A>,
    label: SharedString,
    leading_icon: Option<TriggerIconBuilder>,
    icon_trigger: bool,
    button: Option<(ButtonVariant, ButtonSize, ButtonShape)>,
    contextual_style: Option<(ButtonVariantStyle, Rgba)>,
    tooltip: Option<crate::Tooltip>,
}

impl<A: Clone + 'static> Menu<A> {
    /// Creates a regular menu. The trigger label is its logical accessibility name.
    pub fn new(
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        entries: Vec<MenuEntry<A>>,
    ) -> Self {
        let label = label.into();
        Self {
            core: MenuControl::new(id.into(), label.clone(), entries, TriggerKind::Menu),
            label,
            leading_icon: None,
            icon_trigger: false,
            button: None,
            contextual_style: None,
            tooltip: None,
        }
    }

    pub fn leading_icon(mut self, build: impl Fn(Rgba) -> AnyElement + 'static) -> Self {
        self.leading_icon = Some(Rc::new(build));
        self
    }

    /// Paints the trigger as a button of `variant`, `size`, and `shape` that ends in the
    /// disclosure, for a menu that stands in for a [`ComboButton`] with no primary command.
    pub fn button_trigger(
        mut self,
        variant: ButtonVariant,
        size: ButtonSize,
        shape: ButtonShape,
    ) -> Self {
        self.button = Some((variant, size, shape));
        self
    }

    /// Supplies complete paints for a button trigger, resolved for a contextual meaning such as
    /// a warning. See [`crate::Button::contextual_style`].
    pub fn contextual_style(mut self, style: ButtonVariantStyle, focus_border: Rgba) -> Self {
        self.contextual_style = Some((style, focus_border));
        self
    }

    /// Supplies guidance or status separately from the trigger's name.
    pub fn accessibility_description(mut self, description: impl Into<SharedString>) -> Self {
        self.core.accessibility_description = Some(description.into());
        self
    }

    pub fn tooltip(mut self, tooltip: crate::Tooltip) -> Self {
        self.tooltip = Some(tooltip);
        self
    }

    /// Widens the panel past its size's width so every row shows its label, detail and shortcut
    /// in full. The window still bounds the panel. While open it grows when a row's text grows
    /// and never shrinks; it fits its rows again when it next opens.
    pub fn fit_rows(mut self) -> Self {
        self.core.fit_rows = true;
        self
    }

    /// Uses a compact icon-only trigger while retaining the label as its logical name.
    pub fn icon_trigger(mut self, build: impl Fn(Rgba) -> AnyElement + 'static) -> Self {
        self.leading_icon = Some(Rc::new(build));
        self.icon_trigger = true;
        self.core.icon_trigger = true;
        self
    }

    control_builders!(A, MenuActivation<A>, on_activate);
}

impl<A: Clone + 'static> RenderOnce for Menu<A> {
    fn render(mut self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let style = menu_style(self.core.size, cx);
        let enabled = self.core.is_enabled();
        let contextual_style = self.contextual_style;
        let button = self.button.map(|(variant, size, shape)| {
            let style = resolve_button_style(variant, size, shape, cx);
            match contextual_style {
                Some((paints, focus_border)) => style.contextual(paints, focus_border),
                None => style,
            }
        });
        let (foreground, disclosure_foreground) = match button {
            Some(button) => {
                let paint = if enabled {
                    button.normal
                } else {
                    button.disabled
                };
                (paint.icon_color(), paint.icon_color())
            }
            None => trigger_foregrounds(menu_trigger_paint(cx), enabled),
        };
        self.core.button_segment = button.map(|button| (button, ButtonTrigger::Whole));
        let gap = button.map_or(style.metrics.gap, |button| button.gap);
        let icon_offset = menu_icon_offset(style, window, cx);
        let disclosure_selector = self
            .core
            .debug_selector
            .as_ref()
            .map(|selector| format!("{selector}-disclosure"))
            .unwrap_or_else(|| format!("{}-disclosure", self.core.accessibility_name));
        let icon_trigger = self.icon_trigger;
        let fill_parent_width = self.core.fill_parent_width;
        let content = div()
            .flex()
            .items_center()
            .when(fill_parent_width, |content| content.flex_1().min_w_0())
            .gap(gap)
            .when_some(self.leading_icon, |content, icon| {
                content.child(
                    div()
                        .relative()
                        .when(!icon_trigger, |icon| icon.top(icon_offset))
                        .child(icon(foreground)),
                )
            })
            .when(!self.icon_trigger, |content| {
                content.child(self.label).child(
                    div()
                        .debug_selector(move || disclosure_selector)
                        .ml_auto()
                        .child(Icon::new(
                            IconName::ChevronDown,
                            style.metrics.trigger_icon_size,
                            disclosure_foreground,
                        )),
                )
            })
            .into_any_element();
        let enabled = self.core.is_enabled();
        let tooltip = self.tooltip;
        let trigger = self.core.render(content, window, cx);
        match tooltip {
            Some(tooltip) => tooltip
                .attach(trigger, crate::TooltipTargetVisibility::Visible)
                .disabled(!enabled)
                .into_any_element(),
            None => trigger.into_any_element(),
        }
    }
}

/// What a context menu's content is to assistive technology.
///
/// A context menu with a target publishes its content as one node. That node takes the keyboard
/// trigger's focus, answers a press, and opens the menu on an assistive technology request.
pub struct ContextMenuTarget {
    role: accesskit::Role,
    label: SharedString,
    description: Option<SharedString>,
    selected: Option<bool>,
    expanded: Option<bool>,
    level: Option<usize>,
    set_position: Option<(usize, usize)>,
    disabled: bool,
    on_press: Option<TargetPressHandler>,
}

impl ContextMenuTarget {
    pub fn new(role: accesskit::Role, label: impl Into<SharedString>) -> Self {
        Self {
            role,
            label: label.into(),
            description: None,
            selected: None,
            expanded: None,
            level: None,
            set_position: None,
            disabled: false,
            on_press: None,
        }
    }

    pub fn description(mut self, description: impl Into<SharedString>) -> Self {
        self.description = Some(description.into());
        self
    }

    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = Some(selected);
        self
    }

    /// Publishes whether a tree item's children are shown.
    pub fn expanded(mut self, expanded: bool) -> Self {
        self.expanded = Some(expanded);
        self
    }

    /// Publishes a tree item's depth, starting at 1.
    pub fn level(mut self, level: usize) -> Self {
        self.level = Some(level);
        self
    }

    /// Publishes the content's 1-based position among `size` siblings.
    pub fn set_position(mut self, position: usize, size: usize) -> Self {
        self.set_position = Some((position, size));
        self
    }

    /// Publishes the content as unavailable and withholds its press and menu actions.
    ///
    /// The caller disables the content's own pointer and keyboard paths to match.
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Runs the same operation as a primary press on the content.
    pub fn on_press(mut self, handler: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_press = Some(Rc::new(handler));
        self
    }
}

/// A secondary-click menu attached to arbitrary trigger content.
#[derive(IntoElement)]
pub struct ContextMenu<T: IntoElement + 'static, A: Clone + 'static> {
    core: MenuControl<A>,
    child: T,
}

impl<T: IntoElement + 'static, A: Clone + 'static> ContextMenu<T, A> {
    /// Creates a context menu with a mandatory logical accessibility name for its trigger.
    pub fn new(
        id: impl Into<ElementId>,
        accessibility_name: impl Into<SharedString>,
        child: T,
        entries: Vec<MenuEntry<A>>,
    ) -> Self {
        Self {
            core: MenuControl::new(
                id.into(),
                accessibility_name.into(),
                entries,
                TriggerKind::Context,
            ),
            child,
        }
    }

    control_builders!(A, MenuActivation<A>, on_activate);

    /// Handles a proposed context opening before menu state or focus changes.
    ///
    /// Returning `false` rejects the request and leaves the gesture available to the underlay.
    pub fn on_open_request(
        mut self,
        handler: impl Fn(&ContextMenuOpenRequest, &mut Window, &mut App) -> bool + 'static,
    ) -> Self {
        self.core.on_context_open = Some(Rc::new(handler));
        self
    }

    /// Enables Shift+F10 and the Menu key while the supplied trigger focus is active.
    ///
    /// The caller owns navigation to this focus handle. Opening uses the same request gate,
    /// menu entries, and lifecycle as a secondary click; dismissal restores displaced focus.
    /// An assistive technology opening moves focus here first, so dismissal returns to the target.
    pub fn keyboard_trigger(mut self, focus: &FocusHandle) -> Self {
        self.core.context_focus = Some(focus.clone());
        self
    }

    /// Publishes the content as the supplied target instead of leaving it to the content.
    pub fn target(mut self, target: ContextMenuTarget) -> Self {
        self.core.context_target = Some(target);
        self
    }

    /// Makes the context-menu decorator fill the width allocated by its parent.
    ///
    /// Use this for children such as editors whose percentage width requires a definite
    /// containing block. Intrinsically sized context-menu targets retain their natural width by
    /// default.
    pub fn fill_parent_width(mut self) -> Self {
        self.core.fill_parent_width = true;
        self
    }

    /// Makes the context-menu decorator fill the height allocated by its parent.
    ///
    /// Use this for children whose percentage height requires a definite containing block, such
    /// as an item filling a strip's height.
    pub fn fill_parent_height(mut self) -> Self {
        self.core.fill_parent_height = true;
        self
    }

    /// Leaves pointer cursor selection to the decorated content and its ancestors.
    ///
    /// Context-menu triggers request the default cursor unless this is enabled.
    pub fn preserve_trigger_cursor(mut self) -> Self {
        self.core.preserve_trigger_cursor = true;
        self
    }
}

impl<T: IntoElement + 'static, A: Clone + 'static> RenderOnce for ContextMenu<T, A> {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        self.core.render(self.child.into_any_element(), window, cx)
    }
}

/// One typed option in a [`Picker`].
pub struct PickerOption<T> {
    value: T,
    label: SharedString,
    disabled: bool,
    icon: Option<RowIconBuilder>,
    debug_selector: Option<String>,
}

impl<T> PickerOption<T> {
    /// Creates an enabled option. Its label is also its logical accessibility name.
    pub fn new(value: T, label: impl Into<SharedString>) -> Self {
        Self {
            value,
            label: label.into(),
            disabled: false,
            icon: None,
            debug_selector: None,
        }
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Adds a leading icon built with the resolved row foreground color and live glyph size.
    ///
    /// The icon occupies a separate column beside the selected option mark.
    pub fn icon(mut self, build: impl Fn(Rgba, Pixels) -> AnyElement + 'static) -> Self {
        self.icon = Some(Rc::new(build));
        self
    }

    pub fn debug_selector(mut self, selector: impl Into<String>) -> Self {
        self.debug_selector = Some(selector.into());
        self
    }
}

/// Error returned when a picker cannot represent exactly one current option.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PickerBuildError {
    /// A picker requires at least one option.
    EmptyOptions,
}

impl fmt::Display for PickerBuildError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyOptions => formatter.write_str("a Picker requires at least one option"),
        }
    }
}

impl std::error::Error for PickerBuildError {}

/// A button-triggered single-value picker with typed current value and options.
#[derive(IntoElement)]
pub struct Picker<T: Clone + PartialEq + 'static> {
    core: MenuControl<T>,
    selected_label: SharedString,
    leading_icon: Option<TriggerIconBuilder>,
    on_change: Option<PickerChangeHandler<T>>,
}

impl<T: Clone + PartialEq + 'static> Picker<T> {
    /// Creates a picker that represents exactly one option as current.
    ///
    /// The first option matching `current` is selected. If none matches, the first option is the
    /// bounded fallback so malformed caller state never produces a multi-selected picker.
    ///
    /// # Errors
    ///
    /// Returns [`PickerBuildError::EmptyOptions`] when no option is supplied.
    pub fn new(
        id: impl Into<ElementId>,
        accessibility_name: impl Into<SharedString>,
        current: T,
        options: Vec<PickerOption<T>>,
    ) -> Result<Self, PickerBuildError> {
        if options.is_empty() {
            return Err(PickerBuildError::EmptyOptions);
        }
        let selected = options
            .iter()
            .position(|option| option.value == current)
            .or_else(|| (!options.is_empty()).then_some(0));
        let selected_label = selected
            .and_then(|index| options.get(index))
            .map_or_else(SharedString::default, |option| option.label.clone());
        let entries = options
            .into_iter()
            .enumerate()
            .map(|(index, option)| {
                let mut entry = MenuEntry::item(
                    option.label,
                    option.value,
                    EntryMark::Radio {
                        selected: selected == Some(index),
                        index,
                    },
                )
                .disabled(option.disabled);
                if let Some(icon) = option.icon {
                    entry = entry.icon(move |color, size| icon(color, size));
                }
                if let Some(selector) = option.debug_selector {
                    entry = entry.debug_selector(selector);
                }
                entry
            })
            .collect();
        Ok(Self {
            core: MenuControl::new(
                id.into(),
                accessibility_name.into(),
                entries,
                TriggerKind::Picker,
            ),
            selected_label,
            leading_icon: None,
            on_change: None,
        })
    }

    pub fn leading_icon(mut self, build: impl Fn(Rgba) -> AnyElement + 'static) -> Self {
        self.leading_icon = Some(Rc::new(build));
        self
    }

    /// Handles a typed value change.
    pub fn on_change(
        mut self,
        handler: impl Fn(&PickerChange<T>, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_change = Some(Rc::new(handler));
        self
    }

    lifecycle_builders!();
}

impl<T: Clone + PartialEq + 'static> RenderOnce for Picker<T> {
    fn render(mut self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let on_change = self.on_change.take();
        self.core.on_activate = on_change.map(|handler| {
            Rc::new(
                move |activation: &MenuActivation<T>, window: &mut Window, cx: &mut App| {
                    handler(
                        &PickerChange {
                            value: activation.action().clone(),
                            source: activation.source(),
                        },
                        window,
                        cx,
                    );
                },
            ) as Rc<dyn Fn(&MenuActivation<T>, &mut Window, &mut App)>
        });
        self.core.accessibility_value = Some(self.selected_label.clone());
        let style = menu_style(self.core.size, cx);
        let enabled = self.core.is_enabled();
        let (foreground, disclosure_foreground) =
            trigger_foregrounds(menu_trigger_paint(cx), enabled);
        let icon_offset = menu_icon_offset(style, window, cx);
        let disclosure_selector = self
            .core
            .debug_selector
            .as_ref()
            .map(|selector| format!("{selector}-disclosure"))
            .unwrap_or_else(|| format!("{}-disclosure", self.core.accessibility_name));
        let content = div()
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap(style.metrics.gap)
            .when_some(self.leading_icon, |content, icon| {
                content.child(div().relative().top(icon_offset).child(icon(foreground)))
            })
            .child(div().flex_grow(1.0).child(self.selected_label))
            .child(
                div()
                    .debug_selector(move || disclosure_selector)
                    .child(Icon::new(
                        IconName::ChevronDown,
                        style.metrics.trigger_icon_size,
                        disclosure_foreground,
                    )),
            )
            .into_any_element();
        self.core.render(content, window, cx)
    }
}

/// A button whose trailing segment opens a menu of related commands, as AppKit's combo button.
///
/// The leading segment performs the primary command. The menu segment appears only while the menu
/// has entries; without them the control is an ordinary button.
#[derive(IntoElement)]
pub struct ComboButton<A: Clone + 'static> {
    id: ElementId,
    button: Button,
    menu: MenuControl<A>,
    focus_handle: Option<FocusHandle>,
    focus_selector: String,
    variant: ButtonVariant,
    size: ButtonSize,
    shape: ButtonShape,
    contextual_style: Option<(ButtonVariantStyle, Rgba)>,
    menu_indicator: Option<Box<dyn FnOnce(Rgba) -> AnyElement>>,
    primary_opens_menu: bool,
}

impl<A: Clone + 'static> ComboButton<A> {
    /// Creates a combo button. The label names the primary command and, with "Options", the menu.
    pub fn new(
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        entries: Vec<MenuEntry<A>>,
    ) -> Self {
        let id = id.into();
        let label = label.into();
        let menu_id = ElementId::NamedChild(std::sync::Arc::new(id.clone()), "menu".into());
        Self {
            menu: MenuControl::new(
                menu_id,
                format!("{label} Options").into(),
                entries,
                TriggerKind::Menu,
            ),
            focus_selector: format!("{label}-keyboard-focus"),
            button: Button::new(id.clone(), label),
            id,
            focus_handle: None,
            variant: ButtonVariant::default(),
            size: ButtonSize::default(),
            shape: ButtonShape::default(),
            contextual_style: None,
            menu_indicator: None,
            primary_opens_menu: false,
        }
    }

    /// Makes the primary segment open the menu instead of performing a command, while the
    /// control keeps both segments, its divider and its menu. A control whose primary command
    /// is unavailable for a while, such as one showing progress, keeps its shape this way.
    pub fn primary_opens_menu(mut self, opens: bool) -> Self {
        self.primary_opens_menu = opens;
        self
    }

    pub fn variant(mut self, variant: ButtonVariant) -> Self {
        self.variant = variant;
        self.button = self.button.variant(variant);
        self
    }

    /// Supplies complete paints for both segments, resolved for a contextual meaning such as a
    /// warning. See [`Button::contextual_style`].
    pub fn contextual_style(mut self, style: ButtonVariantStyle, focus_border: Rgba) -> Self {
        self.contextual_style = Some((style, focus_border));
        self.button = self.button.contextual_style(style, focus_border);
        self
    }

    /// Adds leading noninteractive content to the primary segment, rendered with its foreground.
    pub fn leading(mut self, build: impl FnOnce(Rgba) -> AnyElement + 'static) -> Self {
        self.button = self.button.leading(build);
        self
    }

    pub fn tooltip(mut self, tooltip: crate::Tooltip) -> Self {
        self.button = self.button.tooltip(tooltip);
        self
    }

    /// Names the menu segment for assistive technology instead of "{label} Options".
    pub fn menu_label(mut self, label: impl Into<SharedString>) -> Self {
        self.menu.accessibility_name = label.into();
        self
    }

    pub fn menu_size(mut self, size: MenuSize) -> Self {
        self.menu.size = size;
        self
    }

    /// Widens the menu past its size's width so every row shows its label, detail and shortcut
    /// in full. The window still bounds the menu. See [`Menu::fit_rows`].
    pub fn fit_menu_rows(mut self) -> Self {
        self.menu.fit_rows = true;
        self
    }

    /// Marks the menu segment with noninteractive content at the disclosure's trailing top
    /// corner, rendered with the segment's icon color, for a menu that holds more to act on.
    pub fn menu_indicator(mut self, build: impl FnOnce(Rgba) -> AnyElement + 'static) -> Self {
        self.menu_indicator = Some(Box::new(build));
        self
    }

    /// Handles the menu's exact open and closed lifecycle transitions.
    pub fn on_menu_lifecycle(
        mut self,
        handler: impl Fn(&MenuLifecycleEvent, &mut App) + 'static,
    ) -> Self {
        self.menu.on_lifecycle = Some(Rc::new(handler));
        self
    }

    pub fn size(mut self, size: ButtonSize) -> Self {
        self.size = size;
        self.button = self.button.size(size);
        self
    }

    pub fn shape(mut self, shape: ButtonShape) -> Self {
        self.shape = shape;
        self.button = self.button.shape(shape);
        self
    }

    /// Controls whether the primary command can activate. The menu stays available.
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.button = self.button.disabled(disabled);
        self
    }

    pub fn shortcut(mut self, shortcut: impl Into<SharedString>) -> Self {
        self.button = self.button.shortcut(shortcut);
        self
    }

    /// Explains the primary command to assistive technology.
    pub fn accessibility_description(mut self, description: impl Into<SharedString>) -> Self {
        self.button = self.button.accessibility_description(description);
        self
    }

    pub fn menu_disabled(mut self, disabled: bool) -> Self {
        self.menu.disabled = disabled;
        self
    }

    /// Tracks the primary segment's keyboard focus with `focus_handle`, which the owner retains
    /// across frames, so the owner can tell when the segment holds focus.
    pub(crate) fn focus_handle(mut self, focus_handle: FocusHandle) -> Self {
        self.focus_handle = Some(focus_handle);
        self
    }

    pub fn tab_stop(mut self, tab_stop: bool) -> Self {
        self.button = self.button.tab_stop(tab_stop);
        self
    }

    pub fn placement(mut self, placement: MenuPlacementConfig) -> Self {
        self.menu.placement = placement;
        self
    }

    /// Adds stable selectors used by GPUI interaction tests: `selector` names the primary
    /// segment and `{selector}-menu` names the menu segment.
    pub fn debug_selector(mut self, selector: impl Into<String>) -> Self {
        let selector = selector.into();
        self.menu.debug_selector = Some(format!("{selector}-menu"));
        self.focus_selector = format!("{selector}-keyboard-focus");
        self.button = self.button.debug_selector(selector);
        self
    }

    /// Handles the primary command.
    pub fn on_activate(
        mut self,
        handler: impl Fn(&ButtonActivation, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.button = self.button.on_activate(handler);
        self
    }

    /// Handles a typed menu selection.
    pub fn on_menu_activate(
        mut self,
        handler: impl Fn(&MenuActivation<A>, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.menu.on_activate = Some(Rc::new(handler));
        self
    }
}

impl<A: Clone + 'static> RenderOnce for ComboButton<A> {
    fn render(mut self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        if self.menu.entries.is_empty() {
            return match self.focus_handle {
                Some(focus_handle) => self.button.focus_handle(focus_handle),
                None => self.button,
            }
            .into_any_element();
        }
        let mut style = resolve_button_style(self.variant, self.size, self.shape, cx);
        if let Some((paints, focus_border)) = self.contextual_style {
            style = style.contextual(paints, focus_border);
        }
        let paint = if self.menu.is_enabled() {
            style.normal
        } else {
            style.disabled
        };
        let icon_size = menu_style(self.menu.size, cx).metrics.trigger_icon_size;
        let content = div()
            .relative()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .absolute()
                    .left_0()
                    .top_0()
                    .bottom_0()
                    .flex()
                    .items_center()
                    .child(
                        div()
                            .debug_selector(|| "combo-button-divider".to_owned())
                            .h(style.height / 2.0)
                            .w(style.border_width.max(px(1.0)))
                            .bg(Rgba {
                                a: paint.foreground().a * 0.35,
                                ..paint.foreground()
                            }),
                    ),
            )
            .child(
                div()
                    .relative()
                    .child(Icon::new(
                        IconName::ChevronDown,
                        icon_size,
                        paint.icon_color(),
                    ))
                    .when_some(self.menu_indicator, |disclosure, build| {
                        disclosure.child(
                            div()
                                .debug_selector(|| "combo-button-menu-indicator".to_owned())
                                .absolute()
                                .top_0()
                                .right_0()
                                .child(build(paint.icon_color())),
                        )
                    }),
            )
            .into_any_element();
        self.menu.button_segment = Some((style, ButtonTrigger::Segment));
        let focus_handle = self.focus_handle.unwrap_or_else(|| {
            let focus_id =
                ElementId::NamedChild(std::sync::Arc::new(self.id.clone()), "focus".into());
            window
                .use_keyed_state(focus_id, cx, |_, cx| cx.focus_handle())
                .read(cx)
                .clone()
        });
        // A focus ring reaches past its segment's edge. The row paints the primary segment's ring
        // after both segments so the menu segment cannot cover it. The menu segment paints last,
        // so its own ring already lies above the primary segment.
        let ring_target = crate::focus_ring::FocusRingTarget::default();
        let focus_selector = self.focus_selector;
        let ring = focus_handle.is_focused(window).then(|| {
            crate::focus_ring(
                crate::focus_ring::ring_id(&self.id),
                style.focus_border,
                style.corner_radius,
                style.border_width,
            )
            .corner_radii(JoinedEdge::Trailing.corner_radii(style.corner_radius))
            .target(ring_target.clone())
            .debug_selector(focus_selector)
        });
        // The chevron's ink sits about one label gap from each edge of the square menu segment.
        // The primary segment spaces its edges, label, and Shortcut by the same gap, so every
        // space across the control reads alike.
        let button = if self.primary_opens_menu {
            let menu_state = window
                .use_keyed_state(self.menu.id.clone(), cx, MenuState::new)
                .downgrade();
            self.button.on_activate(move |_, window, cx| {
                toggle_menu(&menu_state, None, window, cx);
            })
        } else {
            self.button
        };
        let button = button
            .focus_handle(focus_handle)
            .parent_draws_focus_ring()
            .joined_edge(JoinedEdge::Trailing)
            .even_spacing();
        let menu = self.menu.render(content, window, cx);
        let row = div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .on_children_prepainted(move |bounds, _, _| ring_target.set(bounds.first().copied()))
            .child(button)
            .child(menu);
        crate::Ringed::new(row, ring).into_any_element()
    }
}

macro_rules! lifecycle_builders {
    () => {
        /// Handles exact open and closed lifecycle transitions.
        pub fn on_lifecycle(
            mut self,
            handler: impl Fn(&MenuLifecycleEvent, &mut App) + 'static,
        ) -> Self {
            self.core.on_lifecycle = Some(Rc::new(handler));
            self
        }

        pub fn size(mut self, size: MenuSize) -> Self {
            self.core.size = size;
            self
        }

        pub fn placement(mut self, placement: MenuPlacementConfig) -> Self {
            self.core.placement = placement;
            self
        }

        pub fn disabled(mut self, disabled: bool) -> Self {
            self.core.disabled = disabled;
            self
        }

        pub fn debug_selector(mut self, selector: impl Into<String>) -> Self {
            self.core.debug_selector = Some(selector.into());
            self
        }
    };
}
use lifecycle_builders;

macro_rules! control_builders {
    ($action:ident, $event:ty, $handler:ident) => {
        /// Handles a typed menu selection.
        pub fn $handler(
            mut self,
            handler: impl Fn(&$event, &mut Window, &mut App) + 'static,
        ) -> Self {
            self.core.on_activate = Some(Rc::new(handler));
            self
        }

        lifecycle_builders!();
    };
}
use control_builders;

/// Which button a menu trigger paints as.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ButtonTrigger {
    /// The square menu segment joined to a combo button's primary segment.
    Segment,
    /// A whole button whose label and disclosure open the menu.
    Whole,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TriggerKind {
    Menu,
    Context,
    Picker,
}

impl TriggerKind {
    /// Reports whether a press on this trigger opens or closes its menu.
    fn toggles_with(self, event: &MouseDownEvent, cx: &App) -> bool {
        let pointer = crate::PointerConventions::get(cx);
        match self {
            Self::Context => pointer.secondary(event.button, event.modifiers),
            Self::Menu | Self::Picker => pointer.primary(event.button, event.modifiers),
        }
    }
}

type TypedActivationHandler<A> = Rc<dyn Fn(&MenuActivation<A>, &mut Window, &mut App)>;

struct MenuControl<A> {
    id: ElementId,
    accessibility_name: SharedString,
    entries: Vec<MenuEntry<A>>,
    kind: TriggerKind,
    size: MenuSize,
    placement: MenuPlacementConfig,
    disabled: bool,
    icon_trigger: bool,
    fill_parent_width: bool,
    /// The panel grows past its size's width to fit its widest row, within the window.
    fit_rows: bool,
    fill_parent_height: bool,
    preserve_trigger_cursor: bool,
    debug_selector: Option<String>,
    /// Paints the trigger as a button, or as the menu segment of a combo button, instead of a
    /// menu trigger.
    button_segment: Option<(ButtonStyle, ButtonTrigger)>,
    on_activate: Option<TypedActivationHandler<A>>,
    on_lifecycle: Option<MenuLifecycleHandler>,
    on_context_open: Option<ContextOpenHandler>,
    context_focus: Option<FocusHandle>,
    context_target: Option<ContextMenuTarget>,
    /// The value a Picker trigger publishes to assistive technology.
    accessibility_value: Option<SharedString>,
    /// Guidance or status a trigger publishes separately from its name.
    accessibility_description: Option<SharedString>,
}

impl<A> MenuControl<A> {
    fn new(
        id: ElementId,
        accessibility_name: SharedString,
        entries: Vec<MenuEntry<A>>,
        kind: TriggerKind,
    ) -> Self {
        Self {
            id,
            accessibility_name,
            entries,
            kind,
            size: MenuSize::default(),
            placement: MenuPlacementConfig::default(),
            disabled: false,
            icon_trigger: false,
            fill_parent_width: false,
            fit_rows: false,
            fill_parent_height: false,
            preserve_trigger_cursor: false,
            debug_selector: None,
            button_segment: None,
            on_activate: None,
            on_lifecycle: None,
            on_context_open: None,
            context_focus: None,
            context_target: None,
            accessibility_value: None,
            accessibility_description: None,
        }
    }

    fn is_enabled(&self) -> bool {
        !self.disabled && self.on_activate.is_some() && has_selectable(&self.entries)
    }
}

impl<A: Clone + 'static> MenuControl<A> {
    fn render(self, content: AnyElement, window: &mut Window, cx: &mut App) -> AnyElement {
        let style = menu_style(self.size, cx);
        let font = crate::control_typography(cx).regular().clone();
        let enabled = self.is_enabled();
        let handler = self.on_activate;
        let lifecycle = self.on_lifecycle;
        let context_open = self.on_context_open;
        let key_context_open = context_open.clone();
        let request_open = context_open.clone();
        let context_focus = self.context_focus;
        let request_focus = context_focus.clone();
        let keyboard_context_enabled = context_focus.is_some();
        let entries = convert_entries(self.entries, &move |action: A, mark| {
            let handler = handler.clone();
            Rc::new(move |source, window: &mut Window, cx: &mut App| {
                if let Some(handler) = &handler {
                    let activation = match mark {
                        EntryMark::None => MenuActivation::Action {
                            action: action.clone(),
                            source,
                        },
                        EntryMark::Checkbox(checked) => MenuActivation::Checkbox {
                            action: action.clone(),
                            checked: !checked,
                            source,
                        },
                        EntryMark::Radio { index, .. } => MenuActivation::Radio {
                            action: action.clone(),
                            index,
                            source,
                        },
                    };
                    handler(&activation, window, cx);
                }
            }) as InternalActivation
        });
        let state = window.use_keyed_state(self.id.clone(), cx, MenuState::new);
        let hover = crate::HoverFade::new(
            ElementId::NamedChild(std::sync::Arc::new(self.id.clone()), "hover".into()),
            window,
            cx,
        );
        let mut panel_style = style;
        if self.fit_rows {
            // An open panel grows to fit a row whose text grows, so nothing is cut off, and
            // never shrinks until it closes, so it never pulls away from the pointer.
            let typography = crate::control_typography(cx);
            let fitted = style.metrics.panel_width.max(fitted_width(
                &entries,
                style.metrics,
                &typography,
                window,
            ));
            let held = {
                let state = state.read(cx);
                state.open.then_some(state.style.metrics.panel_width)
            };
            panel_style.metrics.panel_width = held.map_or(fitted, |held| held.max(fitted));
        }
        let closed_reservation = state.update(cx, |state, cx| {
            let should_close = state.open && !enabled;
            state.synchronize(
                entries,
                panel_style,
                self.placement,
                enabled,
                self.kind,
                lifecycle.clone(),
            );
            should_close
                .then(|| state.dismiss(MenuCloseReason::Disabled, true, Some(window), cx))
                .flatten()
        });
        if let Some(reservation) = closed_reservation {
            release_window(reservation, window.window_handle().window_id(), cx);
        }

        let (open, combo_box_overlay_hosted, focus_handle, restore_focus) = {
            let state = state.read(cx);
            (
                state.open,
                state.combo_box_overlay_hosted,
                state.focus_handle.clone(),
                state
                    .restore_focus
                    .as_ref()
                    .and_then(|restore| restore.upgrade()),
            )
        };
        // The open panel takes the trigger's own handle, so while open the trigger counts as
        // focused only when it held focus before opening and will take it back on close.
        let focused = focus_handle.is_focused(window)
            && (!open || restore_focus.is_some_and(|restore| restore == focus_handle));
        let trigger_bounds_state = state.downgrade();
        let trigger_kind = self.kind;
        let trigger_state = state.downgrade();
        let trigger_tracker = canvas(
            move |bounds, window, _| {
                let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
                (bounds, hitbox)
            },
            move |_, (bounds, hitbox), window, cx| {
                let _ =
                    trigger_bounds_state.update(cx, |state, _| state.trigger_bounds = Some(bounds));
                let hitbox = hitbox.clone();
                window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                    if !phase.capture()
                        || !hitbox.is_hovered(window)
                        || !enabled
                        || !trigger_kind.toggles_with(event, cx)
                    {
                        return;
                    }
                    let requesting_open = !trigger_state
                        .read_with(cx, |state, _| state.open)
                        .unwrap_or(false);
                    if trigger_kind == TriggerKind::Context && requesting_open {
                        let request = ContextMenuOpenRequest {
                            position: event.position,
                        };
                        if context_open
                            .as_ref()
                            .is_some_and(|handler| !handler(&request, window, cx))
                        {
                            return;
                        }
                    }
                    window.prevent_default();
                    toggle_menu(
                        &trigger_state,
                        if trigger_kind == TriggerKind::Context {
                            Some(event.position)
                        } else {
                            None
                        },
                        window,
                        cx,
                    );
                    if requesting_open {
                        let _ = trigger_state.update(cx, |state, _| {
                            state.begin_pointer_tracking(event.button);
                        });
                    }
                    cx.stop_propagation();
                });
            },
        )
        .absolute()
        .inset_0();

        let key_state = state.downgrade();
        let request_state = state.downgrade();
        let open_state = state.downgrade();
        let fill_parent_width = self.fill_parent_width;
        let fill_parent_height = self.fill_parent_height;
        let preserve_trigger_cursor = self.preserve_trigger_cursor;
        let debug_selector = self.debug_selector;
        let focus_selector = debug_selector
            .as_ref()
            .map(|selector| format!("{selector}-keyboard-focus"))
            .unwrap_or_else(|| format!("{}-keyboard-focus", self.accessibility_name));
        let accessibility_name = self.accessibility_name;
        let ring_id = crate::focus_ring::ring_id(&self.id);
        let press_state = state.downgrade();
        let mut trigger = div()
            .id(self.id)
            // A context menu's content publishes its own semantics unless it names a target.
            .when_some(self.context_target, |trigger, target| {
                let available = !target.disabled;
                trigger
                    .role(target.role)
                    .aria_label(target.label)
                    .when_some(target.description, |trigger, description| {
                        trigger.aria_description(description)
                    })
                    .when_some(target.selected, |trigger, selected| {
                        trigger.aria_selected(selected)
                    })
                    .when_some(target.expanded, |trigger, expanded| {
                        trigger.aria_expanded(expanded)
                    })
                    .when_some(target.level, |trigger, level| trigger.aria_level(level))
                    .when_some(target.set_position, |trigger, (position, size)| {
                        trigger
                            .aria_position_in_set(position)
                            .aria_size_of_set(size)
                    })
                    .aria_disabled(target.disabled)
                    .when_some(target.on_press.filter(|_| available), |trigger, press| {
                        trigger.on_a11y_action(accesskit::Action::Click, move |_, window, cx| {
                            press(window, cx)
                        })
                    })
                    .when(enabled && available, |trigger| {
                        trigger.on_a11y_action(
                            accesskit::Action::ShowContextMenu,
                            move |_, window, cx| {
                                open_context_menu_below_trigger(
                                    &request_state,
                                    request_open.as_ref(),
                                    request_focus.as_ref(),
                                    window,
                                    cx,
                                );
                            },
                        )
                    })
            })
            .when(self.kind != TriggerKind::Context, |trigger| {
                trigger
                    .role(if self.kind == TriggerKind::Picker {
                        accesskit::Role::ComboBox
                    } else {
                        accesskit::Role::Button
                    })
                    .aria_label(accessibility_name.clone())
                    .when_some(self.accessibility_value, |trigger, value| {
                        trigger.aria_value(value)
                    })
                    .when_some(self.accessibility_description, |trigger, description| {
                        trigger.aria_description(description)
                    })
                    .aria_expanded(open)
                    .aria_disabled(!enabled)
                    .when(enabled, |trigger| {
                        trigger.on_a11y_action(accesskit::Action::Click, move |_, window, cx| {
                            toggle_menu(&press_state, None, window, cx);
                        })
                    })
            })
            .debug_selector(move || {
                debug_selector.unwrap_or_else(|| accessibility_name.to_string())
            })
            .relative()
            .when(!preserve_trigger_cursor, |trigger| trigger.cursor_default())
            .when(fill_parent_width, |trigger| trigger.w_full())
            .when(fill_parent_height, |trigger| trigger.h_full())
            .when(!open && self.kind != TriggerKind::Context, |trigger| {
                trigger.track_focus(&focus_handle)
            })
            .when_some(context_focus.filter(|_| !open), |trigger, focus| {
                trigger.track_focus(&focus)
            })
            .child(content)
            .child(trigger_tracker)
            .when(self.kind != TriggerKind::Context, |trigger| {
                trigger
                    .key_context(TRIGGER_KEY_CONTEXT)
                    .on_action(move |_: &Open, window, cx| {
                        if !enabled {
                            cx.propagate();
                            return;
                        }
                        window.prevent_default();
                        open_menu(&open_state, None, window, cx);
                    })
            })
            .on_key_down(move |event: &KeyDownEvent, window, cx| {
                if !enabled || trigger_kind != TriggerKind::Context || !keyboard_context_enabled {
                    return;
                }
                let modifiers = &event.keystroke.modifiers;
                let requested = (event.keystroke.key == "f10"
                    && modifiers.shift
                    && !modifiers.control
                    && !modifiers.alt
                    && !modifiers.platform)
                    || (event.keystroke.key == "menu" && !modifiers.modified());
                if !requested {
                    return;
                }
                if open_context_menu_below_trigger(
                    &key_state,
                    key_context_open.as_ref(),
                    None,
                    window,
                    cx,
                ) {
                    window.prevent_default();
                    cx.stop_propagation();
                }
            });

        // An open menu holds its trigger in the pressed paint, so hover shows only while closed.
        let hover_level = if enabled && !open {
            hover.level(window, cx)
        } else {
            0.0
        };
        trigger = trigger.child(hover.tracker());
        let mut ring = None;
        if let Some((style, part)) = self.button_segment {
            let corner_radii = match part {
                ButtonTrigger::Segment => JoinedEdge::Leading,
                ButtonTrigger::Whole => JoinedEdge::None,
            }
            .corner_radii(style.corner_radius);
            ring = (enabled && focused).then(|| {
                crate::focus_ring(
                    ring_id,
                    style.focus_border,
                    style.corner_radius,
                    style.border_width,
                )
                .corner_radii(corner_radii)
                .debug_selector(focus_selector)
            });
            let paint = if !enabled {
                style.disabled
            } else if open {
                style.pressed
            } else {
                style.normal.mix(style.hovered, hover_level)
            };
            trigger = trigger
                .flex()
                .items_center()
                .rounded_tl(corner_radii.top_left)
                .rounded_tr(corner_radii.top_right)
                .rounded_br(corner_radii.bottom_right)
                .rounded_bl(corner_radii.bottom_left)
                .border(style.border_width)
                .border_color(paint.border())
                .bg(paint.background());
            trigger = match part {
                ButtonTrigger::Segment => trigger.size(style.height).border_l(px(0.0)),
                ButtonTrigger::Whole => trigger
                    .flex_shrink_0()
                    .h(style.height)
                    .px(style.horizontal_padding)
                    .shadow(paint.shadow().layers())
                    .shadow_outside_only()
                    .text_color(paint.foreground())
                    .text_size(style.font_size)
                    .line_height(gpui::relative(style.single_line_height))
                    .font(font.clone()),
            };
        } else if self.kind != TriggerKind::Context {
            let paint = menu_trigger_paint(cx);
            let (trigger_border, focus_ring) = trigger_edges(paint, enabled, focused);
            ring = focus_ring.map(|ring_color| {
                crate::focus_ring(
                    ring_id,
                    ring_color,
                    style.metrics.trigger_corner_radius,
                    style.metrics.border_width,
                )
                .debug_selector(focus_selector)
            });
            trigger = trigger
                .flex()
                .items_center()
                .h(style.metrics.trigger_height)
                .when(self.icon_trigger, |trigger| {
                    trigger
                        .w(style.metrics.trigger_height)
                        .justify_center()
                        .px(px(0.0))
                })
                // A picker reserves its panel's width because the value it shows changes. A menu's
                // title never changes, so its trigger hugs the title and disclosure, and stops where
                // a reserving trigger would.
                .when(!self.icon_trigger, |trigger| {
                    trigger
                        .when(self.kind == TriggerKind::Picker, |trigger| {
                            trigger.min_w(style.metrics.panel_width)
                        })
                        .when(self.kind == TriggerKind::Menu, |trigger| {
                            trigger.max_w(style.metrics.panel_width)
                        })
                        .px(style.metrics.horizontal_padding)
                })
                .rounded(style.metrics.trigger_corner_radius)
                .border(style.metrics.border_width)
                .border_color(trigger_border)
                .bg(if enabled && open {
                    paint.trigger_hover_background
                } else {
                    crate::mix_rgba(
                        paint.trigger_background,
                        paint.trigger_hover_background,
                        hover_level,
                    )
                })
                .text_color(if enabled {
                    paint.foreground
                } else {
                    paint.disabled
                })
                .text_size(style.metrics.font_size)
                .line_height(style.metrics.label_line_height)
                .font(font);
        }

        div()
            .relative()
            .when(fill_parent_width, |root| root.w_full())
            .when(fill_parent_height, |root| root.h_full())
            .child(crate::Ringed::new(trigger, ring))
            .when(open && !combo_box_overlay_hosted, |root| {
                root.child(render_overlay(state, window, cx))
            })
            .into_any_element()
    }
}

fn has_selectable<A>(entries: &[MenuEntry<A>]) -> bool {
    entries.iter().any(|entry| match &entry.kind {
        MenuEntryKind::Item(item) => !item.disabled,
        MenuEntryKind::Submenu { item, entries } => !item.disabled && has_selectable(entries),
        MenuEntryKind::Section { entries, .. } => has_selectable(entries),
        MenuEntryKind::Separator => false,
    })
}

#[derive(Clone)]
struct InternalEntry {
    kind: InternalEntryKind,
}

#[derive(Clone)]
enum InternalEntryKind {
    Item {
        label: SharedString,
        disabled: bool,
        destructive: bool,
        shortcut: Option<SharedString>,
        icon: Option<RowIconBuilder>,
        mark: EntryMark,
        debug_selector: Option<String>,
        activate: InternalActivation,
        extra: RowExtra,
    },
    Separator,
    Heading(SharedString),
    Submenu {
        label: SharedString,
        disabled: bool,
        destructive: bool,
        shortcut: Option<SharedString>,
        icon: Option<RowIconBuilder>,
        debug_selector: Option<String>,
        entries: Vec<InternalEntry>,
        extra: RowExtra,
    },
}

impl InternalEntry {
    fn selectable(&self) -> bool {
        match &self.kind {
            InternalEntryKind::Item { disabled, .. }
            | InternalEntryKind::Submenu { disabled, .. } => !disabled,
            InternalEntryKind::Separator | InternalEntryKind::Heading(_) => false,
        }
    }

    fn label(&self) -> Option<&str> {
        match &self.kind {
            InternalEntryKind::Item { label, .. } | InternalEntryKind::Submenu { label, .. } => {
                Some(label.as_ref())
            }
            InternalEntryKind::Separator | InternalEntryKind::Heading(_) => None,
        }
    }

    fn submenu(&self) -> Option<&[InternalEntry]> {
        match &self.kind {
            InternalEntryKind::Submenu {
                entries,
                disabled: false,
                ..
            } => Some(entries),
            _ => None,
        }
    }
}

fn convert_entries<A: Clone + 'static>(
    entries: Vec<MenuEntry<A>>,
    make_activation: &impl Fn(A, EntryMark) -> InternalActivation,
) -> Vec<InternalEntry> {
    let mut converted = Vec::new();
    for entry in entries {
        match entry.kind {
            MenuEntryKind::Item(item) => converted.push(InternalEntry {
                kind: InternalEntryKind::Item {
                    label: item.label,
                    disabled: item.disabled,
                    destructive: item.destructive,
                    shortcut: item.shortcut,
                    icon: item.icon,
                    mark: item.mark,
                    debug_selector: item.debug_selector,
                    activate: make_activation(item.action, item.mark),
                    extra: item.extra,
                },
            }),
            MenuEntryKind::Separator => converted.push(InternalEntry {
                kind: InternalEntryKind::Separator,
            }),
            MenuEntryKind::Section { label, entries } => {
                if let Some(label) = label {
                    converted.push(InternalEntry {
                        kind: InternalEntryKind::Heading(label),
                    });
                }
                converted.extend(convert_entries(entries, make_activation));
            }
            MenuEntryKind::Submenu { item, entries } => {
                let disabled = item.disabled || !has_selectable(&entries);
                converted.push(InternalEntry {
                    kind: InternalEntryKind::Submenu {
                        label: item.label,
                        disabled,
                        destructive: item.destructive,
                        shortcut: item.shortcut,
                        icon: item.icon,
                        debug_selector: item.debug_selector,
                        entries: convert_entries(entries, make_activation),
                        extra: item.extra,
                    },
                });
            }
        }
    }
    converted
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct MenuReservation(u64);

struct MenuOwnership {
    owner: WeakEntity<MenuState>,
    reservation: MenuReservation,
    modal_parent: Option<crate::modal::ModalParentToken>,
}

#[derive(Default)]
struct MenuCoordinator {
    owners: HashMap<WindowId, MenuOwnership>,
    next_reservation: u64,
}
impl Global for MenuCoordinator {}

pub(crate) fn owns_tooltip(reservation: MenuReservation, window: &Window, cx: &App) -> bool {
    cx.has_global::<MenuCoordinator>()
        && cx
            .global::<MenuCoordinator>()
            .owners
            .get(&window.window_handle().window_id())
            .is_some_and(|owner| {
                owner.reservation == reservation && owner.owner.upgrade().is_some()
            })
}

fn reserve_window(
    owner: &Entity<MenuState>,
    window: &mut Window,
    cx: &mut App,
) -> Option<(MenuReservation, Option<WeakEntity<MenuState>>)> {
    let window_id = window.window_handle().window_id();
    let current_modal = crate::modal::current_modal_parent(window, cx);
    let modal_parent = crate::modal::focused_modal_parent(window, cx);
    if current_modal.is_some() && modal_parent != current_modal {
        return None;
    }
    let weak = owner.downgrade();
    let reservation = cx.update_global::<MenuCoordinator, _>(|coordinator, _| {
        coordinator.next_reservation = coordinator.next_reservation.wrapping_add(1);
        let reservation = MenuReservation(coordinator.next_reservation);
        let previous = coordinator
            .owners
            .insert(
                window_id,
                MenuOwnership {
                    owner: weak.clone(),
                    reservation,
                    modal_parent,
                },
            )
            .map(|ownership| ownership.owner)
            .filter(|previous| previous != &weak);
        (reservation, previous)
    });
    crate::tooltip::set_window_tooltip_suppression(
        window_id,
        crate::tooltip::TooltipSuppression::Menu,
        true,
        cx,
    );
    Some(reservation)
}

fn release_window(reservation: MenuReservation, window_id: WindowId, cx: &mut App) {
    crate::tooltip::dismiss_menu_tooltip(reservation, window_id, cx);
    let menu_remains = cx.update_global::<MenuCoordinator, _>(|coordinator, _| {
        if coordinator
            .owners
            .get(&window_id)
            .is_some_and(|ownership| ownership.reservation == reservation)
        {
            coordinator.owners.remove(&window_id);
        }
        coordinator
            .owners
            .retain(|_, ownership| ownership.owner.upgrade().is_some());
        coordinator.owners.contains_key(&window_id)
    });
    if !menu_remains {
        crate::tooltip::set_window_tooltip_suppression(
            window_id,
            crate::tooltip::TooltipSuppression::Menu,
            false,
            cx,
        );
        crate::command_palette::retry_window_command_palette_modal_resume(window_id, cx);
    }
}

struct MenuReplacement {
    lifecycle: Option<MenuLifecycleHandler>,
    restore_focus: Option<WeakFocusHandle>,
}

struct MenuDismissal {
    lifecycle: Option<MenuLifecycleHandler>,
    open_generation: u64,
    reservation: Option<MenuReservation>,
}

impl MenuDismissal {
    fn finish(self, reason: MenuCloseReason, cx: &mut App) {
        if let Some(handler) = self.lifecycle {
            handler(&MenuLifecycleEvent::Closed(reason), cx);
        }
    }
}

pub(crate) struct MenuReplacementFocus(pub(crate) Option<WeakFocusHandle>);

/// Returns whether this Operating-System Window currently owns an open menu.
///
/// A transient owner such as the Command Palette stays open while one of its own menus holds
/// focus. The coordinator reserves the window before the menu takes focus, so this answer is
/// already correct when the displaced owner observes its blur.
pub fn window_menu_is_open(window: &Window, cx: &App) -> bool {
    if !cx.has_global::<MenuCoordinator>() {
        return false;
    }
    let window_id = window.window_handle().window_id();
    cx.global::<MenuCoordinator>()
        .owners
        .get(&window_id)
        .and_then(|ownership| ownership.owner.upgrade())
        .is_some_and(|owner| owner.read(cx).open)
}

pub(crate) fn window_menu_is_owned_by_current_modal(window: &Window, cx: &App) -> bool {
    let Some(modal_parent) = crate::modal::current_modal_parent(window, cx) else {
        return false;
    };
    cx.has_global::<MenuCoordinator>()
        && cx
            .global::<MenuCoordinator>()
            .owners
            .get(&window.window_handle().window_id())
            .is_some_and(|ownership| {
                ownership.modal_parent == Some(modal_parent)
                    && ownership
                        .owner
                        .upgrade()
                        .is_some_and(|owner| owner.read(cx).open)
            })
}

pub(crate) fn dismiss_menu_owned_by_modal_parent(
    modal_parent: crate::modal::ModalParentToken,
    cx: &mut App,
) -> Option<WeakFocusHandle> {
    if !cx.has_global::<MenuCoordinator>() {
        return None;
    }
    let (owner, reservation) = cx
        .global::<MenuCoordinator>()
        .owners
        .get(&modal_parent.window_id)
        .filter(|ownership| ownership.modal_parent == Some(modal_parent))
        .map(|ownership| (ownership.owner.clone(), ownership.reservation))?;
    let retired_focus = owner
        .read_with(cx, |state, _| state.focus_handle.downgrade())
        .ok()?;
    let replacement = owner
        .update(cx, |state, cx| state.replace_without_lifecycle(cx))
        .ok()
        .flatten();
    release_window(reservation, modal_parent.window_id, cx);
    let replacement = replacement?;
    if let Some(handler) = replacement.lifecycle {
        cx.defer(move |cx| {
            handler(&MenuLifecycleEvent::Closed(MenuCloseReason::Replaced), cx);
        });
    }
    Some(retired_focus)
}

/// Dismisses the menu owned by this Operating-System Window and restores its displaced focus.
///
/// Returns `true` only when an open menu was dismissed. Application-owned transients use this
/// before capturing focus so the menu cannot remain above or restore focus through the new owner.
pub fn dismiss_active_menu(window: &mut Window, cx: &mut App) -> bool {
    let Some(MenuReplacementFocus(restore_focus)) = dismiss_active_menu_for_replacement(window, cx)
    else {
        return false;
    };
    if let Some(focus) = restore_focus.and_then(|focus| focus.upgrade()) {
        focus.focus(window, cx);
    }
    true
}

pub(crate) fn dismiss_active_menu_for_replacement(
    window: &Window,
    cx: &mut App,
) -> Option<MenuReplacementFocus> {
    if !cx.has_global::<MenuCoordinator>() {
        return None;
    }
    let window_id = window.window_handle().window_id();
    let (owner, reservation) = cx
        .global::<MenuCoordinator>()
        .owners
        .get(&window_id)
        .map(|ownership| (ownership.owner.clone(), ownership.reservation))?;
    let replacement = owner
        .update(cx, |state, cx| state.replace_without_lifecycle(cx))
        .ok()
        .flatten();
    release_window(reservation, window_id, cx);
    let replacement = replacement?;
    if let Some(handler) = replacement.lifecycle {
        handler(&MenuLifecycleEvent::Closed(MenuCloseReason::Replaced), cx);
    }
    Some(MenuReplacementFocus(replacement.restore_focus))
}

#[derive(Default)]
struct MenuPanelScroll {
    handle: ScrollHandle,
    layout: Option<(Size<Pixels>, Pixels, Option<usize>)>,
}

struct MenuState {
    focus_handle: FocusHandle,
    entries: Vec<InternalEntry>,
    style: MenuStyle,
    placement: MenuPlacementConfig,
    enabled: bool,
    trigger_kind: TriggerKind,
    awaiting_context_snapshot: bool,
    open: bool,
    open_generation: u64,
    reservation: Option<MenuReservation>,
    trigger_bounds: Option<Bounds<Pixels>>,
    context_anchor: Option<Point<Pixels>>,
    combo_box_overlay_hosted: bool,
    restore_focus: Option<WeakFocusHandle>,
    active_path: Vec<usize>,
    highlighted: Vec<Option<usize>>,
    hovered_row: Option<(usize, usize)>,
    panel_scroll: Vec<MenuPanelScroll>,
    typeahead: String,
    last_typeahead: Option<Instant>,
    lifecycle: Option<MenuLifecycleHandler>,
    window_id: Option<WindowId>,
    submenu_generation: u64,
    submenu_task: Option<Task<()>>,
    pointer_button: Option<MouseButton>,
    pointer_press: Option<(usize, usize)>,
}

impl MenuState {
    fn new(window: &mut Window, cx: &mut gpui::Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();
        cx.on_blur(&focus_handle, window, |state, window, cx| {
            if state.open {
                let window_id = window.window_handle().window_id();
                if let Some(reservation) = state.dismiss(MenuCloseReason::Outside, false, None, cx)
                {
                    release_window(reservation, window_id, cx);
                }
            }
        })
        .detach();
        cx.observe_window_activation(window, |state, window, cx| {
            if state.open && !window.is_window_active() {
                let window_id = window.window_handle().window_id();
                if let Some(reservation) =
                    state.dismiss(MenuCloseReason::Deactivated, true, Some(window), cx)
                {
                    release_window(reservation, window_id, cx);
                }
            }
        })
        .detach();
        let release_window_handle = window.window_handle();
        cx.on_release(move |state, cx| {
            let reservation = state.reservation.take();
            if state.open {
                state.open = false;
                let retired_focus = state.focus_handle.clone();
                let predecessor = state.restore_focus.take();
                cx.defer(move |cx| {
                    let _ = cx.update_window(release_window_handle, |_, window, cx| {
                        if retired_focus.is_focused(window) {
                            if let Some(predecessor) = predecessor.and_then(|focus| focus.upgrade())
                            {
                                predecessor.focus(window, cx);
                            } else {
                                window.blur(cx);
                            }
                        }
                    });
                });
                state.emit_lifecycle(
                    MenuLifecycleEvent::Closed(MenuCloseReason::TargetDisappeared),
                    cx,
                );
            }
            if let (Some(window_id), Some(reservation)) = (state.window_id.take(), reservation) {
                release_window(reservation, window_id, cx);
            }
        })
        .detach();
        Self {
            focus_handle,
            entries: Vec::new(),
            style: MenuStyle {
                paint: MenuPaint::new(
                    Rgba::default(),
                    Rgba::default(),
                    Rgba::default(),
                    Rgba::default(),
                    Rgba::default(),
                    Rgba::default(),
                ),
                metrics: MenuMetrics::new(px(0.0), px(0.0)),
                shell: crate::FloatingSurfaceTheme::default().shell(MENU_ROLE),
            },
            placement: MenuPlacementConfig::default(),
            enabled: false,
            trigger_kind: TriggerKind::Menu,
            awaiting_context_snapshot: false,
            open: false,
            open_generation: 0,
            reservation: None,
            trigger_bounds: None,
            context_anchor: None,
            combo_box_overlay_hosted: false,
            restore_focus: None,
            active_path: Vec::new(),
            highlighted: vec![None],
            hovered_row: None,
            panel_scroll: Vec::new(),
            typeahead: String::new(),
            last_typeahead: None,
            lifecycle: None,
            window_id: None,
            submenu_generation: 0,
            submenu_task: None,
            pointer_button: None,
            pointer_press: None,
        }
    }

    fn synchronize(
        &mut self,
        entries: Vec<InternalEntry>,
        style: MenuStyle,
        placement: MenuPlacementConfig,
        enabled: bool,
        trigger_kind: TriggerKind,
        lifecycle: Option<MenuLifecycleHandler>,
    ) {
        // A context menu keeps the entries captured for its target while open.
        let freeze_entries_while_open = trigger_kind == TriggerKind::Context;
        if !self.open || !freeze_entries_while_open || self.awaiting_context_snapshot {
            self.entries = entries;
            self.awaiting_context_snapshot = false;
        }
        self.style = style;
        self.placement = placement;
        self.enabled = enabled;
        self.trigger_kind = trigger_kind;
        self.lifecycle = lifecycle;
        self.focus_handle = self
            .focus_handle
            .clone()
            .tab_stop(enabled && trigger_kind != TriggerKind::Context);
        self.repair_path();
    }

    fn repair_path(&mut self) {
        let mut entries = self.entries.as_slice();
        let mut valid = 0;
        for index in &self.active_path {
            let Some(next) = entries.get(*index).and_then(InternalEntry::submenu) else {
                break;
            };
            entries = next;
            valid += 1;
        }
        self.active_path.truncate(valid);
        self.highlighted.truncate(valid + 1);
        while self.highlighted.len() < valid + 1 {
            self.highlighted.push(None);
        }
        for depth in 0..self.highlighted.len() {
            let entries = self.entries_at(depth);
            if self.highlighted[depth]
                .is_some_and(|index| !entries.get(index).is_some_and(InternalEntry::selectable))
            {
                self.highlighted[depth] = first_selectable(entries);
            }
        }
    }

    fn entries_at(&self, depth: usize) -> &[InternalEntry] {
        let mut entries = self.entries.as_slice();
        for index in self.active_path.iter().take(depth) {
            let Some(next) = entries.get(*index).and_then(InternalEntry::submenu) else {
                return &[];
            };
            entries = next;
        }
        entries
    }

    fn open(
        &mut self,
        context_anchor: Option<Point<Pixels>>,
        reservation: Option<MenuReservation>,
        inherited_focus: Option<WeakFocusHandle>,
        combo_box_overlay_hosted: bool,
        window: &mut Window,
        cx: &mut gpui::Context<Self>,
    ) -> bool {
        if self.open || !self.enabled || (context_anchor.is_none() && self.trigger_bounds.is_none())
        {
            return false;
        }
        // Pointer opening must not turn the trigger into a lasting keyboard target. A keyboard
        // opening already has the trigger focused, so the same predecessor rule covers both.
        self.restore_focus =
            inherited_focus.or_else(|| window.focused(cx).map(|handle| handle.downgrade()));
        self.window_id = Some(window.window_handle().window_id());
        self.context_anchor = context_anchor;
        self.combo_box_overlay_hosted = combo_box_overlay_hosted;
        self.open = true;
        self.hovered_row = None;
        self.open_generation = self.open_generation.wrapping_add(1);
        self.reservation = reservation;
        self.awaiting_context_snapshot = self.trigger_kind == TriggerKind::Context;
        self.active_path.clear();
        self.panel_scroll.clear();
        self.highlighted.clear();
        self.highlighted.push(initial_selectable(&self.entries));
        self.typeahead.clear();
        self.last_typeahead = None;
        self.invalidate_submenu_task();
        self.pointer_button = None;
        self.pointer_press = None;
        self.focus_handle.focus(window, cx);
        self.emit_lifecycle(MenuLifecycleEvent::Opened, cx);
        cx.notify();
        true
    }

    fn dismiss(
        &mut self,
        reason: MenuCloseReason,
        restore: bool,
        window: Option<&mut Window>,
        cx: &mut gpui::Context<Self>,
    ) -> Option<MenuReservation> {
        let dismissal = self.begin_dismiss(restore, window, cx)?;
        let reservation = dismissal.reservation;
        dismissal.finish(reason, cx);
        reservation
    }

    fn begin_dismiss(
        &mut self,
        restore: bool,
        window: Option<&mut Window>,
        cx: &mut gpui::Context<Self>,
    ) -> Option<MenuDismissal> {
        if !self.open {
            return None;
        }
        self.open = false;
        self.awaiting_context_snapshot = false;
        let reservation = self.reservation.take();
        self.window_id = None;
        self.context_anchor = None;
        self.combo_box_overlay_hosted = false;
        self.active_path.clear();
        self.panel_scroll.clear();
        self.highlighted.clear();
        self.highlighted.push(None);
        self.typeahead.clear();
        self.last_typeahead = None;
        self.invalidate_submenu_task();
        self.pointer_button = None;
        self.pointer_press = None;
        if restore {
            let predecessor = self.restore_focus.take().and_then(|focus| focus.upgrade());
            if let Some(window) = window {
                if let Some(focus) = predecessor {
                    focus.focus(window, cx);
                } else if self.focus_handle.is_focused(window) {
                    window.blur(cx);
                }
            }
        } else {
            self.restore_focus = None;
        }
        cx.notify();
        Some(MenuDismissal {
            lifecycle: self.lifecycle.clone(),
            open_generation: self.open_generation,
            reservation,
        })
    }

    fn replace_without_lifecycle(
        &mut self,
        cx: &mut gpui::Context<Self>,
    ) -> Option<MenuReplacement> {
        if !self.open {
            return None;
        }
        self.open = false;
        self.awaiting_context_snapshot = false;
        self.reservation = None;
        self.window_id = None;
        self.context_anchor = None;
        self.combo_box_overlay_hosted = false;
        self.active_path.clear();
        self.panel_scroll.clear();
        self.highlighted.clear();
        self.highlighted.push(None);
        self.typeahead.clear();
        self.last_typeahead = None;
        self.invalidate_submenu_task();
        self.pointer_button = None;
        self.pointer_press = None;
        let restore_focus = self.restore_focus.take();
        cx.notify();
        Some(MenuReplacement {
            lifecycle: self.lifecycle.clone(),
            restore_focus,
        })
    }

    fn emit_lifecycle(&self, event: MenuLifecycleEvent, cx: &mut App) {
        if let Some(handler) = &self.lifecycle {
            handler(&event, cx);
        }
    }

    fn invalidate_submenu_task(&mut self) {
        self.submenu_generation = self.submenu_generation.wrapping_add(1);
        self.submenu_task.take();
    }

    fn prepare_panel_scroll(
        &mut self,
        depth: usize,
        panel: Size<Pixels>,
        entries: &[InternalEntry],
        highlighted: Option<usize>,
    ) -> ScrollHandle {
        if self.panel_scroll.len() <= depth {
            self.panel_scroll
                .resize_with(depth + 1, MenuPanelScroll::default);
        }
        let metrics = self.style.metrics;
        let inset = (metrics.panel_padding + metrics.border_width) * 2.0;
        let content_height = panel_size(entries, metrics).height - inset;
        let visible_height = (panel.height - inset).max(px(0.0));
        let maximum_offset = (content_height - visible_height).max(px(0.0));
        let scroll = &mut self.panel_scroll[depth];
        let mut offset = (-scroll.handle.offset().y).clamp(px(0.0), maximum_offset);
        let layout = (panel, content_height, highlighted);
        if scroll.layout != Some(layout) {
            if let Some(index) = highlighted {
                let top = entry_offset(entries, index, metrics);
                let bottom = top + metrics.row_height;
                if top < offset {
                    offset = top;
                } else if bottom > offset + visible_height {
                    offset = (bottom - visible_height).max(px(0.0));
                }
            }
            scroll.layout = Some(layout);
        }
        scroll
            .handle
            .set_offset(point(px(0.0), -offset.clamp(px(0.0), maximum_offset)));
        scroll.handle.clone()
    }

    fn reveal_selection(&mut self, depth: usize) {
        if let Some(scroll) = self.panel_scroll.get_mut(depth) {
            scroll.layout = None;
        }
    }

    fn move_selection(&mut self, delta: isize, cx: &mut gpui::Context<Self>) {
        self.invalidate_submenu_task();
        let depth = self.highlighted.len().saturating_sub(1);
        let entries = self.entries_at(depth);
        let next = adjacent_selectable(entries, self.highlighted[depth], delta);
        if self.highlighted[depth] != next {
            self.highlighted[depth] = next;
            self.active_path.truncate(depth);
        }
        self.reveal_selection(depth);
        cx.notify();
    }

    fn move_edge(&mut self, first: bool, cx: &mut gpui::Context<Self>) {
        self.invalidate_submenu_task();
        let depth = self.highlighted.len().saturating_sub(1);
        let next = if first {
            first_selectable(self.entries_at(depth))
        } else {
            last_selectable(self.entries_at(depth))
        };
        if self.highlighted[depth] != next {
            self.highlighted[depth] = next;
            self.active_path.truncate(depth);
        }
        self.reveal_selection(depth);
        cx.notify();
    }

    fn open_submenu(&mut self, cx: &mut gpui::Context<Self>) {
        self.invalidate_submenu_task();
        let depth = self.highlighted.len().saturating_sub(1);
        let Some(index) = self.highlighted[depth] else {
            return;
        };
        self.open_submenu_at(depth, index, cx);
    }

    fn open_submenu_at(&mut self, depth: usize, index: usize, cx: &mut gpui::Context<Self>) {
        let first = self
            .entries_at(depth)
            .get(index)
            .and_then(InternalEntry::submenu)
            .and_then(initial_selectable);
        if first.is_none() {
            return;
        }
        self.active_path.truncate(depth);
        self.active_path.push(index);
        self.reveal_selection(depth);
        self.panel_scroll.truncate(depth + 1);
        self.highlighted.truncate(depth + 1);
        self.highlighted.push(first);
        cx.notify();
    }

    fn close_submenu(&mut self, cx: &mut gpui::Context<Self>) {
        self.invalidate_submenu_task();
        if self.active_path.pop().is_some() {
            self.highlighted.pop();
            self.reveal_selection(self.highlighted.len().saturating_sub(1));
            cx.notify();
        }
    }

    fn pointer_hover(
        &mut self,
        depth: usize,
        index: usize,
        hovered: bool,
        cx: &mut gpui::Context<Self>,
    ) {
        if !hovered {
            if self.hovered_row == Some((depth, index)) {
                self.hovered_row = None;
                cx.notify();
            }
            if depth > 0 {
                self.schedule_submenu_close(depth - 1, cx);
            } else if self.active_path.get(depth) == Some(&index) {
                self.schedule_submenu_close(depth, cx);
            }
            return;
        }
        if !self
            .entries_at(depth)
            .get(index)
            .is_some_and(InternalEntry::selectable)
        {
            return;
        }
        self.invalidate_submenu_task();
        self.hovered_row = Some((depth, index));
        self.highlighted.truncate(depth + 1);
        while self.highlighted.len() <= depth {
            self.highlighted.push(None);
        }
        self.highlighted[depth] = Some(index);
        let is_submenu = self
            .entries_at(depth)
            .get(index)
            .and_then(InternalEntry::submenu)
            .is_some();
        if is_submenu {
            if self.active_path.get(depth) != Some(&index) {
                self.schedule_submenu_open(depth, index, cx);
            }
        } else if self.active_path.len() > depth {
            self.schedule_submenu_close(depth, cx);
        }
        cx.notify();
    }

    fn schedule_submenu_open(&mut self, depth: usize, index: usize, cx: &mut gpui::Context<Self>) {
        self.invalidate_submenu_task();
        let generation = self.submenu_generation;
        self.submenu_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SUBMENU_OPEN_DELAY).await;
            let _ = this.update(cx, |state, cx| {
                if state.open && state.submenu_generation == generation {
                    state.open_submenu_at(depth, index, cx);
                }
            });
        }));
    }

    fn schedule_submenu_close(&mut self, depth: usize, cx: &mut gpui::Context<Self>) {
        self.invalidate_submenu_task();
        let generation = self.submenu_generation;
        self.submenu_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SUBMENU_CLOSE_GRACE).await;
            let _ = this.update(cx, |state, cx| {
                if state.open && state.submenu_generation == generation {
                    state.active_path.truncate(depth);
                    state.highlighted.truncate(depth + 1);
                    cx.notify();
                }
            });
        }));
    }

    fn begin_pointer_tracking(&mut self, button: MouseButton) {
        self.pointer_button = Some(button);
        self.pointer_press = None;
    }

    fn pointer_down(&mut self, button: MouseButton, depth: usize, index: usize) {
        self.begin_pointer_tracking(button);
        self.pointer_press = self
            .entries_at(depth)
            .get(index)
            .is_some_and(InternalEntry::selectable)
            .then_some((depth, index));
    }

    fn pointer_drag_over(
        &mut self,
        pressed_button: Option<MouseButton>,
        depth: usize,
        index: usize,
        hovered: bool,
    ) {
        if pressed_button != self.pointer_button {
            self.pointer_button = None;
            self.pointer_press = None;
        } else if hovered {
            self.pointer_press = self
                .entries_at(depth)
                .get(index)
                .is_some_and(InternalEntry::selectable)
                .then_some((depth, index));
        }
    }

    fn pointer_up(&mut self, button: MouseButton, depth: usize, index: usize) -> bool {
        let matched =
            self.pointer_button == Some(button) && self.pointer_press == Some((depth, index));
        self.pointer_button = None;
        self.pointer_press = None;
        matched
    }

    fn current_activation(&self) -> Option<InternalActivation> {
        let depth = self.highlighted.len().checked_sub(1)?;
        let index = self.highlighted[depth]?;
        self.activation_at(depth, index)
    }

    fn activation_at(&self, depth: usize, index: usize) -> Option<InternalActivation> {
        match &self.entries_at(depth).get(index)?.kind {
            InternalEntryKind::Item {
                disabled: false,
                activate,
                extra,
                ..
            } if !extra.informational => Some(activate.clone()),
            _ => None,
        }
    }

    fn typeahead(&mut self, text: &str, now: Instant, cx: &mut gpui::Context<Self>) {
        let Some((query, cycling)) =
            update_typeahead(&mut self.typeahead, &mut self.last_typeahead, text, now)
        else {
            return;
        };
        self.invalidate_submenu_task();
        let depth = self.highlighted.len().saturating_sub(1);
        let entries = self.entries_at(depth);
        if let Some(index) = find_typeahead_match(entries, self.highlighted[depth], &query, cycling)
        {
            self.highlighted[depth] = Some(index);
            self.active_path.truncate(depth);
            self.reveal_selection(depth);
            cx.notify();
        }
    }
}

fn initial_selectable(entries: &[InternalEntry]) -> Option<usize> {
    entries
        .iter()
        .position(|entry| {
            matches!(
                &entry.kind,
                InternalEntryKind::Item {
                    disabled: false,
                    mark: EntryMark::Radio { selected: true, .. },
                    ..
                }
            )
        })
        .or_else(|| first_selectable(entries))
}

fn first_selectable(entries: &[InternalEntry]) -> Option<usize> {
    entries.iter().position(InternalEntry::selectable)
}
fn last_selectable(entries: &[InternalEntry]) -> Option<usize> {
    entries.iter().rposition(InternalEntry::selectable)
}
fn adjacent_selectable(
    entries: &[InternalEntry],
    current: Option<usize>,
    delta: isize,
) -> Option<usize> {
    let selectable: Vec<_> = entries
        .iter()
        .enumerate()
        .filter_map(|(i, entry)| entry.selectable().then_some(i))
        .collect();
    if selectable.is_empty() {
        return None;
    }
    let position =
        current.and_then(|current| selectable.iter().position(|index| *index == current));
    if delta >= 0 {
        Some(selectable[position.map_or(0, |position| (position + 1) % selectable.len())])
    } else {
        Some(
            selectable[position.map_or(selectable.len() - 1, |position| {
                position.checked_sub(1).unwrap_or(selectable.len() - 1)
            })],
        )
    }
}

fn update_typeahead(
    buffer: &mut String,
    last_input: &mut Option<Instant>,
    text: &str,
    now: Instant,
) -> Option<(String, bool)> {
    if text.chars().count() != 1 || text.chars().any(char::is_control) {
        return None;
    }
    if last_input.is_none_or(|last| now.saturating_duration_since(last) > TYPEAHEAD_RESET) {
        buffer.clear();
    }
    *last_input = Some(now);
    let character: String = text.chars().flat_map(char::to_lowercase).collect();
    let repeated = !buffer.is_empty()
        && buffer
            .chars()
            .all(|existing| character.starts_with(existing));
    if repeated {
        buffer.clear();
        buffer.push_str(&character);
        Some((buffer.clone(), true))
    } else {
        buffer.push_str(&character);
        Some((buffer.clone(), false))
    }
}

fn find_typeahead_match(
    entries: &[InternalEntry],
    current: Option<usize>,
    query: &str,
    cycling: bool,
) -> Option<usize> {
    if entries.is_empty() {
        return None;
    }
    let start = if cycling {
        current.map_or(0, |index| index.saturating_add(1))
    } else {
        current.unwrap_or(0)
    };
    (0..entries.len())
        .map(|offset| (start + offset) % entries.len())
        .find(|index| {
            entries.get(*index).is_some_and(|entry| {
                entry.selectable()
                    && entry
                        .label()
                        .is_some_and(|label| label.to_lowercase().starts_with(query))
            })
        })
}

fn toggle_menu(
    state: &WeakEntity<MenuState>,
    anchor: Option<Point<Pixels>>,
    window: &mut Window,
    cx: &mut App,
) {
    let is_open = state.read_with(cx, |state, _| state.open).unwrap_or(false);
    if is_open {
        dismiss_menu(state, MenuCloseReason::Trigger, true, window, cx);
    } else {
        open_menu(state, anchor, window, cx);
    }
}

/// Opens a context menu below its trigger, as a keyboard or assistive technology request does.
/// An admitted request first focuses `trigger_focus`, which dismissal then restores.
/// Returns whether the request passed the caller's gate.
fn open_context_menu_below_trigger(
    state: &WeakEntity<MenuState>,
    context_open: Option<&ContextOpenHandler>,
    trigger_focus: Option<&FocusHandle>,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    let Some(position) = state
        .read_with(cx, |state, _| {
            state.trigger_bounds.map(|bounds| bounds.bottom_left())
        })
        .ok()
        .flatten()
    else {
        return false;
    };
    let request = ContextMenuOpenRequest { position };
    if context_open.is_some_and(|handler| !handler(&request, window, cx)) {
        return false;
    }
    if let Some(focus) = trigger_focus {
        focus.focus(window, cx);
    }
    open_menu(state, Some(position), window, cx);
    true
}

fn open_menu(
    state: &WeakEntity<MenuState>,
    anchor: Option<Point<Pixels>>,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(entity) = state.upgrade() else {
        return;
    };
    let can_open = !entity.read(cx).open
        && entity.read(cx).enabled
        && (anchor.is_some() || entity.read(cx).trigger_bounds.is_some());
    if !can_open {
        return;
    }
    let Some((reservation, previous)) = reserve_window(&entity, window, cx) else {
        return;
    };
    let replacement = previous.and_then(|previous| {
        previous
            .update(cx, |state, cx| state.replace_without_lifecycle(cx))
            .ok()
            .flatten()
    });
    let combo_box_overlay_hosted = crate::combo_box::claim_window_combo_box_menu(window, cx);
    let combo_replacement = (!combo_box_overlay_hosted)
        .then(|| crate::combo_box::dismiss_active_combo_box_for_replacement(window, cx))
        .flatten();
    let combo_focus = combo_replacement
        .as_ref()
        .and_then(|replacement| replacement.restore_focus.clone());
    if let Some(combo_replacement) = combo_replacement {
        combo_replacement.finish(cx);
    }
    let inherited_focus = replacement
        .as_ref()
        .and_then(|replacement| replacement.restore_focus.clone())
        .or(combo_focus);
    let opened = entity.update(cx, |state, cx| {
        let opened = state.open(
            anchor,
            Some(reservation),
            inherited_focus,
            combo_box_overlay_hosted,
            window,
            cx,
        );
        if opened && let Some(replacement) = &replacement {
            state.restore_focus = replacement.restore_focus.clone();
        }
        opened
    });
    if opened {
        if let Some(handler) = replacement.and_then(|replacement| replacement.lifecycle) {
            handler(&MenuLifecycleEvent::Closed(MenuCloseReason::Replaced), cx);
        }
    } else {
        release_window(reservation, window.window_handle().window_id(), cx);
    }
}

fn dismiss_menu(
    state: &WeakEntity<MenuState>,
    reason: MenuCloseReason,
    restore: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let window_id = window.window_handle().window_id();
    let reservation = state
        .update(cx, |menu, cx| {
            menu.dismiss(reason, restore, Some(window), cx)
        })
        .ok()
        .flatten();
    if let Some(reservation) = reservation {
        release_window(reservation, window_id, cx);
    }
}

fn activate_menu(
    state: &WeakEntity<MenuState>,
    activation: &InternalActivation,
    source: MenuActivationSource,
    window: &mut Window,
    cx: &mut App,
) {
    let window_id = window.window_handle().window_id();
    let dismissal = state
        .update(cx, |menu, cx| menu.begin_dismiss(true, Some(window), cx))
        .ok()
        .flatten();
    let Some(dismissal) = dismissal else {
        return;
    };
    activation(source, window, cx);
    if let Some(reservation) = dismissal.reservation {
        release_window(reservation, window_id, cx);
    }
    let superseded = state
        .read_with(cx, |menu, _| {
            menu.open_generation != dismissal.open_generation
        })
        .unwrap_or(false);
    if !superseded {
        dismissal.finish(MenuCloseReason::Activated, cx);
    }
}

fn render_overlay(state: Entity<MenuState>, window: &mut Window, cx: &mut App) -> AnyElement {
    crate::floating_surface::present(
        MENU_ROLE.layer(false),
        render_overlay_root(state, window, cx),
    )
}

pub(crate) fn combo_box_owned_overlay() -> impl IntoElement {
    ComboBoxOwnedMenuOverlay
}

#[derive(IntoElement)]
struct ComboBoxOwnedMenuOverlay;

impl RenderOnce for ComboBoxOwnedMenuOverlay {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let owner = cx
            .try_global::<MenuCoordinator>()
            .and_then(|coordinator| coordinator.owners.get(&window.window_handle().window_id()))
            .map(|ownership| ownership.owner.clone())
            .and_then(|owner| owner.upgrade());
        let Some(owner) = owner else {
            return div().into_any_element();
        };
        let hosted = {
            let menu = owner.read(cx);
            menu.open && menu.combo_box_overlay_hosted
        };
        if !hosted {
            return div().into_any_element();
        }
        render_overlay_root(owner, window, cx)
    }
}

fn render_overlay_root(state: Entity<MenuState>, window: &mut Window, cx: &mut App) -> AnyElement {
    let typography = crate::control_typography(cx);
    let content = crate::content_viewport(window);
    let viewport = content.size;
    let hovered_row = state.read(cx).hovered_row;
    let (anchor, entries, active_path, highlighted, style, placement, trigger) = {
        let menu = state.read(cx);
        (
            menu.context_anchor.map_or_else(
                || menu.trigger_bounds.unwrap_or_default(),
                |point| Bounds::new(point, size(px(0.0), px(0.0))),
            ),
            menu.entries.clone(),
            menu.active_path.clone(),
            menu.highlighted.clone(),
            menu.style,
            menu.placement,
            menu.trigger_bounds
                .map(|bounds| (bounds, menu.trigger_kind)),
        )
    };
    let root_size = constrain_anchored_size(
        panel_size(&entries, style.metrics),
        viewport,
        placement.viewport_margin,
    );
    let icon_offset = crate::icon::text_alignment_offset(
        typography.regular(),
        style.metrics.font_size,
        style.metrics.label_line_height,
        style.metrics.icon_baseline_center,
        window,
    );
    let local_anchor = Bounds::new(anchor.origin - content.origin, anchor.size);
    let root_bounds = place_anchored(local_anchor, root_size, viewport, placement);
    let root_highlighted = highlighted.first().copied().flatten();
    let root_scroll = state.update(cx, |state, _| {
        state.prepare_panel_scroll(0, root_bounds.size, &entries, root_highlighted)
    });
    let mut parent_scroll_offset = root_scroll.offset().y;
    let mut panels = vec![(
        0usize,
        root_bounds,
        entries.clone(),
        root_highlighted,
        root_scroll,
    )];
    let mut parent_bounds = root_bounds;
    let mut parent_entries = entries.as_slice();
    for (depth, index) in active_path.iter().copied().enumerate() {
        let Some(entry) = parent_entries.get(index) else {
            break;
        };
        let Some(children) = entry.submenu() else {
            break;
        };
        let row_top = parent_bounds.top()
            + style.metrics.border_width
            + style.metrics.panel_padding
            + parent_scroll_offset
            + entry_offset(parent_entries, index, style.metrics);
        let child_size = constrain_anchored_size(
            panel_size(children, style.metrics),
            viewport,
            placement.viewport_margin,
        );
        let child_bounds = place_adjacent(
            parent_bounds,
            row_top,
            child_size,
            viewport,
            placement.viewport_margin,
            style.metrics.submenu_gap,
        );
        let child_highlighted = highlighted.get(depth + 1).copied().flatten();
        let child_scroll = state.update(cx, |state, _| {
            state.prepare_panel_scroll(depth + 1, child_bounds.size, children, child_highlighted)
        });
        parent_scroll_offset = child_scroll.offset().y;
        panels.push((
            depth + 1,
            child_bounds,
            children.to_vec(),
            child_highlighted,
            child_scroll,
        ));
        parent_bounds = child_bounds;
        parent_entries = children;
    }
    state.update(cx, |state, _| state.panel_scroll.truncate(panels.len()));
    for (_, bounds, _, _, _) in &mut panels {
        bounds.origin += content.origin;
    }
    let chain_bounds: Vec<_> = panels.iter().map(|(_, bounds, _, _, _)| *bounds).collect();

    let outside_state = state.downgrade();
    let outside_tracker = canvas(
        |_, _, _| (),
        move |_, _, window, _| {
            window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                if !phase.capture() {
                    return;
                }
                let inside_panel = chain_bounds
                    .iter()
                    .any(|bounds| bounds.contains(&event.position));
                // The trigger closes the menu itself only for its own gesture. Every other press
                // on it, such as a primary click in a context menu's content, is outside the menu.
                let trigger_toggles = trigger.is_some_and(|(bounds, kind)| {
                    bounds.contains(&event.position) && kind.toggles_with(event, cx)
                });
                if !inside_panel && !trigger_toggles {
                    window.prevent_default();
                    dismiss_menu(&outside_state, MenuCloseReason::Outside, true, window, cx);
                    cx.stop_propagation();
                }
            });
        },
    )
    .absolute()
    .inset_0();

    // The overlay holds focus for every open panel, so it needs a node for the highlighted
    // row to report focus.
    let mut overlay = div()
        .id("menu-overlay")
        .role(accesskit::Role::Group)
        .relative()
        .w(window.viewport_size().width)
        .h(window.viewport_size().height)
        .key_context(KEY_CONTEXT)
        .font(typography.regular().clone())
        .track_focus(&state.read(cx).focus_handle)
        .child(outside_tracker);
    let collection_focused = state.read(cx).focus_handle.contains_focused(window, cx);
    let deepest = panels.len() - 1;
    for (depth, bounds, entries, highlighted, scroll) in panels {
        overlay = overlay.child(render_panel(
            state.downgrade(),
            state.read(cx).reservation,
            depth,
            bounds,
            entries,
            highlighted,
            hovered_row
                .filter(|(hover_depth, _)| *hover_depth == depth)
                .map(|(_, index)| index),
            style,
            scroll,
            &typography,
            icon_offset,
            collection_focused,
            depth == deepest,
        ));
    }

    let key_state = state.downgrade();
    let up_state = key_state.clone();
    let down_state = key_state.clone();
    let home_state = key_state.clone();
    let end_state = key_state.clone();
    let left_state = key_state.clone();
    let right_state = key_state.clone();
    let activate_state = key_state.clone();
    let dismiss_state = key_state.clone();
    overlay = overlay
        .on_action(move |_: &MoveUp, _, cx| {
            let _ = up_state.update(cx, |state, cx| state.move_selection(-1, cx));
            cx.stop_propagation();
        })
        .on_action(move |_: &MoveDown, _, cx| {
            let _ = down_state.update(cx, |state, cx| state.move_selection(1, cx));
            cx.stop_propagation();
        })
        .on_action(move |_: &MoveHome, _, cx| {
            let _ = home_state.update(cx, |state, cx| state.move_edge(true, cx));
            cx.stop_propagation();
        })
        .on_action(move |_: &MoveEnd, _, cx| {
            let _ = end_state.update(cx, |state, cx| state.move_edge(false, cx));
            cx.stop_propagation();
        })
        .on_action(move |_: &MoveLeft, _, cx| {
            let _ = left_state.update(cx, |state, cx| state.close_submenu(cx));
            cx.stop_propagation();
        })
        .on_action(move |_: &MoveRight, _, cx| {
            let _ = right_state.update(cx, |state, cx| state.open_submenu(cx));
            cx.stop_propagation();
        })
        .on_action(move |_: &Activate, window, cx| {
            let activation = activate_state
                .read_with(cx, |state, _| state.current_activation())
                .ok()
                .flatten();
            if let Some(activation) = activation {
                activate_menu(
                    &activate_state,
                    &activation,
                    MenuActivationSource::Keyboard,
                    window,
                    cx,
                );
            } else {
                let _ = activate_state.update(cx, |state, cx| state.open_submenu(cx));
            }
            cx.stop_propagation();
        })
        .on_action(move |_: &Dismiss, window, cx| {
            dismiss_menu(&dismiss_state, MenuCloseReason::Escape, true, window, cx);
            cx.stop_propagation();
        })
        .on_key_down(move |event: &KeyDownEvent, _, cx| {
            if event.keystroke.modifiers.control
                || event.keystroke.modifiers.alt
                || event.keystroke.modifiers.platform
                || event.keystroke.modifiers.function
            {
                return;
            }
            if let Some(text) = event.keystroke.key_char.as_deref().or_else(|| {
                (event.keystroke.key.chars().count() == 1).then_some(event.keystroke.key.as_str())
            }) {
                let _ = key_state.update(cx, |state, cx| state.typeahead(text, Instant::now(), cx));
                cx.stop_propagation();
            }
        });

    anchored()
        .anchor(Anchor::TopLeft)
        .position(point(px(0.0), px(0.0)))
        .snap_to_window()
        .child(overlay)
        .into_any_element()
}

#[expect(
    clippy::too_many_arguments,
    reason = "one recursive overlay renderer consumes placement, state, style, and typography"
)]
fn render_panel(
    state: WeakEntity<MenuState>,
    reservation: Option<MenuReservation>,
    depth: usize,
    bounds: Bounds<Pixels>,
    entries: Vec<InternalEntry>,
    highlighted: Option<usize>,
    hovered: Option<usize>,
    style: MenuStyle,
    scroll: ScrollHandle,
    typography: &crate::ControlTypography,
    icon_offset: Pixels,
    collection_focused: bool,
    deepest: bool,
) -> AnyElement {
    let panel_selector: SharedString = format!("menu-panel-{depth}").into();
    let panel_debug_selector = panel_selector.clone();
    let panel = div()
        .id(panel_selector)
        .role(accesskit::Role::Menu)
        .debug_selector(move || panel_debug_selector.to_string())
        .absolute()
        .left(bounds.left())
        .top(bounds.top())
        .w(bounds.size.width)
        .h(bounds.size.height)
        .text_size(style.metrics.font_size)
        .line_height(style.metrics.label_line_height)
        .block_mouse_except_scroll()
        .cursor_default();
    let mut content = div()
        .id(("menu-panel-scroll", depth))
        .absolute()
        .top(style.metrics.panel_padding)
        .bottom(style.metrics.panel_padding)
        .left_0()
        .right_0()
        .overflow_y_scroll()
        .track_scroll(&scroll);

    let columns = panel_leading_columns(&entries);
    for (index, entry) in entries.into_iter().enumerate() {
        match entry.kind {
            InternalEntryKind::Separator => {
                content = content.child(
                    div()
                        .h(style.metrics.separator_height)
                        .mx(style.metrics.panel_padding)
                        .flex()
                        .items_center()
                        .child(
                            div()
                                .h(style.metrics.separator_thickness)
                                .w_full()
                                .bg(style.shell.divider()),
                        ),
                );
            }
            InternalEntryKind::Heading(label) => {
                content = content.child(
                    div()
                        .h(style.metrics.section_height)
                        .pl(content_leading_inset(style.metrics, columns))
                        .pr(style.metrics.horizontal_padding + style.metrics.panel_padding)
                        .flex()
                        .items_center()
                        .text_color(style.paint.muted)
                        .text_size(style.metrics.section_font_size)
                        .line_height(style.metrics.section_line_height)
                        .font(typography.section_font().clone())
                        .child(
                            div()
                                .id(SharedString::from(format!("menu-heading-{index}")))
                                .role(accesskit::Role::Heading)
                                .aria_label(label.clone())
                                .child(label),
                        ),
                );
            }
            InternalEntryKind::Item {
                label,
                disabled,
                destructive,
                shortcut,
                icon,
                mark,
                debug_selector,
                activate,
                extra,
            } => {
                let activation = (!extra.informational).then_some(activate);
                content = content.child(render_row(
                    state.clone(),
                    reservation,
                    depth,
                    index,
                    label,
                    disabled,
                    destructive,
                    shortcut,
                    extra,
                    icon,
                    mark,
                    columns,
                    debug_selector,
                    false,
                    activation,
                    highlighted == Some(index),
                    hovered == Some(index),
                    style,
                    typography,
                    icon_offset,
                    collection_focused,
                    deepest,
                ));
            }
            InternalEntryKind::Submenu {
                label,
                disabled,
                destructive,
                shortcut,
                icon,
                debug_selector,
                extra,
                ..
            } => {
                content = content.child(render_row(
                    state.clone(),
                    reservation,
                    depth,
                    index,
                    label,
                    disabled,
                    destructive,
                    shortcut,
                    extra,
                    icon,
                    EntryMark::None,
                    columns,
                    debug_selector,
                    true,
                    None,
                    highlighted == Some(index),
                    hovered == Some(index),
                    style,
                    typography,
                    icon_offset,
                    collection_focused,
                    deepest,
                ));
            }
        }
    }
    style.shell.mount(panel.child(content)).into_any_element()
}

#[expect(
    clippy::too_many_arguments,
    reason = "the private renderer receives one normalized semantic row snapshot"
)]
fn render_row(
    state: WeakEntity<MenuState>,
    reservation: Option<MenuReservation>,
    depth: usize,
    index: usize,
    label: SharedString,
    disabled: bool,
    destructive: bool,
    shortcut: Option<SharedString>,
    extra: RowExtra,
    icon: Option<RowIconBuilder>,
    mark: EntryMark,
    columns: LeadingColumns,
    debug_selector: Option<String>,
    submenu: bool,
    activation: Option<InternalActivation>,
    highlighted: bool,
    hovered: bool,
    style: MenuStyle,
    typography: &crate::ControlTypography,
    icon_offset: Pixels,
    collection_focused: bool,
    deepest: bool,
) -> AnyElement {
    let rows = if destructive {
        style.paint.destructive_rows
    } else {
        style.paint.rows
    };
    let row_paint = resolve_row_paint(rows, !disabled, highlighted, hovered, collection_focused);
    let foreground = if hovered && !disabled && !destructive {
        style.paint.hover_foreground
    } else {
        row_foreground(style.paint, disabled, destructive, highlighted)
    };
    let secondary_foreground = if hovered && !disabled && !destructive {
        style.paint.hover_foreground
    } else {
        row_secondary_foreground(style.paint, disabled, destructive, highlighted)
    };
    let foreground = row_paint.map_or(foreground, |paint| paint.foreground);
    let secondary_foreground = row_paint.map_or(secondary_foreground, |paint| paint.secondary);
    let icon_foreground = row_paint.map_or(foreground, |paint| paint.icon);
    let hover_state = state.clone();
    let press_state = state.clone();
    let pointer_state = state;
    let row_selector = debug_selector.unwrap_or_else(|| label.to_string());
    let informational = extra.informational;
    let (role, toggled) = match mark {
        EntryMark::None if informational => (accesskit::Role::Label, None),
        EntryMark::None => (accesskit::Role::MenuItem, None),
        EntryMark::Checkbox(checked) => (accesskit::Role::MenuItemCheckBox, Some(checked)),
        EntryMark::Radio { selected, .. } => (accesskit::Role::MenuItemRadio, Some(selected)),
    };
    let press_activation = activation.clone();
    let label_selector = format!("{row_selector}-label");
    let mark_selector = format!("{row_selector}-mark");
    let icon_selector = format!("{row_selector}-icon");
    let shortcut_selector = format!("{row_selector}-shortcut");
    let detail_selector = format!("{row_selector}-detail");
    let tooltip_id: SharedString = format!("{row_selector}-tooltip").into();
    let mut row = div()
        .id(index)
        .role(role)
        .aria_label(label.clone())
        .aria_disabled(disabled)
        .when_some(extra.description.clone(), |row, description| {
            row.aria_description(description)
        })
        .when_some(toggled, |row, toggled| {
            row.aria_toggled(accesskit::Toggled::from(toggled))
        })
        .when_some(shortcut.clone(), |row, shortcut| {
            row.aria_keyshortcuts(shortcut)
        })
        // The overlay holds keyboard focus while arrows move the highlight between rows of the
        // deepest open panel. Parent panels keep their highlight only to show the open path.
        .when(highlighted && collection_focused && deepest, |row| {
            row.aria_active_descendant()
        })
        .when(
            !disabled && (press_activation.is_some() || submenu),
            |row| {
                row.on_a11y_action(accesskit::Action::Click, move |_, window, cx| {
                    if let Some(activation) = &press_activation {
                        activate_menu(
                            &press_state,
                            activation,
                            MenuActivationSource::Accessibility,
                            window,
                            cx,
                        );
                    } else if submenu {
                        let _ = press_state.update(cx, |state, cx| {
                            state.invalidate_submenu_task();
                            state.open_submenu_at(depth, index, cx);
                        });
                    }
                })
            },
        )
        .debug_selector(move || row_selector)
        .relative()
        .h(style.metrics.row_height)
        .mx(style.metrics.panel_padding)
        .px(style.metrics.horizontal_padding)
        .flex()
        .items_center()
        .gap(style.metrics.gap)
        .rounded(row_corner_radius(style.metrics))
        .font(typography.regular().clone())
        .text_color(foreground)
        .cursor_default()
        .when(highlighted, |row| row.bg(style.paint.selected_background))
        .when(hovered && !disabled, |row| {
            row.bg(style.paint.hover_background)
        })
        .when_some(row_paint, |row, paint| {
            row.bg(paint.background)
                .border(style.metrics.border_width)
                .border_color(paint.border)
        })
        .when(!disabled, |row| {
            row.on_hover(move |hovered, _, cx| {
                let _ = hover_state.update(cx, |state, cx| {
                    state.pointer_hover(depth, index, *hovered, cx)
                });
            })
        });
    let mark = mark_icon(mark).map(|indicator| {
        div()
            .debug_selector(move || mark_selector)
            .child(Icon::new(
                indicator,
                style.metrics.icon_size,
                icon_foreground,
            ))
            .into_any_element()
    });
    let icon = icon.map(|icon| {
        div()
            .debug_selector(move || icon_selector)
            .child(icon(icon_foreground, style.metrics.icon_size))
            .into_any_element()
    });
    let leading = columns
        .render(style.metrics.leading_column_metrics(), mark, icon)
        .map(|columns| columns.relative().top(icon_offset));
    // A row with a detail keeps its label whole and truncates the detail, because the label
    // names what the row acts on, unless the label yields to a detail that says what choosing
    // the row does.
    let keeps_label = extra.detail.is_some() && !extra.label_yields;
    let keeps_detail = extra.detail.is_some() && extra.label_yields;
    row = row
        .children(leading)
        .child(
            div()
                .debug_selector(move || label_selector)
                .min_w_0()
                .flex_grow(1.0)
                .when(keeps_label, |label| label.flex_shrink_0())
                .truncate()
                .when(informational, |label| {
                    label.text_color(secondary_foreground)
                })
                .child(label),
        )
        .when_some(extra.detail, |row, detail| {
            row.child(
                div()
                    .id(SharedString::from(detail_selector.clone()))
                    .role(accesskit::Role::Label)
                    .aria_label(detail.clone())
                    .debug_selector(move || detail_selector)
                    .min_w_0()
                    .when(keeps_detail, |detail| detail.flex_shrink_0())
                    .truncate()
                    .text_color(secondary_foreground)
                    .child(detail),
            )
        })
        .when_some(shortcut, |row, shortcut| {
            row.child(
                div()
                    .debug_selector(move || shortcut_selector)
                    .text_size(style.metrics.shortcut_font_size)
                    .line_height(style.metrics.shortcut_line_height)
                    .font(menu_shortcut_font(typography).clone())
                    .text_color(secondary_foreground)
                    .child(crate::ShortcutLabel::new(shortcut)),
            )
        })
        .when(submenu, |row| {
            row.child(div().relative().top(icon_offset).child(Icon::new(
                IconName::ChevronRight,
                style.metrics.icon_size,
                icon_foreground,
            )))
        });
    if !disabled {
        let hover_state = pointer_state.clone();
        let down_state = pointer_state.clone();
        let move_state = pointer_state.clone();
        let up_state = pointer_state;
        let pointer_tracker = canvas(
            |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
            move |_, hitbox, window, cx| {
                // Layout or submenu replacement can move a row without a pointer event.
                let actually_hovered = hitbox.is_hovered(window);
                if actually_hovered != hovered {
                    let hover_state = hover_state.clone();
                    cx.defer(move |cx| {
                        let _ = hover_state.update(cx, |state, cx| {
                            if !state.open {
                                return;
                            }
                            if actually_hovered {
                                state.hovered_row = Some((depth, index));
                            } else if state.hovered_row == Some((depth, index)) {
                                state.hovered_row = None;
                            } else {
                                return;
                            }
                            cx.notify();
                        });
                    });
                }
                let down_hitbox = hitbox.clone();
                let move_hitbox = hitbox.clone();
                window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                    if !phase.capture()
                        || event.button != MouseButton::Left
                        || !down_hitbox.is_hovered(window)
                    {
                        return;
                    }
                    window.prevent_default();
                    let _ = down_state.update(cx, |state, _| {
                        state.pointer_down(event.button, depth, index)
                    });
                    cx.stop_propagation();
                });
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                    if phase.capture() {
                        let hovered = move_hitbox.is_hovered(window);
                        let _ = move_state.update(cx, |state, _| {
                            state.pointer_drag_over(event.pressed_button, depth, index, hovered);
                        });
                    }
                });
                window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                    if !phase.capture() || !hitbox.is_hovered(window) {
                        return;
                    }
                    let matched = up_state
                        .update(cx, |state, _| state.pointer_up(event.button, depth, index))
                        .unwrap_or(false);
                    if !matched {
                        return;
                    }
                    window.prevent_default();
                    if let Some(activation) = &activation {
                        activate_menu(
                            &up_state,
                            activation,
                            MenuActivationSource::Pointer,
                            window,
                            cx,
                        );
                    } else if submenu {
                        let _ = up_state.update(cx, |state, cx| {
                            state.invalidate_submenu_task();
                            state.open_submenu_at(depth, index, cx);
                        });
                    }
                    cx.stop_propagation();
                });
            },
        )
        .absolute()
        .inset_0();
        row = row.child(pointer_tracker);
    }
    match extra.description {
        Some(description) => crate::Tooltip::new(tooltip_id, description)
            .menu_parent(reservation)
            .attach(row, crate::TooltipTargetVisibility::Visible)
            .disabled(disabled)
            .into_any_element(),
        None => row.into_any_element(),
    }
}

fn resolve_row_paint(
    rows: Option<crate::ListRowPaints>,
    enabled: bool,
    selected: bool,
    hovered: bool,
    collection_focused: bool,
) -> Option<crate::ListRowPaint> {
    rows.map(|rows| rows.resolve_for_collection(enabled, selected, hovered, collection_focused))
}

/// Checkboxes, radio options, and Picker selections share one checkmark, matching the ComboBox
/// popup and the Operating-System menus they stand beside.
fn mark_icon(mark: EntryMark) -> Option<IconName> {
    match mark {
        EntryMark::Checkbox(true) | EntryMark::Radio { selected: true, .. } => {
            Some(IconName::Check)
        }
        EntryMark::None
        | EntryMark::Checkbox(false)
        | EntryMark::Radio {
            selected: false, ..
        } => None,
    }
}

fn trigger_foregrounds(paint: MenuPaint, enabled: bool) -> (Rgba, Rgba) {
    if enabled {
        (paint.foreground, paint.muted)
    } else {
        (paint.disabled, paint.disabled)
    }
}

fn row_foreground(paint: MenuPaint, disabled: bool, destructive: bool, highlighted: bool) -> Rgba {
    if disabled {
        paint.disabled
    } else if destructive {
        paint.destructive
    } else if highlighted {
        paint.selected_foreground
    } else {
        paint.foreground
    }
}

fn row_secondary_foreground(
    paint: MenuPaint,
    disabled: bool,
    destructive: bool,
    highlighted: bool,
) -> Rgba {
    if disabled {
        paint.disabled
    } else if destructive {
        paint.destructive
    } else if highlighted {
        paint.selected_foreground
    } else {
        paint.muted
    }
}

fn row_corner_radius(metrics: MenuMetrics) -> Pixels {
    // Keep the inset highlight concentric with the outer panel instead of reusing the outer radius.
    (metrics.corner_radius - metrics.panel_padding).max(px(0.0))
}

fn content_leading_inset(metrics: MenuMetrics, columns: LeadingColumns) -> Pixels {
    metrics.panel_padding
        + metrics.horizontal_padding
        + columns.label_offset(metrics.leading_column_metrics(), metrics.gap)
}

/// A panel reserves the checkmark column when it holds a checkbox or radio entry, checked or not,
/// so toggling never moves its labels. It reserves the icon column when any entry has an icon.
fn panel_leading_columns(entries: &[InternalEntry]) -> LeadingColumns {
    let (state, icon) =
        entries
            .iter()
            .fold((false, false), |(state, icon), entry| match &entry.kind {
                InternalEntryKind::Item {
                    mark,
                    icon: row_icon,
                    ..
                } => (
                    state || *mark != EntryMark::None,
                    icon || row_icon.is_some(),
                ),
                InternalEntryKind::Submenu { icon: row_icon, .. } => {
                    (state, icon || row_icon.is_some())
                }
                InternalEntryKind::Separator | InternalEntryKind::Heading(_) => (state, icon),
            });
    LeadingColumns::new(state, icon)
}

/// The panel width that shows every row of `entries` and of their submenus in full.
fn fitted_width(
    entries: &[InternalEntry],
    metrics: MenuMetrics,
    typography: &crate::ControlTypography,
    window: &Window,
) -> Pixels {
    let measure = |text: &SharedString, font: &Font, size: Pixels| {
        let run = TextRun {
            len: text.len(),
            font: font.clone(),
            color: window.text_style().color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        window
            .text_system()
            .shape_line(text.clone(), size, &[run], None)
            .width
            .ceil()
    };
    let regular = typography.regular();
    let columns =
        panel_leading_columns(entries).label_offset(metrics.leading_column_metrics(), metrics.gap);
    // Each side holds the panel's border and padding, then the row's own border and padding.
    let fixed = (metrics.panel_padding + metrics.horizontal_padding + metrics.border_width * 2.0)
        * 2.0
        + columns;
    let trailing = |text: &Option<SharedString>, font: &Font, size: Pixels| {
        text.as_ref()
            .map_or(px(0.0), |text| metrics.gap + measure(text, font, size))
    };
    entries
        .iter()
        .map(|entry| match &entry.kind {
            InternalEntryKind::Item {
                label,
                shortcut,
                extra,
                ..
            } => {
                fixed
                    + measure(label, regular, metrics.font_size)
                    + trailing(&extra.detail, regular, metrics.font_size)
                    + trailing(
                        shortcut,
                        menu_shortcut_font(typography),
                        metrics.shortcut_font_size,
                    )
            }
            InternalEntryKind::Submenu {
                label,
                shortcut,
                extra,
                entries,
                ..
            } => (fixed
                + measure(label, regular, metrics.font_size)
                + trailing(&extra.detail, regular, metrics.font_size)
                + trailing(
                    shortcut,
                    menu_shortcut_font(typography),
                    metrics.shortcut_font_size,
                )
                + metrics.gap
                + metrics.icon_size)
                .max(fitted_width(entries, metrics, typography, window)),
            InternalEntryKind::Heading(label) => {
                fixed + measure(label, typography.section_font(), metrics.section_font_size)
            }
            InternalEntryKind::Separator => px(0.0),
        })
        .fold(px(0.0), Pixels::max)
        .ceil()
}

fn panel_size(entries: &[InternalEntry], metrics: MenuMetrics) -> gpui::Size<Pixels> {
    let content_height = entries.iter().fold(px(0.0), |height, entry| {
        height
            + match entry.kind {
                InternalEntryKind::Separator => metrics.separator_height,
                InternalEntryKind::Heading(_) => metrics.section_height,
                InternalEntryKind::Item { .. } | InternalEntryKind::Submenu { .. } => {
                    metrics.row_height
                }
            }
    });
    size(
        metrics.panel_width,
        content_height + (metrics.panel_padding + metrics.border_width) * 2.0,
    )
}

fn entry_offset(entries: &[InternalEntry], index: usize, metrics: MenuMetrics) -> Pixels {
    entries.iter().take(index).fold(px(0.0), |height, entry| {
        height
            + match entry.kind {
                InternalEntryKind::Separator => metrics.separator_height,
                InternalEntryKind::Heading(_) => metrics.section_height,
                InternalEntryKind::Item { .. } | InternalEntryKind::Submenu { .. } => {
                    metrics.row_height
                }
            }
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use gpui::{Context, Entity, Modifiers, Render, TestAppContext, VisualTestContext, rgba};
    use std::{
        cell::{Cell, RefCell},
        rc::Rc,
    };

    fn test_theme() -> MenuTheme {
        let paint = MenuPaint::new(
            rgba(0xffffffff),
            rgba(0xaaaaaaff),
            rgba(0x777777ff),
            rgba(0x336699ff),
            rgba(0xffffffff),
            rgba(0xff5555ff),
        );
        let metrics = MenuMetrics::new(px(160.0), px(28.0));
        MenuTheme::new(paint, MenuSizes::new(metrics, metrics, metrics))
    }

    fn text_shifted_theme() -> MenuTheme {
        let metrics = MenuMetrics::new(px(160.0), px(28.0))
            .font_sizes(px(17.0), px(11.0))
            .text_geometry(px(23.0), px(15.0), px(17.0), px(5.0));
        MenuTheme::new(
            test_theme().paint,
            MenuSizes::new(metrics, metrics, metrics),
        )
    }

    fn test_shell() -> crate::FloatingShell {
        let surface =
            crate::FloatingSurfacePaint::new(rgba(0x202020ff), rgba(0x404040ff), rgba(0x555555ff));
        crate::FloatingSurfaceTheme::new(
            crate::FloatingSurfacePaints::new(surface, surface),
            rgba(0x00000048).into(),
            rgba(0x00000099),
        )
        .shell(crate::FloatingRole::Popover)
    }

    #[test]
    fn focused_trigger_keeps_its_ordinary_border_below_the_focus_ring() {
        let border = rgba(0x112233ff);
        let focus = rgba(0x445566ff);
        let paint = test_theme()
            .paint
            .trigger(rgba(0), rgba(0), border)
            .focus_border(focus);

        assert_eq!(trigger_edges(paint, true, false), (border, None));
        assert_eq!(trigger_edges(paint, true, true), (border, Some(focus)));
        assert_eq!(trigger_edges(paint, false, true), (border, None));
        assert_eq!(
            trigger_edges(paint.focus_border(rgba(0)), true, true),
            (border, None),
            "an inactive presentation must not submit a transparent focus primitive"
        );
    }

    #[gpui::test]
    fn a_button_menu_matches_the_capsule_combo_button_it_stands_in_for(cx: &mut TestAppContext) {
        struct Capsules;
        impl Render for Capsules {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div()
                    .p(px(16.0))
                    .flex()
                    .flex_col()
                    .items_start()
                    .gap(px(8.0))
                    .child(
                        ComboButton::new("split", "Install", vec![MenuEntry::action("Open", ())])
                            .size(ButtonSize::Small)
                            .shape(ButtonShape::Capsule)
                            .menu_indicator(|color| {
                                div().size(px(4.0)).bg(color).into_any_element()
                            })
                            .debug_selector("split")
                            .on_menu_activate(|_, _, _| {}),
                    )
                    .child(
                        Menu::new(
                            "whole",
                            "Update 2 Machines",
                            vec![MenuEntry::action("Open", ())],
                        )
                        .button_trigger(
                            ButtonVariant::Secondary,
                            ButtonSize::Small,
                            ButtonShape::Capsule,
                        )
                        .debug_selector("whole")
                        .on_activate(|_, _, _| {}),
                    )
            }
        }
        cx.update(super::init);
        cx.set_global(test_theme());
        let paint = crate::ButtonPaint::new(rgba(0x252530ff), rgba(0xcdcdcdff), rgba(0x00000000));
        let variant = ButtonVariantStyle::new(paint, paint, paint, paint);
        let metrics = crate::button::ButtonMetrics::new(px(22.0));
        cx.set_global(crate::button::ButtonTheme::new(
            crate::button::ButtonVariants::new(
                variant, variant, variant, variant, variant, variant, variant,
            ),
            crate::button::ButtonSizes::new(metrics, metrics, metrics, metrics),
            rgba(0x405065ff),
        ));
        let (_, cx) = cx.add_window_view(|_, _| Capsules);
        cx.run_until_parked();
        let primary = cx.debug_bounds("split").unwrap();
        let segment = cx.debug_bounds("split-menu").unwrap();
        let indicator = cx.debug_bounds("combo-button-menu-indicator").unwrap();
        let whole = cx.debug_bounds("whole").unwrap();

        assert_eq!(whole.size.height, primary.size.height);
        assert_ne!(
            whole.size.height,
            test_theme().sizes.resolve(MenuSize::Regular).trigger_height,
            "a button menu must not take the menu trigger's height"
        );
        assert!(
            segment.contains(&indicator.origin) && indicator.top() < segment.center().y,
            "the indicator must mark the menu segment's upper half: {indicator:?} in {segment:?}"
        );

        cx.simulate_click(whole.center(), Modifiers::none());
        cx.run_until_parked();
        assert!(
            cx.update(|window, cx| window_menu_is_open(window, cx)),
            "the whole button must open its menu"
        );
    }

    #[gpui::test]
    fn a_primary_segment_that_opens_the_menu_keeps_both_segments(cx: &mut TestAppContext) {
        struct Split;
        impl Render for Split {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().p(px(16.0)).child(
                    ComboButton::new(
                        "split",
                        "Restarting",
                        vec![MenuEntry::action("Open", ()).debug_selector("split-open")],
                    )
                    .shape(ButtonShape::Capsule)
                    .primary_opens_menu(true)
                    .debug_selector("split")
                    .on_menu_activate(|_, _, _| {}),
                )
            }
        }
        cx.update(super::init);
        cx.set_global(test_theme());
        let paint = crate::ButtonPaint::new(rgba(0x252530ff), rgba(0xcdcdcdff), rgba(0x00000000));
        let variant = ButtonVariantStyle::new(paint, paint, paint, paint);
        let metrics = crate::button::ButtonMetrics::new(px(22.0));
        cx.set_global(crate::button::ButtonTheme::new(
            crate::button::ButtonVariants::new(
                variant, variant, variant, variant, variant, variant, variant,
            ),
            crate::button::ButtonSizes::new(metrics, metrics, metrics, metrics),
            rgba(0x405065ff),
        ));
        let (_, cx) = cx.add_window_view(|_, _| Split);
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("split-menu").is_some(),
            "the menu segment stays"
        );
        assert!(
            cx.debug_bounds("combo-button-divider").is_some(),
            "with its divider"
        );
        let primary = cx.debug_bounds("split").unwrap();
        cx.simulate_click(primary.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("split-open").is_some(),
            "the primary segment opens the menu"
        );
        assert!(cx.debug_bounds("split-menu").is_some());
    }

    #[gpui::test]
    fn menu_triggers_hug_their_title_while_picker_disclosures_trail(cx: &mut TestAppContext) {
        struct Triggers;
        impl Render for Triggers {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div()
                    .p(px(16.0))
                    .flex()
                    .flex_col()
                    .items_start()
                    .gap(px(8.0))
                    .child(
                        Menu::new("hug-menu", "Actions", vec![MenuEntry::action("Open", ())])
                            .debug_selector("hug-menu")
                            .on_activate(|_, _, _| {}),
                    )
                    .child(
                        Picker::new(
                            "reserve-picker",
                            "Choice",
                            1,
                            vec![PickerOption::new(1, "One")],
                        )
                        .unwrap()
                        .debug_selector("reserve-picker")
                        .on_change(|_, _, _| {}),
                    )
            }
        }
        cx.update(super::init);
        cx.set_global(test_theme());
        let (_, cx) = cx.add_window_view(|_, _| Triggers);
        cx.run_until_parked();
        let menu = cx.debug_bounds("hug-menu").unwrap();
        let menu_disclosure = cx.debug_bounds("hug-menu-disclosure").unwrap();
        let picker = cx.debug_bounds("reserve-picker").unwrap();
        let picker_disclosure = cx.debug_bounds("reserve-picker-disclosure").unwrap();
        let trailing = |trigger: Bounds<Pixels>, disclosure: Bounds<Pixels>| {
            trigger.right() - disclosure.right()
        };

        assert!(
            menu.size.width < picker.size.width,
            "a menu trigger must hug its title: menu {:?}, picker {:?}",
            menu.size.width,
            picker.size.width
        );
        assert_eq!(
            trailing(menu, menu_disclosure),
            trailing(picker, picker_disclosure),
            "both disclosures must stand on the trigger's trailing padding"
        );
    }

    #[gpui::test]
    fn focused_ghost_triggers_show_the_ring_over_their_resting_fill(cx: &mut TestAppContext) {
        struct Triggers;
        impl Render for Triggers {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div()
                    .p(px(16.0))
                    .flex()
                    .flex_col()
                    .child(
                        Menu::new("ghost-menu", "Actions", vec![MenuEntry::action("Open", ())])
                            .debug_selector("ghost-menu")
                            .on_activate(|_, _, _| {}),
                    )
                    .child(
                        Picker::new(
                            "ghost-picker",
                            "Choice",
                            1,
                            vec![PickerOption::new(1, "One")],
                        )
                        .unwrap()
                        .debug_selector("ghost-picker")
                        .on_change(|_, _, _| {}),
                    )
            }
        }
        cx.update(super::init);
        let hover = rgba(0x454545ff);
        let mut theme = test_theme();
        theme.paint = theme
            .paint
            .trigger(rgba(0), hover, rgba(0))
            .focus_border(rgba(0x3399ffff));
        cx.set_global(theme);
        let (_, cx) = cx.add_window_view(|_, _| Triggers);
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        for (selector, focus_selector) in [
            ("ghost-menu", "ghost-menu-keyboard-focus"),
            ("ghost-picker", "ghost-picker-keyboard-focus"),
        ] {
            cx.update(|window, cx| window.focus_next(cx));
            cx.run_until_parked();
            let bounds = cx.debug_bounds(selector).unwrap();
            let keyboard_focus = cx.update(|window, cx| window.focused(cx)).unwrap();
            assert!(
                cx.debug_bounds(focus_selector).is_some(),
                "focused {selector} must show the ring"
            );
            cx.update(|window, _| {
                assert!(
                    !window.painted_quads().iter().any(|quad| {
                        quad.bounds.intersect(&quad.content_mask.bounds)
                            == bounds.scale(window.scale_factor())
                            && quad.background == hover.into()
                    }),
                    "focused {selector} must keep its resting fill; the ring states focus"
                );
            });
            cx.simulate_keystrokes("space");
            cx.run_until_parked();
            assert!(cx.update(|window, cx| window_menu_is_open(window, cx)));
            assert!(
                cx.debug_bounds(focus_selector).is_some(),
                "a keyboard-opened {selector} keeps its ring"
            );
            cx.simulate_keystrokes("escape");
            cx.run_until_parked();
            assert!(cx.update(|window, _| keyboard_focus.is_focused(window)));
        }
        for selector in ["ghost-menu", "ghost-picker"] {
            cx.update(|window, cx| window.blur(cx));
            let bounds = cx.debug_bounds(selector).unwrap();
            cx.simulate_click(bounds.center(), Modifiers::none());
            cx.run_until_parked();
            assert!(cx.update(|window, cx| window_menu_is_open(window, cx)));
            crate::focus_ring::settle(cx);
            assert!(
                cx.update(|window, _| {
                    !window.painted_quads().iter().any(|quad| {
                        let color = Rgba::from(quad.border_color);
                        let ring = rgba(0x3399ffff);
                        (color.b - ring.b).abs() < 0.01 && (color.g - ring.g).abs() < 0.01
                    })
                }),
                "a pointer-opened {selector} shows no focus ring"
            );
            cx.simulate_keystrokes("escape");
            cx.simulate_mouse_move(point(px(500.0), px(500.0)), None, Modifiers::none());
            // The trigger under the still pointer took its hover at once as the menu closed, and
            // eases out after the pointer leaves.
            crate::hover_fade::settle(cx);
            assert!(cx.update(|window, cx| window.focused(cx).is_none()));
            cx.update(|window, _| {
                assert!(
                    !window.painted_quads().iter().any(|quad| {
                        quad.bounds.intersect(&quad.content_mask.bounds)
                            == bounds.scale(window.scale_factor())
                            && quad.background == hover.into()
                    }),
                    "dismissed {selector} must not retain ghost focus fill"
                );
            });
        }
    }

    #[gpui::test]
    fn focused_trigger_submits_an_unclipped_outset_ring(cx: &mut TestAppContext) {
        struct InsetTrigger;
        impl Render for InsetTrigger {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().p(px(16.0)).child(
                    div().w(px(180.0)).child(
                        Menu::new("ring-menu", "Actions", vec![MenuEntry::action("Open", ())])
                            .debug_selector("menu-trigger")
                            .on_activate(|_, _, _| {}),
                    ),
                )
            }
        }
        cx.update(super::init);
        let ordinary = rgba(0x123456ff);
        let focus = rgba(0xabcdefef);
        let mut theme = test_theme();
        theme.paint = theme
            .paint
            .trigger(rgba(0), rgba(0), ordinary)
            .focus_border(focus);
        cx.set_global(theme);
        let (_, cx) = cx.add_window_view(|_, _| InsetTrigger);
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        cx.update(|window, cx| window.focus_next(cx));
        crate::focus_ring::settle(cx);

        let trigger = cx
            .debug_bounds("menu-trigger")
            .expect("menu trigger should reach the scene");
        let ring = cx
            .debug_bounds("menu-trigger-keyboard-focus")
            .expect("focused menu trigger should submit its outline");
        // The ring reaches 3pt past the fill, which the trigger's 1pt border insets.
        let outset = px(2.0);
        assert!(
            ring.left() == trigger.left() - outset
                && ring.top() == trigger.top() - outset
                && ring.right() == trigger.right() + outset
                && ring.bottom() == trigger.bottom() + outset,
            "trigger={trigger:?}; ring={ring:?}"
        );
        assert!(
            cx.update(|_, cx| crate::floating_surface::shell(MENU_ROLE, cx).content_inset())
                > px(0.0),
            "the regression must exercise the ordinary nonzero popover content inset"
        );
        cx.update(|window, _| {
            let scale = window.scale_factor();
            let quads = window.painted_quads();
            let visible = |color: Rgba| {
                quads
                    .iter()
                    .filter(|quad| quad.border_color == color.into())
                    .map(|quad| quad.bounds.intersect(&quad.content_mask.bounds))
                    .reduce(|bounds, next| bounds.union(&next))
            };
            assert_eq!(
                visible(ordinary),
                None,
                "the band hides the ordinary border"
            );
            assert_eq!(visible(focus), Some(ring.scale(scale)));
        });
    }

    fn row_paint(seed: u32) -> crate::ListRowPaint {
        let colors = [seed, seed + 1, seed + 2, seed + 3, seed + 4, seed + 5].map(rgba);
        crate::ListRowPaint::new(
            colors[0], colors[1], colors[2], colors[3], colors[4], colors[5],
        )
    }

    #[gpui::test]
    fn renderer_should_reach_selected_hovered_row_paint(cx: &mut TestAppContext) {
        let normal = row_paint(10);
        let hovered = row_paint(20);
        let selected = row_paint(30);
        let selected_hovered = row_paint(40);
        let disabled = row_paint(50);
        let rows = crate::ListRowPaints::new(
            normal,
            hovered,
            selected,
            selected_hovered,
            disabled,
            disabled,
        );

        assert_eq!(
            resolve_row_paint(Some(rows), true, true, true, true),
            Some(selected_hovered)
        );

        let (_root, _events, cx) = menu_window(cx);
        let mut theme = test_theme();
        theme.paint = theme.paint.rows(rows);
        cx.update(|window, cx| {
            cx.set_global(theme);
            window.refresh();
        });
        cx.run_until_parked();
        let trigger = cx
            .debug_bounds("menu-trigger")
            .expect("mounted menu trigger");
        cx.simulate_click(trigger.center(), Modifiers::none());
        cx.run_until_parked();
        let row = cx.debug_bounds("open-entry").expect("mounted selected row");
        let assert_row_paint = |expected: crate::ListRowPaint,
                                row: Bounds<Pixels>,
                                cx: &mut VisualTestContext| {
            cx.update(|window, _| {
                let quads = window.painted_quads();
                let background = quads
                    .iter()
                    .filter(|quad| quad.background == gpui::Background::from(expected.background))
                    .map(|quad| quad.bounds.intersect(&quad.content_mask.bounds))
                    .reduce(|bounds, next| bounds.union(&next));
                let border = quads
                    .iter()
                    .filter(|quad| quad.border_color == expected.border.into())
                    .map(|quad| quad.bounds.intersect(&quad.content_mask.bounds))
                    .reduce(|bounds, next| bounds.union(&next));
                let painted_row = Some(row.scale(window.scale_factor()));
                assert_eq!(
                    background, painted_row,
                    "the mounted row must paint the authored background"
                );
                assert_eq!(
                    border, painted_row,
                    "the mounted row must paint the authored border"
                );
            });
        };
        assert_row_paint(selected, row, cx);

        cx.simulate_mouse_move(row.center(), None, Modifiers::none());
        cx.run_until_parked();
        assert_row_paint(selected_hovered, row, cx);
    }

    fn inert(label: &str, disabled: bool) -> InternalEntry {
        InternalEntry {
            kind: InternalEntryKind::Item {
                label: label.to_owned().into(),
                disabled,
                destructive: false,
                shortcut: None,
                icon: None,
                mark: EntryMark::None,
                debug_selector: None,
                activate: Rc::new(|_, _, _| {}),
                extra: RowExtra::default(),
            },
        }
    }

    #[gpui::test]
    fn informational_entries_keep_their_menu_open_but_never_activate(cx: &mut TestAppContext) {
        use crate::a11y_testing::{A11yTree, supports};

        struct InformationRoot {
            activations: Rc<Cell<usize>>,
        }

        impl Render for InformationRoot {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let activations = self.activations.clone();
                let info = MenuEntry::action("penguin installed 0.9", ())
                    .informational()
                    .debug_selector("information-entry");
                Menu::new(
                    "information-menu",
                    "Updates",
                    vec![MenuEntry::submenu("Recent", vec![info])],
                )
                .debug_selector("information-menu")
                .on_activate(move |_, _, _| activations.set(activations.get() + 1))
            }
        }

        cx.update(super::init);
        cx.set_global(test_theme());
        let activations = Rc::new(Cell::new(0));
        let root_activations = activations.clone();
        let (_, cx) = cx.add_window_view(move |_, _| InformationRoot {
            activations: root_activations,
        });
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        let trigger = cx.debug_bounds("information-menu").expect("menu trigger");
        cx.simulate_click(trigger.center(), Modifiers::none());
        cx.run_until_parked();

        // A submenu holding only information still opens, and the keyboard reaches its row.
        cx.simulate_keystrokes("right");
        cx.run_until_parked();
        let tree = A11yTree::read(cx);
        assert_eq!(
            tree.focused().expect("a highlighted row")["aria"]["label"],
            "penguin installed 0.9"
        );
        assert!(!supports(
            tree.node("penguin installed 0.9"),
            gpui::accesskit::Action::Click
        ));

        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(activations.get(), 0, "Return must not activate information");
        assert!(cx.update(|window, cx| window_menu_is_open(window, cx)));

        let row = cx
            .debug_bounds("information-entry")
            .expect("the information row stays presented");
        cx.simulate_click(row.center(), Modifiers::none());
        cx.run_until_parked();
        assert_eq!(
            activations.get(),
            0,
            "a click must not activate information"
        );
        assert!(cx.update(|window, cx| window_menu_is_open(window, cx)));
        assert!(cx.debug_bounds("information-entry").is_some());
    }

    #[test]
    fn navigation_should_wrap_and_skip_nonselectable_entries() {
        let entries = vec![
            inert("Disabled", true),
            InternalEntry {
                kind: InternalEntryKind::Separator,
            },
            inert("One", false),
            inert("Two", false),
        ];
        assert_eq!(first_selectable(&entries), Some(2));
        assert_eq!(adjacent_selectable(&entries, Some(3), 1), Some(2));
        assert_eq!(adjacent_selectable(&entries, Some(2), -1), Some(3));
    }

    #[test]
    fn typeahead_should_cycle_repeated_characters_and_extend_mixed_prefixes() {
        let start = Instant::now();
        let mut buffer = String::new();
        let mut last = None;

        assert_eq!(
            update_typeahead(&mut buffer, &mut last, "a", start),
            Some(("a".to_owned(), false))
        );
        assert_eq!(
            update_typeahead(
                &mut buffer,
                &mut last,
                "a",
                start + Duration::from_millis(10)
            ),
            Some(("a".to_owned(), true))
        );
        assert_eq!(
            update_typeahead(
                &mut buffer,
                &mut last,
                "l",
                start + Duration::from_millis(20)
            ),
            Some(("al".to_owned(), false))
        );
        assert_eq!(
            update_typeahead(
                &mut buffer,
                &mut last,
                "b",
                start + TYPEAHEAD_RESET + Duration::from_millis(21),
            ),
            Some(("b".to_owned(), false))
        );
    }

    #[test]
    fn typeahead_match_should_wrap_and_skip_disabled_entries() {
        let entries = vec![
            inert("Alpha", true),
            inert("Alpine", false),
            inert("Beta", false),
            inert("Atlas", false),
        ];

        assert_eq!(find_typeahead_match(&entries, Some(3), "a", true), Some(1));
        assert_eq!(
            find_typeahead_match(&entries, Some(1), "at", false),
            Some(3)
        );
    }

    #[test]
    fn size_catalog_should_preserve_three_bounded_widths() {
        let paint = test_theme().paint;
        let sizes = MenuSizes::new(
            MenuMetrics::new(px(208.0), px(28.0)),
            MenuMetrics::new(px(220.0), px(28.0)),
            MenuMetrics::new(px(248.0), px(28.0)),
        );
        let theme = MenuTheme::new(paint, sizes);

        assert_eq!(
            theme
                .resolve(MenuSize::Small, test_shell())
                .metrics
                .panel_width,
            px(208.0)
        );
        assert_eq!(
            theme
                .resolve(MenuSize::Regular, test_shell())
                .metrics
                .panel_width,
            px(220.0)
        );
        assert_eq!(
            theme
                .resolve(MenuSize::Wide, test_shell())
                .metrics
                .panel_width,
            px(248.0)
        );
    }

    #[test]
    fn selected_checkbox_and_radio_marks_use_check() {
        assert!(mark_icon(EntryMark::None).is_none());
        assert!(mark_icon(EntryMark::Checkbox(false)).is_none());
        assert!(matches!(
            mark_icon(EntryMark::Checkbox(true)),
            Some(IconName::Check)
        ));
        assert!(
            mark_icon(EntryMark::Radio {
                selected: false,
                index: 0,
            })
            .is_none()
        );
        assert!(matches!(
            mark_icon(EntryMark::Radio {
                selected: true,
                index: 0,
            }),
            Some(IconName::Check)
        ));
    }

    #[test]
    fn trigger_and_row_fallback_foregrounds_follow_state() {
        let mut paint = test_theme().paint;
        paint.foreground = rgba(0x112233ff);
        paint.selected_foreground = rgba(0xaabbccff);

        assert_eq!(
            trigger_foregrounds(paint, true),
            (paint.foreground, paint.muted)
        );
        assert_eq!(
            trigger_foregrounds(paint, false),
            (paint.disabled, paint.disabled)
        );
        assert_eq!(row_foreground(paint, false, false, false), paint.foreground);
        assert_eq!(
            row_foreground(paint, false, false, true),
            paint.selected_foreground
        );
        assert_eq!(row_foreground(paint, true, false, true), paint.disabled);
        assert_eq!(row_foreground(paint, false, true, true), paint.destructive);
        assert_eq!(
            row_secondary_foreground(paint, false, true, true),
            paint.destructive
        );
        assert_eq!(
            row_secondary_foreground(paint, false, false, true),
            paint.selected_foreground
        );
    }

    #[gpui::test]
    fn panel_contains_independently_sized_rows_and_separator(cx: &mut TestAppContext) {
        let (_, cx) = open_columns_menu(
            cx,
            vec![
                MenuEntry::action("First", "first").debug_selector("extent-menu-first"),
                MenuEntry::action("Second", "second").debug_selector("extent-menu-second"),
                MenuEntry::separator(),
                MenuEntry::action("Third", "third").debug_selector("extent-menu-third"),
            ],
        );
        let panel = cx.debug_bounds("menu-panel-0").expect("panel");
        let first = cx.debug_bounds("extent-menu-first").expect("first row");
        let second = cx.debug_bounds("extent-menu-second").expect("second row");
        let third = cx.debug_bounds("extent-menu-third").expect("third row");
        assert_eq!(first.size.height, px(28.0));
        assert_eq!(second.size.height, px(28.0));
        assert_eq!(third.size.height, px(28.0));
        assert_eq!(second.top(), first.bottom());
        assert_eq!(third.top() - second.bottom(), px(9.0));
        assert_eq!(first.top() - panel.top(), px(5.0));
        assert_eq!(panel.bottom() - third.bottom(), px(5.0));
        assert_eq!(first.left() - panel.left(), px(5.0));
        assert_eq!(panel.right() - first.right(), px(5.0));
        assert_eq!(panel.size.height, px(103.0));
        cx.update(|window, _| {
            let first = first.scale(window.scale_factor());
            // GPUI paints a rounded quad as an interior rectangle and edge strips. The strips
            // carry the corner radii.
            let rows = window
                .painted_quads()
                .into_iter()
                .filter(|quad| quad.bounds == first && quad.corner_radii != Default::default())
                .collect::<Vec<_>>();
            assert!(!rows.is_empty(), "the highlighted row must reach the scene");
            let radius = px(6.0).scale(window.scale_factor());
            for quad in rows {
                assert_eq!(
                    [
                        quad.corner_radii.top_left,
                        quad.corner_radii.top_right,
                        quad.corner_radii.bottom_right,
                        quad.corner_radii.bottom_left
                    ],
                    [radius; 4],
                    "row corners must use the independent 6 px inset radius"
                );
            }
        });
    }

    pub(crate) fn consumer_fonts(typography: &crate::ControlTypography) -> Vec<gpui::Font> {
        vec![super::menu_shortcut_font(typography).clone()]
    }

    #[test]
    fn picker_should_normalize_duplicate_current_values_to_one_selected_option() {
        let picker = Picker::new(
            "picker",
            "Picker",
            2,
            vec![
                PickerOption::new(2, "First Two"),
                PickerOption::new(2, "Second Two"),
            ],
        )
        .unwrap_or_else(|error| panic!("valid picker rejected: {error}"));
        let selected = picker
            .core
            .entries
            .iter()
            .filter(|entry| {
                matches!(
                    &entry.kind,
                    MenuEntryKind::Item(MenuItem {
                        mark: EntryMark::Radio { selected: true, .. },
                        ..
                    })
                )
            })
            .count();

        assert_eq!((picker.selected_label.as_ref(), selected), ("First Two", 1));
        let rows: Vec<_> = picker
            .core
            .entries
            .iter()
            .map(|entry| match &entry.kind {
                MenuEntryKind::Item(MenuItem {
                    label,
                    mark: EntryMark::Radio { selected, index },
                    ..
                }) => (label.as_ref(), *selected, *index),
                _ => panic!("picker did not create a radio row"),
            })
            .collect();
        assert_eq!(rows, [("First Two", true, 0), ("Second Two", false, 1)]);
    }

    #[test]
    fn picker_should_reject_an_empty_option_list() {
        let result = Picker::new("picker", "Picker", 1_u8, Vec::new());

        assert!(matches!(result, Err(PickerBuildError::EmptyOptions)));
    }

    struct TestRoot {
        events: Rc<RefCell<Vec<MenuActivation<&'static str>>>>,
        other_focus: FocusHandle,
        icon_color: Rc<Cell<Rgba>>,
    }
    impl Render for TestRoot {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let events = self.events.clone();
            let icon_color = self.icon_color.clone();
            div()
                .size_full()
                .child(div().track_focus(&self.other_focus).child("Other"))
                .child(
                    Menu::new(
                        "test-menu",
                        "Actions",
                        vec![
                            MenuEntry::action("Disabled", "disabled")
                                .disabled(true)
                                .debug_selector("disabled-entry"),
                            MenuEntry::action("Open", "open")
                                .icon(move |foreground, size| {
                                    icon_color.set(foreground);
                                    div()
                                        .debug_selector(|| "open-entry-icon".to_owned())
                                        .size(size)
                                        .bg(foreground)
                                        .into_any_element()
                                })
                                .debug_selector("open-entry"),
                            MenuEntry::action("Close", "close"),
                            MenuEntry::action("Inspect", "inspect"),
                        ],
                    )
                    .debug_selector("menu-trigger")
                    .on_activate(move |event, _, _| events.borrow_mut().push(event.clone())),
                )
        }
    }

    type TestMenuWindow<'a> = (
        Entity<TestRoot>,
        Rc<RefCell<Vec<MenuActivation<&'static str>>>>,
        &'a mut VisualTestContext,
    );

    fn menu_window(cx: &mut TestAppContext) -> TestMenuWindow<'_> {
        cx.update(super::init);
        cx.set_global(test_theme());
        let events = Rc::new(RefCell::new(Vec::new()));
        let root_events = events.clone();
        let (root, cx) = cx.add_window_view(move |_, cx| TestRoot {
            events: root_events,
            other_focus: cx.focus_handle().tab_stop(true),
            icon_color: Rc::new(Cell::new(rgba(0))),
        });
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        (root, events, cx)
    }

    #[gpui::test]
    fn menu_descriptions_show_after_hover_and_close_with_their_menu(cx: &mut TestAppContext) {
        struct DescribedMenu;
        impl Render for DescribedMenu {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                crate::TooltipLayer::new(
                    div()
                        .size_full()
                        .p(px(20.0))
                        .flex()
                        .gap(px(40.0))
                        .child(
                            Menu::new(
                                "described-menu",
                                "Updates",
                                vec![
                                    MenuEntry::action("Restart pending", ())
                                        .description("Restarts when nothing is running.")
                                        .debug_selector("described-entry"),
                                ],
                            )
                            .debug_selector("described-trigger")
                            .on_activate(|_, _, _| {}),
                        )
                        .child(
                            crate::Tooltip::new("underlying-target", "Underlying help")
                                .debug_selector("underlying-tooltip")
                                .attach(
                                    div()
                                        .id("underlying-control")
                                        .debug_selector(|| "underlying-control".to_owned())
                                        .w(px(80.0))
                                        .h(px(24.0)),
                                    crate::TooltipTargetVisibility::Visible,
                                ),
                        ),
                )
            }
        }

        cx.update(super::init);
        cx.update(crate::tooltip::init);
        cx.set_global(test_theme());
        cx.set_global(crate::TooltipTheme::new(
            crate::TooltipPaint::new(rgba(0xffffffff), rgba(0xaaaaaaff), rgba(0xccccccff)),
            crate::TooltipMetrics::new(px(320.0)),
        ));
        let (_, cx) = cx.add_window_view(|_, _| DescribedMenu);
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        let trigger = cx.debug_bounds("described-trigger").unwrap().center();
        cx.simulate_click(trigger, Modifiers::none());
        cx.run_until_parked();
        let row = cx.debug_bounds("described-entry").unwrap().center();
        let delay = Duration::from_millis(500);
        cx.simulate_mouse_move(row, None, Modifiers::none());
        cx.executor()
            .advance_clock(delay - Duration::from_millis(1));
        cx.run_until_parked();
        assert!(cx.debug_bounds("tooltip").is_none());
        cx.executor().advance_clock(Duration::from_millis(1));
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("tooltip").is_some(),
            "the menu description must open"
        );

        // The menu's permission does not extend to controls beneath it.
        let underlying = cx.debug_bounds("underlying-control").unwrap().center();
        cx.simulate_mouse_move(underlying, None, Modifiers::none());
        cx.executor().advance_clock(delay);
        cx.run_until_parked();
        assert!(cx.debug_bounds("underlying-tooltip").is_none());

        cx.simulate_mouse_move(row, None, Modifiers::none());
        cx.executor().advance_clock(delay);
        cx.run_until_parked();
        assert!(cx.debug_bounds("tooltip").is_some());
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(cx.debug_bounds("tooltip").is_none());

        // Closing a menu also invalidates a description whose delay has not elapsed.
        cx.simulate_click(trigger, Modifiers::none());
        cx.run_until_parked();
        let row = cx.debug_bounds("described-entry").unwrap().center();
        cx.simulate_mouse_move(row, None, Modifiers::none());
        cx.executor().advance_clock(delay / 2);
        cx.simulate_keystrokes("escape");
        cx.executor().advance_clock(delay);
        cx.run_until_parked();
        assert!(cx.debug_bounds("tooltip").is_none());
    }

    #[gpui::test]
    fn menus_publish_a_button_that_opens_a_menu_of_items(cx: &mut TestAppContext) {
        use crate::a11y_testing::{A11yTree, perform, supports};
        use gpui::accesskit::Action;

        let (_, events, cx) = menu_window(cx);
        let tree = A11yTree::read(cx);
        let trigger = tree.node("Actions");
        assert_eq!(trigger["aria"]["role"], "Button");
        assert_eq!(trigger["aria"]["expanded"], false);
        assert!(tree.with_role("Menu").is_empty());

        perform(cx, trigger, Action::Click);
        let tree = A11yTree::read(cx);
        assert_eq!(tree.node("Actions")["aria"]["expanded"], true);
        let menus = tree.with_role("Menu");
        assert_eq!(menus.len(), 1);
        let items = tree
            .children(menus[0])
            .into_iter()
            .map(|item| {
                (
                    item["aria"]["role"].as_str().unwrap(),
                    item["aria"]["label"].as_str().unwrap(),
                    item["aria"]["disabled"] == true,
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            items,
            [
                ("MenuItem", "Disabled", true),
                ("MenuItem", "Open", false),
                ("MenuItem", "Close", false),
                ("MenuItem", "Inspect", false),
            ]
        );
        assert_eq!(tree.focused().unwrap()["aria"]["label"], "Open");
        assert!(!supports(tree.node("Disabled"), Action::Click));

        perform(cx, tree.node("Close"), Action::Click);
        assert_eq!(
            *events.borrow(),
            [MenuActivation::Action {
                action: "close",
                source: MenuActivationSource::Accessibility,
            }]
        );
        assert!(A11yTree::read(cx).with_role("Menu").is_empty());
    }

    #[gpui::test]
    fn context_menus_publish_their_target_and_open_on_request(cx: &mut TestAppContext) {
        use crate::a11y_testing::{A11yTree, perform, supports};
        use gpui::accesskit::{Action, Role};

        struct TargetRoot {
            focus: FocusHandle,
            presses: Rc<Cell<usize>>,
        }
        impl Render for TargetRoot {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let presses = self.presses.clone();
                ContextMenu::new(
                    "row-menu",
                    "Row actions",
                    div().w(px(80.0)).h(px(40.0)),
                    vec![MenuEntry::action("Inspect", ())],
                )
                .keyboard_trigger(&self.focus)
                .target(
                    ContextMenuTarget::new(Role::ListBoxOption, "Row")
                        .description("Detail")
                        .selected(true)
                        .on_press(move |_, _| presses.set(presses.get() + 1)),
                )
                .on_activate(|_, _, _| {})
            }
        }

        cx.update(super::init);
        cx.set_global(test_theme());
        let presses = Rc::new(Cell::new(0));
        let root_presses = presses.clone();
        let (root, cx) = cx.add_window_view(move |_, cx| TargetRoot {
            focus: cx.focus_handle(),
            presses: root_presses,
        });
        cx.update(|window, cx| {
            window.activate_window();
            root.read(cx).focus.clone().focus(window, cx);
        });

        let tree = A11yTree::read(cx);
        let target = tree.node("Row");
        assert_eq!(target["aria"]["role"], "ListBoxOption");
        assert_eq!(target["aria"]["description"], "Detail");
        assert_eq!(target["aria"]["selected"], true);
        assert_eq!(tree.focused().unwrap()["aria"]["label"], "Row");
        assert!(supports(target, Action::ShowContextMenu));

        perform(cx, target, Action::Click);
        assert_eq!(presses.get(), 1);

        perform(cx, tree.node("Row"), Action::ShowContextMenu);
        let tree = A11yTree::read(cx);
        assert_eq!(tree.with_role("Menu").len(), 1);
        assert_eq!(tree.focused().unwrap()["aria"]["label"], "Inspect");
    }

    #[gpui::test]
    fn context_menus_return_focus_to_the_target_after_an_assistive_opening(
        cx: &mut TestAppContext,
    ) {
        use crate::a11y_testing::{A11yTree, node_id, perform};
        use gpui::accesskit::{Action, Role};

        struct TargetRoot {
            focus: FocusHandle,
            other: FocusHandle,
        }
        impl Render for TargetRoot {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div()
                    .child(
                        div()
                            .id("other")
                            .role(Role::Button)
                            .aria_label("Other")
                            .track_focus(&self.other)
                            .w(px(80.0))
                            .h(px(40.0)),
                    )
                    .child(
                        ContextMenu::new(
                            "row-menu",
                            "Row actions",
                            div().w(px(80.0)).h(px(40.0)),
                            vec![MenuEntry::action("Inspect", ())],
                        )
                        .keyboard_trigger(&self.focus)
                        .target(ContextMenuTarget::new(Role::ListBoxOption, "Row"))
                        .debug_selector("row-menu")
                        .on_activate(|_, _, _| {}),
                    )
            }
        }

        cx.update(super::init);
        cx.set_global(test_theme());
        let (root, cx) = cx.add_window_view(|_, cx| TargetRoot {
            focus: cx.focus_handle(),
            other: cx.focus_handle(),
        });
        let focus_other = |cx: &mut VisualTestContext| {
            cx.update(|window, cx| root.read(cx).other.clone().focus(window, cx));
        };
        cx.update(|window, _| window.activate_window());
        focus_other(cx);
        let tree = A11yTree::read(cx);
        let (row, other) = (node_id(tree.node("Row")), node_id(tree.node("Other")));

        perform(cx, tree.node("Row"), Action::ShowContextMenu);
        assert_eq!(A11yTree::read(cx).with_role("Menu").len(), 1);
        cx.simulate_keystrokes("escape");
        let tree = A11yTree::read(cx);
        assert!(tree.with_role("Menu").is_empty());
        assert_eq!(tree.focused().map(node_id), Some(row));

        cx.simulate_keystrokes("shift-f10");
        assert_eq!(A11yTree::read(cx).with_role("Menu").len(), 1);
        cx.simulate_keystrokes("escape");
        assert_eq!(A11yTree::read(cx).focused().map(node_id), Some(row));

        focus_other(cx);
        let position = cx.debug_bounds("row-menu").unwrap().center();
        cx.simulate_mouse_down(position, MouseButton::Right, Modifiers::none());
        cx.simulate_mouse_up(position, MouseButton::Right, Modifiers::none());
        assert_eq!(A11yTree::read(cx).with_role("Menu").len(), 1);
        cx.simulate_keystrokes("escape");
        assert_eq!(A11yTree::read(cx).focused().map(node_id), Some(other));
    }

    #[gpui::test]
    fn a_disabled_context_menu_target_publishes_its_state_and_refuses_actions(
        cx: &mut TestAppContext,
    ) {
        use crate::a11y_testing::{A11yTree, supports};
        use gpui::accesskit::{Action, Role};

        struct TargetRoot;
        impl Render for TargetRoot {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                ContextMenu::new(
                    "row-menu",
                    "Row actions",
                    div().w(px(80.0)).h(px(40.0)),
                    vec![MenuEntry::action("Inspect", ())],
                )
                .target(
                    ContextMenuTarget::new(Role::ListBoxOption, "Row")
                        .disabled(true)
                        .on_press(|_, _| {}),
                )
                .on_activate(|_, _, _| {})
            }
        }

        cx.update(super::init);
        cx.set_global(test_theme());
        let (_, cx) = cx.add_window_view(|_, _| TargetRoot);
        let tree = A11yTree::read(cx);
        let target = tree.node("Row");
        assert_eq!(target["aria"]["disabled"], true);
        assert!(!supports(target, Action::Click));
        assert!(!supports(target, Action::ShowContextMenu));
    }

    #[gpui::test]
    fn pickers_publish_a_pop_up_button_with_checked_options(cx: &mut TestAppContext) {
        use crate::a11y_testing::{A11yTree, perform};
        use gpui::accesskit::Action;

        struct PickerRoot;
        impl Render for PickerRoot {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().child(
                    Picker::new(
                        "picker",
                        "Cursor",
                        2,
                        vec![PickerOption::new(1, "Block"), PickerOption::new(2, "Bar")],
                    )
                    .unwrap()
                    .on_change(|_, _, _| {}),
                )
            }
        }
        cx.update(super::init);
        cx.set_global(test_theme());
        let (_, cx) = cx.add_window_view(|_, _| PickerRoot);
        let tree = A11yTree::read(cx);
        let picker = tree.node("Cursor");
        assert_eq!(picker["aria"]["role"], "ComboBox");
        assert_eq!(picker["aria"]["value"], "Bar");

        perform(cx, picker, Action::Click);
        let tree = A11yTree::read(cx);
        assert_eq!(tree.node("Block")["aria"]["role"], "MenuItemRadio");
        assert_eq!(tree.node("Block")["aria"]["toggled"], "False");
        assert_eq!(tree.node("Bar")["aria"]["toggled"], "True");
    }

    #[gpui::test]
    fn submenus_report_only_their_highlighted_row_as_focused(cx: &mut TestAppContext) {
        use crate::a11y_testing::{A11yTree, perform};
        use gpui::accesskit::Action;

        let (_, cx) = open_columns_menu(
            cx,
            vec![
                MenuEntry::action("New Tab", "new-tab"),
                MenuEntry::submenu("Move To", vec![MenuEntry::action("Window", "window")]),
            ],
        );
        let tree = A11yTree::read(cx);
        assert_eq!(tree.focused().unwrap()["aria"]["label"], "New Tab");

        perform(cx, tree.node("Move To"), Action::Click);
        let tree = A11yTree::read(cx);
        assert_eq!(tree.with_role("Menu").len(), 2);
        assert_eq!(tree.focused().unwrap()["aria"]["label"], "Window");
    }

    #[gpui::test]
    fn menu_disclosure_should_stay_centered_when_label_geometry_changes(cx: &mut TestAppContext) {
        let (_, _, cx) = menu_window(cx);
        cx.update(|window, cx| {
            cx.set_global(text_shifted_theme());
            window.refresh();
        });
        cx.run_until_parked();

        let trigger = cx
            .debug_bounds("menu-trigger")
            .expect("menu trigger should render");
        let disclosure = cx
            .debug_bounds("menu-trigger-disclosure")
            .expect("menu disclosure should render");
        assert_eq!(disclosure.center().y, trigger.center().y);
    }

    #[gpui::test]
    fn menu_hover_should_use_its_paired_foreground(cx: &mut TestAppContext) {
        let original = test_theme().paint;
        let hovered = original
            .hover_background(rgba(0xabcdef80))
            .hover_foreground(rgba(0x123456ff));
        assert_eq!(hovered.hover_background, rgba(0xabcdef80));
        assert_eq!(hovered.hover_foreground, rgba(0x123456ff));
        assert_eq!(hovered.selected_foreground, original.selected_foreground);
        assert_eq!(hovered.selected_background, original.selected_background);
        assert_eq!(
            hovered.trigger_hover_background,
            original.trigger_hover_background
        );

        let background = rgba(0xabcdef80);
        let foreground = rgba(0x123456ff);
        let border = rgba(0x89abcdef);
        let rows = crate::ListRowPaints::new(
            row_paint(10),
            row_paint(20),
            row_paint(30),
            row_paint(40),
            row_paint(50),
            row_paint(60),
        );
        for (operation, actual, expected) in [
            (
                "hover background",
                original.hover_background(background),
                MenuPaint {
                    hover_background: background,
                    ..original
                },
            ),
            (
                "hover foreground",
                original.hover_foreground(foreground),
                MenuPaint {
                    hover_foreground: foreground,
                    ..original
                },
            ),
            (
                "trigger states",
                original.trigger(foreground, background, border),
                MenuPaint {
                    trigger_background: foreground,
                    trigger_hover_background: background,
                    trigger_border: border,
                    ..original
                },
            ),
            (
                "row states",
                original.rows(rows),
                MenuPaint {
                    rows: Some(rows),
                    ..original
                },
            ),
            (
                "destructive row states",
                original.destructive_rows(rows),
                MenuPaint {
                    destructive_rows: Some(rows),
                    ..original
                },
            ),
        ] {
            assert_eq!(
                actual, expected,
                "{operation} must preserve every sibling paint field"
            );
        }

        let (root, events, cx) = menu_window(cx);
        let mut theme = test_theme();
        theme.paint = theme
            .paint
            .hover_background(rgba(0xffffffff))
            .hover_foreground(rgba(0x000000ff));
        cx.update(|window, cx| {
            cx.set_global(theme);
            window.refresh();
        });
        let trigger = cx.debug_bounds("menu-trigger").unwrap().center();
        cx.simulate_click(trigger, Modifiers::none());
        cx.run_until_parked();
        assert_eq!(
            root.read_with(cx, |root, _| root.icon_color.get()),
            rgba(0xffffffff)
        );
        let row = cx.debug_bounds("open-entry").unwrap().center();
        cx.simulate_mouse_move(row, None, Modifiers::none());
        cx.run_until_parked();
        assert_eq!(
            root.read_with(cx, |root, _| root.icon_color.get()),
            rgba(0x000000ff)
        );
        theme.paint = theme.paint.hover_foreground(rgba(0x004400ff));
        cx.update(|window, cx| {
            cx.set_global(theme);
            window.refresh();
        });
        cx.run_until_parked();
        assert_eq!(
            root.read_with(cx, |root, _| root.icon_color.get()),
            rgba(0x004400ff)
        );
        let moved = MenuMetrics::new(px(320.0), px(56.0));
        theme.sizes = MenuSizes::new(moved, moved, moved);
        cx.update(|window, cx| {
            cx.set_global(theme);
            window.refresh();
        });
        cx.run_until_parked();
        let moved_row = cx.debug_bounds("open-entry").unwrap();
        assert!(!moved_row.contains(&row));
        assert_eq!(
            root.read_with(cx, |root, _| root.icon_color.get()),
            rgba(0xffffffff),
            "a row moved away from a stationary pointer must lose hover paint",
        );
        cx.simulate_mouse_move(moved_row.center(), None, Modifiers::none());
        cx.run_until_parked();
        assert_eq!(
            root.read_with(cx, |root, _| root.icon_color.get()),
            rgba(0x004400ff)
        );
        cx.simulate_mouse_move(trigger, None, Modifiers::none());
        cx.run_until_parked();
        assert_eq!(
            root.read_with(cx, |root, _| root.icon_color.get()),
            rgba(0xffffffff)
        );
        assert!(events.borrow().is_empty());
    }

    #[gpui::test]
    fn custom_row_icon_should_follow_the_resolved_live_menu_metric(cx: &mut TestAppContext) {
        let (_root, _events, cx) = menu_window(cx);
        let default_size = test_theme()
            .resolve(MenuSize::Regular, test_shell())
            .metrics
            .icon_size;
        let trigger = cx.debug_bounds("menu-trigger").expect("menu trigger");
        cx.simulate_click(trigger.center(), Modifiers::none());
        cx.run_until_parked();
        let default_icon = cx
            .debug_bounds("open-entry-icon")
            .expect("the default custom row icon was not rendered");

        let metrics =
            MenuMetrics::new(px(160.0), px(28.0)).decoration_metrics(default_size * 2.0, px(1.0));
        let theme = MenuTheme::new(
            test_theme().paint,
            MenuSizes::new(metrics, metrics, metrics),
        );
        let expected_size = theme
            .resolve(MenuSize::Regular, test_shell())
            .metrics
            .icon_size;
        cx.update(|window, cx| {
            cx.set_global(theme);
            window.refresh();
        });
        cx.run_until_parked();

        let scaled_icon = cx
            .debug_bounds("open-entry-icon")
            .expect("the open custom row icon was not refreshed");
        assert_eq!(default_icon.size, size(default_size, default_size));
        assert_eq!(scaled_icon.size, size(expected_size, expected_size));
    }

    struct ColumnsRoot {
        entries: Vec<MenuEntry<&'static str>>,
    }

    impl Render for ColumnsRoot {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            Menu::new("columns-menu", "Actions", self.entries.clone())
                .debug_selector("columns-menu")
                .on_activate(|_, _, _| {})
        }
    }

    fn open_columns_menu<'a>(
        cx: &'a mut TestAppContext,
        entries: Vec<MenuEntry<&'static str>>,
    ) -> (MenuMetrics, &'a mut VisualTestContext) {
        cx.update(super::init);
        cx.set_global(test_theme());
        let (_, cx) = cx.add_window_view(move |_, _| ColumnsRoot { entries });
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        let trigger = cx.debug_bounds("columns-menu").expect("menu trigger");
        cx.simulate_click(trigger.center(), Modifiers::none());
        cx.run_until_parked();
        let metrics = test_theme()
            .resolve(MenuSize::Regular, test_shell())
            .metrics;
        (metrics, cx)
    }

    struct FitRoot {
        fit: bool,
        entries: Vec<MenuEntry<&'static str>>,
    }

    impl Render for FitRoot {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            Menu::new("fit-menu", "Actions", self.entries.clone())
                .debug_selector("fit-menu")
                .when(self.fit, Menu::fit_rows)
                .on_activate(|_, _, _| {})
        }
    }

    /// The laid-out widths of a row's label and detail, and the widths their text needs.
    fn row_widths(fit: bool, cx: &mut TestAppContext) -> [(Pixels, Pixels); 2] {
        const LABEL: &str = "This Computer at the end of a long name";
        const DETAIL: &str = "Closes 3 sessions \u{b7} Restart\u{2026}";
        cx.update(super::init);
        // Bordered rows and a leading icon, as the update menu draws them.
        let mut theme = test_theme();
        let paint = row_paint(10);
        theme.paint = theme.paint.rows(crate::ListRowPaints::new(
            paint, paint, paint, paint, paint, paint,
        ));
        cx.set_global(theme);
        let entries = vec![
            MenuEntry::action(LABEL, "restart")
                .detail(DETAIL)
                .icon(test_icon("fit-row-glyph"))
                .debug_selector("fit-row"),
        ];
        let (_, cx) = cx.add_window_view(move |_, _| FitRoot { fit, entries });
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        let trigger = cx.debug_bounds("fit-menu").expect("menu trigger");
        cx.simulate_click(trigger.center(), Modifiers::none());
        cx.run_until_parked();
        let label = cx.debug_bounds("fit-row-label").expect("label").size.width;
        let detail = cx
            .debug_bounds("fit-row-detail")
            .expect("detail")
            .size
            .width;
        let metrics = test_theme()
            .resolve(MenuSize::Regular, test_shell())
            .metrics;
        let [label_text, detail_text] = cx.update(|window, cx| {
            let font = crate::control_typography(cx).regular().clone();
            [LABEL, DETAIL].map(|text| {
                let run = TextRun {
                    len: text.len(),
                    font: font.clone(),
                    color: window.text_style().color,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                window
                    .text_system()
                    .shape_line(text.into(), metrics.font_size, &[run], None)
                    .width
            })
        });
        [(label, label_text), (detail, detail_text)]
    }

    #[gpui::test]
    fn fitted_rows_show_their_label_and_detail_in_full(cx: &mut TestAppContext) {
        let [(label, label_text), (detail, detail_text)] = row_widths(true, cx);
        assert!(label >= label_text, "label {label:?} < {label_text:?}");
        assert!(detail >= detail_text, "detail {detail:?} < {detail_text:?}");
    }

    #[gpui::test]
    fn an_unfitted_panel_truncates_the_detail_of_a_row_wider_than_its_size(
        cx: &mut TestAppContext,
    ) {
        let [(label, label_text), (detail, detail_text)] = row_widths(false, cx);
        assert!(label >= label_text, "label {label:?} < {label_text:?}");
        assert!(
            detail < detail_text,
            "the fixture must overflow the regular width"
        );
    }

    fn label_inset(cx: &mut VisualTestContext, row: &'static str) -> Pixels {
        let row_bounds = cx.debug_bounds(row).expect("menu row");
        let label_selector: &'static str = format!("{row}-label").leak();
        let label = cx.debug_bounds(label_selector).expect("menu row label");
        label.left() - row_bounds.left()
    }

    fn test_icon(selector: &'static str) -> impl Fn(Rgba, Pixels) -> AnyElement + 'static {
        move |foreground, size| {
            div()
                .debug_selector(move || selector.to_owned())
                .size(size)
                .bg(foreground)
                .into_any_element()
        }
    }

    #[gpui::test]
    fn command_menu_should_start_labels_at_the_row_padding(cx: &mut TestAppContext) {
        let (metrics, cx) = open_columns_menu(
            cx,
            vec![
                MenuEntry::action("New Tab", "new-tab").debug_selector("new-tab"),
                MenuEntry::submenu("Move To", vec![MenuEntry::action("Window", "window")])
                    .debug_selector("move-to"),
                MenuEntry::separator(),
                MenuEntry::action("Close", "close")
                    .destructive(true)
                    .debug_selector("close"),
            ],
        );

        for row in ["new-tab", "move-to", "close"] {
            assert_eq!(label_inset(cx, row), metrics.horizontal_padding, "{row}");
        }
    }

    #[gpui::test]
    fn unchecked_checkbox_should_reserve_the_state_column_for_its_panel(cx: &mut TestAppContext) {
        let (metrics, cx) = open_columns_menu(
            cx,
            vec![
                MenuEntry::checkbox("Wrap Lines", false, "wrap").debug_selector("wrap"),
                MenuEntry::action("Reset", "reset").debug_selector("reset"),
            ],
        );

        let expected = metrics.horizontal_padding + metrics.state_column_width + metrics.gap;
        assert_eq!(label_inset(cx, "wrap"), expected);
        assert_eq!(label_inset(cx, "reset"), expected);
    }

    #[gpui::test]
    fn checked_row_should_keep_its_icon_beside_the_checkmark(cx: &mut TestAppContext) {
        let (metrics, cx) = open_columns_menu(
            cx,
            vec![
                MenuEntry::checkbox("Wrap Lines", true, "wrap")
                    .icon(test_icon("wrap-icon"))
                    .debug_selector("wrap"),
                MenuEntry::action("Reset", "reset").debug_selector("reset"),
            ],
        );

        let mark = cx.debug_bounds("wrap-mark").expect("checkmark");
        let icon = cx
            .debug_bounds("wrap-icon")
            .expect("a checkmark must not replace the row icon");
        assert!(mark.right() <= icon.left());
        let expected = metrics.horizontal_padding
            + metrics.state_column_width
            + metrics.column_gap
            + metrics.icon_column_width
            + metrics.gap;
        assert_eq!(label_inset(cx, "wrap"), expected);
        assert_eq!(label_inset(cx, "reset"), expected);
    }

    pub(crate) fn density_extents(theme: MenuTheme) -> (gpui::Pixels, gpui::Pixels) {
        (
            theme
                .resolve(MenuSize::Regular, test_shell())
                .metrics
                .trigger_height,
            theme
                .resolve(MenuSize::Regular, test_shell())
                .metrics
                .trigger_corner_radius,
        )
    }

    struct ScrollTestRoot {
        events: Rc<RefCell<Vec<MenuActivation<usize>>>>,
    }

    impl Render for ScrollTestRoot {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let events = Rc::clone(&self.events);
            div().size_full().child(
                div().absolute().left(px(180.0)).top(px(180.0)).child(
                    Menu::new(
                        "scroll-menu",
                        "Actions",
                        (0..40)
                            .map(|index| {
                                MenuEntry::action(format!("Command {index}"), index)
                                    .debug_selector(format!("scroll-menu-row-{index}"))
                            })
                            .collect(),
                    )
                    .debug_selector("scroll-menu-trigger")
                    .on_activate(move |event, _, _| events.borrow_mut().push(event.clone())),
                ),
            )
        }
    }

    #[gpui::test]
    fn constrained_menu_should_scroll_the_last_command_into_view_before_end_activation(
        cx: &mut TestAppContext,
    ) {
        cx.update(super::init);
        cx.set_global(test_theme());
        let events = Rc::new(RefCell::new(Vec::new()));
        let root_events = Rc::clone(&events);
        let (_, cx) = cx.add_window_view(move |_, _| ScrollTestRoot {
            events: root_events,
        });
        cx.simulate_resize(size(px(600.0), px(420.0)));
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        let trigger = cx.debug_bounds("scroll-menu-trigger").expect("trigger");
        cx.simulate_click(trigger.center(), Modifiers::none());
        cx.run_until_parked();

        cx.simulate_keystrokes("end");
        cx.run_until_parked();

        let panel = cx.debug_bounds("menu-panel-0").expect("constrained menu");
        let row = cx.debug_bounds("scroll-menu-row-39").expect("last command");
        assert_eq!(row.size.height, px(28.0));
        assert!(row.top() >= panel.top() && row.bottom() <= panel.bottom());
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(
            events.borrow().as_slice(),
            [MenuActivation::Action {
                action: 39,
                source: MenuActivationSource::Keyboard,
            }]
        );
    }

    #[gpui::test]
    fn constrained_menu_should_reveal_down_navigation_and_keep_highlight_visible_after_resize(
        cx: &mut TestAppContext,
    ) {
        cx.update(super::init);
        cx.set_global(test_theme());
        let events = Rc::new(RefCell::new(Vec::new()));
        let (_, cx) = cx.add_window_view(move |_, _| ScrollTestRoot { events });
        cx.simulate_resize(size(px(600.0), px(700.0)));
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        let trigger = cx.debug_bounds("scroll-menu-trigger").expect("trigger");
        cx.simulate_click(trigger.center(), Modifiers::none());
        cx.run_until_parked();

        for _ in 0..39 {
            cx.simulate_keystrokes("down");
            cx.run_until_parked();
        }
        let original_panel = cx.debug_bounds("menu-panel-0").expect("menu");
        let last_row = cx.debug_bounds("scroll-menu-row-39").expect("last command");
        assert!(
            last_row.top() >= original_panel.top() && last_row.bottom() <= original_panel.bottom()
        );

        cx.simulate_resize(size(px(600.0), px(420.0)));
        cx.run_until_parked();

        let panel = cx.debug_bounds("menu-panel-0").expect("resized menu");
        let last_row = cx
            .debug_bounds("scroll-menu-row-39")
            .expect("last command after resize");
        assert!(panel.size.height < original_panel.size.height);
        assert!(last_row.top() >= panel.top() && last_row.bottom() <= panel.bottom());

        cx.simulate_keystrokes("home");
        cx.run_until_parked();
        let first_row = cx.debug_bounds("scroll-menu-row-0").expect("first command");
        assert!(first_row.top() >= panel.top() && first_row.bottom() <= panel.bottom());
    }

    #[gpui::test]
    fn constrained_menu_should_preserve_wheel_scroll_and_reveal_repeated_end_selection(
        cx: &mut TestAppContext,
    ) {
        cx.update(super::init);
        cx.set_global(test_theme());
        let events = Rc::new(RefCell::new(Vec::new()));
        let (_, cx) = cx.add_window_view(move |_, _| ScrollTestRoot { events });
        cx.simulate_resize(size(px(600.0), px(420.0)));
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        let trigger = cx.debug_bounds("scroll-menu-trigger").expect("trigger");
        cx.simulate_click(trigger.center(), Modifiers::none());
        cx.run_until_parked();
        cx.simulate_keystrokes("end");
        cx.run_until_parked();
        let panel = cx.debug_bounds("menu-panel-0").expect("constrained menu");

        cx.simulate_event(gpui::ScrollEvent {
            position: panel.center(),
            delta: gpui::ScrollDelta::Pixels(point(px(0.0), px(140.0))),
            modifiers: Modifiers::none(),
            touch_phase: gpui::TouchPhase::Moved,
            source: gpui::ScrollSource::Pointer,
        });
        cx.run_until_parked();
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        let offscreen_last = cx.debug_bounds("scroll-menu-row-39").expect("last command");
        assert!(offscreen_last.bottom() > panel.bottom());

        cx.simulate_keystrokes("end");
        cx.run_until_parked();

        let last = cx
            .debug_bounds("scroll-menu-row-39")
            .expect("revealed last command");
        assert!(last.top() >= panel.top() && last.bottom() <= panel.bottom());
    }

    struct ScrolledSubmenuRoot;

    impl Render for ScrolledSubmenuRoot {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let entries = (0..40)
                .map(|index| {
                    if index == 20 {
                        MenuEntry::submenu(
                            "More commands",
                            vec![MenuEntry::action("Child command", 40)],
                        )
                        .debug_selector("scrolled-submenu-row")
                    } else {
                        MenuEntry::action(format!("Command {index}"), index)
                    }
                })
                .collect();
            div().size_full().child(
                div().absolute().left(px(180.0)).top(px(180.0)).child(
                    Menu::new("scrolled-submenu", "Actions", entries)
                        .debug_selector("scrolled-submenu-trigger")
                        .on_activate(|_, _, _| {}),
                ),
            )
        }
    }

    #[gpui::test]
    fn constrained_menu_should_anchor_submenus_to_the_scrolled_parent_row(cx: &mut TestAppContext) {
        cx.update(super::init);
        cx.set_global(test_theme());
        let (_, cx) = cx.add_window_view(move |_, _| ScrolledSubmenuRoot);
        cx.simulate_resize(size(px(600.0), px(420.0)));
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        let trigger = cx
            .debug_bounds("scrolled-submenu-trigger")
            .expect("trigger");
        cx.simulate_click(trigger.center(), Modifiers::none());
        cx.run_until_parked();
        cx.simulate_keystrokes("end");
        for _ in 0..19 {
            cx.simulate_keystrokes("up");
        }
        cx.simulate_keystrokes("right");
        cx.run_until_parked();

        let row = cx
            .debug_bounds("scrolled-submenu-row")
            .expect("scrolled parent row");
        let child = cx.debug_bounds("menu-panel-1").expect("child menu");
        assert!(child.top() <= row.bottom() && child.bottom() >= row.top());
        let parent = cx.debug_bounds("menu-panel-0").expect("parent menu");
        let viewport = cx.update(|window, _| crate::content_viewport(window));
        assert!(row.top() >= parent.top() && row.bottom() <= parent.bottom());
        let expected_top = row
            .top()
            .max(viewport.top() + px(12.0))
            .min((viewport.bottom() - px(12.0) - child.size.height).max(viewport.top() + px(12.0)));
        assert_eq!(child.top(), expected_top);
        let gap = px(2.0);
        let expected_left =
            if parent.right() + gap + child.size.width <= viewport.right() - px(12.0) {
                parent.right() + gap
            } else {
                parent.left() - gap - child.size.width
            };
        assert_eq!(child.left(), expected_left);
    }

    #[gpui::test]
    fn pointer_should_open_and_activate_an_enabled_entry(cx: &mut TestAppContext) {
        let (_, events, cx) = menu_window(cx);
        let trigger = cx
            .debug_bounds("menu-trigger")
            .unwrap_or_else(|| panic!("trigger not painted"));
        cx.simulate_click(trigger.center(), Modifiers::none());
        cx.run_until_parked();
        let entry = cx
            .debug_bounds("open-entry")
            .unwrap_or_else(|| panic!("entry not painted"));
        cx.simulate_click(entry.center(), Modifiers::none());
        cx.run_until_parked();
        assert_eq!(
            events.borrow().as_slice(),
            [MenuActivation::Action {
                action: "open",
                source: MenuActivationSource::Pointer
            }]
        );
    }

    #[gpui::test]
    fn open_menu_should_suppress_tooltips_until_the_menu_closes(cx: &mut TestAppContext) {
        let (_, _, cx) = menu_window(cx);
        let trigger = cx
            .debug_bounds("menu-trigger")
            .unwrap_or_else(|| panic!("trigger not painted"));

        cx.simulate_click(trigger.center(), Modifiers::none());
        cx.run_until_parked();
        assert!(cx.update(|window, cx| { crate::tooltip::window_tooltips_suppressed(window, cx) }));

        cx.simulate_keystrokes("escape");
        cx.run_until_parked();

        assert!(
            !cx.update(|window, cx| { crate::tooltip::window_tooltips_suppressed(window, cx) })
        );
    }

    #[gpui::test]
    fn trigger_press_drag_release_should_activate_the_traversed_entry(cx: &mut TestAppContext) {
        let (_, events, cx) = menu_window(cx);
        let trigger = cx
            .debug_bounds("menu-trigger")
            .unwrap_or_else(|| panic!("trigger not painted"));
        cx.simulate_mouse_down(trigger.center(), MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        let entry = cx
            .debug_bounds("open-entry")
            .unwrap_or_else(|| panic!("entry not painted"));

        cx.simulate_mouse_move(entry.center(), Some(MouseButton::Left), Modifiers::none());
        cx.simulate_mouse_up(entry.center(), MouseButton::Left, Modifiers::none());
        cx.run_until_parked();

        assert_eq!(
            events.borrow().as_slice(),
            [MenuActivation::Action {
                action: "open",
                source: MenuActivationSource::Pointer,
            }]
        );
    }

    #[gpui::test]
    fn isolated_pointer_release_should_not_activate_a_row(cx: &mut TestAppContext) {
        let (_, events, cx) = menu_window(cx);
        let trigger = cx
            .debug_bounds("menu-trigger")
            .unwrap_or_else(|| panic!("trigger not painted"));
        cx.simulate_click(trigger.center(), Modifiers::none());
        cx.run_until_parked();
        let entry = cx
            .debug_bounds("open-entry")
            .unwrap_or_else(|| panic!("entry not painted"));

        cx.simulate_mouse_up(entry.center(), MouseButton::Left, Modifiers::none());
        cx.run_until_parked();

        assert!(events.borrow().is_empty());
    }

    #[gpui::test]
    fn keyboard_should_open_and_skip_disabled_entries(cx: &mut TestAppContext) {
        let (_, events, cx) = menu_window(cx);
        cx.update(|window, cx| {
            window.focus_next(cx);
            window.focus_next(cx);
        });
        cx.simulate_keystrokes("space");
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(
            events.borrow().as_slice(),
            [MenuActivation::Action {
                action: "open",
                source: MenuActivationSource::Keyboard
            }]
        );
    }

    #[gpui::test]
    fn macos_control_navigation_should_move_selection_in_button_menu(cx: &mut TestAppContext) {
        let (_, events, cx) = menu_window(cx);
        cx.update(|_, cx| install_menu_keybindings(cx, MenuKeybindingProfile::MacOs));
        let trigger = cx.debug_bounds("menu-trigger").expect("menu trigger");

        cx.simulate_click(trigger.center(), Modifiers::none());
        cx.run_until_parked();
        cx.simulate_keystrokes("ctrl-n enter");
        cx.run_until_parked();

        cx.simulate_click(trigger.center(), Modifiers::none());
        cx.run_until_parked();
        cx.simulate_keystrokes("ctrl-p enter");
        cx.run_until_parked();

        assert_eq!(
            events.borrow().as_slice(),
            [
                MenuActivation::Action {
                    action: "close",
                    source: MenuActivationSource::Keyboard,
                },
                MenuActivation::Action {
                    action: "inspect",
                    source: MenuActivationSource::Keyboard,
                },
            ]
        );
    }

    struct SemanticRoot {
        events: Rc<RefCell<Vec<MenuActivation<&'static str>>>>,
    }

    impl Render for SemanticRoot {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let events = self.events.clone();
            Menu::new(
                "semantic-menu",
                "Semantic",
                vec![MenuEntry::checkbox("Flag", false, "flag").debug_selector("checkbox-entry")],
            )
            .debug_selector("semantic-trigger")
            .on_activate(move |event, _, _| events.borrow_mut().push(event.clone()))
        }
    }

    #[gpui::test]
    fn checkbox_should_emit_typed_proposal(cx: &mut TestAppContext) {
        cx.update(super::init);
        cx.set_global(test_theme());
        let events = Rc::new(RefCell::new(Vec::new()));
        let root_events = events.clone();
        let (_, cx) = cx.add_window_view(move |_, _| SemanticRoot {
            events: root_events,
        });
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();

        let trigger = cx
            .debug_bounds("semantic-trigger")
            .unwrap_or_else(|| panic!("semantic trigger not painted"));
        cx.simulate_click(trigger.center(), Modifiers::none());
        cx.run_until_parked();
        let checkbox = cx
            .debug_bounds("checkbox-entry")
            .unwrap_or_else(|| panic!("checkbox not painted"));
        cx.simulate_click(checkbox.center(), Modifiers::none());
        cx.run_until_parked();

        assert_eq!(
            events.borrow().as_slice(),
            [MenuActivation::Checkbox {
                action: "flag",
                checked: true,
                source: MenuActivationSource::Pointer,
            },]
        );
    }

    struct PickerRoot {
        changes: Rc<RefCell<Vec<PickerChange<u8>>>>,
    }

    impl Render for PickerRoot {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let changes = self.changes.clone();
            Picker::new(
                "test-picker",
                "Choice",
                1,
                vec![
                    PickerOption::new(1, "One")
                        .disabled(true)
                        .debug_selector("disabled-option"),
                    PickerOption::new(2, "Two").debug_selector("enabled-option"),
                ],
            )
            .unwrap_or_else(|error| panic!("valid picker rejected: {error}"))
            .debug_selector("picker-trigger")
            .on_change(move |change, _, _| changes.borrow_mut().push(change.clone()))
        }
    }

    #[gpui::test]
    fn picker_keyboard_activation_skips_a_disabled_current_option(cx: &mut TestAppContext) {
        cx.update(super::init);
        cx.set_global(test_theme());
        let changes = Rc::new(RefCell::new(Vec::new()));
        let root_changes = changes.clone();
        let (_, cx) = cx.add_window_view(move |_, _| PickerRoot {
            changes: root_changes,
        });
        cx.update(|window, cx| {
            window.activate_window();
            window.focus_next(cx);
        });
        cx.run_until_parked();

        cx.simulate_keystrokes("space");
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();

        assert_eq!(
            changes.borrow().as_slice(),
            [PickerChange {
                value: 2,
                source: MenuActivationSource::Keyboard,
            }]
        );
    }

    #[gpui::test]
    fn picker_disclosure_should_stay_centered_when_label_geometry_changes(cx: &mut TestAppContext) {
        cx.update(super::init);
        cx.set_global(text_shifted_theme());
        let changes = Rc::new(RefCell::new(Vec::new()));
        let root_changes = changes.clone();
        let (_, cx) = cx.add_window_view(move |_, _| PickerRoot {
            changes: root_changes,
        });
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();

        let trigger = cx
            .debug_bounds("picker-trigger")
            .expect("picker trigger should render");
        let disclosure = cx
            .debug_bounds("picker-trigger-disclosure")
            .expect("picker disclosure should render");
        assert_eq!(disclosure.center().y, trigger.center().y);
    }

    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    enum ActivationOrderEvent {
        Lifecycle(MenuLifecycleEvent),
        Activation,
    }

    struct ActivationOrderRoot {
        events: Rc<RefCell<Vec<ActivationOrderEvent>>>,
        callback_had_focus: Rc<Cell<bool>>,
        predecessor: FocusHandle,
    }

    impl Render for ActivationOrderRoot {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let activation_events = self.events.clone();
            let lifecycle_events = self.events.clone();
            let callback_had_focus = self.callback_had_focus.clone();
            let predecessor = self.predecessor.clone();
            div()
                .child(div().track_focus(&self.predecessor).child("Predecessor"))
                .child(
                    Menu::new(
                        "activation-order-menu",
                        "Activation order",
                        vec![MenuEntry::action("Run", ())],
                    )
                    .debug_selector("activation-order-trigger")
                    .on_activate(move |_, window, cx| {
                        callback_had_focus.set(window.focused(cx).as_ref() == Some(&predecessor));
                        activation_events
                            .borrow_mut()
                            .push(ActivationOrderEvent::Activation);
                    })
                    .on_lifecycle(move |event, _| {
                        lifecycle_events
                            .borrow_mut()
                            .push(ActivationOrderEvent::Lifecycle(*event));
                    }),
                )
        }
    }

    #[gpui::test]
    fn activation_callback_should_run_after_internal_focus_restore_and_before_final_close(
        cx: &mut TestAppContext,
    ) {
        cx.update(super::init);
        cx.set_global(test_theme());
        let events = Rc::new(RefCell::new(Vec::new()));
        let callback_had_focus = Rc::new(Cell::new(false));
        let root_events = events.clone();
        let root_callback_had_focus = callback_had_focus.clone();
        let (root, cx) = cx.add_window_view(move |_, cx| ActivationOrderRoot {
            events: root_events,
            callback_had_focus: root_callback_had_focus,
            predecessor: cx.focus_handle(),
        });
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();

        let trigger = cx
            .debug_bounds("activation-order-trigger")
            .unwrap_or_else(|| panic!("activation-order trigger not painted"));
        // This case exercises restoration to an existing keyboard target before activation.
        let predecessor = root.read_with(cx, |root, _| root.predecessor.clone());
        cx.update(|window, cx| predecessor.focus(window, cx));
        cx.simulate_click(trigger.center(), Modifiers::none());
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();

        assert!(callback_had_focus.get());
        assert_eq!(
            events.borrow().as_slice(),
            [
                ActivationOrderEvent::Lifecycle(MenuLifecycleEvent::Opened),
                ActivationOrderEvent::Activation,
                ActivationOrderEvent::Lifecycle(MenuLifecycleEvent::Closed(
                    MenuCloseReason::Activated,
                )),
            ]
        );
    }

    struct LifecycleRoot {
        lifecycle: Rc<RefCell<Vec<MenuLifecycleEvent>>>,
        underlay_presses: Rc<Cell<usize>>,
        other_focus: FocusHandle,
        show_menu: bool,
    }

    impl Render for LifecycleRoot {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let lifecycle = self.lifecycle.clone();
            let underlay_presses = self.underlay_presses.clone();
            div()
                .id("lifecycle-root")
                .debug_selector(|| "lifecycle-root".into())
                .relative()
                .size_full()
                .on_mouse_down(MouseButton::Left, move |_, _, _| {
                    underlay_presses.set(underlay_presses.get() + 1);
                })
                .child(
                    div()
                        .debug_selector(|| "other-focus".into())
                        .track_focus(&self.other_focus)
                        .child("Other"),
                )
                .when(self.show_menu, |root| {
                    root.child(
                        Menu::new(
                            "lifecycle-menu",
                            "Lifecycle",
                            vec![MenuEntry::action("Run", ())],
                        )
                        .debug_selector("lifecycle-trigger")
                        .on_activate(|_, _, _| {})
                        .on_lifecycle(move |event, _| lifecycle.borrow_mut().push(*event)),
                    )
                })
        }
    }

    type LifecycleWindow<'a> = (
        Entity<LifecycleRoot>,
        Rc<RefCell<Vec<MenuLifecycleEvent>>>,
        Rc<Cell<usize>>,
        &'a mut VisualTestContext,
    );

    fn lifecycle_window(cx: &mut TestAppContext) -> LifecycleWindow<'_> {
        cx.update(super::init);
        cx.set_global(test_theme());
        let lifecycle = Rc::new(RefCell::new(Vec::new()));
        let underlay = Rc::new(Cell::new(0));
        let root_lifecycle = lifecycle.clone();
        let root_underlay = underlay.clone();
        let (root, cx) = cx.add_window_view(move |_, cx| LifecycleRoot {
            lifecycle: root_lifecycle,
            underlay_presses: root_underlay,
            other_focus: cx.focus_handle(),
            show_menu: true,
        });
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        (root, lifecycle, underlay, cx)
    }

    #[gpui::test]
    fn outside_dismissal_should_restore_focus_and_not_leak_to_underlay(cx: &mut TestAppContext) {
        let (root, lifecycle, underlay, cx) = lifecycle_window(cx);
        let focus = root.read_with(cx, |root, _| root.other_focus.clone());
        cx.update(|window, cx| focus.focus(window, cx));
        let trigger = cx
            .debug_bounds("lifecycle-trigger")
            .unwrap_or_else(|| panic!("lifecycle trigger not painted"));
        let root_bounds = cx
            .debug_bounds("lifecycle-root")
            .unwrap_or_else(|| panic!("lifecycle root not painted"));
        cx.simulate_click(trigger.center(), Modifiers::none());
        cx.run_until_parked();

        let outside = point(
            root_bounds.right() - px(4.0),
            root_bounds.bottom() - px(4.0),
        );
        cx.simulate_mouse_down(outside, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();

        assert_eq!(
            lifecycle.borrow().as_slice(),
            [
                MenuLifecycleEvent::Opened,
                MenuLifecycleEvent::Closed(MenuCloseReason::Outside),
            ]
        );
        assert_eq!(underlay.get(), 0);
        assert!(cx.update(|window, _| focus.is_focused(window)));

        cx.simulate_keystrokes("space");
        cx.run_until_parked();
        assert!(!cx.update(|window, cx| window_menu_is_open(window, cx)));
    }

    #[gpui::test]
    fn pointer_menu_dismissal_returns_focus_to_its_predecessor(cx: &mut TestAppContext) {
        for prior_focus in [false, true] {
            for dismissal in ["escape", "enter", "trigger", "outside", "deactivate"] {
                let (root, _, _, cx) = lifecycle_window(cx);
                let prior = root.read_with(cx, |root, _| root.other_focus.clone());
                cx.update(|window, cx| {
                    if prior_focus {
                        prior.focus(window, cx);
                    } else {
                        window.blur(cx);
                    }
                });
                let trigger = cx.debug_bounds("lifecycle-trigger").unwrap();
                cx.simulate_click(trigger.center(), Modifiers::none());
                cx.run_until_parked();
                assert!(cx.update(|window, cx| window_menu_is_open(window, cx)));
                match dismissal {
                    "deactivate" => {
                        cx.deactivate_window();
                        cx.run_until_parked();
                        cx.update(|window, _| window.activate_window());
                    }
                    "trigger" => cx.simulate_click(trigger.center(), Modifiers::none()),
                    "outside" => {
                        let bounds = cx.debug_bounds("lifecycle-root").unwrap();
                        cx.simulate_click(
                            point(bounds.right() - px(4.0), bounds.bottom() - px(4.0)),
                            Modifiers::none(),
                        );
                    }
                    key => cx.simulate_keystrokes(key),
                }
                cx.run_until_parked();
                assert!(!cx.update(|window, cx| window_menu_is_open(window, cx)));
                cx.update(|window, cx| {
                    if prior_focus {
                        assert!(
                            prior.is_focused(window),
                            "{dismissal} must restore the previous control"
                        );
                    } else {
                        assert!(
                            window.focused(cx).is_none(),
                            "{dismissal} must not leave the trigger focused"
                        );
                    }
                });
            }
        }
    }

    #[gpui::test]
    fn explicit_replacement_should_close_the_window_menu_without_restoring_focus(
        cx: &mut TestAppContext,
    ) {
        let (root, lifecycle, _, cx) = lifecycle_window(cx);
        let focus = root.read_with(cx, |root, _| root.other_focus.clone());
        cx.update(|window, cx| focus.focus(window, cx));
        let trigger = cx
            .debug_bounds("lifecycle-trigger")
            .unwrap_or_else(|| panic!("lifecycle trigger not painted"));
        cx.simulate_click(trigger.center(), Modifiers::none());
        cx.run_until_parked();

        let dismissed = cx.update(|window, cx| dismiss_active_menu_for_replacement(window, cx));
        cx.run_until_parked();

        assert!(dismissed.is_some());
        assert_eq!(dismissed.expect("replaced menu").0, Some(focus.downgrade()));
        assert!(cx.debug_bounds("menu-panel-0").is_none());
        assert!(!cx.update(|window, cx| window_menu_is_open(window, cx)));
        assert!(!cx.update(|window, _| focus.is_focused(window)));
        assert_eq!(
            lifecycle.borrow().as_slice(),
            [
                MenuLifecycleEvent::Opened,
                MenuLifecycleEvent::Closed(MenuCloseReason::Replaced),
            ]
        );
    }

    #[gpui::test]
    fn escape_and_deactivation_should_emit_one_closed_transition_each(cx: &mut TestAppContext) {
        let (_, lifecycle, _, cx) = lifecycle_window(cx);
        cx.update(|window, cx| window.focus_next(cx));
        cx.simulate_keystrokes("space");
        cx.run_until_parked();
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        cx.simulate_keystrokes("space");
        cx.run_until_parked();
        cx.deactivate_window();
        cx.run_until_parked();

        assert_eq!(
            lifecycle.borrow().as_slice(),
            [
                MenuLifecycleEvent::Opened,
                MenuLifecycleEvent::Closed(MenuCloseReason::Escape),
                MenuLifecycleEvent::Opened,
                MenuLifecycleEvent::Closed(MenuCloseReason::Deactivated),
            ]
        );
    }

    #[gpui::test]
    fn disappearing_open_target_should_emit_closed_once(cx: &mut TestAppContext) {
        let (root, lifecycle, _, cx) = lifecycle_window(cx);
        let prior_focus = root.read_with(cx, |root, _| root.other_focus.clone());
        cx.update(|window, cx| prior_focus.focus(window, cx));
        let trigger = cx
            .debug_bounds("lifecycle-trigger")
            .unwrap_or_else(|| panic!("lifecycle trigger not painted"));
        cx.simulate_click(trigger.center(), Modifiers::none());
        cx.run_until_parked();
        root.update(cx, |root, cx| {
            root.show_menu = false;
            cx.notify();
        });
        cx.run_until_parked();
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();

        assert_eq!(
            lifecycle.borrow().as_slice(),
            [
                MenuLifecycleEvent::Opened,
                MenuLifecycleEvent::Closed(MenuCloseReason::TargetDisappeared),
            ]
        );
        assert!(cx.update(|window, _| prior_focus.is_focused(window)));
    }

    struct StateHarness {
        first: Entity<MenuState>,
        second: Entity<MenuState>,
    }

    impl Render for StateHarness {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    fn state_harness(cx: &mut TestAppContext) -> (Entity<StateHarness>, &mut VisualTestContext) {
        cx.update(super::init);
        cx.set_global(test_theme());
        let (root, cx) = cx.add_window_view(|window, cx| {
            let first = cx.new(|cx| MenuState::new(window, cx));
            let second = cx.new(|cx| MenuState::new(window, cx));
            StateHarness { first, second }
        });
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        (root, cx)
    }

    fn submenu_entries() -> Vec<InternalEntry> {
        vec![
            InternalEntry {
                kind: InternalEntryKind::Submenu {
                    label: "Parent".into(),
                    disabled: false,
                    destructive: false,
                    shortcut: None,
                    icon: None,
                    debug_selector: None,
                    entries: vec![inert("Child", false)],
                    extra: RowExtra::default(),
                },
            },
            inert("Other", false),
        ]
    }

    fn prepare_state(
        state: &Entity<MenuState>,
        entries: Vec<InternalEntry>,
        lifecycle: Option<MenuLifecycleHandler>,
        cx: &mut VisualTestContext,
    ) {
        let style = test_theme().resolve(MenuSize::Regular, test_shell());
        cx.update(|window, app| {
            state.update(app, |state, cx| {
                state.trigger_bounds = Some(Bounds::new(
                    point(px(20.0), px(20.0)),
                    size(px(80.0), px(30.0)),
                ));
                state.synchronize(
                    entries,
                    style,
                    MenuPlacementConfig::default(),
                    true,
                    TriggerKind::Menu,
                    lifecycle,
                );
                state.open(None, None, None, false, window, cx);
            });
        });
        cx.run_until_parked();
    }

    #[gpui::test]
    fn pointer_submenu_timing_should_delay_open_and_preserve_transit_grace(
        cx: &mut TestAppContext,
    ) {
        let (root, cx) = state_harness(cx);
        let state = root.read_with(cx, |root, _| root.first.clone());
        prepare_state(&state, submenu_entries(), None, cx);

        state.update(cx, |state, cx| state.pointer_hover(0, 0, true, cx));
        cx.executor()
            .advance_clock(SUBMENU_OPEN_DELAY - Duration::from_millis(1));
        cx.run_until_parked();
        assert!(state.read_with(cx, |state, _| state.active_path.is_empty()));
        cx.executor().advance_clock(Duration::from_millis(1));
        cx.run_until_parked();
        assert_eq!(
            state.read_with(cx, |state, _| state.active_path.clone()),
            [0]
        );

        state.update(cx, |state, cx| {
            state.pointer_hover(0, 0, false, cx);
            state.pointer_hover(1, 0, true, cx);
        });
        cx.executor().advance_clock(SUBMENU_CLOSE_GRACE);
        cx.run_until_parked();
        assert_eq!(
            state.read_with(cx, |state, _| state.active_path.clone()),
            [0]
        );

        state.update(cx, |state, cx| state.pointer_hover(1, 0, false, cx));
        cx.executor()
            .advance_clock(SUBMENU_CLOSE_GRACE - Duration::from_millis(1));
        cx.run_until_parked();
        assert_eq!(
            state.read_with(cx, |state, _| state.active_path.clone()),
            [0]
        );
        cx.executor().advance_clock(Duration::from_millis(1));
        cx.run_until_parked();
        assert!(state.read_with(cx, |state, _| state.active_path.is_empty()));
    }

    #[gpui::test]
    fn keyboard_submenu_should_be_immediate_and_stale_pointer_open_should_be_inert(
        cx: &mut TestAppContext,
    ) {
        let (root, cx) = state_harness(cx);
        let state = root.read_with(cx, |root, _| root.first.clone());
        prepare_state(&state, submenu_entries(), None, cx);

        state.update(cx, |state, cx| state.open_submenu(cx));
        assert_eq!(
            state.read_with(cx, |state, _| state.active_path.clone()),
            [0]
        );
        state.update(cx, |state, cx| state.close_submenu(cx));
        state.update(cx, |state, cx| {
            state.pointer_hover(0, 0, true, cx);
            state.pointer_hover(0, 1, true, cx);
        });
        cx.executor().advance_clock(SUBMENU_OPEN_DELAY);
        cx.run_until_parked();

        assert!(state.read_with(cx, |state, _| state.active_path.is_empty()));
    }

    #[gpui::test]
    fn context_entries_should_freeze_after_the_opening_target_snapshot(cx: &mut TestAppContext) {
        let (root, cx) = state_harness(cx);
        let state = root.read_with(cx, |root, _| root.first.clone());
        let style = test_theme().resolve(MenuSize::Regular, test_shell());
        cx.update(|window, app| {
            state.update(app, |state, cx| {
                state.trigger_bounds = Some(Bounds::new(
                    point(px(20.0), px(20.0)),
                    size(px(80.0), px(30.0)),
                ));
                state.synchronize(
                    vec![inert("Before capture", false)],
                    style,
                    MenuPlacementConfig::default(),
                    true,
                    TriggerKind::Context,
                    None,
                );
                state.open(
                    Some(point(px(24.0), px(24.0))),
                    None,
                    None,
                    false,
                    window,
                    cx,
                );
                state.synchronize(
                    vec![inert("Captured target A", false)],
                    style,
                    MenuPlacementConfig::default(),
                    true,
                    TriggerKind::Context,
                    None,
                );
                state.synchronize(
                    vec![inert("Later target B", false)],
                    style,
                    MenuPlacementConfig::default(),
                    true,
                    TriggerKind::Context,
                    None,
                );
            });
        });

        let label = state.read_with(cx, |state, _| {
            state
                .entries
                .first()
                .and_then(InternalEntry::label)
                .map(str::to_owned)
        });
        assert_eq!(label.as_deref(), Some("Captured target A"));
    }

    #[gpui::test]
    fn competing_menu_should_open_replacement_before_closing_previous_chain(
        cx: &mut TestAppContext,
    ) {
        let (root, cx) = state_harness(cx);
        let (first, second) =
            root.read_with(cx, |root, _| (root.first.clone(), root.second.clone()));
        let events = Rc::new(RefCell::new(Vec::new()));
        let first_events = events.clone();
        let second_events = events.clone();
        let style = test_theme().resolve(MenuSize::Regular, test_shell());
        cx.update(|window, app| {
            first.update(app, |state, _| {
                state.trigger_bounds = Some(Bounds::new(
                    point(px(10.0), px(10.0)),
                    size(px(20.0), px(20.0)),
                ));
                state.synchronize(
                    vec![inert("First", false)],
                    style,
                    MenuPlacementConfig::default(),
                    true,
                    TriggerKind::Menu,
                    Some(Rc::new(move |event, _| {
                        first_events.borrow_mut().push((1, *event))
                    })),
                );
            });
            second.update(app, |state, _| {
                state.trigger_bounds = Some(Bounds::new(
                    point(px(40.0), px(10.0)),
                    size(px(20.0), px(20.0)),
                ));
                state.synchronize(
                    vec![inert("Second", false)],
                    style,
                    MenuPlacementConfig::default(),
                    true,
                    TriggerKind::Menu,
                    Some(Rc::new(move |event, _| {
                        second_events.borrow_mut().push((2, *event))
                    })),
                );
            });
            open_menu(&first.downgrade(), None, window, app);
            open_menu(&second.downgrade(), None, window, app);
        });

        assert_eq!(
            events.borrow().as_slice(),
            [
                (1, MenuLifecycleEvent::Opened),
                (2, MenuLifecycleEvent::Opened),
                (1, MenuLifecycleEvent::Closed(MenuCloseReason::Replaced)),
            ]
        );
    }

    #[gpui::test]
    fn same_menu_reopen_during_activation_should_keep_new_reservation_and_lifecycle(
        cx: &mut TestAppContext,
    ) {
        let (root, cx) = state_harness(cx);
        let state = root.read_with(cx, |root, _| root.first.clone());
        let weak_state = state.downgrade();
        let events = Rc::new(RefCell::new(Vec::new()));
        let lifecycle_events = events.clone();
        let style = test_theme().resolve(MenuSize::Regular, test_shell());
        cx.update(|window, app| {
            state.update(app, |state, _| {
                state.trigger_bounds = Some(Bounds::new(
                    point(px(10.0), px(10.0)),
                    size(px(20.0), px(20.0)),
                ));
                state.synchronize(
                    vec![inert("Reopen", false)],
                    style,
                    MenuPlacementConfig::default(),
                    true,
                    TriggerKind::Menu,
                    Some(Rc::new(move |event, _| {
                        lifecycle_events
                            .borrow_mut()
                            .push(ActivationOrderEvent::Lifecycle(*event));
                    })),
                );
            });
            open_menu(&weak_state, None, window, app);
        });

        let activation_events = events.clone();
        let reopening_state = weak_state.clone();
        let activation: InternalActivation = Rc::new(move |_, window, cx| {
            activation_events
                .borrow_mut()
                .push(ActivationOrderEvent::Activation);
            open_menu(&reopening_state, None, window, cx);
        });
        cx.update(|window, app| {
            activate_menu(
                &weak_state,
                &activation,
                MenuActivationSource::Keyboard,
                window,
                app,
            );
        });

        let state_is_coherent = cx.update(|window, app| {
            let window_id = window.window_handle().window_id();
            let reservation = state.read(app).reservation;
            let owns_window = app
                .global::<MenuCoordinator>()
                .owners
                .get(&window_id)
                .is_some_and(|ownership| {
                    ownership.owner == weak_state && Some(ownership.reservation) == reservation
                });
            (
                state.read(app).open,
                owns_window,
                window_menu_is_open(window, app),
            )
        });
        assert_eq!(state_is_coherent, (true, true, true));
        assert_eq!(
            events.borrow().as_slice(),
            [
                ActivationOrderEvent::Lifecycle(MenuLifecycleEvent::Opened),
                ActivationOrderEvent::Activation,
                ActivationOrderEvent::Lifecycle(MenuLifecycleEvent::Opened),
            ]
        );
    }

    struct ContextRequestRoot {
        accept: Rc<Cell<bool>>,
        requests: Rc<RefCell<Vec<Point<Pixels>>>>,
        secondary_presses: Rc<Cell<usize>>,
        predecessor: FocusHandle,
    }

    impl Render for ContextRequestRoot {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let accept = self.accept.clone();
            let requests = self.requests.clone();
            let secondary_presses = self.secondary_presses.clone();
            div()
                .on_mouse_down(MouseButton::Right, move |_, _, _| {
                    secondary_presses.set(secondary_presses.get() + 1);
                })
                .child(div().track_focus(&self.predecessor).child("Predecessor"))
                .child(
                    ContextMenu::new(
                        "request-context",
                        "Requested context",
                        div()
                            .debug_selector(|| "request-target".into())
                            .w(px(80.0))
                            .h(px(40.0)),
                        vec![MenuEntry::action("Inspect", ())],
                    )
                    .on_open_request(move |request, _, _| {
                        requests.borrow_mut().push(request.position());
                        accept.get()
                    })
                    .on_activate(|_, _, _| {}),
                )
        }
    }

    #[gpui::test]
    fn context_open_request_should_capture_position_and_allow_rejection(cx: &mut TestAppContext) {
        cx.update(super::init);
        cx.set_global(test_theme());
        let accept = Rc::new(Cell::new(false));
        let requests = Rc::new(RefCell::new(Vec::new()));
        let root_accept = accept.clone();
        let root_requests = requests.clone();
        let secondary_presses = Rc::new(Cell::new(0));
        let root_secondary_presses = secondary_presses.clone();
        let (root, cx) = cx.add_window_view(move |_, cx| ContextRequestRoot {
            accept: root_accept,
            requests: root_requests,
            secondary_presses: root_secondary_presses,
            predecessor: cx.focus_handle(),
        });
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        let target = cx
            .debug_bounds("request-target")
            .unwrap_or_else(|| panic!("request target not painted"));
        let predecessor = root.read_with(cx, |root, _| root.predecessor.clone());
        cx.update(|window, cx| predecessor.focus(window, cx));
        assert!(cx.update(|window, _| predecessor.is_focused(window)));

        cx.simulate_mouse_down(target.center(), MouseButton::Right, Modifiers::none());
        cx.simulate_mouse_up(target.center(), MouseButton::Right, Modifiers::none());
        cx.run_until_parked();
        assert_eq!(requests.borrow().as_slice(), [target.center()]);
        assert!(cx.debug_bounds("Inspect").is_none());
        assert!(cx.update(|window, _| predecessor.is_focused(window)));
        assert_eq!(secondary_presses.get(), 1);

        accept.set(true);
        let accepted_position = target.center() + point(px(3.0), px(2.0));
        cx.simulate_mouse_down(accepted_position, MouseButton::Right, Modifiers::none());
        cx.simulate_mouse_up(accepted_position, MouseButton::Right, Modifiers::none());
        cx.run_until_parked();
        assert!(cx.debug_bounds("Inspect").is_some());
        assert_eq!(
            requests.borrow().as_slice(),
            [target.center(), accepted_position]
        );
        assert_eq!(secondary_presses.get(), 1);
    }

    #[gpui::test]
    fn primary_press_on_context_content_should_dismiss_the_menu(cx: &mut TestAppContext) {
        cx.update(super::init);
        cx.set_global(test_theme());
        let (root, cx) = cx.add_window_view(move |_, cx| ContextRequestRoot {
            accept: Rc::new(Cell::new(true)),
            requests: Rc::new(RefCell::new(Vec::new())),
            secondary_presses: Rc::new(Cell::new(0)),
            predecessor: cx.focus_handle(),
        });
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        let target = cx
            .debug_bounds("request-target")
            .unwrap_or_else(|| panic!("request target not painted"));
        let predecessor = root.read_with(cx, |root, _| root.predecessor.clone());
        cx.update(|window, cx| predecessor.focus(window, cx));
        cx.simulate_mouse_down(target.center(), MouseButton::Right, Modifiers::none());
        cx.simulate_mouse_up(target.center(), MouseButton::Right, Modifiers::none());
        cx.run_until_parked();
        assert!(cx.debug_bounds("Inspect").is_some());

        // The menu opens below and after the pointer, so the target's leading corner lies outside it.
        let content = target.origin + point(px(2.0), px(2.0));
        cx.simulate_mouse_down(content, MouseButton::Left, Modifiers::none());
        cx.simulate_mouse_up(content, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();

        assert!(cx.debug_bounds("Inspect").is_none());
        assert!(cx.update(|window, _| predecessor.is_focused(window)));
    }

    struct KeyboardContextRoot {
        focus: FocusHandle,
        accept: Rc<Cell<bool>>,
        requests: Rc<Cell<usize>>,
        activations: Rc<RefCell<Vec<MenuActivation<&'static str>>>>,
        disabled: bool,
    }

    impl Render for KeyboardContextRoot {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let accept = self.accept.clone();
            let requests = self.requests.clone();
            let activations = self.activations.clone();
            ContextMenu::new(
                "keyboard-context",
                "Workspace actions",
                div().w(px(100.0)).h(px(40.0)),
                vec![
                    MenuEntry::action("Unavailable", "unavailable").disabled(true),
                    MenuEntry::action("Inspect", "inspect"),
                ],
            )
            .keyboard_trigger(&self.focus)
            .disabled(self.disabled)
            .on_open_request(move |_, _, _| {
                requests.set(requests.get() + 1);
                accept.get()
            })
            .on_activate(move |activation, _, _| activations.borrow_mut().push(activation.clone()))
        }
    }

    struct NavigationContextRoot {
        events: Rc<RefCell<Vec<MenuActivation<&'static str>>>>,
    }

    impl Render for NavigationContextRoot {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let events = Rc::clone(&self.events);
            ContextMenu::new(
                "navigation-context",
                "Workspace actions",
                div()
                    .debug_selector(|| "navigation-context-target".into())
                    .w(px(100.0))
                    .h(px(40.0)),
                vec![
                    MenuEntry::action("Open", "open"),
                    MenuEntry::action("Close", "close"),
                    MenuEntry::action("Inspect", "inspect"),
                ],
            )
            .on_activate(move |activation, _, _| events.borrow_mut().push(activation.clone()))
        }
    }

    #[gpui::test]
    fn macos_control_navigation_should_move_selection_in_context_menu(cx: &mut TestAppContext) {
        cx.update(|cx| {
            super::init(cx);
            install_menu_keybindings(cx, MenuKeybindingProfile::MacOs);
        });
        cx.set_global(test_theme());
        let events = Rc::new(RefCell::new(Vec::new()));
        let root_events = Rc::clone(&events);
        let (_, cx) = cx.add_window_view(move |_, _| NavigationContextRoot {
            events: root_events,
        });
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        let target = cx
            .debug_bounds("navigation-context-target")
            .expect("context menu target");

        cx.simulate_mouse_down(target.center(), MouseButton::Right, Modifiers::none());
        cx.simulate_mouse_up(target.center(), MouseButton::Right, Modifiers::none());
        cx.run_until_parked();
        cx.simulate_keystrokes("ctrl-n enter");
        cx.run_until_parked();

        cx.simulate_mouse_down(target.center(), MouseButton::Right, Modifiers::none());
        cx.simulate_mouse_up(target.center(), MouseButton::Right, Modifiers::none());
        cx.run_until_parked();
        cx.simulate_keystrokes("ctrl-p enter");
        cx.run_until_parked();

        assert_eq!(
            events.borrow().as_slice(),
            [
                MenuActivation::Action {
                    action: "close",
                    source: MenuActivationSource::Keyboard,
                },
                MenuActivation::Action {
                    action: "inspect",
                    source: MenuActivationSource::Keyboard,
                },
            ]
        );
    }

    #[gpui::test]
    fn keyboard_context_menu_should_share_request_gate_activation_and_focus_cleanup(
        cx: &mut TestAppContext,
    ) {
        cx.update(super::init);
        cx.set_global(test_theme());
        let accept = Rc::new(Cell::new(false));
        let requests = Rc::new(Cell::new(0));
        let activations = Rc::new(RefCell::new(Vec::new()));
        let (root, cx) = cx.add_window_view(|_, cx| KeyboardContextRoot {
            focus: cx.focus_handle(),
            accept: accept.clone(),
            requests: requests.clone(),
            activations: activations.clone(),
            disabled: false,
        });
        cx.update(|window, cx| {
            window.activate_window();
            let focus = root.read(cx).focus.clone();
            focus.focus(window, cx);
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("shift-f10");
        cx.run_until_parked();
        assert_eq!(requests.get(), 1);
        assert!(!cx.update(|window, cx| window_menu_is_open(window, cx)));
        assert!(cx.update(|window, cx| root.read(cx).focus.is_focused(window)));

        accept.set(true);
        cx.simulate_keystrokes("ctrl-shift-f10");
        cx.run_until_parked();
        assert_eq!(requests.get(), 1);
        cx.simulate_keystrokes("fn-shift-f10");
        cx.run_until_parked();
        assert!(cx.update(|window, cx| window_menu_is_open(window, cx)));
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(
            activations.borrow().as_slice(),
            [MenuActivation::Action {
                action: "inspect",
                source: MenuActivationSource::Keyboard
            }]
        );
        assert!(cx.update(|window, cx| root.read(cx).focus.is_focused(window)));

        cx.simulate_keystrokes("menu");
        cx.run_until_parked();
        assert!(cx.update(|window, cx| window_menu_is_open(window, cx)));
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(!cx.update(|window, cx| window_menu_is_open(window, cx)));
        assert!(cx.update(|window, cx| root.read(cx).focus.is_focused(window)));

        root.update(cx, |root, cx| {
            root.disabled = true;
            cx.notify();
        });
        cx.run_until_parked();
        cx.simulate_keystrokes("shift-f10");
        cx.run_until_parked();
        assert!(!cx.update(|window, cx| window_menu_is_open(window, cx)));
        assert_eq!(requests.get(), 3);
    }

    struct ContextRoot {
        primary_presses: Rc<Cell<usize>>,
    }

    impl Render for ContextRoot {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let primary_presses = self.primary_presses.clone();
            ContextMenu::new(
                "context",
                "Context actions",
                div()
                    .debug_selector(|| "context-target".into())
                    .w(px(80.0))
                    .h(px(40.0))
                    .on_mouse_down(MouseButton::Left, move |_, _, _| {
                        primary_presses.set(primary_presses.get() + 1);
                    }),
                vec![MenuEntry::action("Inspect", ())],
            )
            .on_activate(|_, _, _| {})
        }
    }

    struct ContextCursorRoot;

    impl Render for ContextCursorRoot {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let menu = |id: &'static str| {
                ContextMenu::new(
                    id,
                    "Context actions",
                    div().w(px(80.0)).h(px(40.0)),
                    vec![MenuEntry::action("Inspect", ())],
                )
                .debug_selector(id)
                .on_activate(|_, _, _| {})
            };
            // The surrounding element requests the text cursor, as a terminal does around its
            // context menu.
            div()
                .flex()
                .cursor(gpui::CursorStyle::IBeam)
                .child(menu("default-context-cursor"))
                .child(menu("preserving-context-cursor").preserve_trigger_cursor())
        }
    }

    #[gpui::test]
    fn context_trigger_should_request_the_default_cursor_unless_it_preserves_the_surrounding_one(
        cx: &mut TestAppContext,
    ) {
        cx.update(super::init);
        cx.set_global(test_theme());
        let (_, cx) = cx.add_window_view(|_, _| ContextCursorRoot);
        let mut cursor_over = |selector: &'static str| {
            let trigger = cx.debug_bounds(selector).expect("context menu trigger");
            cx.simulate_mouse_move(trigger.center(), None, Modifiers::none());
            cx.update(|window, _| window.requested_cursor_style())
        };

        assert_eq!(
            cursor_over("default-context-cursor"),
            Some(gpui::CursorStyle::Arrow)
        );
        assert_eq!(
            cursor_over("preserving-context-cursor"),
            Some(gpui::CursorStyle::IBeam)
        );
    }

    struct ContextDragRoot {
        activations: Rc<Cell<usize>>,
    }

    impl Render for ContextDragRoot {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let activations = self.activations.clone();
            ContextMenu::new(
                "drag-context",
                "Context actions",
                div()
                    .debug_selector(|| "drag-context-target".into())
                    .w(px(80.0))
                    .h(px(40.0)),
                vec![MenuEntry::action("Drag Inspect", ()).debug_selector("drag-context-entry")],
            )
            .on_activate(move |_, _, _| activations.set(activations.get() + 1))
        }
    }

    #[gpui::test]
    fn context_press_drag_release_should_activate_with_the_secondary_button(
        cx: &mut TestAppContext,
    ) {
        cx.update(super::init);
        cx.set_global(test_theme());
        let activations = Rc::new(Cell::new(0));
        let root_activations = activations.clone();
        let (_, cx) = cx.add_window_view(move |_, _| ContextDragRoot {
            activations: root_activations,
        });
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        let target = cx
            .debug_bounds("drag-context-target")
            .unwrap_or_else(|| panic!("context target not painted"));

        cx.simulate_mouse_down(target.center(), MouseButton::Right, Modifiers::none());
        cx.run_until_parked();
        let entry = cx
            .debug_bounds("drag-context-entry")
            .unwrap_or_else(|| panic!("context entry not painted"));
        cx.simulate_mouse_move(entry.center(), Some(MouseButton::Right), Modifiers::none());
        cx.simulate_mouse_up(entry.center(), MouseButton::Right, Modifiers::none());
        cx.run_until_parked();

        assert_eq!(activations.get(), 1);
    }

    #[gpui::test]
    fn context_menu_should_open_for_control_primary_click(cx: &mut TestAppContext) {
        cx.update(super::init);
        cx.set_global(test_theme());
        let (_, cx) = cx.add_window_view(|_, _| ContextRoot {
            primary_presses: Rc::new(Cell::new(0)),
        });
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        let target = cx
            .debug_bounds("context-target")
            .unwrap_or_else(|| panic!("target not painted"));
        let modifiers = Modifiers {
            control: true,
            ..Modifiers::none()
        };
        cx.simulate_click(target.center(), modifiers);
        cx.run_until_parked();
        assert!(cx.debug_bounds("Inspect").is_some());
    }

    #[gpui::test]
    fn linux_control_click_reaches_content_and_secondary_button_still_opens_menu(
        cx: &mut TestAppContext,
    ) {
        cx.update(super::init);
        cx.set_global(test_theme());
        cx.update(|cx| {
            crate::install_pointer_conventions(cx, crate::PointerConventions::SecondaryButton)
        });
        let primary_presses = Rc::new(Cell::new(0));
        let (_, cx) = cx.add_window_view(|_, _| ContextRoot {
            primary_presses: primary_presses.clone(),
        });
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        let target = cx.debug_bounds("context-target").expect("target painted");
        cx.simulate_click(target.center(), Modifiers::control());
        cx.run_until_parked();
        assert!(cx.debug_bounds("Inspect").is_none());
        assert_eq!(primary_presses.get(), 1);
        cx.simulate_mouse_down(target.center(), MouseButton::Right, Modifiers::none());
        cx.run_until_parked();
        assert!(cx.debug_bounds("Inspect").is_some());
        assert_eq!(primary_presses.get(), 1);
    }
}
