use super::*;
use crate::ui::appearance::gpui_color;
use crate::ui::chrome_geometry::RadiusRole;
use crate::ui::chrome_icons::IconRole;
use crate::ui::chrome_typography::{ChromeTextStyleExt as _, TextRole};
use crate::ui::drag_and_drop::{
    ItemMotion, LIFTED_OPACITY, SelectionOverlay, SelectionPart, drag_release_observer,
    lift_shadow, prepaint_selection_last,
};
use crate::ui::selection_chip::{ChipPaint, ChipShape, SelectionChip};
use gpui::{
    Bounds, Div, Element, ElementId, GlobalElementId, InspectorElementId, LayoutId, Stateful,
    accesskit,
};
use spaceterm_ui::{ContextMenuTarget, HoverFade};

/// How far a new row grows in before it shows, fading in after. Its words sit clear of its
/// growing edge by then, so its slot never cuts through them.
pub(super) const ROW_REVEAL: f32 = 0.85;

/// Adds the selection semantics to the existing scroll element so the tree keeps its row children.
struct WorkspaceTree(Stateful<Div>);

impl IntoElement for WorkspaceTree {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for WorkspaceTree {
    type RequestLayoutState = <Stateful<Div> as Element>::RequestLayoutState;
    type PrepaintState = <Stateful<Div> as Element>::PrepaintState;

    fn id(&self) -> Option<ElementId> {
        Element::id(&self.0)
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        self.0.source_location()
    }

    fn a11y_role(&self) -> Option<accesskit::Role> {
        Some(accesskit::Role::Tree)
    }

    fn write_a11y_info(&self, node: &mut accesskit::Node) {
        self.0.write_a11y_info(node);
        node.set_multiselectable();
    }

    fn request_layout(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        self.0.request_layout(id, inspector_id, window, cx)
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        self.0.prepaint(id, inspector_id, bounds, state, window, cx)
    }

    fn paint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.0.paint(
            id,
            inspector_id,
            bounds,
            request_layout,
            prepaint,
            window,
            cx,
        );
    }
}

#[cfg(test)]
#[test]
fn workspace_tree_reports_multiselection_to_accesskit() {
    let tree = WorkspaceTree(div().id("workspace-tree").aria_label("Workspaces"));
    let mut node = accesskit::Node::new(tree.a11y_role().expect("workspace tree role"));
    tree.write_a11y_info(&mut node);
    assert!(node.is_multiselectable());
    assert_eq!(node.label(), Some("Workspaces"));
}

/// Where the pointer stands over one row.
pub(super) struct RowHover {
    /// How far the row has eased toward its hovered paint.
    pub(super) level: f32,
    /// What follows the pointer over the row; the lifted copy has none.
    pub(super) tracker: Option<HoverFade>,
}

/// A row's hover as read at the start of a frame.
pub(super) struct RowFade {
    fade: HoverFade,
    level: f32,
    /// Each disclosed Worktree row's hover, in list order.
    worktrees: Vec<RowFade>,
}

/// How far a Workspace row discloses its Worktree rows this frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct RowDisclosure {
    /// From 0 with the Worktree rows hidden to 1 with them disclosed.
    pub(super) disclosed: f32,
    /// How far the chevron shows, from 0 without a Worktree section to 1 with one.
    pub(super) chevron: f32,
}

impl RowDisclosure {
    /// A row at rest with `section`.
    pub(super) fn at_rest(section: Option<&WorktreeSection>) -> Self {
        let frame = GroupFrame::at_rest(section);
        Self {
            disclosed: frame.disclosed.reveal,
            chevron: frame.disclosing.reveal,
        }
    }
}

const DISCLOSURE_WIDTH: f32 = 16.0;
const ICON_COLUMN_WIDTH: f32 = 18.0;
const ROW_CONTENT_GAP: f32 = 10.0;
const SINGLE_LINE_ROW_HEIGHT: f32 = 32.0;
const WORKTREE_LEVEL_INDENT: f32 = 14.0;

/// The chip carrying a Workspace row's hover and persistent selection. An emphasized selection
/// marks a sidebar with keyboard focus.
fn row_chip(
    selected: bool,
    emphasized: bool,
    appearance: &crate::ui::appearance::ChromeAppearance,
    colors: &crate::appearance::ChromeColors,
    selection_colors: &crate::appearance::ChromeColors,
    cx: &App,
) -> SelectionChip {
    let paint = if selected {
        ChipPaint {
            fill: Some(selection_colors.row_selected_background),
            rim: Some(selection_colors.row_selected_border),
            hover_fill: appearance
                .active
                .then_some(selection_colors.row_selected_hover_background),
            hover_rim: appearance
                .active
                .then_some(selection_colors.row_selected_hover_border),
        }
    } else {
        ChipPaint {
            fill: None,
            rim: None,
            hover_fill: appearance.active.then_some(colors.row_hover_background),
            hover_rim: appearance.active.then_some(colors.row_hover_border),
        }
    };
    let paint = if selected && emphasized {
        // The accent is opaque, so the window's material does not thin it.
        paint
    } else if selected {
        paint.selected_on(appearance, colors.row_background)
    } else {
        paint.raised_on(appearance, colors.row_background)
    };
    let frame = crate::ui::workspace_frame::WorkspaceFrame::for_appearance(appearance, cx);
    SelectionChip::new(
        // A row's chip keeps the frame's one visible gap on both sides: to the window edge on one,
        // and to the Pane beside the sidebar on the other.
        ChipShape {
            inset_leading: frame.sidebar_chip_leading_inset(),
            inset_trailing: frame.sidebar_chip_trailing_inset(),
            inset_y: appearance.spacing(SIDEBAR_ROW_SELECTION_INSET_Y),
            radius: frame.chip_radius(),
        },
        paint,
    )
}

/// The leading and trailing row padding that keeps a row's content balanced inside its chip.
fn row_padding(appearance: &crate::ui::appearance::ChromeAppearance, cx: &App) -> (Pixels, Pixels) {
    let frame = crate::ui::workspace_frame::WorkspaceFrame::for_appearance(appearance, cx);
    let air = appearance.spacing(SIDEBAR_ROW_CHIP_PADDING);
    (
        frame.sidebar_chip_leading_inset() + air,
        frame.sidebar_chip_trailing_inset() + air,
    )
}

/// A row's chip and the Panel-host row colors its text and icons use, promoted for a selected row
/// and eased toward hover paint.
fn row_paint(
    selected: bool,
    emphasized: bool,
    hover: f32,
    appearance: &crate::ui::appearance::ChromeAppearance,
    cx: &App,
) -> (SelectionChip, crate::appearance::ChromeColors) {
    let mut row_colors = appearance
        .host_colors(spaceterm_ui::ControlHost::Panel)
        .clone();
    // The chip's paints are read before the selected colors are promoted below, because that
    // promotion is what the row's text and icons consume. A keyboard-focused sidebar emphasizes
    // its selection in the accent color, like an AppKit source list, and draws no focus ring.
    let selection_colors = if emphasized {
        crate::ui::selection_chip::emphasized_selection_colors(&row_colors)
    } else if appearance.active {
        appearance
            .unfocused_selection_colors(spaceterm_ui::ControlHost::Panel)
            .clone()
    } else {
        row_colors.clone()
    };
    let chip = row_chip(
        selected,
        emphasized,
        appearance,
        &row_colors,
        &selection_colors,
        cx,
    );
    if selected {
        row_colors.row_selected_background = selection_colors.row_selected_background;
        row_colors.row_selected_hover_background = selection_colors.row_selected_hover_background;
        row_colors.row_foreground = selection_colors.row_selected_foreground;
        row_colors.row_secondary = selection_colors.row_selected_secondary;
        row_colors.row_icon = selection_colors.row_selected_icon;
        row_colors.row_hover_foreground = selection_colors.row_selected_hover_foreground;
        row_colors.row_hover_secondary = selection_colors.row_selected_hover_secondary;
        row_colors.row_hover_icon = selection_colors.row_selected_hover_icon;
    }
    // Text and icons follow the chip's hover paint.
    let level = f64::from(hover);
    row_colors.row_foreground = row_colors
        .row_foreground
        .fade(row_colors.row_hover_foreground, level);
    row_colors.row_secondary = row_colors
        .row_secondary
        .fade(row_colors.row_hover_secondary, level);
    row_colors.row_icon = row_colors.row_icon.fade(row_colors.row_hover_icon, level);
    (chip, row_colors)
}

/// Where a Worktree row's icon starts: one level inside its Workspace's icon.
fn worktree_indent(appearance: &crate::ui::appearance::ChromeAppearance, cx: &App) -> Pixels {
    row_padding(appearance, cx).0 + appearance.spacing(WORKTREE_LEVEL_INDENT)
}

/// The one muted line an empty Workspace list shows where its first row would be. It speaks for
/// the whole list, never for one server, so the list keeps no per-server placeholder. The stage
/// beside it already says no Workspace is attached, so the line only says where they appear.
fn empty_list_caption(
    appearance: &crate::ui::appearance::ChromeAppearance,
    cx: &App,
) -> AnyElement {
    let (leading, trailing) = row_padding(appearance, cx);
    let colors = appearance.host_colors(spaceterm_ui::ControlHost::Panel);
    div()
        .id("workspace-list-empty")
        .debug_selector(|| "workspace-list-empty".to_owned())
        .w_full()
        .flex_shrink_0()
        .pl(leading)
        .pr(trailing)
        .py(appearance.spacing(SIDEBAR_ROW_SELECTION_INSET_Y + 4.0))
        .whitespace_normal()
        .chrome_text(appearance.typography.style(TextRole::Secondary))
        .text_color(gpui_color(colors.text_muted))
        .child(gpui::Text::new(
            "workspace-list-empty-text".into(),
            EMPTY_LIST_DETAIL.into(),
        ))
        .into_any_element()
}

const NO_TABS: &str = "No Tabs";
pub(super) const EMPTY_LIST_DETAIL: &str = "Workspaces you attach appear here.";

/// The height of a row that holds one line: an expanded Workspace's.
fn single_line_row_height(appearance: &crate::ui::appearance::ChromeAppearance) -> Pixels {
    appearance.spacing(SINGLE_LINE_ROW_HEIGHT).max(
        appearance
            .typography
            .style(TextRole::Navigation)
            .line_height
            + appearance
                .spacing(SIDEBAR_ROW_TITLE_LINE_PADDING + 2.0 * SIDEBAR_ROW_SELECTION_INSET_Y),
    )
}

/// The height of a Workspace row `disclosed` of the way from collapsed to expanded.
fn workspace_row_height(
    appearance: &crate::ui::appearance::ChromeAppearance,
    disclosed: f32,
) -> Pixels {
    let (collapsed, expanded) = (row_height(appearance), single_line_row_height(appearance));
    if disclosed <= 0.0 {
        collapsed
    } else if disclosed >= 1.0 {
        expanded
    } else {
        collapsed + (expanded - collapsed) * disclosed
    }
}

/// How much taller line 2 makes a row, with the gap above it.
fn detail_line_height(appearance: &crate::ui::appearance::ChromeAppearance) -> Pixels {
    appearance.typography.style(TextRole::Secondary).line_height
        + appearance.spacing(SIDEBAR_ROW_DETAIL_LINE_PADDING + SIDEBAR_ROW_LINE_GAP)
}

