use gpui::prelude::*;
use gpui::{AnyElement, Pixels, SharedString, canvas, div, px};
use spaceterm_ui::{Icon, IconName};
use unicode_segmentation::UnicodeSegmentation;

use crate::ui::appearance::ChromeAppearance;
use crate::ui::chrome_icons::IconRole;
use crate::ui::chrome_typography::{ChromeTextStyleExt, ChromeTypography, TextRole};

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

pub(super) fn detail(
    text: SharedString,
    status_color: Option<crate::appearance::Color>,
    selector: Option<String>,
    id: u64,
    appearance: ChromeAppearance,
) -> AnyElement {
    let height = appearance.typography.style(TextRole::Secondary).line_height
        + appearance.spacing(super::SIDEBAR_ROW_DETAIL_LINE_PADDING);
    canvas(
        move |bounds, window, cx| {
            let fitted = if status_color.is_some() {
                text
            } else {
                fit_trailing_path(&text, bounds.size.width, |value| {
                    appearance
                        .typography
                        .measure(TextRole::Secondary, value, window)
                })
                .into()
            };
            let mut content = div()
                .w_full()
                .h_full()
                .flex()
                .items_center()
                .chrome_text(appearance.typography.style(TextRole::Secondary))
                .child(
                    div()
                        .min_w_0()
                        .w_full()
                        .truncate()
                        .id(("workspace-row-detail", id))
                        .debug_selector(move || {
                            selector.unwrap_or_else(|| format!("workspace-row-path-{id}"))
                        })
                        .text_color(gpui_color(
                            status_color.unwrap_or(appearance.colors.row_secondary),
                        ))
                        .child(fitted),
                )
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
