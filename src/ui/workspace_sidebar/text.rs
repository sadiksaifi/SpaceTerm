use gpui::prelude::*;
use gpui::{AnyElement, Pixels, SharedString, canvas, div, px};
use spaceterm_ui::{Icon, IconName, Tooltip, TooltipTargetVisibility};
use unicode_segmentation::UnicodeSegmentation;

use crate::appearance::PullRequestPaint;
use crate::repository_status::presentation::SidebarBadge;
use crate::ui::appearance::ChromeAppearance;
use crate::ui::chrome_icons::IconRole;
use crate::ui::chrome_typography::{ChromeTextStyleExt, ChromeTypography, TextRole};
use crate::ui::workspace_status::WorkspaceStatusPaint;

use crate::ui::appearance::gpui_color;

const GAP: f32 = 8.0;
/// The space between the connection alert and the Machine name it precedes.
const ALERT_GAP: f32 = 4.0;

/// The Machine a remote Workspace's first line ends with, and the color of the alert that
/// precedes its name while the connection is in trouble.
pub(super) struct TitleMachine {
    pub(super) name: SharedString,
    pub(super) alert: Option<crate::appearance::Color>,
}

/// A row's first line: its name, then the Machine of a remote Workspace at the trailing edge.
pub(super) fn title(
    name: SharedString,
    name_element: AnyElement,
    machine: Option<TitleMachine>,
    id: u64,
    appearance: ChromeAppearance,
) -> AnyElement {
    let height = appearance
        .typography
        .style(TextRole::Navigation)
        .line_height
        + appearance.spacing(super::SIDEBAR_ROW_TITLE_LINE_PADDING);
    canvas(
        move |bounds, window, cx| {
            let name_width = ChromeTypography::round_measurement_up(
                appearance
                    .typography
                    .measure(TextRole::Navigation, &name, window),
                window,
            );
            let alert_size = appearance.icons.metrics(IconRole::Caption).glyph_size;
            let machine = machine.and_then(|machine| {
                let alert_width = machine.alert.map_or(px(0.0), |_| {
                    window.pixel_snap(alert_size + appearance.spacing(ALERT_GAP))
                });
                let full_width = ChromeTypography::round_measurement_up(
                    appearance
                        .typography
                        .measure(TextRole::Secondary, &machine.name, window),
                    window,
                ) + alert_width;
                machine_width(bounds.size.width, name_width, full_width)
                    .map(|width| (machine, width))
            });
            let mut content = div()
                .w_full()
                .h_full()
                .flex()
                .items_center()
                .child(div().min_w_0().flex_1().child(name_element))
                .when_some(machine, |row, (machine, width)| {
                    row.child(
                        div()
                            .w(width)
                            .flex_shrink_0()
                            .ml(appearance.spacing(GAP))
                            .flex()
                            .items_center()
                            .justify_end()
                            .gap(appearance.spacing(ALERT_GAP))
                            .when_some(machine.alert, |line, alert| {
                                line.child(
                                    div()
                                        .id(("workspace-machine-alert", id))
                                        .debug_selector(move || {
                                            format!("workspace-machine-alert-{id}")
                                        })
                                        .flex_shrink_0()
                                        .text_color(gpui_color(alert))
                                        .child(Icon::inherited(IconName::CircleAlert, alert_size)),
                                )
                            })
                            .child(
                                div()
                                    .id(("workspace-machine", id))
                                    .debug_selector(move || format!("workspace-machine-{id}"))
                                    .min_w_0()
                                    .truncate()
                                    .chrome_text(appearance.typography.style(TextRole::Secondary))
                                    .text_color(gpui_color(appearance.colors.row_secondary))
                                    .child(machine.name),
                            ),
                    )
                })
                .into_any_element();
            content.layout_as_root(bounds.size.map(gpui::AvailableSpace::Definite), window, cx);
            content.prepaint_at(bounds.origin, window, cx);
            content
        },
        |_, mut content, window, cx| content.paint(window, cx),
    )
    .w_full()
    .h(height)
    .into_any_element()
}

fn machine_width(available: Pixels, name: Pixels, machine: Pixels) -> Option<Pixels> {
    let remaining = (available - name - px(GAP)).min(machine);
    (remaining >= machine.min(px(48.0)) && remaining > px(0.0)).then_some(remaining)
}