fn row_height(appearance: &crate::ui::appearance::ChromeAppearance) -> Pixels {
    let content_height = appearance
        .typography
        .style(TextRole::Navigation)
        .line_height
        + appearance.typography.style(TextRole::Secondary).line_height
        + appearance.spacing(
            SIDEBAR_ROW_TITLE_LINE_PADDING + SIDEBAR_ROW_DETAIL_LINE_PADDING + SIDEBAR_ROW_LINE_GAP,
        );
    appearance.spacing(SIDEBAR_ROW_HEIGHT).max(content_height)
}

/// Resolves the rename frame after the row enters its Panel control host.
#[derive(IntoElement)]
struct WorkspaceRenameField {
    workspace_id: WorkspaceId,
    input: Entity<TextInput>,
    focus_handle: FocusHandle,
    appearance: crate::ui::appearance::ChromeAppearance,
}

impl gpui::RenderOnce for WorkspaceRenameField {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let focus_on_click = self.focus_handle.clone();
        let text_style = self.appearance.typography.style(TextRole::Navigation);
        let field_height = self
            .appearance
            .spacing(22.0)
            .max(text_style.line_height + self.appearance.spacing(6.0));
        spaceterm_ui::field_frame(
            ("workspace-rename-input", self.workspace_id.get()),
            &self.focus_handle,
            spaceterm_ui::FieldState::default(),
            RadiusRole::ControlSmall.pixels(),
            cx,
        )
        .debug_selector(move || format!("workspace-rename-input-{}", self.workspace_id.get()))
        .h(field_height)
        .w_full()
        .px(self.appearance.spacing(5.0))
        .flex()
        .items_center()
        .chrome_text(text_style)
        .text_color(gpui_color(self.appearance.colors.text))
        .on_click(move |_, window, cx| {
            focus_on_click.focus(window, cx);
            cx.stop_propagation();
        })
        .child(self.input)
    }
}

pub(super) fn row_background(
    appearance: &crate::ui::appearance::ChromeAppearance,
) -> Option<Color> {
    let colors = appearance.host_colors(spaceterm_ui::ControlHost::Panel);
    let base = crate::ui::workspace_frame::base_surface(&appearance.colors);
    (colors.row_background != base).then(|| {
        appearance.materials.paint(
            crate::appearance::SurfaceRole::Surface,
            base,
            colors.row_background,
        )
    })
}

/// Whether a row face is the row in the Workspace list, its lifted copy following the pointer, or
/// the row of a Workspace that left, fading where it stood.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum RowRole {
    InList,
    Lifted,
    /// The row of a Workspace that left, which keeps whether it carried the selection.
    Leaving {
        selected: bool,
    },
}

