//! The upload capsule: a Pane-local Notice at the bottom right that reports the Pane's uploads
//! and offers Cancel, and Try Again after a failure.

use std::rc::Rc;
use std::sync::Arc;

use gpui::prelude::*;
use gpui::{Animation, AnimationExt as _, App, Pixels, SharedString, Window, accesskit, div, px};
use spaceterm_ui::{
    Button, ButtonSize, ButtonVariant, ControlMotion, DeterminateProgress, FloatingShell, Icon,
    IconName, ProgressRing, ProgressSize, ProgressState,
};

use super::StatusIntent;
use crate::byte_count::{format_bytes, format_rate};
use crate::repository_status::presentation::{MAXIMUM_NAME_CHARS, sanitize_for_display};
use crate::terminal::pane_upload_view::{CAPSULE_EXIT, UploadFailure, UploadState, UploadView};
use crate::ui::appearance::{ChromeAppearance, gpui_color};
use crate::ui::chrome_icons::IconRole;
use crate::ui::chrome_typography::{ChromeTextStyleExt as _, ChromeTypography, TextRole};

/// The capsule's accessible group name.
const GROUP_LABEL: &str = "Upload";
const PROGRESS_LABEL: &str = "Upload progress";
const CANCEL: &str = "Cancel";
const TRY_AGAIN: &str = "Try Again";
const UPLOADED: &str = "Uploaded";
const PREPARING: &str = "Preparing\u{2026}";
/// The side inset, in points, of a capsule in a Pane too narrow for the regular one. The
/// actions' own padding still keeps their labels clear of the edge.
const NARROW_INSET: f32 = 2.0;

/// "Uploading “hero.png”" for one dropped item, otherwise "Uploading 3 items".
pub(crate) fn uploading_label(view: &UploadView) -> String {
    match &view.name {
        Some(name) => format!(
            "Uploading \u{201c}{}\u{201d}",
            sanitize_for_display(name, MAXIMUM_NAME_CHARS)
        ),
        None if view.items == 1 => "Uploading 1 item".to_owned(),
        None => format!("Uploading {} items", view.items),
    }
}

/// "Preparing “hero.png” for upload" for one dropped item, otherwise "Preparing 3 items for
/// upload": what the capsule says while it shows Preparing.
fn preparing_label(view: &UploadView) -> String {
    match &view.name {
        Some(name) => format!(
            "Preparing \u{201c}{}\u{201d} for upload",
            sanitize_for_display(name, MAXIMUM_NAME_CHARS)
        ),
        None if view.items == 1 => "Preparing 1 item for upload".to_owned(),
        None => format!("Preparing {} items for upload", view.items),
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
        UploadState::Preparing => preparing_label(view),
        UploadState::Running => uploading_label(view),
        UploadState::Failed(failure) => failure_sentence(failure).to_owned(),
        UploadState::Done => UPLOADED.to_owned(),
    }
}

/// Which muted details a running capsule shows beside its label. The percentage always shows.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Details {
    size: bool,
    rate: bool,
}

/// The richest details that fit `budget` beside a label `label` wide. A narrow Pane drops the
/// rate first, then the size; the label truncates only after both are gone.
fn fitting_details(
    budget: f32,
    label: f32,
    gap: f32,
    percent: f32,
    size: f32,
    rate: Option<f32>,
) -> Details {
    let candidates = [
        Details {
            size: true,
            rate: rate.is_some(),
        },
        Details {
            size: true,
            rate: false,
        },
    ];
    candidates
        .into_iter()
        .find(|details| {
            let mut width = label + gap + percent;
            if details.size {
                width += gap + size;
            }
            if details.rate {
                width += gap + rate.unwrap_or_default();
            }
            width <= budget
        })
        .unwrap_or(Details {
            size: false,
            rate: false,
        })
}

/// How a running capsule fits a narrow Pane once its label truncated away.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Narrowing {
    /// The narrow side insets instead of the regular ones.
    narrow: bool,
    /// The percentage, or Preparing, still shows.
    detail: bool,
    /// Cancel moves under the ring.
    stacked: bool,
}

