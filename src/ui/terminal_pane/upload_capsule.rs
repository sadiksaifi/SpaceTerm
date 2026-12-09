//! The upload capsule: a Pane-local Notice at the bottom right that reports the Pane's uploads
//! and offers Cancel, and Try Again after a failure.

use std::rc::Rc;
use std::sync::Arc;

use gpui::prelude::*;
use gpui::{Animation, AnimationExt as _, App, Pixels, SharedString, Window, accesskit, div, px};
use spaceterm_ui::{
    Button, ButtonSize, ButtonVariant, ControlMotion, DeterminateProgress, FloatingShell, Icon,
    ProgressRing, ProgressSize, ProgressState,
};

use super::StatusIntent;
use crate::byte_count::format_bytes;
use crate::terminal::pane_upload_view::{CAPSULE_EXIT, UploadFailure, UploadState, UploadView};
use crate::ui::appearance::{ChromeAppearance, gpui_color};
use crate::ui::chrome_icons::IconRole;
use crate::ui::chrome_typography::{ChromeTextStyleExt as _, ChromeTypography, TextRole};
use crate::ui::control_theme::button::{COMPACT_HORIZONTAL_PADDING, CONTROL_BORDER_WIDTH};
use crate::ui::control_theme::progress::COMPACT_RING_DIAMETER;

/// The capsule's accessible group name.
const GROUP_LABEL: &str = "Upload";
const PROGRESS_LABEL: &str = "Upload progress";
const CANCEL: &str = "Cancel";
const TRY_AGAIN: &str = "Try Again";
/// What assistive technology hears once uploads it heard start succeed. Nothing shows it.
const FINISHED: &str = "Upload finished";
/// The widest percentage a running upload shows for long, whose width the percentage keeps so
/// the capsule holds still while the number changes.
const PERCENT_SLOT: &str = "00%";

/// The capsule's spacing, in points before the density scale. Every state and width uses the
/// same values, and nothing inside the capsule stretches, so it hugs its content.
mod spacing {
    /// From the leading and trailing edges to the first and last part of a row.
    pub(super) const INSET_X: f32 = 8.0;
    /// From the top and bottom edges to the tallest part, the actions, and from every edge in
    /// the narrowest Panes, whose actions span the capsule.
    pub(super) const INSET_Y: f32 = 5.0;
    /// Between the ring or glyph, the label, and the percentage.
    pub(super) const GAP: f32 = 8.0;
    /// Before the actions, beside or under what they act on.
    pub(super) const ACTION_GAP: f32 = 12.0;
    /// Between two actions.
    pub(super) const BUTTON_GAP: f32 = 8.0;
    /// A Small button's padding on either side of its label.
    pub(super) const SMALL_BUTTON_PADDING: f32 = 8.0;
}

/// "Uploading 2.5 GB": the size of every dropped file, or "Uploading" until it is known.
fn uploading_label(view: &UploadView) -> String {
    if view.bytes_total == 0 {
        "Uploading".to_owned()
    } else {
        format!("Uploading {}", format_bytes(view.bytes_total))
    }
}

/// The fixed sentence a failed upload shows. It never names a path or a file.
pub(crate) const fn failure_sentence(failure: UploadFailure) -> &'static str {
    match failure {
        UploadFailure::InsufficientSpace => "Not enough space on the Machine.",
        UploadFailure::NotPermitted => "The Machine refused to save the files.",
        UploadFailure::InUse => "These files are uploading from another device.",
        UploadFailure::Damaged => "The files didn\u{2019}t arrive intact.",
        UploadFailure::SourceUnreadable => "Couldn\u{2019}t read the dropped files.",
        UploadFailure::ConnectionLost => "The connection to SpaceTerm Core was lost.",
        UploadFailure::Unsupported => "This SpaceTerm Core can\u{2019}t receive files.",
        UploadFailure::Failed => "Couldn\u{2019}t upload the files.",
    }
}

/// The one sentence assistive technology announces, which changes only with the state.
fn announcement(view: &UploadView) -> String {
    match view.state {
        UploadState::Hashing | UploadState::Running => uploading_label(view),
        UploadState::Failed(failure) => failure_sentence(failure).to_owned(),
        UploadState::Done => FINISHED.to_owned(),
    }
}