impl WorkspaceSidebar {
    /// One Workspace row, or the lifted copy that follows the pointer during a drag. The copy
    /// claims no pointer input because it lies over every drop target.
    #[expect(
        clippy::too_many_arguments,
        reason = "one row render step needs its model, role, hover, disclosure, owner, presentation, and host geometry"
    )]
    pub(super) fn render_workspace_row(
        &self,
        row: WorkspaceRowViewModel,
        role: RowRole,
        hover: RowHover,
        disclosure: RowDisclosure,
        sidebar: WeakEntity<Self>,
        presentation: &crate::desktop_profile::DesktopPresentation,
        window: &Window,
        appearance: &crate::ui::appearance::ChromeAppearance,
        cx: &App,
    ) -> AnyElement {
        let WorkspaceRowViewModel {
            workspace_id,
            name,
            path,
            machine,
            tooltip,
            pinned,
            remote_connection_phase,
            repository,
            worktrees,
            creates_worktrees,
            active,
            binding,
        } = row;
        let row_background = row_background(appearance);
        let emphasized = appearance.active && self.has_visible_focus(window);
        let lifted = role == RowRole::Lifted;
        // A row outside the list takes no input and keeps the selection it showed.
        let detached = role != RowRole::InList;
        let selected = match role {
            RowRole::InList => self.selected_key() == Some(SidebarRowKey::Workspace(workspace_id)),
            RowRole::Lifted => active,
            RowRole::Leaving { selected } => selected,
        };
        let batch_selected = !detached
            && self
                .batch_selection
                .as_ref()
                .is_some_and(|set| set.contains(&workspace_id));
        let RowHover {
            level: hover,
            tracker,
        } = hover;
        let hover = if appearance.active { hover } else { 0.0 };
        let level = f64::from(hover);
        let (chip, row_colors) = row_paint(selected, emphasized, hover, appearance, cx);
        let chip = if detached {
            chip
        } else if self.workspace_reorder.motion(workspace_id, cx).lifted {
            chip.landing(row_colors.row_foreground)
        } else if emphasized
            && self.batch_selection.is_some()
            && self.cursor == Some(SidebarRowKey::Workspace(workspace_id))
            && !selected
        {
            chip.outlined(row_colors.primary_background)
        } else {
            self.outline_menu_target(chip, SidebarRowKey::Workspace(workspace_id), appearance)
        };
        let expanded = worktrees.as_ref().map(|section| section.expanded);
        // A disclosing row describes the Workspace: its pin moves to line 1, and while expanded
        // its one line leaves each directory and branch to the Worktree rows below it.
        let disclosing = expanded.is_some();
        let single_line = expanded == Some(true);
        // Between collapsed and expanded, line 2 fades as the row's height eases between one and
        // two lines, and line 1 moves between the centers of each.
        let RowDisclosure { disclosed, chevron } = disclosure;
        let shows_detail = disclosed < 1.0;
        // A collapsed row stands for its Active Worktree, so its menu removes that Worktree.
        let collapsed_worktree = worktrees
            .as_ref()
            .filter(|section| !section.expanded)
            .and_then(|section| section.rows().find(|worktree| worktree.active))
            .filter(|worktree| {
                !matches!(
                    worktree.removal,
                    WorktreeRemoval::Main | WorktreeRemoval::Unlisted
                )
            })
            .map(|worktree| {
                (
                    worktree.worktree_id,
                    worktree.name.clone(),
                    worktree.removal,
                )
            });
        // Text helpers consume no materials or surfaces. Give only those helpers the promoted
        // Panel-host row colors while all surface composition keeps the root appearance.
        let mut row_text_appearance = appearance.clone();
        row_text_appearance.colors = row_colors.clone();
        let click_sidebar = sidebar.clone();
        let remote_status = remote_connection_phase.and_then(remote_connection_status);
        let remote_color =
            remote_connection_phase.map(|phase| remote_connection_color(phase, &row_colors));
        // The Remote connection status takes line 2 from the repository, as it takes it from the
        // directory.
        let repository = repository.filter(|_| remote_status.is_none());
        let pull_request_paint = appearance.colors.pull_request(if selected {
            appearance.colors.row_selected_background
        } else {
            crate::ui::workspace_frame::base_surface(&appearance.colors)
        });
        let workspace_status = binding.as_ref().and_then(|binding| binding.status.as_ref());
        let (detail, detail_color, detail_selector) = if let Some(status) = workspace_status {
            (
                status.label(),
                // Work in progress keeps the directory's quiet color; only a problem warns.
                status.warning.then_some(row_colors.warning),
                Some(format!("workspace-row-status-{}", workspace_id.get())),
            )
        } else if let Some(status) = remote_status {
            (
                status.into(),
                remote_color,
                Some(format!(
                    "workspace-row-remote-status-{}",
                    workspace_id.get()
                )),
            )
        } else {
            (path, None, None)
        };
        let under_pointer = |paint: WorkspaceStatusPaint| WorkspaceStatusPaint {
            normal: paint.normal.fade(paint.hovered, level),
            ..paint
        };
        let detail_paint = detail_color.map(|color| {
            under_pointer(workspace_row_status_paint(
                color,
                selected,
                4.5,
                &row_colors,
            ))
        });
        // The row icon carries the Remote connection status, as the collapsed identity does.
        let icon_paint = remote_color.map(|color| {
            under_pointer(workspace_row_status_paint(
                color,
                selected,
                3.0,
                &row_colors,
            ))
        });
        let target_name = name.clone();
        let target_detail = if single_line {
            tooltip.clone()
        } else {
            detail.clone()
        };
        // Another computer's Workspace names that computer, as its title does, so same-named rows
        // on different servers stay distinguishable when a row is reached on its own.
        let target_detail: SharedString = match &machine {
            Some(machine) => format!("{machine}, {target_detail}").into(),
            None => target_detail,
        };
        let on_machine = machine
            .as_ref()
            .map_or_else(String::new, |machine| format!(" on {machine}"));
        let accessibility_name = match (workspace_status, remote_status) {
            (Some(status), _) => {
                format!(
                    "Workspace actions for {name}{on_machine}, {}",
                    status.label()
                )
            }
            (None, Some(status)) if binding.is_none() => {
                format!("Workspace actions for {name}{on_machine}, connection {status}")
            }
            (None, _) => format!("Workspace actions for {name}{on_machine}"),
        };
        let rename = self
            .rename
            .as_ref()
            .filter(|rename| rename.workspace_id == workspace_id);
        let renaming = rename.is_some();
        let first_line = if let Some(rename) = rename {
            WorkspaceRenameField {
                workspace_id,
                input: rename.input.clone(),
                focus_handle: rename.focus_handle.clone(),
                appearance: row_text_appearance.clone(),
            }
            .into_any_element()
        } else {
            div()
                .id(("workspace-row-name", workspace_id.get()))
                .debug_selector(move || format!("workspace-row-name-{}", workspace_id.get()))
                .w_full()
                .truncate()
                .chrome_text(appearance.typography.style(TextRole::Navigation))
                .text_color(gpui_color(row_colors.row_foreground))
                .child(name.clone())
                .into_any_element()
        };

        let tooltip_text = remote_status
            .map(|status| format!("{tooltip}: {status}"))
            .unwrap_or_else(|| tooltip.to_string());
        let tooltip_text = format!("{name}\n{tooltip_text}");
        let tooltip_label = if binding.is_some() {
            "Workspace"
        } else if remote_status.is_some() {
            "Workspace connection"
        } else if disclosing {
            "Workspace"
        } else {
            "Directory"
        };

        let (row_padding_leading, row_padding_trailing) = row_padding(appearance, cx);
        let drag_sidebar = sidebar.clone();
        let owner = sidebar.entity_id();
        // The lifted copy shows its whole lift; the row in the list shows what remains of its
        // lift as it settles.
        let lift = match role {
            RowRole::InList => self.workspace_reorder.motion(workspace_id, cx).lift,
            RowRole::Lifted => 1.0,
            RowRole::Leaving { .. } => 0.0,
        };
        let element_name = match role {
            RowRole::InList => "workspace-row",
            RowRole::Lifted => "workspace-row-preview",
            RowRole::Leaving { .. } => "workspace-row-leaving",
        };
        // The chevron, and the "+" of an expanded row, trail the name on line 1, so line 2 runs
        // to the row's end like a row without Worktrees. A collapsed row offers New Worktree from
        // its menu.
        // A row whose Worktree section left keeps its fading chevron, which no longer acts.
        let trailing = expanded
            .or((chevron > 0.0).then_some(false))
            .map(|shown_expanded| {
                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .when(
                        shown_expanded && creates_worktrees && !detached && !renaming,
                        |trailing| {
                            trailing.child(new_worktree_button(
                                workspace_id,
                                // The button keeps its place while hidden, so the row never
                                // shifts.
                                (if selected { 1.0 } else { hover }) * disclosed,
                                sidebar.clone(),
                                binding.as_ref().is_none_or(|s| s.edits),
                                appearance,
                            ))
                        },
                    )
                    .child(self.render_disclosure(
                        workspace_id,
                        expanded,
                        disclosure,
                        !detached,
                        row_colors.row_icon,
                        sidebar.clone(),
                        appearance,
                    ))
            });
        // The list draws the selection of a row in it beneath every row, so nothing a row clips
        // cuts it off. The row draws its own chip only as the place a release would land it.
        // The selection a Workspace that left held fades where the list drew it.
        let drawn_chip =
            !selected || lifted || self.workspace_reorder.motion(workspace_id, cx).lifted;
        let row_content = div()
            .id((element_name, workspace_id.get()))
            .debug_selector(move || {
                format!(
                    "{element_name}-{}-{}",
                    workspace_id.get(),
                    if active { "active" } else { "inactive" }
                )
            })
            .relative()
            .w_full()
            .h(workspace_row_height(appearance, disclosed))
            .flex_shrink_0()
            .pl(row_padding_leading)
            .pr(row_padding_trailing)
            .flex()
            .flex_row()
            .items_center()
            .gap(appearance.spacing(ROW_CONTENT_GAP))
            .when(!detached, |row| row.block_mouse_except_scroll())
            .when_some(row_background, |row, background| {
                row.bg(gpui_color(background))
            })
            .when(lifted, |row| row.opacity(LIFTED_OPACITY))
            .when(drawn_chip, |row| {
                let selector = format!("{element_name}-selection-{}", workspace_id.get());
                row.child(if lift > 0.0 {
                    chip.render_lifted(selector, hover.max(lift), lift_shadow(appearance, lift))
                } else {
                    chip.render(selector, hover)
                })
            })
            .when(!detached, |row| {
                row.on_click(move |event, window, cx| {
                    let _ = click_sidebar.update(cx, |sidebar, cx| {
                        sidebar.click_workspace_row(workspace_id, event.modifiers(), window, cx);
                    });
                    cx.stop_propagation();
                })
            })
            .when(!renaming && !detached, |row| {
                row.on_drag(
                    DraggedWorkspace {
                        workspace_id,
                        owner,
                    },
                    move |_, cursor_offset, window, cx| {
                        let preview = drag_sidebar
                            .update(cx, |sidebar, cx| {
                                sidebar.begin_workspace_drag(
                                    workspace_id,
                                    cursor_offset,
                                    window,
                                    cx,
                                )
                            })
                            .unwrap_or_else(|_| DragPreview::empty());
                        cx.new(|_| preview)
                    },
                )
            })
            .child(
                div()
                    .w(appearance.spacing(ICON_COLUMN_WIDTH))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .text_color(gpui_color(
                                icon_paint.map_or(row_colors.row_icon, |paint| paint.normal),
                            ))
                            .child(Icon::inherited(
                                if remote_connection_phase.is_some() {
                                    IconName::Globe
                                } else {
                                    IconName::Terminal
                                },
                                appearance.icons.metrics(IconRole::Row).glyph_size,
                            )),
                    ),
            )
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap(appearance.spacing(SIDEBAR_ROW_LINE_GAP))
                    // Between one and two lines, the lines fill the row and clip there, so line 2
                    // never draws over the row below. The padding moves line 1 from where two
                    // lines center it toward where one line centers it.
                    .when(shows_detail && disclosed > 0.0, |lines| {
                        lines
                            .debug_selector(move || {
                                format!("workspace-row-lines-{}", workspace_id.get())
                            })
                            .h(workspace_row_height(appearance, disclosed))
                            .justify_center()
                            .overflow_hidden()
                            .pt(detail_line_height(appearance) * disclosed)
                    })
                    .child(
                        div()
                            .flex()
                            .gap(appearance.spacing(ROW_CONTENT_GAP))
                            .child(
                                div().min_w_0().flex_1().child(text::title(
                                    name,
                                    first_line,
                                    if renaming { None } else { machine },
                                    (pinned && disclosing && !renaming)
                                        .then_some(text::TitleMark::Pinned),
                                    workspace_id.get(),
                                    row_text_appearance.clone(),
                                )),
                            )
                            .when(batch_selected, |line| {
                                line.child(Icon::new(
                                    IconName::Check,
                                    appearance.icons.metrics(IconRole::Row).glyph_size,
                                    gpui_color(row_colors.row_foreground),
                                ))
                            })
                            .children(trailing),
                    )
                    .when(shows_detail, |lines| {
                        let detail = text::detail(
                            detail,
                            repository.map(|badge| text::RowRepository {
                                badge,
                                pull_request_paint,
                                // A row outside the list opens no Pull Request.
                                interactive: !detached,
                            }),
                            pinned && !disclosing && detail_color.is_none(),
                            detail_paint,
                            detail_selector,
                            workspace_id.get(),
                            row_text_appearance,
                        );
                        if disclosed > 0.0 {
                            lines.child(div().opacity(1.0 - disclosed).child(detail))
                        } else {
                            lines.child(detail)
                        }
                    }),
            )
            // Rows rest on the continuous base surface without separators. The hover and selection
            // chips alone give each Workspace its shape; collection focus never adds a row ring.
            .when_some(tracker, |row, tracker| row.child(tracker.tracker()));
        if detached {
            return row_content.into_any_element();
        }
        let row = Tooltip::new(("workspace-row-tooltip", workspace_id.get()), tooltip_label)
            .detail(tooltip_text)
            .debug_selector(format!("workspace-row-tooltip-{}", workspace_id.get()))
            .attach(row_content, TooltipTargetVisibility::Visible)
            .into_any_element();

        if renaming {
            return div()
                .id(("workspace-menu", workspace_id.get()))
                .debug_selector(move || format!("workspace-menu-{}", workspace_id.get()))
                .w_full()
                .flex_shrink_0()
                .child(row)
                .into_any_element();
        }

        let press_sidebar = sidebar.clone();
        let target_detail = if active && self.batch_selection.is_some() {
            format!("Active Workspace, {target_detail}").into()
        } else {
            target_detail
        };
        let target = ContextMenuTarget::new(accesskit::Role::TreeItem, target_name)
            .description(target_detail)
            .selected(if self.batch_selection.is_none() {
                selected
            } else {
                batch_selected
            })
            .level(1);
        let target = match expanded {
            Some(expanded) => target.expanded(expanded),
            None => target,
        };
        let target = target.on_press(move |_, cx| {
            let _ = press_sidebar.update(cx, |sidebar, cx| {
                sidebar.activate_workspace_row(workspace_id, cx);
            });
        });
        let key = SidebarRowKey::Workspace(workspace_id);
        let selector = format!("workspace-menu-controls-{}", workspace_id.get());
        let menu = if let Some(selection) = &self.batch_selection
            && batch_selected
            && selection.len() > 1
        {
            let rows: Vec<_> = self
                .rows
                .iter()
                .filter(|row| selection.contains(&row.workspace_id))
                .collect();
            let workspaces: Vec<_> = rows.iter().map(|row| row.workspace_id).collect();
            self.row_menu(
                key,
                selector,
                format!("Actions for {} selected Workspaces", workspaces.len()),
                row,
                workspace_batch_menu_entries(&rows),
                target,
                sidebar,
                window,
                move |_, command, _, cx| {
                    cx.emit(SidebarEvent::BatchCommand {
                        workspaces: workspaces.clone(),
                        command,
                    });
                },
            )
        } else {
            self.row_menu(
                key,
                selector,
                accessibility_name,
                row,
                // An expanded Workspace's Tabs belong to its Worktrees, whose rows open them.
                workspace_menu_entries(
                    !single_line,
                    creates_worktrees,
                    collapsed_worktree,
                    pinned,
                    remote_connection_phase,
                    binding.as_ref(),
                    presentation,
                ),
                target,
                sidebar,
                window,
                move |sidebar, command, window, cx| {
                    sidebar.perform_menu_command(workspace_id, command, window, cx);
                },
            )
        };
        div()
            .id(("workspace-menu", workspace_id.get()))
            .debug_selector(move || format!("workspace-menu-{}", workspace_id.get()))
            .w_full()
            .flex_shrink_0()
            .child(menu)
            .into_any_element()
    }

    /// Each row a Workspace group draws this frame, in order, with how far its face stands from
    /// the group's start and how tall its slot is, closing gaps and growth included.
    fn group_layout(
        &self,
        workspace_id: WorkspaceId,
        appearance: &crate::ui::appearance::ChromeAppearance,
        cx: &App,
    ) -> Vec<(GroupRow, Pixels, Pixels)> {
        let Some(group) = self.groups.get(&workspace_id) else {
            return Vec::new();
        };
        let mut top = px(0.0);
        group
            .row_ids()
            .into_iter()
            .map(|row| {
                let natural = match row {
                    GroupRow::Workspace => {
                        workspace_row_height(appearance, group.frame.disclosed.reveal)
                    }
                    GroupRow::Worktree(_) => row_height(appearance),
                };
                let motion = group.rows.motion(row, cx);
                let face = top + motion.leading_gap;
                let slot =
                    motion.leading_gap + motion.extent.unwrap_or(natural) + motion.trailing_gap;
                top += slot;
                (row, face, slot)
            })
            .collect()
    }

    /// The groups of Workspaces that left the list from a closing gap, each as it drew as it
    /// left and as much of it as shows, fading before the gap closes. Their rows take no input
    /// and present no accessible element.
    fn render_departed_rows(
        &self,
        leaving: &[crate::ui::drag_and_drop::Leaving<WorkspaceId>],
        presentation: &crate::desktop_profile::DesktopPresentation,
        sidebar: WeakEntity<Self>,
        window: &Window,
        appearance: &crate::ui::appearance::ChromeAppearance,
        cx: &App,
    ) -> Option<AnyElement> {
        (!leaving.is_empty()).then(|| {
            div()
                .w_full()
                .flex()
                .flex_col()
                .children(leaving.iter().map(|leaving| {
                    let departed = leaving
                        .id
                        .and_then(|workspace_id| self.departed_groups.get(&workspace_id));
                    div()
                        .w_full()
                        .h(leaving.extent)
                        .flex_shrink_0()
                        .overflow_hidden()
                        .opacity(leaving.opacity(cx) * leaving.motion().reveal(ROW_REVEAL))
                        .children(departed.map(|group| {
                            self.render_departed_group(
                                group,
                                presentation,
                                sidebar.clone(),
                                window,
                                appearance,
                                cx,
                            )
                        }))
                }))
                .into_any_element()
        })
    }

    /// The rows of a Workspace group that left, as it drew them as it left: its Workspace row,
    /// and below it its Worktree rows as far as they had disclosed, with the selection's row
    /// still painted as selected. None of them takes input.
    fn render_departed_group(
        &self,
        group: &DepartedGroup,
        presentation: &crate::desktop_profile::DesktopPresentation,
        sidebar: WeakEntity<Self>,
        window: &Window,
        appearance: &crate::ui::appearance::ChromeAppearance,
        cx: &App,
    ) -> AnyElement {
        let workspace_id = group.row.workspace_id;
        let header = self.render_workspace_row(
            group.row.clone(),
            RowRole::Leaving {
                selected: group.selected == Some(SidebarRowKey::Workspace(workspace_id)),
            },
            RowHover {
                level: 0.0,
                tracker: None,
            },
            group.disclosure,
            sidebar.clone(),
            presentation,
            window,
            appearance,
            cx,
        );
        // Each Worktree row keeps the slot it was drawn in, how far it had grown, and the rows
        // fading beside it, so nothing it showed comes back and nothing it hid shows.
        // A closing gap shows as much of the rows in it as its drawn height holds.
        let gap = |extent: Pixels, rows: &[(Option<WorktreeRowViewModel>, Pixels, f32)]| {
            div()
                .w_full()
                .h(extent)
                .flex_shrink_0()
                .overflow_hidden()
                .flex()
                .flex_col()
                .children(rows.iter().map(|(departed, extent, opacity)| {
                    div()
                        .w_full()
                        .h(*extent)
                        .flex_shrink_0()
                        .overflow_hidden()
                        .opacity(*opacity)
                        .children(departed.as_ref().map(|departed| {
                            self.render_worktree_row(
                                workspace_id,
                                departed,
                                (1, 1),
                                None,
                                Some(false),
                                sidebar.clone(),
                                window,
                                appearance,
                                cx,
                            )
                        }))
                }))
        };
        let worktrees = group.slots.iter().map(|slot| {
            let key = SidebarRowKey::Worktree(workspace_id, slot.worktree.worktree_id);
            let row = div().w_full().flex_shrink_0().opacity(slot.reveal).child(
                self.render_worktree_row(
                    workspace_id,
                    &slot.worktree,
                    slot.position,
                    None,
                    Some(group.selected == Some(key)),
                    sidebar.clone(),
                    window,
                    appearance,
                    cx,
                ),
            );
            let worktree_id = slot.worktree.worktree_id;
            div()
                .debug_selector(move || {
                    format!("worktree-slot-leaving-{}-{worktree_id}", workspace_id.get())
                })
                .w_full()
                .h(slot.height)
                .flex_shrink_0()
                .overflow_hidden()
                .flex()
                .flex_col()
                .when(slot.grows_from_end, |slot| slot.justify_end())
                // Worktree rows fade as they disclose, and keep how far they had.
                .opacity(group.disclosure.disclosed)
                .child(gap(slot.leading_gap, &slot.before))
                .child(row)
                .child(gap(slot.trailing_gap, &slot.after))
        });
        div()
            .debug_selector(move || format!("workspace-group-leaving-{}", workspace_id.get()))
            .w_full()
            .flex()
            .flex_col()
            .child(header)
            .children(worktrees)
            .into_any_element()
    }

    /// The selection on the row `key`, which the list draws beneath its rows where the frame lays
    /// that row out, gliding there from where it was drawn when it moves. `hover` is how far that
    /// row has eased toward its hovered paint.
    fn render_selection(
        &self,
        key: SidebarRowKey,
        hover: f32,
        window: &Window,
        appearance: &crate::ui::appearance::ChromeAppearance,
        cx: &App,
    ) -> SelectionOverlay {
        let workspace_id = key.workspace_id();
        let emphasized = appearance.active && self.has_visible_focus(window);
        let hover = if appearance.active { hover } else { 0.0 };
        let (chip, _) = row_paint(true, emphasized, hover, appearance, cx);
        let chip = self.outline_menu_target(chip, key, appearance);
        let motion = self.workspace_reorder.motion(workspace_id, cx);
        // A lifted Workspace shows where a release would land it instead. One that settles from
        // a drop carries the selection with what remains of its lift.
        let lifted = motion.lifted;
        let lift = match key {
            SidebarRowKey::Workspace(_) => motion.lift,
            SidebarRowKey::Worktree(..) => 0.0,
        };
        let shadow = lift_shadow(appearance, lift);
        let selector = match key {
            SidebarRowKey::Workspace(workspace_id) => {
                format!("workspace-row-selection-{}", workspace_id.get())
            }
            SidebarRowKey::Worktree(workspace_id, worktree_id) => {
                format!(
                    "worktree-row-{}-{worktree_id}-selection",
                    workspace_id.get()
                )
            }
        };
        let group = self.groups.get(&workspace_id);
        let place = group.map(|group| {
            group
                .rows
                .place_face(key.group_row(), &group.row_ids(), &group.items, cx)
        });
        // Worktree rows that disclose or close show only as far as their group has opened, so a
        // selection on one stands within that, whole, and follows the group as it opens.
        let disclosing = group
            .filter(|group| group.frame.disclosed.moving)
            .and(self.row_position(workspace_id))
            .map(|position| (self.scroll_handle.clone(), position));
        let place = move |cx: &App| {
            if lifted {
                return None;
            }
            let face = place?(cx)?;
            let Some((list, position)) = &disclosing else {
                return Some(face);
            };
            let Some(group) = list.bounds_for_item(*position) else {
                return Some(face);
            };
            let top = list.offset().y + group.top();
            let bottom = list.offset().y + group.bottom();
            let along = face.top().min(bottom - face.size.height).max(top);
            Some(gpui::Bounds::new(point(face.origin.x, along), face.size))
        };
        SelectionOverlay::new(
            gpui::Axis::Vertical,
            &self.scroll_handle,
            self.workspace_reorder
                .selection_motion(workspace_id, key.worktree_id(), cx),
            place,
            move |size, opacity, part| {
                let face = div()
                    .relative()
                    .w(size.width)
                    .h(size.height)
                    .opacity(opacity);
                match part {
                    // The selection a Workspace that left held fades where it was drawn.
                    SelectionPart::Departing => {
                        face.child(chip.render("workspace-departing-selection".to_owned(), 0.0))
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

    /// Outlines the row whose menu is open. A secondary click leaves the selection where it was,
    /// so the outline is what names the row the menu acts on.
    fn outline_menu_target(
        &self,
        chip: SelectionChip,
        key: SidebarRowKey,
        appearance: &crate::ui::appearance::ChromeAppearance,
    ) -> SelectionChip {
        if self.menu == Some(key) {
            chip.outlined(
                appearance
                    .host_colors(spaceterm_ui::ControlHost::Panel)
                    .primary_background,
            )
        } else {
            chip
        }
    }

    /// Decorates a row with its context menu, which the keyboard opens from the selected row.
    #[expect(
        clippy::too_many_arguments,
        reason = "one menu decoration needs its row, entries, target, owner, and command handler"
    )]
    fn row_menu<A: Copy + 'static>(
        &self,
        key: SidebarRowKey,
        selector: String,
        accessibility_name: String,
        row: AnyElement,
        entries: Vec<MenuEntry<A>>,
        target: ContextMenuTarget,
        sidebar: WeakEntity<Self>,
        window: &Window,
        perform: impl Fn(&mut Self, A, &mut Window, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        let open_sidebar = sidebar.clone();
        let lifecycle_sidebar = sidebar.clone();
        let lifecycle_window = window.window_handle();
        let keyboard = self.keyboard_key() == Some(key);
        ContextMenu::new(
            SharedString::from(selector.clone()),
            accessibility_name,
            row,
            entries,
        )
        .size(MenuSize::Wide)
        .when(keyboard, |menu| menu.keyboard_trigger(&self.focus))
        .target(target)
        .debug_selector(selector)
        .on_open_request(move |_, window, cx| {
            open_sidebar
                .update(cx, |sidebar, cx| sidebar.request_menu(key, window, cx))
                .unwrap_or(false)
        })
        .on_lifecycle(move |event, cx| {
            let sidebar = lifecycle_sidebar.clone();
            let event = *event;
            // Menu lifecycle delivery can occur while its Window is borrowed.
            // Resolve ownership after that delivery, using the current Window facts.
            cx.defer(move |cx| {
                let _ = lifecycle_window.update(cx, |_, window, cx| {
                    let _ = sidebar.update(cx, |sidebar, cx| {
                        sidebar.handle_menu_lifecycle(key, event, window, cx);
                    });
                });
            });
        })
        .on_activate(move |activation, window, cx| {
            let command = *activation.action();
            let _ = sidebar.update(cx, |sidebar, cx| perform(sidebar, command, window, cx));
        })
        .into_any_element()
    }

    /// Each row's hover, in list order.
    pub(super) fn row_hovers(&self, window: &mut Window, cx: &mut App) -> Vec<RowFade> {
        self.rows
            .iter()
            .map(|row| {
                let fade =
                    HoverFade::new(("workspace-row-hover", row.workspace_id.get()), window, cx);
                let worktrees = row
                    .worktrees
                    .iter()
                    .filter(|section| section.expanded)
                    .flat_map(|section| section.rows())
                    .map(|worktree| {
                        let fade = HoverFade::new(
                            SharedString::from(format!(
                                "worktree-row-hover-{}-{}",
                                row.workspace_id.get(),
                                worktree.worktree_id
                            )),
                            window,
                            cx,
                        );
                        RowFade {
                            level: fade.level(window, cx),
                            fade,
                            worktrees: Vec::new(),
                        }
                    })
                    .collect();
                RowFade {
                    level: fade.level(window, cx),
                    fade,
                    worktrees,
                }
            })
            .collect()
    }

    pub(super) fn render_body(
        &self,
        hovers: Vec<RowFade>,
        sidebar: WeakEntity<Self>,
        window: &Window,
        cx: &App,
    ) -> AnyElement {
        let appearance = crate::ui::appearance::chrome(cx);
        let presentation = crate::desktop_profile::DesktopPresentation::get(cx);
        let footer_icon_size = appearance.icons.metrics(IconRole::Control).glyph_size;
        let settings_shortcut = presentation.shortcut(&crate::ui::settings_window::OpenSettings);
        let scroll_sidebar = sidebar.clone();
        let reorder_sidebar = sidebar.clone();
        let owner = sidebar.entity_id();
        let mut list = div()
            .id("workspace-list")
            .aria_label("Workspaces")
            .debug_selector(|| "workspace-list".to_owned())
            .w_full()
            .min_h_0()
            .flex_1()
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .track_scroll(&self.scroll_handle)
            .on_scroll_wheel(move |_, _, cx| {
                let _ = scroll_sidebar.update(cx, |sidebar, cx| {
                    sidebar.reveal_scrollbar(cx);
                });
            })
            .on_drag_move::<DraggedWorkspace>(move |event, _, cx| {
                let dragged = event.drag(cx);
                if dragged.owner != owner {
                    return;
                }
                let workspace_id = dragged.workspace_id;
                let pointer = event.event.position;
                let _ = reorder_sidebar.update(cx, |sidebar, cx| {
                    sidebar.drag_workspace_to(workspace_id, pointer, cx);
                });
            })
            .occlude();
        // The observer stays outside the list, whose children are exactly its rows.
        let release_sidebar = sidebar.clone();
        let release_observer = drag_release_observer(move |window, cx| {
            let pointer = window.mouse_position();
            let _ = release_sidebar.update(cx, |sidebar, cx| {
                sidebar.finish_workspace_drag(pointer, cx);
            });
        });
        // Each Workspace and its Worktrees are one scroll child, so reordering, revealing, and
        // drag previews stay indexed by Workspace.
        let selected_key = self.selected_key();
        // How far the selected row has eased toward its hovered paint, which the selection drawn
        // beneath it follows.
        let mut selected_hover = 0.0;
        for (row, fade) in self.rows.iter().zip(hovers) {
            let workspace_id = row.workspace_id;
            if selected_key == Some(SidebarRowKey::Workspace(workspace_id)) {
                selected_hover = fade.level;
            }
            let group = self.groups.get(&workspace_id);
            let frame = group.map_or_else(
                || GroupFrame::at_rest(row.worktrees.as_ref()),
                |group| group.frame,
            );
            // Worktree rows that are closing still draw, from the section the group last
            // presented, but take no input and are not announced.
            let open = row.worktrees.as_ref().filter(|section| section.expanded);
            let drawn = row
                .worktrees
                .as_ref()
                .or(group.and_then(|group| group.section.as_ref()))
                .filter(|_| frame.draws_worktrees());
            let parent = self.render_workspace_row(
                row.clone(),
                RowRole::InList,
                RowHover {
                    level: fade.level,
                    tracker: Some(fade.fade),
                },
                RowDisclosure {
                    disclosed: frame.disclosed.reveal,
                    chevron: frame.disclosing.reveal,
                },
                sidebar.clone(),
                presentation,
                window,
                appearance,
                cx,
            );
            let worktree_rows = drawn.map(worktree_group_rows).unwrap_or_default();
            let keys: Vec<Option<SidebarRowKey>> =
                std::iter::once(Some(SidebarRowKey::Workspace(workspace_id)))
                    .chain(worktree_rows.iter().map(|(row, _)| match row {
                        GroupRow::Worktree(worktree_id) => {
                            Some(SidebarRowKey::Worktree(workspace_id, *worktree_id))
                        }
                        GroupRow::Workspace => None,
                    }))
                    .collect();
            let mut fades = open
                .is_some()
                .then_some(fade.worktrees)
                .into_iter()
                .flatten();
            let mut elements = vec![(GroupRow::Workspace, parent)];
            for (row, (worktree, position)) in worktree_rows {
                let fade = match open {
                    Some(_) => match fades.next() {
                        Some(fade) => Some(fade),
                        None => break,
                    },
                    None => None,
                };
                if let Some(fade) = fade.as_ref()
                    && selected_key
                        == Some(SidebarRowKey::Worktree(workspace_id, worktree.worktree_id))
                {
                    selected_hover = fade.level;
                }
                let element = self.render_worktree_row(
                    workspace_id,
                    worktree,
                    position,
                    fade,
                    None,
                    sidebar.clone(),
                    window,
                    appearance,
                    cx,
                );
                elements.push((row, element));
            }
            // Every row holds a slot that grows it in, and draws the rows that left beside it,
            // each fading in what showed of it before its place closes. Their faces take no
            // input and present no accessible element.
            let departed = |rows: Vec<DepartedRow<'_>>| {
                (!rows.is_empty()).then(|| {
                    div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .children(rows.into_iter().map(|departed| {
                            div()
                                .w_full()
                                .h(departed.extent)
                                .flex_shrink_0()
                                .overflow_hidden()
                                .opacity(departed.opacity * departed.motion.reveal(ROW_REVEAL))
                                .children(departed.row.map(|departed| {
                                    self.render_worktree_row(
                                        workspace_id,
                                        departed,
                                        (1, 1),
                                        None,
                                        None,
                                        sidebar.clone(),
                                        window,
                                        appearance,
                                        cx,
                                    )
                                }))
                        }))
                        .into_any_element()
                })
            };
            let children = elements.into_iter().map(|(row, element)| {
                let measure_sidebar = sidebar.clone();
                let motion =
                    group.map_or_else(ItemMotion::default, |group| group.rows.motion(row, cx));
                let (before, after) =
                    group.map_or_else(Default::default, |group| group.departed_beside(row, cx));
                // A row growing in shows once it nearly fits, so its slot never cuts its words.
                let element = div()
                    .w_full()
                    .opacity(motion.reveal(ROW_REVEAL))
                    .child(element)
                    .into_any_element();
                motion
                    .frame_item(
                        gpui::Axis::Vertical,
                        div().w_full().flex_shrink_0(),
                        element,
                        departed(before),
                        departed(after),
                        move |size, cx| {
                            let _ = measure_sidebar.update(cx, |sidebar, _| {
                                if let Some(group) = sidebar.groups.get_mut(&workspace_id) {
                                    group.rows.measure(row, size);
                                }
                            });
                        },
                    )
                    // Worktree rows fade as they disclose and close.
                    .when(
                        row != GroupRow::Workspace && frame.disclosed.moving,
                        |slot| slot.opacity(frame.disclosed.reveal),
                    )
            });
            // While the Worktree rows disclose or close, the group shows as much of them as the
            // motion has reached, from the height they are drawn at, and the groups below follow.
            let disclosing_height = drawn.filter(|_| frame.disclosed.moving).map(|_| {
                let parent = workspace_row_height(appearance, frame.disclosed.reveal);
                let drawn = self
                    .group_layout(workspace_id, appearance, cx)
                    .into_iter()
                    .fold(px(0.0), |height, (_, _, slot)| height + slot);
                parent + (drawn - parent) * frame.disclosed.reveal
            });
            let measure_sidebar = sidebar.clone();
            let grow_sidebar = sidebar.clone();
            let motion = self.workspace_reorder.motion(workspace_id, cx);
            // The group's scroll handle tracks its rows, which leaves the prepaint listener none,
            // so the listener reads them from the handle.
            let group_element = div()
                .on_children_prepainted(move |_, _, cx| {
                    let _ = measure_sidebar.update(cx, |sidebar, _| {
                        sidebar.record_row_spans(workspace_id, &keys);
                    });
                })
                .id(("workspace-group", workspace_id.get()))
                .debug_selector(move || format!("workspace-group-{}", workspace_id.get()))
                .relative()
                .left(motion.offset.x)
                .top(motion.offset.y)
                .opacity(motion.opacity() * motion.reveal(ROW_REVEAL))
                .w_full()
                .flex()
                .flex_col()
                .when_some(disclosing_height, |group, height| {
                    group.h(height).overflow_hidden()
                })
                .when_some(group, |element, group| element.track_scroll(&group.items))
                .children(children);
            // The slot keeps the group's laid-out place, so a drag measures every group at rest
            // while the group itself slides. It also grows a new group in, and draws the rows of
            // Workspaces that left beside it, fading, while their places close.
            let (before, after) = self.workspace_reorder.leaving_beside(workspace_id);
            list = list.child(motion.frame_item(
                gpui::Axis::Vertical,
                div().w_full().flex_shrink_0(),
                group_element.into_any_element(),
                self.render_departed_rows(
                    before,
                    presentation,
                    sidebar.clone(),
                    window,
                    appearance,
                    cx,
                ),
                self.render_departed_rows(
                    after,
                    presentation,
                    sidebar.clone(),
                    window,
                    appearance,
                    cx,
                ),
                move |size, cx| {
                    let _ = grow_sidebar.update(cx, |sidebar, _| {
                        sidebar.workspace_reorder.measure(workspace_id, size);
                    });
                },
            ));
        }
        // The selection paints beneath the rows, and prepaints after them, from the layout and
        // scroll the frame settles.
        let selection = selected_key
            .map(|key| self.render_selection(key, selected_hover, window, appearance, cx));
        let children = 1 + usize::from(selection.is_some());
        let list = div()
            .relative()
            .w_full()
            .min_h_0()
            .flex_1()
            .flex()
            .flex_col()
            .children(selection)
            .child(WorkspaceTree(list))
            .with_dynamic_prepaint_order(move |_, _| prepaint_selection_last(children));

        let scrollbar = self.scrollbar.clone();
        let menu_sidebar = sidebar.clone();
        let lifecycle_sidebar = sidebar.clone();
        let create_workspace_menu = Menu::new(
            "create-workspace-menu",
            CREATE_WORKSPACE,
            create_workspace_menu_entries(presentation),
        )
        .size(MenuSize::Wide)
        .placement(AnchoredPlacementConfig::new(
            AnchoredPlacement::Top,
            AnchoredAlignment::End,
        ))
        .icon_trigger(move |foreground| {
            div()
                .debug_selector(|| "create-workspace-icon".to_owned())
                .flex()
                .child(Icon::new(IconName::Plus, footer_icon_size, foreground))
                .into_any_element()
        })
        .debug_selector("create-workspace-button")
        .on_lifecycle(move |event, cx| {
            let sidebar = lifecycle_sidebar.clone();
            let event = *event;
            // Menu lifecycle delivery can occur while its Window is borrowed.
            // Resolve ownership after that delivery, as row menus do.
            cx.defer(move |cx| {
                let _ = sidebar.update(cx, |sidebar, cx| {
                    sidebar.handle_create_workspace_menu_lifecycle(event, cx);
                });
            });
        })
        .on_activate(move |activation, window, cx| match *activation.action() {
            WorkspaceCreation::Scratch => {
                let _ = menu_sidebar.update(cx, |_, cx| {
                    cx.emit(SidebarEvent::Create(WorkspaceCreation::Scratch));
                });
            }
            creation @ (WorkspaceCreation::Local | WorkspaceCreation::Remote) => {
                let sidebar = menu_sidebar.clone();
                let _ = menu_sidebar.update(cx, |sidebar, cx| {
                    sidebar.dismiss_editing(window, cx);
                });
                // A chooser opens after this menu closes so it captures Terminal Input Focus, not
                // the menu, to restore on cancel.
                cx.defer(move |cx| {
                    let _ = sidebar.update(cx, |_, cx| {
                        cx.emit(SidebarEvent::Create(creation));
                    });
                });
            }
        });
        let create_workspace_menu = Tooltip::new("create-workspace-tooltip", CREATE_WORKSPACE)
            .debug_selector("create-workspace-tooltip")
            .attach(create_workspace_menu, TooltipTargetVisibility::Visible);
        let application_menu = (!presentation
            .has_feature(crate::desktop_profile::HostFeature::ApplicationMenuBar))
        .then(|| application_menu(presentation, footer_icon_size));
        let sidebar = div()
            .id("workspace-sidebar")
            .debug_selector(|| "workspace-sidebar".to_owned())
            // The Workspace Manager places the sidebar and slides it in as it shows.
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .overflow_hidden()
            .on_key_down({
                let sidebar = sidebar.clone();
                move |event, window, cx| {
                    let _ =
                        sidebar.update(cx, |sidebar, cx| sidebar.on_key_down(event, window, cx));
                }
            })
            .font(appearance.typography.style(TextRole::Body).font.clone())
            .bg(gpui_color(appearance.surface(
                crate::appearance::SurfaceRole::Base,
                crate::ui::workspace_frame::base_surface(&appearance.colors),
            )))
            .occlude()
            .when(self.rows.is_empty(), |sidebar| {
                sidebar.child(empty_list_caption(appearance, cx))
            })
            .child(list)
            .child(release_observer)
            .child(
                div()
                    .id("workspace-sidebar-footer")
                    .debug_selector(|| "workspace-sidebar-footer".to_owned())
                    .relative()
                    .w_full()
                    .h(appearance.spacing(SIDEBAR_FOOTER_HEIGHT))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px(appearance.spacing(SIDEBAR_FOOTER_HORIZONTAL_PADDING))
                    .child(
                        IconButton::new("open-settings-button", "Settings", move |foreground| {
                            div()
                                .debug_selector(|| "open-settings-icon".to_owned())
                                .flex()
                                .child(Icon::new(IconName::Cog, footer_icon_size, foreground))
                                .into_any_element()
                        })
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::Regular)
                        .preserve_ancestor_hover()
                        .debug_selector("open-settings-button")
                        .tooltip(
                            Tooltip::new("open-settings-tooltip", "Settings")
                                .shortcut(settings_shortcut.unwrap_or_default())
                                .debug_selector("open-settings-tooltip"),
                        )
                        // The same application action the menu item and the Shortcut
                        // carry, so every way in reaches the one Settings Window.
                        .on_activate(move |_, window, cx| {
                            window.dispatch_action(
                                Box::new(crate::ui::settings_window::OpenSettings),
                                cx,
                            );
                        }),
                    )
                    .children(application_menu)
                    .child(div().flex_1())
                    .child(create_workspace_menu),
            )
            .child(scrollbar)
            // A sidebar that is hiding still draws as it slides out, but takes no input.
            .when(!self.layout.visible, |sidebar| {
                sidebar.child(div().absolute().top_0().left_0().size_full().occlude())
            })
            .into_any_element();
        spaceterm_ui::ControlHost::Panel
            .mount(sidebar)
            .into_any_element()
    }

    pub(in crate::ui) fn render_resize_handle(
        &self,
        sidebar: WeakEntity<Self>,
        resting_width: Pixels,
        handle_width: Pixels,
        pointer_input: bool,
        top_chrome_height: Pixels,
    ) -> AnyElement {
        let pointer_guard = Self::pointer_guard(sidebar.clone());
        let selector = "workspace-sidebar-resize-handle";
        // The handle resizes from the width the sidebar rests at, while it sits where a moving
        // sidebar is drawn.
        let current_width = f32::from(resting_width);
        let handle = ResizeHandle::new(
            selector,
            "Resize Workspace sidebar",
            ResizeAxis::Horizontal,
            current_width,
        )
        .tab_stop(true)
        .reset_on_double_click(true)
        // The sidebar and the content stage share one continuous base surface, so the edge keeps
        // its resize target and cursor while only keyboard focus reveals an indicator.
        .paint_divider(false)
        // A moving sidebar's edge takes no pointer input until it settles.
        .pointer_input(pointer_input)
        .target(ResizeHandleTarget::SpaciousLeading(top_chrome_height))
        .debug_selector(selector)
        .on_event_with_accepted_value(move |event, window, cx| {
            let event = *event;
            sidebar
                .update(cx, |sidebar, cx| {
                    sidebar.handle_resize_event(event, window, cx)
                })
                .ok()
                .flatten()
        });
        // A hidden sidebar is zero wide, although its handle stays at the collapsed chrome's edge.
        let handle = if self.layout.visible {
            handle
        } else {
            handle.accessibility_value(0.0)
        };
        let handle = SidebarResizeHandle {
            handle,
            divider_position: handle_width,
        };
        let wrapper = div()
            .absolute()
            .top_0()
            .left(handle_width - px(CHROME_DIVIDER_SIZE / 2.0))
            .w(px(CHROME_DIVIDER_SIZE))
            .child(pointer_guard);
        if self.layout.visible {
            wrapper.bottom_0().child(handle).into_any_element()
        } else {
            wrapper
                .h(top_chrome_height)
                .child(handle)
                .into_any_element()
        }
    }
}
/// The sidebar Resize Handle, given the range the window allows when it renders.
#[derive(IntoElement)]
struct SidebarResizeHandle {
    handle: ResizeHandle,
    divider_position: Pixels,
}

