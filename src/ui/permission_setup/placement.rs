//! Where the Setup Guide goes: docked on System Settings' content column, or beside its window from
//! macOS 27.3.
//! Every frame here is relative to the top-left corner of one display.

use gpui::{Bounds, Pixels, point, px, size};

use crate::platform::setup_guide_host::SystemSettingsFrames;

/// The space between the guide's sides and the content column's edges, which lines the guide up
/// with the privacy list's rows.
const SIDE_INSET: f32 = 20.0;
/// The space between the guide and the bottom of the column.
const BOTTOM_INSET: f32 = 12.0;
/// The guide's width limits. Past the widest, the instruction gains nothing; below the narrowest,
/// it truncates.
const MIN_WIDTH: f32 = 300.0;
const MAX_WIDTH: f32 = 560.0;

/// Places the guide inside the bottom of System Settings' content column, directly below the
/// privacy list, so "the list above" is where the guide points. The guide stays on the display's
/// visible area when the window extends past it.
pub(super) fn place_guide(
    content: Bounds<Pixels>,
    visible: Bounds<Pixels>,
    height: Pixels,
) -> Bounds<Pixels> {
    let width = (content.size.width - px(SIDE_INSET) * 2.0).clamp(px(MIN_WIDTH), px(MAX_WIDTH));
    let left = content.left() + (content.size.width - width) / 2.0;
    let top = content.bottom() - px(BOTTOM_INSET) - height;
    let clamp = |start: Pixels, length: Pixels, low: Pixels, high: Pixels| {
        // A guide longer than the visible area keeps its leading edge visible.
        start.min(high - length).max(low)
    };
    Bounds::new(
        point(
            clamp(left, width, visible.left(), visible.right()),
            clamp(top, height, visible.top(), visible.bottom()),
        ),
        size(width, height),
    )
}

/// The guide's width and its distance from System Settings when it stands beside the window.
pub(super) const BESIDE_WIDTH: Pixels = px(300.0);
const BESIDE_GAP: Pixels = px(12.0);

/// Places the guide beside everything System Settings covers, on the right when it fits and else on
/// the left, with its top at the window's. When neither side has room the guide covers the
/// sidebar, which no step needs.
pub(super) fn place_beside(
    frames: SystemSettingsFrames,
    visible: Bounds<Pixels>,
    height: Pixels,
) -> Bounds<Pixels> {
    let right = frames.covered.right() + BESIDE_GAP;
    let left = frames.covered.left() - BESIDE_GAP - BESIDE_WIDTH;
    let left = if right + BESIDE_WIDTH <= visible.right() {
        right
    } else if left >= visible.left() {
        left
    } else {
        (frames.content.left() - BESIDE_WIDTH).max(visible.left())
    };
    let top = frames
        .window
        .top()
        .min(visible.bottom() - height)
        .max(visible.top());
    Bounds::new(point(left, top), size(BESIDE_WIDTH, height))
}

#[cfg(test)]
mod tests {
    use gpui::bounds;

    use super::*;

    const HEIGHT: Pixels = px(92.0);

    fn visible() -> Bounds<Pixels> {
        bounds(point(px(0.0), px(25.0)), size(px(1512.0), px(920.0)))
    }

    #[test]
    fn the_guide_docks_inside_the_bottom_of_the_content_column() {
        let content = bounds(point(px(532.0), px(100.0)), size(px(483.0), px(500.0)));

        let placed = place_guide(content, visible(), HEIGHT);

        assert_eq!(placed.bottom(), px(600.0 - 12.0));
        assert_eq!(placed.left(), px(532.0 + 20.0));
        assert_eq!(placed.right(), px(1015.0 - 20.0));
    }

    #[test]
    fn a_wide_column_centers_the_guide() {
        let content = bounds(point(px(332.0), px(100.0)), size(px(1000.0), px(500.0)));

        let placed = place_guide(content, visible(), HEIGHT);

        assert_eq!(placed.size.width, px(MAX_WIDTH));
        assert_eq!(placed.left(), px(332.0 + (1000.0 - MAX_WIDTH) / 2.0));
    }

    #[test]
    fn a_column_past_the_display_keeps_the_guide_on_the_display() {
        let content = bounds(point(px(1332.0), px(600.0)), size(px(483.0), px(500.0)));

        let placed = place_guide(content, visible(), HEIGHT);

        assert_eq!(placed.right(), px(1512.0));
        assert_eq!(placed.bottom(), px(945.0));
    }

    /// System Settings at `left`, with a file panel reaching `overhang` past each side.
    fn frames(left: f32, overhang: f32) -> SystemSettingsFrames {
        let window = bounds(point(px(left), px(154.0)), size(px(740.0), px(624.0)));
        SystemSettingsFrames {
            window,
            content: bounds(
                point(px(left + 232.0), px(154.0)),
                size(px(508.0), px(624.0)),
            ),
            covered: bounds(
                point(px(left - overhang), px(142.0)),
                size(px(740.0 + overhang * 2.0), px(636.0)),
            ),
        }
    }

    #[test]
    fn the_guide_stands_beside_system_settings_on_the_side_with_room() {
        let height = px(400.0);
        for (left, overhang, expected) in [
            (270.0, 0.0, 1022.0),
            // The file panel reaches further, and its Add button stays free.
            (270.0, 100.0, 1122.0),
            (700.0, 0.0, 388.0),
            // Neither side has room, so the guide covers the sidebar.
            (400.0, 100.0, 332.0),
            (0.0, 500.0, 0.0),
        ] {
            let placed = place_beside(frames(left, overhang), visible(), height);
            assert_eq!(placed.left(), px(expected), "{left} {overhang}");
            assert_eq!(placed.top(), px(154.0));
            assert_eq!(placed.size, size(px(300.0), height));
        }
        let tall = place_beside(frames(270.0, 0.0), visible(), px(850.0));
        assert_eq!(tall.bottom(), visible().bottom(), "the guide stays visible");
    }
}