/// How a running capsule fits its Pane.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Narrowing {
    /// "Uploading 2.5 GB" still shows.
    label: bool,
    /// The percentage still shows.
    percent: bool,
    /// Cancel moves under the ring.
    stacked: bool,
}

/// The widest layout of a running capsule that fits `budget`: everything, then without the
/// label, then without the percentage, and last with Cancel under the ring. `row` is the width of
/// a row with only the ring and Cancel, `gap` comes before the label and before the percentage,
/// and `percent` is `None` while no percentage shows.
fn narrowing(budget: f32, row: f32, label: f32, gap: f32, percent: Option<f32>) -> Narrowing {
    let shows_percent = percent.is_some();
    let percent = percent.unwrap_or_default();
    [
        (true, shows_percent),
        (false, shows_percent),
        (false, false),
    ]
    .into_iter()
    .map(|(label, percent)| Narrowing {
        label,
        percent,
        stacked: false,
    })
    .find(|layout| {
        let label = if layout.label { gap + label } else { 0.0 };
        let percent = if layout.percent { gap + percent } else { 0.0 };
        row + label + percent <= budget
    })
    .unwrap_or(Narrowing {
        label: false,
        percent: false,
        stacked: true,
    })
}

/// Tells assistive technology that the uploads finished, without showing anything.
#[derive(IntoElement)]
pub(crate) struct FinishedAnnouncement;

impl RenderOnce for FinishedAnnouncement {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        div()
            .id("upload-finished-announcement")
            .debug_selector(|| "upload-finished-announcement".to_owned())
            .role(accesskit::Role::Group)
            .aria_label(GROUP_LABEL)
            .a11y_synthetic_children(|builder| {
                builder.push_child(
                    builder.synthetic_node_id("status"),
                    status_node(FINISHED, accesskit::Live::Polite),
                );
            })
            .absolute()
            .size_0()
    }
}

fn status_node(sentence: &str, live: accesskit::Live) -> accesskit::Node {
    let mut node = accesskit::Node::new(accesskit::Role::Status);
    node.set_label(sentence);
    node.set_value(sentence);
    node.set_live(live);
    node
}

type CapsuleAction = Rc<dyn Fn(&mut Window, &mut App)>;
type Frame = gpui::Stateful<gpui::Div>;

/// The upload capsule for one Pane's [`UploadView`], placed at the bottom right of its host.
#[derive(IntoElement)]
pub(crate) struct UploadCapsule {
    selector: SharedString,
    view: UploadView,
    leaving: bool,
    max_width: Pixels,
    appearance: Arc<ChromeAppearance>,
    shell: FloatingShell,
    on_cancel: Option<CapsuleAction>,
    on_try_again: Option<CapsuleAction>,
}

impl UploadCapsule {
    /// `max_width` is the widest the capsule may grow in its host, usually most of the Pane.
    pub(crate) fn new(
        view: UploadView,
        max_width: Pixels,
        appearance: Arc<ChromeAppearance>,
        shell: FloatingShell,
    ) -> Self {
        Self {
            selector: "upload-capsule".into(),
            view,
            leaving: false,
            max_width,
            appearance,
            shell,
            on_cancel: None,
            on_try_again: None,
        }
    }

