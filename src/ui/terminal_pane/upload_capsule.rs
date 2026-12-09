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

/// The capsule's accessible group name.
const GROUP_LABEL: &str = "Upload";
const PROGRESS_LABEL: &str = "Upload progress";
const CANCEL: &str = "Cancel";
const TRY_AGAIN: &str = "Try Again";
/// What assistive technology hears once uploads it heard start succeed. Nothing shows it.
const FINISHED: &str = "Upload finished";
/// The side inset, in points, of a capsule in a Pane too narrow for the regular one. The
/// actions' own padding still keeps their labels clear of the edge.
const NARROW_INSET: f32 = 2.0;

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
    /// The narrow side insets instead of the regular ones.
    narrow: bool,
    /// "Uploading 2.5 GB" still shows.
    label: bool,
    /// The percentage still shows.
    percent: bool,
    /// Cancel moves under the ring.
    stacked: bool,
}

/// The widest layout of a running capsule that fits `budget`: everything with regular insets,
/// then without the label, then with narrow insets, then without the percentage, and last with
/// Cancel under the ring. `row` is the width of a row with the given side inset and no label or
/// percentage, `gap` separates the label from the percentage, and `percent` is `None` while no
/// percentage shows.
fn narrowing(
    budget: f32,
    regular: f32,
    narrow: f32,
    row: impl Fn(f32) -> f32,
    label: f32,
    gap: f32,
    percent: Option<f32>,
) -> Narrowing {
    let shows_percent = percent.is_some();
    let percent = percent.unwrap_or_default();
    [
        (false, true, shows_percent),
        (false, false, shows_percent),
        (true, false, shows_percent),
        (true, false, false),
    ]
    .into_iter()
    .map(|(narrowed, label, percent)| Narrowing {
        narrow: narrowed,
        label,
        percent,
        stacked: false,
    })
    .find(|layout| {
        let inset = if layout.narrow { narrow } else { regular };
        let content = match (layout.label, layout.percent) {
            (true, true) => label + gap + percent,
            (true, false) => label,
            (false, true) => percent,
            (false, false) => 0.0,
        };
        row(inset) + content <= budget
    })
    .unwrap_or(Narrowing {
        narrow: true,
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
        let ring_width = appearance.icons.metrics(IconRole::Status).glyph_size;
        let cancel_width = self.button_width(CANCEL, window);
        let hairlines = self.shell.hairline() * 2.0;
        // While the files are hashed no percentage shows and the ring spins.
        let percent = (!hashing).then(|| format!("{}%", self.view.percent()));
        let percent_width = percent
            .as_deref()
            .map(|percent| self.measure(TextRole::Secondary, percent, window));
        let chrome =
            |inset: Pixels| inset * 2.0 + ring_width + gap * 3.0 + cancel_width + hairlines;
        let fit = narrowing(
            f32::from(self.max_width),
            f32::from(appearance.spacing(10.0)),
            f32::from(appearance.spacing(NARROW_INSET)),
            |inset| f32::from(chrome(px(inset))),
            f32::from(label_width),
            f32::from(detail_gap),
            percent_width.map(f32::from),
        );
        let inset = appearance.spacing(if fit.narrow { NARROW_INSET } else { 10.0 });
        let mut content = px(0.0);
        if fit.label {
            content += label_width;
        }
        if let Some(width) = percent_width.filter(|_| fit.percent) {
            content += width + if fit.label { detail_gap } else { px(0.0) };
        }
        let width = if fit.stacked {
            self.max_width
        } else {
            (chrome(inset) + content).min(self.max_width)
        };
        let on_cancel = self.on_cancel.clone();
        let label_selector = self.part("label");
        let percent_selector = self.part("percent");
        let cancel = self.part("cancel");
        let status = div()
            .min_w_0()
            .flex_1()
            .flex()
            .items_baseline()
            .gap(detail_gap)
            .when(fit.label, |status| {
                status.child(
                    div()
                        .debug_selector(move || label_selector.to_string())
                        .min_w_0()
                        .truncate()
                        .child(label),
                )
            })
            .when_some(percent.filter(|_| fit.percent), |status, percent| {
                status.child(
                    div()
                        .debug_selector(move || percent_selector.to_string())
                        .flex_none()
                        .chrome_text(appearance.typography.style(TextRole::Secondary))
                        .text_color(gpui_color(colors.text_muted))
                        .child(percent),
                )
            });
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

    /// The shared Notice frame: placement, accessible group, live status, and one row.
    fn frame(&self) -> Frame {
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
    fn a_narrower_pane_drops_the_size_then_narrows_the_insets_then_drops_the_percentage() {
        // A row is 50 wide without its insets, label and percentage; the label is 40, the
        // percentage 20, and 5 separates them.
        let row = |inset: f32| inset * 2.0 + 50.0;
        let (regular, narrow, label, gap, percent) = (10.0, 2.0, 40.0, 5.0, 20.0);
        for (budget, expected) in [
            (135.0, (false, true, true, false)),
            (134.0, (false, false, true, false)),
            (90.0, (false, false, true, false)),
            (89.0, (true, false, true, false)),
            (74.0, (true, false, true, false)),
            (73.0, (true, false, false, false)),
            (54.0, (true, false, false, false)),
            (53.0, (true, false, false, true)),
        ] {
            let fit = narrowing(budget, regular, narrow, row, label, gap, Some(percent));
            assert_eq!(
                (fit.narrow, fit.label, fit.percent, fit.stacked),
                expected,
                "{budget}"
            );
        }
        // While the files are hashed only the label can go.
        let fit = narrowing(110.0, regular, narrow, row, label, gap, None);
        assert_eq!((fit.label, fit.percent), (true, false));
        let fit = narrowing(109.0, regular, narrow, row, label, gap, None);
        assert_eq!((fit.label, fit.percent), (false, false));
    }
}