impl RenderOnce for SidebarResizeHandle {
    fn render(self, window: &mut Window, _: &mut App) -> impl IntoElement {
        self.handle.range(WorkspaceSidebar::resize_range(
            self.divider_position,
            window,
        ))
    }
}

impl WorkspaceSidebar {
    /// The trailing chevron that shows or hides a git Workspace's Worktrees, `expanded` or not,
    /// or `None` once the Workspace has no Worktree section. It turns as the rows disclose and
    /// fades as the section comes and goes. The lifted copy of a dragged row, and a row whose
    /// section left, draw it without taking input.
    #[expect(
        clippy::too_many_arguments,
        reason = "one chevron render step needs its state, motion, owner, and host geometry"
    )]
    fn render_disclosure(
        &self,
        workspace_id: WorkspaceId,
        expanded: Option<bool>,
        disclosure: RowDisclosure,
        interactive: bool,
        color: Color,
        sidebar: WeakEntity<Self>,
        appearance: &crate::ui::appearance::ChromeAppearance,
    ) -> AnyElement {
        let RowDisclosure { disclosed, chevron } = disclosure;
        let glyph_size = appearance.icons.metrics(IconRole::Caption).glyph_size;
        let glyph = if disclosed >= 1.0 {
            Icon::inherited(IconName::ChevronDown, glyph_size)
        } else {
            Icon::inherited(IconName::ChevronRight, glyph_size)
                .rotated(gpui::radians(std::f32::consts::FRAC_PI_2 * disclosed))
        };
        let icon = div()
            .text_color(gpui_color(color))
            .when(chevron < 1.0, |icon| icon.opacity(chevron))
            .child(glyph);
        let column = div()
            .id(("workspace-disclosure", workspace_id.get()))
            .w(appearance.spacing(DISCLOSURE_WIDTH))
            .h_full()
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center();
        let Some(expanded) = expanded.filter(|_| interactive) else {
            return column.child(icon).into_any_element();
        };
        column
            .debug_selector(move || {
                format!(
                    "workspace-disclosure-{}-{}",
                    workspace_id.get(),
                    if expanded { "expanded" } else { "collapsed" }
                )
            })
            .cursor_pointer()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(move |_, window, cx| {
                let _ = sidebar.update(cx, |sidebar, cx| {
                    sidebar.set_expanded(workspace_id, !expanded, window, cx);
                });
                cx.stop_propagation();
            })
            .child(icon)
            .into_any_element()
    }

    /// A Worktree row below a Workspace row. Without `fade` it is closing or has left, so it
    /// takes no input.
    #[expect(
        clippy::too_many_arguments,
        reason = "one row render step needs its model, set position, hover, owner, and host geometry"
    )]
    fn render_worktree_row(
        &self,
        workspace_id: WorkspaceId,
        worktree: &WorktreeRowViewModel,
        (position, size): (usize, usize),
        fade: Option<RowFade>,
        departed_selection: Option<bool>,
        sidebar: WeakEntity<Self>,
        window: &Window,
        appearance: &crate::ui::appearance::ChromeAppearance,
        cx: &App,
    ) -> AnyElement {
        let worktree_id = worktree.worktree_id;
        let key = SidebarRowKey::Worktree(workspace_id, worktree_id);
        // A row of a Workspace that left keeps whether it carried the selection.
        let selected = departed_selection.unwrap_or_else(|| self.selected_key() == Some(key));
        let emphasized = appearance.active && self.has_visible_focus(window);
        let hover = match &fade {
            Some(fade) if appearance.active => fade.level,
            _ => 0.0,
        };
        let (chip, row_colors) = row_paint(selected, emphasized, hover, appearance, cx);
        let chip = self.outline_menu_target(chip, key, appearance);
        // A closing row draws its face alone, which takes no input.
        let closing = fade.is_none();
        let openable = worktree.openable() && !closing;
        // A Worktree with no Tabs reads as secondary until it is opened.
        let title_color = if worktree.has_tabs && !worktree.missing {
            row_colors.row_foreground
        } else {
            row_colors.row_secondary
        };
        let mut text_appearance = appearance.clone();
        text_appearance.colors = row_colors.clone();
        let text_id = worktree_text_id(workspace_id, worktree_id);
        let selector = format!("worktree-row-{}-{worktree_id}", workspace_id.get());
        // A Worktree whose head this client never saw listed names no branch.
        let head = if worktree.label.is_empty() {
            String::new()
        } else if worktree.detached {
            format!("Detached at {}", worktree.label)
        } else {
            format!("Branch {}", worktree.label)
        };
        let mut states = Vec::new();
        if worktree.main {
            states.push("Main Worktree");
        }
        if worktree.missing {
            states.push("Missing");
        } else if worktree.locked {
            states.push("Locked");
        }
        if !worktree.has_tabs {
            states.push(NO_TABS);
        }
        // A Pane that left the Worktree is named apart, so its directory never reads as the
        // Worktree's.
        let outside_pane = worktree
            .outside_pane_directory
            .as_ref()
            .map(|directory| format!("{OUTSIDE_PANE_LABEL}: {directory}"))
            .unwrap_or_default();
        let description = std::iter::once(head.as_str())
            .chain([worktree.directory_tooltip.as_ref(), outside_pane.as_str()])
            .chain(states.iter().copied())
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(", ");
        let tooltip_detail = std::iter::once(worktree.name.as_ref())
            .chain([
                head.as_str(),
                worktree.directory_tooltip.as_ref(),
                outside_pane.as_str(),
            ])
            .filter(|part| !part.is_empty())
            .chain(
                states
                    .iter()
                    .copied()
                    .filter(|state| *state != "Main Worktree"),
            )
            .collect::<Vec<_>>()
            .join("\n");
        // A Missing Worktree's directory gives way to its state, as an unavailable Workspace's does.
        let (detail, detail_paint, detail_selector) = if worktree.missing {
            (
                SharedString::from("Directory missing"),
                Some(workspace_row_status_paint(
                    row_colors.warning,
                    selected,
                    4.5,
                    &row_colors,
                )),
                format!("{selector}-missing"),
            )
        } else if !worktree.has_tabs {
            // A Worktree with no Tabs says so where its directory would be; its tooltip keeps
            // the directory.
            (
                SharedString::from(NO_TABS),
                None,
                format!("{selector}-no-tabs"),
            )
        } else {
            (worktree.directory.clone(), None, format!("{selector}-path"))
        };
        let pull_request_paint = appearance.colors.pull_request(if selected {
            appearance.colors.row_selected_background
        } else {
            crate::ui::workspace_frame::base_surface(&appearance.colors)
        });
        let id = SharedString::from(selector.clone());
        let state = if closing {
            "closing"
        } else if selected {
            "selected"
        } else {
            "unselected"
        };
        let click_sidebar = sidebar.clone();
        let press_sidebar = sidebar.clone();
        let menu_sidebar = sidebar;
        let icon_size = appearance.icons.metrics(IconRole::Row).glyph_size;
        let row = div()
            .id(id)
            .debug_selector({
                let selector = selector.clone();
                move || format!("{selector}-{state}")
            })
            .relative()
            .w_full()
            .h(row_height(appearance))
            .flex_shrink_0()
            .pl(worktree_indent(appearance, cx))
            .pr(row_padding(appearance, cx).1)
            .flex()
            .items_center()
            .gap(appearance.spacing(ROW_CONTENT_GAP))
            .block_mouse_except_scroll()
            .when_some(row_background(appearance), |row, background| {
                row.bg(gpui_color(background))
            })
            // The list draws the selection beneath every row, and fades the selection of a
            // Workspace that left where it drew it.
            .when(!selected, |row| {
                row.child(chip.render(format!("{selector}-selection"), hover))
            })
            .when(openable, |row| {
                row.on_click(move |event, _, cx| {
                    let modifiers = event.modifiers();
                    if modifiers.shift
                        || spaceterm_ui::PointerConventions::get(cx).activates_link(modifiers)
                    {
                        cx.stop_propagation();
                        return;
                    }
                    let _ = click_sidebar.update(cx, |sidebar, cx| {
                        sidebar.clear_workspace_selection();
                        sidebar.cursor = None;
                        cx.emit(SidebarEvent::ActivateWorktree {
                            workspace_id,
                            worktree_id,
                            focus_pane: true,
                        });
                    });
                    cx.stop_propagation();
                })
            })
            .child(
                div()
                    .w(appearance.spacing(ICON_COLUMN_WIDTH))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(gpui_color(
                        detail_paint.map_or(row_colors.row_icon, |paint| paint.normal),
                    ))
                    .child(Icon::inherited(
                        if worktree.locked && !worktree.missing {
                            IconName::Lock
                        } else {
                            IconName::Folder
                        },
                        icon_size,
                    )),
            )
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .gap(appearance.spacing(SIDEBAR_ROW_LINE_GAP))
                    .child(text::title(
                        worktree.name.clone(),
                        div()
                            .debug_selector({
                                let selector = selector.clone();
                                move || format!("{selector}-name")
                            })
                            .w_full()
                            .truncate()
                            .chrome_text(appearance.typography.style(TextRole::Navigation))
                            .text_color(gpui_color(title_color))
                            .child(worktree.name.clone())
                            .into_any_element(),
                        None,
                        worktree
                            .outside_pane_directory
                            .is_some()
                            .then(|| text::TitleMark::OutsidePane(selector.clone().into())),
                        text_id,
                        text_appearance.clone(),
                    ))
                    .child(text::detail(
                        detail,
                        worktree
                            .repository
                            .clone()
                            .filter(|_| !worktree.missing)
                            .map(|badge| text::RowRepository {
                                badge,
                                pull_request_paint,
                                interactive: !closing,
                            }),
                        false,
                        detail_paint,
                        Some(detail_selector),
                        text_id,
                        text_appearance,
                    )),
            )
            .when_some(fade, |row, fade| row.child(fade.fade.tracker()));
        if closing {
            return row.into_any_element();
        }
        let row = Tooltip::new(
            SharedString::from(format!("{selector}-tooltip")),
            if worktree.main {
                "Main Worktree"
            } else {
                "Worktree"
            },
        )
        .detail(tooltip_detail)
        .debug_selector(format!("{selector}-tooltip"))
        .attach(row, TooltipTargetVisibility::Visible)
        .into_any_element();
        let target = ContextMenuTarget::new(accesskit::Role::TreeItem, worktree.name.clone())
            .description(description)
            .selected(selected && self.batch_selection.is_none())
            .level(2)
            .set_position(position, size);
        // A Worktree that can't open keeps its menu, which still copies and removes it.
        let target = if openable {
            target.on_press(move |_, cx| {
                let _ = press_sidebar.update(cx, |sidebar, cx| {
                    sidebar.clear_workspace_selection();
                    sidebar.cursor = None;
                    cx.emit(SidebarEvent::ActivateWorktree {
                        workspace_id,
                        worktree_id,
                        focus_pane: true,
                    });
                });
            })
        } else {
            target
        };
        let presentation = crate::desktop_profile::DesktopPresentation::get(cx);
        let mut entries = vec![
            new_tab_entry(
                WorktreeMenuCommand::NewTab,
                "worktree-menu-row-new-tab",
                presentation,
            )
            .disabled(!worktree.opens_tabs()),
            MenuEntry::action("Copy Path", WorktreeMenuCommand::CopyPath)
                .icon(|foreground, size| {
                    Icon::new(IconName::Copy, size, foreground).into_any_element()
                })
                .debug_selector("worktree-menu-row-copy-path"),
            MenuEntry::action("Close Tabs", WorktreeMenuCommand::CloseTabs)
                .disabled(!worktree.closes_tabs)
                .icon(|foreground, size| {
                    Icon::new(IconName::X, size, foreground).into_any_element()
                })
                .debug_selector("worktree-menu-row-close-tabs"),
        ];
        if let Some(remove) = remove_worktree_entry(
            WorktreeMenuCommand::Remove,
            worktree.removal,
            None,
            "worktree-menu-row-remove",
        ) {
            entries.extend([MenuEntry::separator(), remove]);
        }
        self.row_menu(
            key,
            format!("{selector}-menu"),
            format!("Worktree actions for {}", worktree.name),
            row,
            entries,
            target,
            menu_sidebar,
            window,
            move |_, command, _, cx| {
                cx.emit(SidebarEvent::WorktreeCommand {
                    workspace_id,
                    worktree_id,
                    command,
                });
            },
        )
    }
}