    /// Names the capsule's element and the prefix of its parts' interaction-test selectors, so
    /// several capsules can share a window.
    #[cfg_attr(
        not(feature = "developer-tools"),
        expect(
            dead_code,
            reason = "only the Developer Workbench shows several capsules"
        )
    )]
    pub(crate) fn selector(mut self, selector: impl Into<SharedString>) -> Self {
        self.selector = selector.into();
        self
    }

    fn part(&self, name: &str) -> SharedString {
        format!("{}-{name}", self.selector).into()
    }

    /// Fades the capsule out after success, unless motion is reduced.
    pub(crate) fn leaving(mut self, leaving: bool) -> Self {
        self.leaving = leaving;
        self
    }

    pub(crate) fn on_cancel(mut self, action: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_cancel = Some(Rc::new(action));
        self
    }

    pub(crate) fn on_try_again(mut self, action: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_try_again = Some(Rc::new(action));
        self
    }

    fn measure(&self, role: TextRole, text: &str, window: &Window) -> Pixels {
        ChromeTypography::round_measurement_up(
            self.appearance.typography.measure(role, text, window),
            window,
        )
    }

    /// A button's width: its label, the padding on either side, and its border.
    fn button_width(&self, label: &str, size: ButtonSize, window: &Window) -> Pixels {
        let padding = if size == ButtonSize::Compact {
            COMPACT_HORIZONTAL_PADDING
        } else {
            spacing::SMALL_BUTTON_PADDING
        };
        self.measure(TextRole::Body, label, window)
            + self.appearance.spacing(padding * 2.0)
            + px(CONTROL_BORDER_WIDTH * 2.0)
    }

    /// A Small button, as the Permission Request Notice uses, or a Compact one in the narrowest
    /// Panes: Try Again is the primary action, Cancel a secondary one.
    fn action_button(
        id: SharedString,
        label: &'static str,
        variant: ButtonVariant,
        size: ButtonSize,
        action: Option<CapsuleAction>,
    ) -> Button {
        Button::new(id.clone(), label)
            .variant(variant)
            .size(size)
            .debug_selector(id.to_string())
            .on_activate(move |_, window, cx| {
                if let Some(action) = &action {
                    action(window, cx);
                }
            })
    }

    fn render_progress(self, window: &Window) -> Frame {
        let appearance = self.appearance.clone();
        let colors = &appearance.floating_colors;
        let inset = appearance.spacing(spacing::INSET_X);
        let gap = appearance.spacing(spacing::GAP);
        let action_gap = appearance.spacing(spacing::ACTION_GAP);
        let hashing = self.view.state == UploadState::Hashing;
        let label = uploading_label(&self.view);
        let label_width = self.measure(TextRole::Body, &label, window);
        let ring = ProgressRing::new(
            self.part("progress"),
            PROGRESS_LABEL,
            if hashing {
                ProgressState::Indeterminate
            } else {
                ProgressState::Determinate(
                    DeterminateProgress::new(self.view.fraction())
                        .expect("an upload's fraction is finite"),
                )
            },
        )
        .size(ProgressSize::Compact)
        .debug_selector(self.part("progress"));
        let ring_width = appearance.spacing(COMPACT_RING_DIAMETER);
        let cancel_width = self.button_width(CANCEL, ButtonSize::Small, window);
        let hairlines = self.shell.hairline() * 2.0;
        // While the files are hashed no percentage shows and the ring spins. The percentage has
        // tabular figures and keeps the width of two digits, so it holds still as it counts.
        let percent_style = appearance.typography.style(TextRole::Secondary).tabular();
        let percent = (!hashing).then(|| format!("{}%", self.view.percent()));
        let percent_width = percent.as_deref().map(|percent| {
            ChromeTypography::round_measurement_up(
                ChromeTypography::measure_style(&percent_style, percent, window).max(
                    ChromeTypography::measure_style(&percent_style, PERCENT_SLOT, window),
                ),
                window,
            )
        });
        let row = inset * 2.0 + hairlines + ring_width + action_gap + cancel_width;
        let fit = narrowing(
            f32::from(self.max_width),
            f32::from(row),
            f32::from(label_width),
            f32::from(gap),
            percent_width.map(f32::from),
        );
        let edge = appearance.spacing(spacing::INSET_Y);
        // The narrowest Pane stacks a Compact Cancel under the ring.
        let cancel_size = if fit.stacked {
            ButtonSize::Compact
        } else {
            ButtonSize::Small
        };
        let mut width = if fit.stacked {
            edge * 2.0 + hairlines + ring_width.max(self.button_width(CANCEL, cancel_size, window))
        } else {
            row
        };
        if fit.label {
            width += gap + label_width;
        }
        if let Some(percent_width) = percent_width.filter(|_| fit.percent) {
            width += gap + percent_width;
        }
        let on_cancel = self.on_cancel.clone();
        let label_selector = self.part("label");
        let percent_selector = self.part("percent");
        let cancel = Self::action_button(
            self.part("cancel"),
            CANCEL,
            ButtonVariant::Secondary,
            cancel_size,
            on_cancel,
        );
        let ring = div().flex_none().child(ring);
        if fit.stacked {
            // The narrowest Pane: Cancel moves under the ring.
            return self
                .frame(edge)
                .w(width)
                .flex_col()
                .items_center()
                .gap(action_gap)
                .child(ring)
                .child(cancel);
        }
        self.frame(inset)
            .w(width)
            .child(ring)
            .when(fit.label, |frame| {
                frame.child(
                    div()
                        .debug_selector(move || label_selector.to_string())
                        .ml(gap)
                        .min_w_0()
                        .truncate()
                        .child(label),
                )
            })
            .when_some(percent.filter(|_| fit.percent), |frame, percent| {
                frame.child(
                    div()
                        .debug_selector(move || percent_selector.to_string())
                        .ml(gap)
                        .flex_none()
                        .when_some(percent_width, |percent, width| percent.w(width))
                        .flex()
                        .justify_end()
                        .chrome_text(&percent_style)
                        .text_color(gpui_color(colors.text_muted))
                        .child(percent),
                )
            })
            .child(div().ml(action_gap).flex_none().child(cancel))
    }

    fn render_failure(self, failure: UploadFailure, window: &Window) -> Frame {
        let appearance = self.appearance.clone();
        let intent = StatusIntent::Warning;
        let color = gpui_color(intent.color(&appearance.floating_control_colors));
        let glyph = intent.glyph(appearance.capabilities.differentiate_without_color);
        let glyph_size = appearance.icons.metrics(IconRole::Status).glyph_size;
        let line_height = appearance.typography.style(TextRole::Body).line_height;
        let inset = appearance.spacing(spacing::INSET_X);
        let gap = appearance.spacing(spacing::GAP);
        let action_gap = appearance.spacing(spacing::ACTION_GAP);
        let button_gap = appearance.spacing(spacing::BUTTON_GAP);
        let hairlines = self.shell.hairline() * 2.0;
        let sentence = failure_sentence(failure);
        let sentence_width = self.measure(TextRole::Body, sentence, window);
        let try_again_width = self.button_width(TRY_AGAIN, ButtonSize::Small, window);
        let cancel_width = self.button_width(CANCEL, ButtonSize::Small, window);
        let actions_width = try_again_width + button_gap + cancel_width;
        let message_width = glyph_size + gap + sentence_width;
        let one_line = inset * 2.0 + hairlines + message_width + action_gap + actions_width;
        // A narrow Pane moves the actions under the sentence and lets the sentence wrap. A
        // narrower one also stacks the actions, puts the glyph above the sentence, and centers
        // everything, and the capsule keeps at least the width of its widest action.
        let stacked = one_line > self.max_width;
        let narrow = stacked && inset * 2.0 + hairlines + actions_width > self.max_width;
        let edge = appearance.spacing(spacing::INSET_Y);
        let size = if narrow {
            ButtonSize::Compact
        } else {
            ButtonSize::Small
        };
        let width = if narrow {
            self.max_width
                .max(edge * 2.0 + hairlines + self.button_width(TRY_AGAIN, size, window))
        } else if stacked {
            (inset * 2.0 + hairlines + message_width.max(actions_width)).min(self.max_width)
        } else {
            one_line
        };
        let actions = div()
            .flex_none()
            .flex()
            .gap(button_gap)
            .when(narrow, |actions| actions.flex_col().items_center())
            .child(Self::action_button(
                self.part("try-again"),
                TRY_AGAIN,
                ButtonVariant::Primary,
                size,
                self.on_try_again.clone(),
            ))
            .child(Self::action_button(
                self.part("cancel"),
                CANCEL,
                ButtonVariant::Secondary,
                size,
                self.on_cancel.clone(),
            ));
        let glyph_selector = self.part("glyph");
        let failure_selector = self.part("failure");
        // The glyph sits in a slot one line tall, so it centers on the sentence's first line.
        let message = div()
            .min_w_0()
            .flex_1()
            .flex()
            .when(narrow, |message| message.flex_col().items_center())
            .when(!narrow, |message| message.items_start())
            .gap(gap)
            .child(
                div()
                    .debug_selector(move || format!("{glyph_selector}-{glyph:?}"))
                    .flex_none()
                    .h(line_height)
                    .flex()
                    .items_center()
                    .child(Icon::new(glyph, glyph_size, color)),
            )
            .child(
                div()
                    .debug_selector(move || failure_selector.to_string())
                    .min_w_0()
                    .when(narrow, |text| text.w_full().text_center())
                    .when(!narrow, |text| text.flex_1())
                    .when(stacked, |text| text.whitespace_normal())
                    .when(!stacked, |text| text.truncate())
                    .child(sentence),
            );
        let frame = self.frame(if narrow { edge } else { inset }).w(width);
        if stacked {
            frame
                .flex_col()
                .when(narrow, |frame| frame.items_center())
                .when(!narrow, |frame| frame.items_end())
                .gap(action_gap)
                .child(message.w_full())
                .child(actions)
        } else {
            frame.gap(action_gap).child(message).child(actions)
        }
    }

    /// The shared Notice frame: placement, accessible group, live status, insets, and one row.
    /// `inset` is the leading and trailing inset.
    fn frame(&self, inset: Pixels) -> Frame {
        let appearance = &self.appearance;
        let announcement = SharedString::from(announcement(&self.view));
        // Success is announced by [`FinishedAnnouncement`], which outlives the capsule's fade.
        let live = if self.view.state == UploadState::Done {
            accesskit::Live::Off
        } else {
            accesskit::Live::Polite
        };
        div()
            .id(self.selector.clone())
            .debug_selector({
                let selector = self.selector.clone();
                move || selector.to_string()
            })
            .role(accesskit::Role::Group)
            .aria_label(GROUP_LABEL)
            .a11y_synthetic_children(move |builder| {
                let mut node = status_node(&announcement, live);
                if let Some(bounds) = builder.parent_node().bounds() {
                    node.set_bounds(bounds);
                }
                builder.push_child(builder.synthetic_node_id("status"), node);
            })
            .absolute()
            .right(appearance.spacing(8.0))
            .bottom(appearance.spacing(8.0))
            .px(inset)
            .py(appearance.spacing(spacing::INSET_Y))
            .flex()
            .flex_row()
            .items_center()
            .text_color(gpui_color(appearance.floating_colors.text))
            .chrome_text(appearance.typography.style(TextRole::Body))
            .block_mouse_except_scroll()
    }
}

