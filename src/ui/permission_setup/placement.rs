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
/// The height at the bottom of a file panel that holds its Cancel and Add buttons.
const PANEL_BUTTONS: Pixels = px(60.0);

/// Places the guide beside System Settings and its open file panel, on the right when it fits and
/// else on the left, with its top at the window's. When neither side has room, the guide stands
/// beside the window alone and ends above the panel's buttons. A window without room of its own
/// has the guide over its sidebar, which no step needs.
pub(super) fn place_beside(
    frames: SystemSettingsFrames,
    visible: Bounds<Pixels>,
    height: Pixels,
) -> Bounds<Pixels> {
    let beside = |covered: Bounds<Pixels>| {
        let right = covered.right() + BESIDE_GAP;
        let left = covered.left() - BESIDE_GAP - BESIDE_WIDTH;
        if right + BESIDE_WIDTH <= visible.right() {
            Some(right)
        } else {
            (left >= visible.left()).then_some(left)
        }
    };
    let SystemSettingsFrames {
        window,
        content,
        panel,
    } = frames;
    let clear = beside(panel.map_or(window, |panel| window.union(&panel)));
    let left = clear
        .or_else(|| beside(window))
        .unwrap_or_else(|| (content.left() - BESIDE_WIDTH).max(visible.left()));
    let top = match panel {
        Some(panel) if clear.is_none() => window.top().min(panel.bottom() - PANEL_BUTTONS - height),
        _ => window.top(),
    };
    let top = top.min(visible.bottom() - height).max(visible.top());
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

    /// System Settings at `left`, with the file panel that adds apps when it is open.
    fn frames(left: f32, panel: bool) -> SystemSettingsFrames {
        SystemSettingsFrames {
            window: bounds(point(px(left), px(154.0)), size(px(740.0), px(624.0))),
            content: bounds(
                point(px(left + 232.0), px(154.0)),
                size(px(508.0), px(624.0)),
            ),
            panel: panel.then(|| {
                bounds(
                    point(px(left - 70.0), px(142.0)),
                    size(px(880.0), px(448.0)),
                )
            }),
        }
    }

    #[test]
    fn the_guide_stands_beside_system_settings_on_the_side_with_room() {
        for (display, left, panel, height, expected) in [
            (1440.0, 270.0, false, 400.0, (1022.0, 154.0)),
            (1440.0, 700.0, false, 400.0, (388.0, 154.0)),
            // The guide clears the panel where a side has room for both.
            (1440.0, 318.0, true, 400.0, (1140.0, 154.0)),
            (1440.0, 400.0, true, 400.0, (18.0, 154.0)),
            // No side has room beside the panel, so the guide ends 60 points above its bottom.
            (1440.0, 350.0, true, 400.0, (1102.0, 130.0)),
            (1440.0, 350.0, true, 300.0, (1102.0, 154.0)),
            (1440.0, 350.0, true, 600.0, (1102.0, 25.0)),
            // The window alone leaves no room either, so the guide covers the sidebar.
            (1000.0, 100.0, false, 400.0, (32.0, 154.0)),
            // A tall guide stays visible.
            (1440.0, 270.0, false, 850.0, (1022.0, 95.0)),
        ] {
            let visible = bounds(point(px(0.0), px(25.0)), size(px(display), px(920.0)));
            let placed = place_beside(frames(left, panel), visible, px(height));
            let (x, y) = expected;
            assert_eq!(
                placed.origin,
                point(px(x), px(y)),
                "{left} {panel} {height}"
            );
            assert_eq!(placed.size, size(px(300.0), px(height)));
        }
    }
}