/// The element id a Worktree row's text uses. Workspace rows use their Workspace id, so a Worktree
/// row takes the upper half of the id space.
fn worktree_text_id(workspace_id: WorkspaceId, worktree_id: WorktreeId) -> u64 {
    (1 << 63) | ((workspace_id.get() & 0x7fff_ffff) << 32) | (worktree_id.get() & 0xffff_ffff)
}

/// "New Tab", with the Shortcut that creates a Tab.
fn new_tab_entry<A: Clone>(
    command: A,
    selector: &'static str,
    presentation: &crate::desktop_profile::DesktopPresentation,
) -> MenuEntry<A> {
    let entry = MenuEntry::action("New Tab", command);
    match presentation.shortcut(&crate::ui::NewTab) {
        Some(shortcut) => entry.shortcut(shortcut),
        None => entry,
    }
    .icon(|foreground, size| Icon::new(IconName::SquarePlus, size, foreground).into_any_element())
    .debug_selector(selector)
}

/// "Remove Worktree…", named when a Workspace row stands for the Worktree. A Worktree that can't
/// be removed says why in place of the action; one git no longer lists offers none.
fn remove_worktree_entry<A: Clone>(
    command: A,
    removal: WorktreeRemoval,
    name: Option<&str>,
    selector: &'static str,
) -> Option<MenuEntry<A>> {
    let reason = match removal {
        WorktreeRemoval::Allowed => None,
        WorktreeRemoval::NeedsCore => Some("Remove Worktree…"),
        WorktreeRemoval::Main => Some("Can\u{2019}t Remove Main Worktree"),
        WorktreeRemoval::Locked => Some("Can\u{2019}t Remove Locked Worktree"),
        WorktreeRemoval::HoldsPinnedDirectory => Some("Unpin Directory to Remove"),
        WorktreeRemoval::CheckingPinnedDirectories => {
            Some("Checking for Pinned Directories\u{2026}")
        }
        WorktreeRemoval::PinnedDirectoriesUnavailable => {
            Some("Pinned Directories Couldn\u{2019}t Be Checked")
        }
        // The removal may still be checking, so the label names no Git step.
        WorktreeRemoval::RemovalRunning => Some("Removal in Progress\u{2026}"),
        WorktreeRemoval::Unlisted => return None,
    };
    let label = match (reason, name) {
        (Some(reason), _) => SharedString::from(reason),
        (None, Some(name)) => format!("Remove Worktree \u{201c}{name}\u{201d}\u{2026}").into(),
        (None, None) => SharedString::from("Remove Worktree\u{2026}"),
    };
    Some(
        MenuEntry::action(label, command)
            .disabled(reason.is_some())
            .destructive(reason.is_none())
            .icon(|foreground, size| {
                Icon::new(IconName::Trash2, size, foreground).into_any_element()
            })
            .debug_selector(selector),
    )
}