/// The branch or Pull Request a row's second line shows before its directory.
pub(super) struct RowRepository {
    pub(super) badge: SidebarBadge,
    pub(super) pull_request_paint: PullRequestPaint,
    /// The warning color a missing Worktree or directory is drawn in.
    pub(super) missing: crate::appearance::Color,
    /// Whether a Pull Request number is a link. A row that is closing or has left draws it as
    /// plain text, with no handler, tooltip or accessible role.
    pub(super) interactive: bool,
}

/// The repository's share of line 2 when the directory also needs room.
const MAXIMUM_REPOSITORY_SHARE: f32 = 0.6;
/// The space between the branch mark and the branch name.
const BRANCH_GLYPH_GAP: f32 = 4.0;

pub(super) fn detail(
    text: SharedString,
    repository: Option<RowRepository>,
    status_paint: Option<WorkspaceStatusPaint>,
    selector: Option<String>,
    id: u64,
    appearance: ChromeAppearance,
) -> AnyElement {
    let height = appearance.typography.style(TextRole::Secondary).line_height
        + appearance.spacing(super::SIDEBAR_ROW_DETAIL_LINE_PADDING);
    canvas(
        move |bounds, window, cx| {
            let row_width = bounds.size.width;
            let measure = |value: &str| {
                ChromeTypography::round_measurement_up(
                    appearance
                        .typography
                        .measure(TextRole::Secondary, value, window)
                        .ceil(),
                    window,
                )
            };
            let repository_width = repository.as_ref().map_or(px(0.0), |repository| {
                let (glyph, glyph_gap) = match &repository.badge {
                    SidebarBadge::Branch { glyph, .. } => (
                        crate::ui::tab_view::head_glyph_width(*glyph, &appearance, measure),
                        appearance.spacing(BRANCH_GLYPH_GAP),
                    ),
                    SidebarBadge::PullRequest { .. } | SidebarBadge::Missing { .. } => {
                        (px(0.0), px(0.0))
                    }
                };
                spaceterm_ui::reserve_measured_width(
                    px(0.0),
                    [
                        glyph,
                        glyph_gap,
                        measure(repository.badge.text()),
                        appearance.spacing(GAP),
                    ],
                    window,
                )
                .min(row_width * MAXIMUM_REPOSITORY_SHARE)
            });
            let available = (row_width - repository_width).max(px(0.0));
            let fitted = if status_paint.is_some() {
                text
            } else {
                fit_trailing_path(&text, available, |value| {
                    appearance
                        .typography
                        .measure(TextRole::Secondary, value, window)
                })
                .into()
            };
            let status_normal = status_paint.map(|paint| paint.normal);
            let path = div()
                .min_w_0()
                .flex_1()
                .flex()
                .items_center()
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .id(("workspace-row-detail", id))
                        .debug_selector(move || {
                            selector.unwrap_or_else(|| format!("workspace-row-path-{id}"))
                        })
                        .text_color(gpui_color(
                            status_normal.unwrap_or(appearance.colors.row_secondary),
                        ))
                        .child(fitted),
                )
                .when_some(repository.as_ref(), |path, repository| {
                    path.child(render_repository(
                        repository,
                        repository_width,
                        id,
                        &appearance,
                    ))
                });
            let mut content = div()
                .w_full()
                .h_full()
                .flex()
                .items_center()
                .gap(appearance.spacing(GAP))
                .chrome_text(appearance.typography.style(TextRole::Secondary))
                .child(path)
                .into_any_element();
            content.layout_as_root(bounds.size.map(gpui::AvailableSpace::Definite), window, cx);
            content.prepaint_at(bounds.origin, window, cx);
            content
        },
        |_, mut content, window, cx| content.paint(window, cx),
    )
    .w_full()
    .h(height)
    .into_any_element()
}