impl RenderOnce for UploadCapsule {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let shell = self.shell;
        let fade =
            self.leaving && cx.try_global::<ControlMotion>() != Some(&ControlMotion::Reduced);
        let frame = match self.view.state {
            // A capsule fading out after success still shows the progress, at 100%.
            UploadState::Hashing | UploadState::Running | UploadState::Done => {
                self.render_progress(window)
            }
            UploadState::Failed(failure) => self.render_failure(failure, window),
        };
        let capsule = shell.mount(frame);
        if !fade {
            return capsule.into_any_element();
        }
        // Opacity reaches every descendant, so a layout-free layer fades the whole Notice.
        div()
            .absolute()
            .inset_0()
            .child(capsule)
            .with_animation(
                "upload-capsule-leaving",
                Animation::new(CAPSULE_EXIT),
                |layer, delta| layer.opacity(1.0 - delta),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_capsule_announces_the_total_size_and_each_state_change_only() {
        let view = |state, bytes_total| UploadView {
            bytes_done: 0,
            bytes_total,
            state,
        };
        for (state, total, expected) in [
            (UploadState::Hashing, 0, "Uploading"),
            (UploadState::Hashing, 2_500_000_000, "Uploading 2.5 GB"),
            (UploadState::Running, 2_500_000_000, "Uploading 2.5 GB"),
            (
                UploadState::Failed(UploadFailure::InsufficientSpace),
                2_500_000_000,
                "Not enough space on the Machine.",
            ),
            (UploadState::Done, 2_500_000_000, "Upload finished"),
        ] {
            assert_eq!(announcement(&view(state, total)), expected);
        }
    }

    #[test]
    fn a_narrower_pane_drops_the_size_then_the_percentage_then_stacks_cancel() {
        // The ring and Cancel take 50 with the insets; the label is 40, the percentage 20, and 5
        // comes before each.
        let (row, label, gap, percent) = (50.0, 40.0, 5.0, 20.0);
        for (budget, expected) in [
            (120.0, (true, true, false)),
            (119.0, (false, true, false)),
            (75.0, (false, true, false)),
            (74.0, (false, false, false)),
            (50.0, (false, false, false)),
            (49.0, (false, false, true)),
        ] {
            let fit = narrowing(budget, row, label, gap, Some(percent));
            assert_eq!((fit.label, fit.percent, fit.stacked), expected, "{budget}");
        }
        // While the files are hashed only the label can go.
        let fit = narrowing(95.0, row, label, gap, None);
        assert_eq!((fit.label, fit.percent, fit.stacked), (true, false, false));
        let fit = narrowing(94.0, row, label, gap, None);
        assert_eq!((fit.label, fit.percent, fit.stacked), (false, false, false));
    }
}