/// "New Worktree…", which presents the New Worktree dialog.
fn new_worktree_entry<A: Clone>(
    command: A,
    selector: &'static str,
    enabled: bool,
    presentation: &crate::desktop_profile::DesktopPresentation,
) -> MenuEntry<A> {
    let entry = MenuEntry::action(
        if enabled {
            NEW_WORKTREE_LABEL
        } else {
            "New Worktree…"
        },
        command,
    );
    match presentation.shortcut(&crate::ui::NewWorktree) {
        Some(shortcut) => entry.shortcut(shortcut),
        None => entry,
    }
    .icon(|foreground, size| Icon::new(IconName::GitBranch, size, foreground).into_any_element())
    .debug_selector(selector)
}

const NEW_WORKTREE_LABEL: &str = "New Worktree\u{2026}";

/// The "+" an expanded git Workspace row shows under the pointer and while selected.
fn new_worktree_button(
    workspace_id: WorkspaceId,
    reveal: f32,
    sidebar: WeakEntity<WorkspaceSidebar>,
    enabled: bool,
    appearance: &crate::ui::appearance::ChromeAppearance,
) -> AnyElement {
    let label = if enabled {
        NEW_WORKTREE_LABEL
    } else {
        "New Worktree…"
    };
    let glyph_size = appearance.icons.metrics(IconRole::Caption).glyph_size;
    div()
        .flex_shrink_0()
        .opacity(reveal)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            IconButton::new(
                ("workspace-new-worktree", workspace_id.get()),
                label,
                move |foreground| {
                    Icon::new(IconName::Plus, glyph_size, foreground).into_any_element()
                },
            )
            .disabled(!enabled)
            .variant(ButtonVariant::Ghost)
            .size(ButtonSize::Small)
            .tab_stop(false)
            .preserve_ancestor_hover()
            .debug_selector(format!("workspace-new-worktree-{}", workspace_id.get()))
            .tooltip(
                Tooltip::new(
                    ("workspace-new-worktree-tooltip", workspace_id.get()),
                    label,
                )
                .debug_selector(format!(
                    "workspace-new-worktree-tooltip-{}",
                    workspace_id.get()
                )),
            )
            .on_activate(move |_, _, cx| {
                let _ = sidebar.update(cx, |_, cx| {
                    cx.emit(SidebarEvent::Command {
                        workspace_id,
                        command: WorkspaceMenuCommand::NewWorktree,
                    });
                });
            }),
        )
        .into_any_element()
}