/// The branch, or the Pull Request number that opens the Pull Request, at the end of line 2.
/// Hovering the number shows the cached Pull Request facts and makes no lookup of its own.
fn render_repository(
    repository: &RowRepository,
    width: Pixels,
    id: u64,
    appearance: &ChromeAppearance,
) -> AnyElement {
    let secondary = gpui_color(appearance.colors.row_secondary);
    let badge = match &repository.badge {
        SidebarBadge::Branch { glyph, text } => div()
            .id(("workspace-row-branch", id))
            .debug_selector(move || format!("workspace-row-branch-{id}"))
            .min_w_0()
            .flex()
            .items_center()
            .gap(appearance.spacing(BRANCH_GLYPH_GAP))
            .text_color(secondary)
            .child(crate::ui::tab_view::render_head_glyph(*glyph, appearance))
            .child(div().min_w_0().truncate().child(text.clone()))
            .into_any_element(),
        SidebarBadge::Missing { .. } => div()
            .id(("workspace-row-missing", id))
            .debug_selector(move || format!("workspace-row-missing-{id}"))
            .min_w_0()
            .truncate()
            .text_color(gpui_color(repository.missing))
            .child(repository.badge.text().to_owned())
            .into_any_element(),
        SidebarBadge::PullRequest {
            text,
            url,
            hover,
            accessible_label,
            ..
        } => {
            // The number is a link in either state, as in the popover; the hover names the state.
            let color = repository.pull_request_paint.link;
            if !repository.interactive {
                return badge_column(
                    div()
                        .debug_selector(move || format!("workspace-row-pull-request-text-{id}"))
                        .min_w_0()
                        .truncate()
                        .text_color(gpui_color(color))
                        .child(text.clone())
                        .into_any_element(),
                    width,
                    appearance,
                );
            }
            let url = url.clone();
            let number = div()
                .id(("workspace-row-pull-request", id))
                .debug_selector(move || format!("workspace-row-pull-request-{id}"))
                .role(gpui::accesskit::Role::Link)
                .aria_label(SharedString::from(accessible_label.clone()))
                .min_w_0()
                .truncate()
                .cursor_pointer()
                .text_color(gpui_color(color))
                .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, _, cx| {
                    cx.open_url(&url);
                    cx.stop_propagation();
                })
                .child(text.clone());
            let [heading, title, branches] = hover.lines();
            Tooltip::new(
                ("workspace-row-pull-request-tooltip", id),
                heading.to_owned(),
            )
            .detail(format!("{title}\n{branches}"))
            .debug_selector(format!("workspace-row-pull-request-tooltip-{id}"))
            .attach(number, TooltipTargetVisibility::Visible)
            .into_any_element()
        }
    };
    badge_column(badge, width, appearance)
}

/// The end of line 2 that holds a row's branch or Pull Request, at most `width` wide.
fn badge_column(badge: AnyElement, width: Pixels, appearance: &ChromeAppearance) -> AnyElement {
    div()
        .flex_shrink_0()
        .max_w(width)
        .min_w_0()
        .ml_auto()
        .pl(appearance.spacing(GAP))
        .flex()
        .items_center()
        .child(badge)
        .into_any_element()
}

fn fit_trailing_path(text: &str, available: Pixels, measure: impl Fn(&str) -> Pixels) -> String {
    if measure(text) <= available {
        return text.to_owned();
    }
    if measure("…") > available {
        return String::new();
    }
    let boundaries: Vec<_> = text
        .grapheme_indices(true)
        .map(|(index, _)| index)
        .chain(std::iter::once(text.len()))
        .collect();
    let mut low = 0;
    let mut high = boundaries.len() - 1;
    while low < high {
        let mid = low + (high - low) / 2;
        if measure(&format!("…{}", &text[boundaries[mid]..])) <= available {
            high = mid;
        } else {
            low = mid + 1;
        }
    }
    format!("…{}", &text[boundaries[low]..])
}

#[cfg(test)]
mod tests {
    use super::*;

    struct RepositoryBadgeFixture;

    impl gpui::Render for RepositoryBadgeFixture {
        fn render(
            &mut self,
            _: &mut gpui::Window,
            _: &mut gpui::Context<Self>,
        ) -> impl IntoElement {
            let appearance = ChromeAppearance::default();
            div().w(px(400.0)).child(detail(
                "~/project".into(),
                Some(RowRepository {
                    badge: SidebarBadge::Branch {
                        glyph: crate::repository_status::presentation::HeadGlyph::Branch,
                        text: "aaaaa".into(),
                    },
                    pull_request_paint: appearance
                        .colors
                        .pull_request(appearance.colors.panel_background),
                    missing: appearance.colors.warning,
                    interactive: true,
                }),
                None,
                None,
                1,
                appearance,
            ))
        }
    }