/// The widest layout of a running capsule that fits `budget`: one row with regular insets,
/// then narrow insets, then without the percentage, and last with Cancel under the ring.
/// `row` is the width of a row with the given side inset and no label or detail.
fn narrowing(
    budget: f32,
    regular: f32,
    narrow: f32,
    row: impl Fn(f32) -> f32,
    detail: f32,
) -> Narrowing {
    let fits = |inset: f32, detail: f32| row(inset) + detail <= budget;
    let layout = |narrow, detail, stacked| Narrowing {
        narrow,
        detail,
        stacked,
    };
    if fits(regular, detail) {
        layout(false, true, false)
    } else if fits(narrow, detail) {
        layout(true, true, false)
    } else if fits(narrow, 0.0) {
        layout(true, false, false)
    } else {
        layout(true, false, true)
    }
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

    /// Fades the capsule out, unless motion is reduced.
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

    /// A compact link button's width: its label and the padding on either side.
    fn button_width(&self, label: &str, window: &Window) -> Pixels {
        self.measure(TextRole::Body, label, window) + self.appearance.spacing(18.0)
    }

    fn action_button(
        id: SharedString,
        label: &'static str,
        action: Option<CapsuleAction>,
    ) -> Button {
        Button::new(id.clone(), label)
            .variant(ButtonVariant::Link)
            .size(ButtonSize::Compact)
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
        let gap = appearance.spacing(8.0);
        let detail_gap = appearance.spacing(6.0);
        let label = uploading_label(&self.view);
        let label_width = self.measure(TextRole::Body, &label, window);
        let ring = ProgressRing::new(
            self.part("progress"),
            PROGRESS_LABEL,
            match self.view.state {
                UploadState::Preparing => ProgressState::Indeterminate,
                _ => ProgressState::Determinate(
                    DeterminateProgress::new(self.view.fraction())
                        .expect("an upload's fraction is finite"),
                ),
            },
        )
        .size(ProgressSize::Compact)
        .debug_selector(self.part("progress"));
        let ring_width = appearance.icons.metrics(IconRole::Status).glyph_size;
        let cancel_width = self.button_width(CANCEL, window);
        let hairlines = self.shell.hairline() * 2.0;
        let percent = format!("{}%", self.view.percent());
        // The percentage, or Preparing, is the last detail a narrow Pane gives up.
        let essential = if self.view.state == UploadState::Preparing {
            PREPARING
        } else {
            &percent
        };
        let fit = narrowing(
            f32::from(self.max_width),
            f32::from(appearance.spacing(10.0)),
            f32::from(appearance.spacing(NARROW_INSET)),
            |inset| f32::from(px(inset) * 2.0 + ring_width + gap * 3.0 + cancel_width + hairlines),
            f32::from(detail_gap + self.measure(TextRole::Secondary, essential, window)),
        );
        let inset = appearance.spacing(if fit.narrow { NARROW_INSET } else { 10.0 });
        let chrome = inset * 2.0 + ring_width + gap * 3.0 + cancel_width + hairlines;
        let budget = (self.max_width - chrome).max(px(0.0));
        let mut details: Vec<(SharedString, String)> = Vec::new();
        if fit.detail && self.view.state == UploadState::Preparing {
            details.push((self.part("preparing"), PREPARING.to_owned()));
        } else if fit.detail {
            let size = format!(
                "{} of {}",
                format_bytes(self.view.bytes_done),
                format_bytes(self.view.bytes_total)
            );
            let rate =
                (self.view.bytes_per_second > 0).then(|| format_rate(self.view.bytes_per_second));
            let fit = fitting_details(
                f32::from(budget),
                f32::from(label_width),
                f32::from(detail_gap),
                f32::from(self.measure(TextRole::Secondary, &percent, window)),
                f32::from(self.measure(TextRole::Secondary, &size, window)),
                rate.as_deref()
                    .map(|rate| f32::from(self.measure(TextRole::Secondary, rate, window))),
            );
            if fit.size {
                details.push((self.part("size"), size));
            }
            details.push((self.part("percent"), percent));
            if let Some(rate) = rate.filter(|_| fit.rate) {
                details.push((self.part("rate"), rate));
            }
        }
        let details_width = details.iter().fold(px(0.0), |width, (_, text)| {
            width + detail_gap + self.measure(TextRole::Secondary, text, window)
        });
        let width = if fit.stacked {
            self.max_width
        } else {
            (chrome + label_width + details_width).min(self.max_width)
        };
        let on_cancel = self.on_cancel.clone();
        let label_selector = self.part("label");
        let cancel = self.part("cancel");
        let status = div()
            .min_w_0()
            .flex_1()
            .flex()
            .items_baseline()
            .gap(detail_gap)
            .child(
                div()
                    .debug_selector(move || label_selector.to_string())
                    .min_w_0()
                    .truncate()
                    .child(label),
            )
            .children(details.into_iter().map(|(selector, text)| {
                div()
                    .debug_selector(move || selector.to_string())
                    .flex_none()
                    .chrome_text(appearance.typography.style(TextRole::Secondary))
                    .text_color(gpui_color(colors.text_muted))
                    .child(text)
            }));
        let cancel = div()
            .flex_none()
            .child(Self::action_button(cancel, CANCEL, on_cancel));
        let frame = self.frame().w(width).px(inset).gap(gap);
        if fit.stacked {
            // The narrowest Pane: Cancel moves under the ring.
            frame
                .flex_col()
                .items_end()
                .py(appearance.spacing(4.0))
                .child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .gap(gap)
                        .child(div().flex_none().child(ring))
                        .child(status),
                )
                .child(cancel)
        } else {
            frame
                .child(div().flex_none().child(ring))
                .child(status)
                .child(cancel)
        }
    }

    fn render_failure(self, failure: UploadFailure, window: &Window) -> Frame {
        let appearance = self.appearance.clone();
        let intent = StatusIntent::Warning;
        let color = gpui_color(intent.color(&appearance.floating_control_colors));
        let glyph = intent.glyph(appearance.capabilities.differentiate_without_color);
        let glyph_size = appearance.icons.metrics(IconRole::Status).glyph_size;
        let gap = appearance.spacing(8.0);
        let regular = appearance.spacing(10.0);
        let hairlines = self.shell.hairline() * 2.0;
        let sentence = failure_sentence(failure);
        let try_again_width = self.button_width(TRY_AGAIN, window);
        let cancel_width = self.button_width(CANCEL, window);
        let actions_width = try_again_width + cancel_width + gap;
        let chrome = regular * 2.0 + glyph_size + gap * 2.0 + hairlines;
        let one_line = chrome + self.measure(TextRole::Body, sentence, window) + actions_width;
        // A narrow Pane moves the actions under the sentence and lets the sentence wrap. A
        // narrower one also stacks the actions, puts the glyph above the sentence and narrows
        // the insets, and the capsule keeps at least the width of its widest action.
        let stacked = one_line > self.max_width;
        let narrow = stacked && regular * 2.0 + actions_width + hairlines > self.max_width;
        let inset = if narrow {
            appearance.spacing(NARROW_INSET)
        } else {
            regular
        };
        let width = if narrow {
            self.max_width
                .max(inset * 2.0 + try_again_width.max(cancel_width) + hairlines)
        } else {
            one_line.min(self.max_width)
        };
        let actions = div()
            .flex_none()
            .flex()
            .when(narrow, |actions| actions.flex_col().items_end())
            .when(!narrow, |actions| actions.items_center())
            .gap(if narrow { px(0.0) } else { gap })
            .child(Self::action_button(
                self.part("try-again"),
                TRY_AGAIN,
                self.on_try_again.clone(),
            ))
            .child(Self::action_button(
                self.part("cancel"),
                CANCEL,
                self.on_cancel.clone(),
            ));
        let glyph_selector = self.part("glyph");
        let failure_selector = self.part("failure");
        let message = div()
            .min_w_0()
            .flex_1()
            .flex()
            .when(narrow, |message| message.flex_col())
            .items_start()
            .gap(if narrow { appearance.spacing(4.0) } else { gap })
            .child(
                div()
                    .debug_selector(move || format!("{glyph_selector}-{glyph:?}"))
                    .flex_none()
                    .child(Icon::new(glyph, glyph_size, color)),
            )
            .child(
                div()
                    .debug_selector(move || failure_selector.to_string())
                    .min_w_0()
                    .when(narrow, |text| text.w_full())
                    .when(!narrow, |text| text.flex_1())
                    .when(stacked, |text| text.whitespace_normal())
                    .when(!stacked, |text| text.truncate())
                    .child(sentence),
            );
        let frame = self
            .frame()
            .w(width)
            .when(narrow, |frame| frame.max_w(width))
            .px(inset)
            .gap(gap);
        if stacked {
            frame
                .flex_col()
                .items_end()
                .py(appearance.spacing(6.0))
                .child(message.w_full())
                .child(actions)
        } else {
            frame.child(message).child(actions)
        }
    }

    fn render_done(self, window: &Window) -> Frame {
        let appearance = self.appearance.clone();
        let intent = StatusIntent::Success;
        let color = gpui_color(intent.color(&appearance.floating_control_colors));
        let glyph_size = appearance.icons.metrics(IconRole::Status).glyph_size;
        let gap = appearance.spacing(8.0);
        let inset = appearance.spacing(10.0);
        let width = inset * 2.0
            + glyph_size
            + gap
            + self.measure(TextRole::Body, UPLOADED, window)
            + self.shell.hairline() * 2.0;
        let done_selector = self.part("done");
        self.frame()
            .w(width.min(self.max_width))
            .px(inset)
            .gap(gap)
            .child(
                div()
                    .debug_selector(move || done_selector.to_string())
                    .flex_none()
                    .child(Icon::new(IconName::Check, glyph_size, color)),
            )
            .child(div().min_w_0().truncate().child(UPLOADED))
    }

    /// The shared Notice frame: placement, accessible group, live status, and one row.
    fn frame(&self) -> Frame {
        let appearance = &self.appearance;
        let announcement = SharedString::from(announcement(&self.view));
        div()
            .id(self.selector.clone())
            .debug_selector({
                let selector = self.selector.clone();
                move || selector.to_string()
            })
            .role(accesskit::Role::Group)
            .aria_label(GROUP_LABEL)
            .a11y_synthetic_children(move |builder| {
                let mut node = accesskit::Node::new(accesskit::Role::Status);
                node.set_label(announcement.as_ref());
                node.set_value(announcement.as_ref());
                node.set_live(accesskit::Live::Polite);
                if let Some(bounds) = builder.parent_node().bounds() {
                    node.set_bounds(bounds);
                }
                builder.push_child(builder.synthetic_node_id("status"), node);
            })
            .absolute()
            .right(appearance.spacing(8.0))
            .bottom(appearance.spacing(8.0))
            .max_w(self.max_width)
            .min_h(appearance.spacing(32.0))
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
            UploadState::Preparing | UploadState::Running => self.render_progress(window),
            UploadState::Failed(failure) => self.render_failure(failure, window),
            UploadState::Done => self.render_done(window),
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
    fn preparing_is_announced_as_preparing_and_running_as_uploading() {
        let view = |state, items, name: Option<&str>| UploadView {
            items,
            done_items: 0,
            name: name.map(str::to_owned),
            bytes_done: 0,
            bytes_total: 10,
            bytes_per_second: 0,
            state,
        };
        for (state, items, name, expected) in [
            (
                UploadState::Preparing,
                3,
                None,
                "Preparing 3 items for upload",
            ),
            (
                UploadState::Preparing,
                1,
                None,
                "Preparing 1 item for upload",
            ),
            (
                UploadState::Preparing,
                1,
                Some("hero.png"),
                "Preparing \u{201c}hero.png\u{201d} for upload",
            ),
            (UploadState::Running, 3, None, "Uploading 3 items"),
            (UploadState::Done, 3, None, "Uploaded"),
        ] {
            assert_eq!(announcement(&view(state, items, name)), expected);
        }
    }

    #[test]
    fn a_narrower_pane_narrows_the_insets_then_drops_the_percentage_then_stacks_cancel() {
        // A row is 50 wide without its insets, label and detail; the detail is 20.
        let row = |inset: f32| inset * 2.0 + 50.0;
        let (regular, narrow, detail) = (10.0, 2.0, 20.0);
        for (budget, expected) in [
            (90.0, (false, true, false)),
            (89.0, (true, true, false)),
            (74.0, (true, true, false)),
            (73.0, (true, false, false)),
            (54.0, (true, false, false)),
            (53.0, (true, false, true)),
        ] {
            let fit = narrowing(budget, regular, narrow, row, detail);
            assert_eq!((fit.narrow, fit.detail, fit.stacked), expected, "{budget}");
        }
    }

    #[test]
    fn a_narrow_pane_drops_the_rate_then_the_size() {
        let (label, gap, percent, size, rate) = (100.0, 6.0, 30.0, 120.0, 70.0);
        let full = label + gap + percent + gap + size + gap + rate;
        let without_rate = full - gap - rate;
        for (budget, expected) in [
            (full, (true, true)),
            (full - 1.0, (true, false)),
            (without_rate, (true, false)),
            (without_rate - 1.0, (false, false)),
            (0.0, (false, false)),
        ] {
            let details = fitting_details(budget, label, gap, percent, size, Some(rate));
            assert_eq!((details.size, details.rate), expected, "{budget}");
        }
        assert_eq!(
            fitting_details(full, label, gap, percent, size, None),
            Details {
                size: true,
                rate: false
            }
        );
    }
}