/// An application command the sidebar footer offers in place of a menu bar.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ApplicationMenuCommand {
    CommandPalette,
    AddMachine,
    KeyboardShortcuts,
    About,
}

impl ApplicationMenuCommand {
    const ALL: [Self; 4] = [
        Self::CommandPalette,
        Self::AddMachine,
        Self::KeyboardShortcuts,
        Self::About,
    ];

    const fn label(self) -> &'static str {
        match self {
            Self::CommandPalette => "Command Palette\u{2026}",
            Self::AddMachine => "Add Machine\u{2026}",
            Self::KeyboardShortcuts => crate::keybindings::Command::KeyboardShortcuts.label(),
            Self::About => crate::keybindings::Command::About.label(),
        }
    }

    const fn selector(self) -> &'static str {
        match self {
            Self::CommandPalette => "application-menu-command-palette",
            Self::AddMachine => "application-menu-add-server",
            Self::KeyboardShortcuts => "application-menu-keyboard-shortcuts",
            Self::About => "application-menu-about",
        }
    }

    /// The same application action the Shortcut and every other entry point carry.
    fn action(self) -> Box<dyn gpui::Action> {
        match self {
            Self::CommandPalette => Box::new(crate::ui::application_commands::OpenCommandPalette),
            Self::AddMachine => Box::new(crate::ui::settings_window::AddMachine),
            Self::KeyboardShortcuts => crate::keybindings::Command::KeyboardShortcuts.action(),
            Self::About => crate::keybindings::Command::About.action(),
        }
    }

    /// Server and help entries start their own groups.
    const fn starts_group(self) -> bool {
        matches!(self, Self::KeyboardShortcuts)
    }
}