    #[gpui::test]
    fn repository_badge_should_fit_at_fractional_scales(cx: &mut gpui::TestAppContext) {
        let (_, cx) = cx.add_window_view(|_, _| RepositoryBadgeFixture);
        let mut failures = Vec::new();
        for scale in [1.21, 1.25, 1.5, 1.75] {
            cx.simulate_scale_factor_change(scale);
            cx.run_until_parked();
            let required = cx.update(|window, _| {
                let appearance = ChromeAppearance::default();
                window.pixel_snap(appearance.icons.metrics(IconRole::Caption).glyph_size)
                    + window.pixel_snap(appearance.spacing(BRANCH_GLYPH_GAP))
                    + appearance
                        .typography
                        .measure(TextRole::Secondary, "aaaaa", window)
            });
            let badge = cx
                .debug_bounds("workspace-row-branch-1")
                .expect("branch badge");
            if badge.size.width < required {
                failures.push((scale, required, badge));
            }
        }
        assert!(
            failures.is_empty(),
            "repository badge must fit its glyph, gap, and text: {failures:?}"
        );
    }

    struct MachineLabelFixture {
        machine: &'static str,
    }

    impl gpui::Render for MachineLabelFixture {
        fn render(
            &mut self,
            _: &mut gpui::Window,
            _: &mut gpui::Context<Self>,
        ) -> impl IntoElement {
            div().w(px(400.0)).child(title(
                "Workspace".into(),
                div().child("Workspace").into_any_element(),
                Some(TitleMachine {
                    name: self.machine.into(),
                    alert: None,
                }),
                1,
                ChromeAppearance::default(),
            ))
        }
    }

    #[gpui::test]
    fn machine_label_does_not_truncate_at_fractional_scales(cx: &mut gpui::TestAppContext) {
        let (view, cx) = cx.add_window_view(|_, _| MachineLabelFixture { machine: "A aaa" });
        let mut failures = Vec::new();
        for (scale, machine) in [(1.25, "A aaa"), (1.5, "A aaa"), (1.75, "A aa")] {
            view.update(cx, |view, cx| {
                view.machine = machine;
                cx.notify();
            });
            cx.run_until_parked();
            let measured = cx.update(|window, _| {
                ChromeAppearance::default()
                    .typography
                    .measure(TextRole::Secondary, machine, window)
            });
            // Put the intrinsic width a quarter device pixel past an integer. Rounding
            // to the nearest device pixel would clip it with any host font.
            let width = f32::from(measured);
            let scale = ((width * scale).floor() + 0.25) / width;
            cx.simulate_scale_factor_change(scale);
            cx.run_until_parked();
            let label = cx
                .debug_bounds("workspace-machine-1")
                .expect("machine label");
            if label.size.width < measured {
                failures.push((scale, machine, measured, label));
            }
        }
        assert!(
            failures.is_empty(),
            "machine labels must fit without truncation: {failures:?}"
        );
    }

    #[test]
    fn machine_should_shrink_then_hide_before_name_shrinks() {
        let widths = [300.0, 220.0, 180.0, 100.0]
            .map(|width| machine_width(px(width), px(150.0), px(120.0)));
        assert_eq!(widths, [Some(px(120.0)), Some(px(62.0)), None, None]);
    }

    #[test]
    fn short_machine_should_fit_without_an_artificial_minimum() {
        assert_eq!(
            machine_width(px(178.0), px(150.0), px(20.0)),
            Some(px(20.0))
        );
        assert_eq!(machine_width(px(177.0), px(150.0), px(20.0)), None);
    }

    #[test]
    fn path_truncation_should_keep_combining_accents_with_their_base() {
        let measure = |text: &str| px(text.chars().count() as f32);
        let path = "/projects/e\u{301}x";
        assert_eq!(
            [3.0, 4.0].map(|width| fit_trailing_path(path, px(width), measure)),
            ["…x", "…e\u{301}x"]
        );
    }

    #[test]
    fn path_truncation_should_keep_joined_emoji_whole() {
        let measure = |text: &str| px(text.chars().count() as f32);
        let path = "/projects/👩‍💻x";
        assert_eq!(
            [4.0, 5.0].map(|width| fit_trailing_path(path, px(width), measure)),
            ["…x", "…👩‍💻x"]
        );
    }

    #[test]
    fn long_paths_should_keep_their_unicode_suffix_and_fit_the_remaining_width() {
        let measure = |text: &str| px(text.chars().count() as f32);
        assert_eq!(
            fit_trailing_path("~/projects/日本語/api", px(8.0), measure),
            "…日本語/api"
        );
        assert_eq!(fit_trailing_path("~/api", px(8.0), measure), "~/api");
        assert_eq!(fit_trailing_path("/api", px(0.0), measure), "");
    }
}