fn application_menu(
    presentation: &crate::desktop_profile::DesktopPresentation,
    icon_size: Pixels,
) -> AnyElement {
    let mut entries = Vec::new();
    for command in ApplicationMenuCommand::ALL {
        if command.starts_group() {
            entries.push(MenuEntry::separator());
        }
        let entry = MenuEntry::action(command.label(), command).debug_selector(command.selector());
        entries.push(match presentation.shortcut(command.action().as_ref()) {
            Some(shortcut) => entry.shortcut(shortcut),
            None => entry,
        });
    }
    let menu = Menu::new("application-menu", "SpaceTerm", entries)
        .placement(AnchoredPlacementConfig::new(
            AnchoredPlacement::Top,
            AnchoredAlignment::Start,
        ))
        .icon_trigger(move |foreground| {
            div()
                .flex()
                .child(Icon::new(IconName::Ellipsis, icon_size, foreground))
                .into_any_element()
        })
        .debug_selector("application-menu")
        .on_activate(|activation, window, cx| {
            window.dispatch_action(activation.action().action(), cx);
        });
    Tooltip::new("application-menu-tooltip", "More")
        .debug_selector("application-menu-tooltip")
        .attach(menu, TooltipTargetVisibility::Visible)
        .into_any_element()
}

/// The name of the sidebar's footer menu, whose rows are the Workspace creation Commands.
const CREATE_WORKSPACE: &str = "Create Workspace";

/// The Create Workspace menu's rows: the creation Commands with their Shortcuts.
fn create_workspace_menu_entries(
    presentation: &crate::desktop_profile::DesktopPresentation,
) -> Vec<MenuEntry<WorkspaceCreation>> {
    WorkspaceCreation::ALL
        .into_iter()
        .map(|creation| {
            let entry = MenuEntry::action(creation.label(), creation);
            let entry = match creation.shortcut(presentation) {
                Some(shortcut) => entry.shortcut(shortcut),
                None => entry,
            };
            entry
                .icon(move |foreground, size| {
                    Icon::custom(creation.icon(), size, foreground).into_any_element()
                })
                .debug_selector(format!("create-workspace-menu-{}", creation.selector()))
        })
        .collect()
}

fn workspace_batch_menu_entries(
    rows: &[&WorkspaceRowViewModel],
) -> Vec<MenuEntry<WorkspaceBatchCommand>> {
    let count = rows.len();
    let detach_blocked = rows
        .iter()
        .find(|row| !row.binding.as_ref().is_some_and(|binding| binding.detaches));
    let kill_blocked = rows.iter().find_map(|row| {
        let reason = row
            .binding
            .as_ref()
            .map_or(Some("This Workspace is unavailable."), |binding| {
                binding.batch_kill_blocked
            })?;
        Some((*row, reason))
    });
    let mut detach = MenuEntry::action(
        format!("Detach {count} Workspaces"),
        WorkspaceBatchCommand::Detach,
    )
    .disabled(detach_blocked.is_some())
    .icon(|foreground, size| Icon::new(IconName::Minus, size, foreground).into_any_element())
    .debug_selector("workspace-menu-batch-detach");
    if let Some(row) = detach_blocked {
        detach = detach.detail(format!("{} is unavailable for Detach.", row.name));
    }
    let mut kill = MenuEntry::action(
        format!("Kill {count} Workspaces…"),
        WorkspaceBatchCommand::Kill,
    )
    .disabled(kill_blocked.is_some())
    .destructive(kill_blocked.is_none())
    .icon(|foreground, size| Icon::new(IconName::X, size, foreground).into_any_element())
    .debug_selector("workspace-menu-batch-kill");
    if let Some((row, reason)) = kill_blocked {
        let target = row.machine.as_ref().map_or_else(
            || row.name.to_string(),
            |machine| format!("{} on {machine}", row.name),
        );
        kill = kill
            .detail(format!("{target} unavailable"))
            .description(format!("{target}: {reason}"));
    }
    vec![detach, MenuEntry::separator(), kill]
}

/// Every Workspace command carries a symbol, so all labels share the icon column.
fn workspace_menu_entries(
    new_tab: bool,
    new_worktree: bool,
    active_worktree: Option<(WorktreeId, SharedString, WorktreeRemoval)>,
    pinned: bool,
    remote_connection_phase: Option<MachineConnectionPhase>,
    binding: Option<&WorkspaceRow>,
    presentation: &crate::desktop_profile::DesktopPresentation,
) -> Vec<MenuEntry<RowMenuCommand>> {
    // A Workspace's New Tab, Rename, and pin commands ask the server, so they wait while
    // this client is offline or an earlier edit is unanswered.
    let edits = binding.is_none_or(|binding| binding.edits);
    let new_tab = new_tab && edits;
    let mut entries = Vec::new();
    if new_tab {
        entries.push(new_tab_entry(
            RowMenuCommand::Workspace(WorkspaceMenuCommand::NewTab),
            "workspace-menu-row-new-tab",
            presentation,
        ));
    }
    if new_worktree {
        entries.push(
            new_worktree_entry(
                RowMenuCommand::Workspace(WorkspaceMenuCommand::NewWorktree),
                "workspace-menu-row-new-worktree",
                edits,
                presentation,
            )
            .disabled(!edits),
        );
    }
    entries.push(
        MenuEntry::action("Rename Workspace", RowMenuCommand::Rename)
            .disabled(!edits)
            .icon(|foreground, size| {
                Icon::new(IconName::Pencil, size, foreground).into_any_element()
            })
            .debug_selector("workspace-menu-row-rename"),
    );
    entries.push(
        MenuEntry::action(
            if pinned {
                "Change Pinned Directory"
            } else {
                "Pin to Directory"
            },
            RowMenuCommand::Workspace(WorkspaceMenuCommand::PinDirectory),
        )
        .disabled(!edits)
        .icon(|foreground, size| Icon::new(IconName::Pin, size, foreground).into_any_element())
        .debug_selector("workspace-menu-row-pin-directory"),
    );
    if pinned {
        entries.push(
            MenuEntry::action(
                "Unpin Directory",
                RowMenuCommand::Workspace(WorkspaceMenuCommand::UnpinDirectory),
            )
            .disabled(!edits)
            .icon(|foreground, size| {
                Icon::new(IconName::PinOff, size, foreground).into_any_element()
            })
            .debug_selector("workspace-menu-row-unpin-directory"),
        );
    }
    if matches!(
        remote_connection_phase,
        Some(MachineConnectionPhase::Disconnected | MachineConnectionPhase::Failed)
    ) {
        entries.push(
            MenuEntry::action(
                "Reconnect",
                RowMenuCommand::Workspace(WorkspaceMenuCommand::Reconnect),
            )
            .icon(|foreground, size| {
                Icon::new(IconName::RotateCw, size, foreground).into_any_element()
            })
            .debug_selector("workspace-menu-row-reconnect"),
        );
    }
    if binding.is_some_and(|binding| binding.stopped) {
        entries.push(
            MenuEntry::action(
                "Start SpaceTerm Core",
                RowMenuCommand::Workspace(WorkspaceMenuCommand::StartCore),
            )
            .icon(|foreground, size| Icon::new(IconName::Play, size, foreground).into_any_element())
            .debug_selector("workspace-menu-row-start-core"),
        );
    }
    // Detach Workspace stops presenting the Workspace here and releases this client's control
    // of its Panes. The Workspace and its Terminal Sessions keep running on the server, so it
    // sits apart from Kill Workspace, which ends them for every client. It needs no server, so
    // it stays available while this client is offline.
    if let Some(binding) = binding {
        entries.push(
            MenuEntry::action(
                "Detach Workspace",
                RowMenuCommand::Workspace(WorkspaceMenuCommand::Detach),
            )
            .disabled(!binding.detaches)
            .icon(|foreground, size| {
                Icon::new(IconName::Minus, size, foreground).into_any_element()
            })
            .debug_selector("workspace-menu-row-detach"),
        );
    }
    // The destructive commands sit together below the divider.
    entries.push(MenuEntry::separator());
    if let Some((worktree_id, name, removal)) = active_worktree
        && let Some(entry) = remove_worktree_entry(
            RowMenuCommand::Worktree(worktree_id, WorktreeMenuCommand::Remove),
            removal,
            Some(&name),
            "workspace-menu-row-remove-worktree",
        )
    {
        entries.push(entry);
    }
    entries.push(
        // Kill Workspace ends every Pane in the Workspace after a confirmation. It asks the
        // server, so it waits while this client cannot ask.
        MenuEntry::action(
            "Kill Workspace",
            RowMenuCommand::Workspace(WorkspaceMenuCommand::Close),
        )
        .destructive(edits)
        .disabled(!edits)
        .icon(|foreground, size| Icon::new(IconName::X, size, foreground).into_any_element())
        .debug_selector("workspace-menu-row-close"),
    );
    entries
}

impl WorkspaceSidebar {
    fn pointer_guard(sidebar: WeakEntity<Self>) -> AnyElement {
        let suppressed_move_sidebar = sidebar.clone();
        let suppressed_up_sidebar = sidebar;
        canvas(
            |_, _, _| (),
            move |_, _, window, _| {
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                    if phase != DispatchPhase::Capture {
                        return;
                    }
                    let suppressed = suppressed_move_sidebar
                        .update(cx, |sidebar, cx| {
                            if !sidebar.suppress_pointer_until_release {
                                return false;
                            }
                            if event.pressed_button != Some(MouseButton::Left) {
                                sidebar.suppress_pointer_until_release = false;
                                cx.notify();
                            }
                            true
                        })
                        .unwrap_or(false);
                    if suppressed {
                        window.prevent_default();
                        cx.stop_propagation();
                    }
                });
                window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                    if phase != DispatchPhase::Capture || event.button != MouseButton::Left {
                        return;
                    }
                    let suppressed = suppressed_up_sidebar
                        .update(cx, |sidebar, cx| {
                            if !sidebar.suppress_pointer_until_release {
                                return false;
                            }
                            sidebar.suppress_pointer_until_release = false;
                            cx.notify();
                            true
                        })
                        .unwrap_or(false);
                    if suppressed {
                        window.prevent_default();
                        cx.stop_propagation();
                    }
                });
            },
        )
        .absolute()
        .inset_0()
        .into_any_element()
    }
}
