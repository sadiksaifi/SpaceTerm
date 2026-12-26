//! macOS adapter for the Setup Guide: System Settings' window from the window server's list, the
//! dragged bundle's icon from AppKit, and the Liquid Glass material behind the guide.

use std::ffi::c_void;
use std::path::Path;
use std::sync::Arc;

use gpui::{Bounds, DisplayId, ImageFormat, Pixels, Rgba, point, px, size};
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::AnyObject;
use objc2::{AnyThread as _, MainThreadMarker, MainThreadOnly as _};
use objc2_app_kit::{
    NSAttributedStringNSStringDrawing as _, NSAutoresizingMaskOptions, NSBezierPath,
    NSBitmapImageFileType, NSBitmapImageRep, NSColor, NSDeviceRGBColorSpace, NSFont,
    NSFontAttributeName, NSFontWeight, NSFontWeightBold, NSFontWeightMedium, NSFontWeightRegular,
    NSFontWeightSemibold, NSForegroundColorAttributeName, NSGlassEffectView,
    NSGlassEffectViewStyle, NSGraphicsContext, NSImage, NSLineBreakMode, NSMutableParagraphStyle,
    NSPanel, NSParagraphStyleAttributeName, NSRunningApplication, NSView, NSWindowOrderingMode,
    NSWorkspace,
};
use objc2_foundation::{
    NSArray, NSAttributedString, NSDictionary, NSNumber, NSPoint, NSRect, NSSize, NSString,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

use super::setup_guide_host::{
    ApplicationBundle, ApplicationRowImage, SetupGuideHost, SystemSettingsFrames,
    SystemSettingsWindow,
};

const SYSTEM_SETTINGS_BUNDLE_IDENTIFIER: &str = "com.apple.systempreferences";
/// The system process that asks about recording the screen. Its message can stay open behind
/// System Settings while the person follows the guide.
const PERMISSION_MESSAGE_BUNDLE_IDENTIFIER: &str =
    "com.apple.accessibility.universalAccessAuthWarn";
/// The width of System Settings' sidebar. The content column beside it holds the privacy list.
const SIDEBAR_WIDTH: f32 = 232.0;
/// The icon's pixel size, enough for the guide's largest presentation on a Retina display.
const ICON_PIXELS: isize = 128;
/// Windows smaller than this are utility surfaces, such as the window server's own overlays, that
/// never cover an application.
const MINIMUM_WINDOW_SIDE: f64 = 40.0;

const ON_SCREEN_ONLY: u32 = 1 << 0;
const EXCLUDE_DESKTOP_ELEMENTS: u32 = 1 << 4;
const NULL_WINDOW: u32 = 0;
const MAXIMUM_DISPLAYS: u32 = 16;

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGWindowListCopyWindowInfo(option: u32, relative_to_window: u32) -> *mut c_void;
    fn CGGetActiveDisplayList(max_displays: u32, displays: *mut u32, count: *mut u32) -> i32;
    fn CGDisplayBounds(display: u32) -> NSRect;
}

pub(crate) struct MacosSetupGuideHost;

impl SetupGuideHost for MacosSetupGuideHost {
    fn locate_system_settings(&self) -> SystemSettingsWindow {
        autoreleasepool(|_| {
            let owners = running_processes(SYSTEM_SETTINGS_BUNDLE_IDENTIFIER);
            if owners.is_empty() {
                return SystemSettingsWindow::Closed;
            }
            if spaceterm_core::permissions::has_protection_override() {
                return locate_beside(&owners);
            }
            let Some(frame) = frontmost_window(&on_screen_windows(), &owners) else {
                return SystemSettingsWindow::Covered;
            };
            match display_relative(frame, &active_displays()) {
                Some((display, window)) => SystemSettingsWindow::Frontmost {
                    display,
                    content: content_column(window),
                },
                None => SystemSettingsWindow::Covered,
            }
        })
    }

    fn shows_permission_message(&self) -> bool {
        autoreleasepool(|_| {
            let messages = running_processes(PERMISSION_MESSAGE_BUNDLE_IDENTIFIER);
            !messages.is_empty()
                && shows_message(
                    &on_screen_windows(),
                    &messages,
                    &running_processes(SYSTEM_SETTINGS_BUNDLE_IDENTIFIER),
                )
        })
    }

    fn application_bundle(&self, path: &Path) -> Option<ApplicationBundle> {
        autoreleasepool(|_| {
            if !path.extension().is_some_and(|extension| extension == "app") || !path.is_dir() {
                return None;
            }
            let icon = application_icon(path)?;
            let png = icon_png(&icon)?;
            Some(ApplicationBundle {
                path: path.to_owned(),
                icon: Arc::new(gpui::Image::from_bytes(ImageFormat::Png, png)),
            })
        })
    }

    fn configure_window(&self, window: &gpui::Window, corner_radius: Pixels) -> bool {
        let Some(mtm) = MainThreadMarker::new() else {
            return false;
        };
        let Ok(handle) = HasWindowHandle::window_handle(window) else {
            return false;
        };
        let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
            return false;
        };
        // SAFETY: GPUI owns this live NSView for the synchronous call.
        let rendering_view = unsafe { &*handle.ns_view.as_ptr().cast::<NSView>() };
        let Some(native_window) = rendering_view.window() else {
            return false;
        };
        let Ok(panel) = native_window.downcast::<NSPanel>() else {
            return false;
        };
        // Nonactivating GPUI panels can still take keyboard focus when clicked. The guide has
        // no native text input, so clicking or starting a drag must leave focus with System Settings.
        panel.setBecomesKeyOnlyIfNeeded(true);
        let Some(content_view) = panel.contentView() else {
            return false;
        };
        // An ordinary, unmodified glass view below GPUI's rendering view, which paints the guide
        // over it with zero opacity wherever the guide draws nothing.
        let glass =
            NSGlassEffectView::initWithFrame(NSGlassEffectView::alloc(mtm), content_view.bounds());
        glass.setStyle(NSGlassEffectViewStyle::Regular);
        glass.setCornerRadius(f64::from(corner_radius.as_f32()));
        glass.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        content_view.addSubview_positioned_relativeTo(&glass, NSWindowOrderingMode::Below, None);
        true
    }

    fn draw_application_row(
        &self,
        bundle: &Path,
        row: &ApplicationRowImage,
    ) -> Option<Arc<gpui::Image>> {
        autoreleasepool(|_| {
            let icon = application_icon(bundle)?;
            let png = row_png(row, &icon)?;
            Some(Arc::new(gpui::Image::from_bytes(ImageFormat::Png, png)))
        })
    }
}

fn application_icon(path: &Path) -> Option<Retained<NSImage>> {
    let path = NSString::from_str(path.to_str()?);
    Some(NSWorkspace::sharedWorkspace().iconForFile(&path))
}

/// Whether a message of `messages` shows with no window of `settings` over it. A person can't
/// answer one that opened behind System Settings.
fn shows_message(windows: &[ListedWindow], messages: &[i32], settings: &[i32]) -> bool {
    windows
        .iter()
        .enumerate()
        .filter(|(_, window)| {
            messages.contains(&window.owner)
                && window.alpha > 0.0
                && window.frame.size.width >= MINIMUM_WINDOW_SIDE
                && window.frame.size.height >= MINIMUM_WINDOW_SIDE
        })
        .any(|(index, message)| {
            !windows[..index].iter().any(|above| {
                settings.contains(&above.owner)
                    && above.alpha > 0.0
                    && overlap(above.frame, message.frame) > 0.0
            })
        })
}

/// System Settings' frames from macOS 27.3. The system's own permission message never counts as
/// covering System Settings, because it can stay open after the person answered it there.
fn locate_beside(owners: &[i32]) -> SystemSettingsWindow {
    let messages = running_processes(PERMISSION_MESSAGE_BUNDLE_IDENTIFIER);
    let mut windows = on_screen_windows();
    windows.retain(|window| !messages.contains(&window.owner));
    let displays = active_displays();
    let located = frontmost_window(&windows, owners)
        .and_then(|frame| Some((frame, display_relative(frame, &displays)?)));
    let Some((frame, (display, window))) = located else {
        return SystemSettingsWindow::Covered;
    };
    let panel = panel_frame(&windows, owners, frame);
    let offset = window.origin - point(px(frame.origin.x as f32), px(frame.origin.y as f32));
    SystemSettingsWindow::FrontmostBeside {
        display,
        frames: SystemSettingsFrames {
            window,
            content: content_column(window),
            panel: panel.map(|panel| panel + offset),
        },
    }
}

/// The frame of the panels of `owners` that touch `frame` and reach past it. A file panel lies on
/// layer 8, and menus, which come and go, on layer 101.
fn panel_frame(windows: &[ListedWindow], owners: &[i32], frame: NSRect) -> Option<Bounds<Pixels>> {
    windows
        .iter()
        .filter(|window| {
            let touching = overlap(window.frame, frame);
            (0..20).contains(&window.layer)
                && window.alpha > 0.0
                && owners.contains(&window.owner)
                && touching > 0.0
                && touching < area(window.frame)
        })
        .map(|window| {
            let frame = window.frame;
            Bounds::new(
                point(px(frame.origin.x as f32), px(frame.origin.y as f32)),
                size(px(frame.size.width as f32), px(frame.size.height as f32)),
            )
        })
        .reduce(|panel, window| panel.union(&window))
}

fn running_processes(bundle_identifier: &str) -> Vec<i32> {
    let identifier = NSString::from_str(bundle_identifier);
    NSRunningApplication::runningApplicationsWithBundleIdentifier(&identifier)
        .iter()
        .map(|application| application.processIdentifier())
        .filter(|process| *process > 0)
        .collect()
}

/// One on-screen window as the window server lists it, front to back.
#[derive(Clone, Copy, Debug, PartialEq)]
struct ListedWindow {
    owner: i32,
    layer: i64,
    alpha: f64,
    /// The frame in global coordinates, with the origin at the primary display's top-left corner.
    frame: NSRect,
}

fn on_screen_windows() -> Vec<ListedWindow> {
    // SAFETY: The call takes plain options and returns a +1 CFArray of CFDictionary, or null. Both
    // are toll-free bridged to their Foundation counterparts, so `Retained` takes that reference.
    let list = unsafe {
        CGWindowListCopyWindowInfo(ON_SCREEN_ONLY | EXCLUDE_DESKTOP_ELEMENTS, NULL_WINDOW)
    };
    // SAFETY: See above; a null result yields `None`.
    let Some(list) =
        (unsafe { Retained::from_raw(list.cast::<NSArray<NSDictionary<NSString, AnyObject>>>()) })
    else {
        return Vec::new();
    };
    list.iter()
        .filter_map(|window| {
            let number = |key: &str| {
                window
                    .objectForKey(&NSString::from_str(key))
                    .and_then(|value| value.downcast::<NSNumber>().ok())
            };
            let bounds = window
                .objectForKey(&NSString::from_str("kCGWindowBounds"))
                .and_then(|value| value.downcast::<NSDictionary>().ok())?;
            let coordinate = |key: &str| {
                bounds
                    .objectForKey(&NSString::from_str(key))
                    .and_then(|value| value.downcast::<NSNumber>().ok())
                    .map(|value| value.doubleValue())
            };
            Some(ListedWindow {
                owner: number("kCGWindowOwnerPID")?.intValue(),
                layer: number("kCGWindowLayer")?.longLongValue(),
                alpha: number("kCGWindowAlpha").map_or(1.0, |alpha| alpha.doubleValue()),
                frame: NSRect::new(
                    NSPoint::new(coordinate("X")?, coordinate("Y")?),
                    NSSize::new(coordinate("Width")?, coordinate("Height")?),
                ),
            })
        })
        .collect()
}

/// System Settings' largest application-layer window, when the frontmost application-layer window
/// belongs to System Settings.
fn frontmost_window(windows: &[ListedWindow], owners: &[i32]) -> Option<NSRect> {
    let mut application_windows = windows.iter().filter(|window| {
        window.layer == 0
            && window.alpha > 0.0
            && window.frame.size.width >= MINIMUM_WINDOW_SIDE
            && window.frame.size.height >= MINIMUM_WINDOW_SIDE
    });
    let front = application_windows.next()?;
    if !owners.contains(&front.owner) {
        return None;
    }
    std::iter::once(front)
        .chain(application_windows)
        .filter(|window| owners.contains(&window.owner))
        .map(|window| window.frame)
        .max_by(|first, second| area(*first).total_cmp(&area(*second)))
}

fn active_displays() -> Vec<(u32, NSRect)> {
    let mut displays = [0_u32; MAXIMUM_DISPLAYS as usize];
    let mut count = 0_u32;
    // SAFETY: The buffer holds `MAXIMUM_DISPLAYS` entries and `count` receives how many were set.
    let status =
        unsafe { CGGetActiveDisplayList(MAXIMUM_DISPLAYS, displays.as_mut_ptr(), &mut count) };
    if status != 0 {
        return Vec::new();
    }
    displays[..count.min(MAXIMUM_DISPLAYS) as usize]
        .iter()
        // SAFETY: Each identifier came from the active display list.
        .map(|display| (*display, unsafe { CGDisplayBounds(*display) }))
        .collect()
}

/// The display showing most of `frame`, and `frame` relative to that display's top-left corner.
fn display_relative(
    frame: NSRect,
    displays: &[(u32, NSRect)],
) -> Option<(DisplayId, Bounds<Pixels>)> {
    let (display, display_frame) = displays
        .iter()
        .map(|(display, bounds)| (*display, *bounds, overlap(frame, *bounds)))
        .filter(|(_, _, overlap)| *overlap > 0.0)
        .max_by(|first, second| first.2.total_cmp(&second.2))
        .map(|(display, bounds, _)| (display, bounds))?;
    Some((
        DisplayId::new(u64::from(display)),
        Bounds::new(
            point(
                px((frame.origin.x - display_frame.origin.x) as f32),
                px((frame.origin.y - display_frame.origin.y) as f32),
            ),
            size(px(frame.size.width as f32), px(frame.size.height as f32)),
        ),
    ))
}

/// The part of System Settings' window beside its sidebar. A narrow window keeps at least two
/// thirds of its width for the column.
fn content_column(window: Bounds<Pixels>) -> Bounds<Pixels> {
    let sidebar = px(SIDEBAR_WIDTH.min(window.size.width.as_f32() / 3.0));
    Bounds::new(
        point(window.left() + sidebar, window.top()),
        size(window.size.width - sidebar, window.size.height),
    )
}

fn area(frame: NSRect) -> f64 {
    frame.size.width * frame.size.height
}

fn overlap(first: NSRect, second: NSRect) -> f64 {
    let width = (first.origin.x + first.size.width).min(second.origin.x + second.size.width)
        - first.origin.x.max(second.origin.x);
    let height = (first.origin.y + first.size.height).min(second.origin.y + second.size.height)
        - first.origin.y.max(second.origin.y);
    width.max(0.0) * height.max(0.0)
}

/// Draws the icon into a fixed-size bitmap and encodes it as PNG.
fn icon_png(icon: &NSImage) -> Option<Vec<u8>> {
    draw_png(ICON_PIXELS, ICON_PIXELS, || {
        icon.drawInRect(NSRect::new(
            NSPoint::new(0.0, 0.0),
            NSSize::new(ICON_PIXELS as f64, ICON_PIXELS as f64),
        ));
    })
}

/// Draws the row at its device pixel size: a rounded surface with a hairline edge, the icon, and
/// the name centered on the row's middle and truncated at its end.
fn row_png(row: &ApplicationRowImage, icon: &NSImage) -> Option<Vec<u8>> {
    let scale = f64::from(row.scale);
    let points = |value: Pixels| f64::from(value.as_f32()) * scale;
    let width = points(row.size.width);
    let height = points(row.size.height);
    let icon_size = points(row.icon_size);
    let name_left = points(row.padding) + icon_size + points(row.gap);
    let font = NSFont::systemFontOfSize_weight(points(row.font_size), font_weight(row.font_weight));
    let paragraph = NSMutableParagraphStyle::new();
    paragraph.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
    let color = ns_color(row.name_color);
    // SAFETY: Each attribute key names the type of the value stored beside it.
    let attributes = unsafe {
        NSDictionary::<NSString, AnyObject>::from_slices(
            &[
                NSFontAttributeName,
                NSForegroundColorAttributeName,
                NSParagraphStyleAttributeName,
            ],
            &[font.as_ref(), color.as_ref(), paragraph.as_ref()],
        )
    };
    // SAFETY: The attributes hold only the font, color, and paragraph style keys.
    let name = unsafe {
        NSAttributedString::initWithString_attributes(
            NSAttributedString::alloc(),
            &NSString::from_str(&row.name),
            Some(&attributes),
        )
    };
    let name_height = name.size().height;
    draw_png(width.ceil() as isize, height.ceil() as isize, || {
        // Half a pixel in, so the hairline edge lands on whole pixels.
        let surface = NSBezierPath::bezierPathWithRoundedRect_xRadius_yRadius(
            NSRect::new(
                NSPoint::new(0.5, 0.5),
                NSSize::new(width - 1.0, height - 1.0),
            ),
            points(row.corner_radius),
            points(row.corner_radius),
        );
        ns_color(row.fill).setFill();
        surface.fill();
        ns_color(row.border).setStroke();
        surface.setLineWidth(1.0);
        surface.stroke();
        icon.drawInRect(NSRect::new(
            NSPoint::new(points(row.padding), (height - icon_size) / 2.0),
            NSSize::new(icon_size, icon_size),
        ));
        name.drawInRect(NSRect::new(
            NSPoint::new(name_left, (height - name_height) / 2.0),
            NSSize::new(
                (width - name_left - points(row.padding)).max(0.0),
                name_height,
            ),
        ));
    })
}

/// Runs `draw` into a new RGBA bitmap of the given pixel size and encodes the bitmap as PNG.
fn draw_png(width: isize, height: isize, draw: impl FnOnce()) -> Option<Vec<u8>> {
    if width <= 0 || height <= 0 {
        return None;
    }
    // SAFETY: Null planes ask AppKit to allocate the bitmap, and every size argument describes the
    // same 8-bit RGBA layout.
    let bitmap = unsafe {
        NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(
            NSBitmapImageRep::alloc(),
            std::ptr::null_mut(),
            width,
            height,
            8,
            4,
            true,
            false,
            NSDeviceRGBColorSpace,
            0,
            0,
        )
    }?;
    let context = NSGraphicsContext::graphicsContextWithBitmapImageRep(&bitmap)?;
    NSGraphicsContext::saveGraphicsState_class();
    NSGraphicsContext::setCurrentContext(Some(&context));
    draw();
    context.flushGraphics();
    NSGraphicsContext::restoreGraphicsState_class();
    // SAFETY: An empty property dictionary asks for the default PNG encoding.
    let png = unsafe {
        bitmap.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new())
    }?;
    Some(png.to_vec())
}

fn ns_color(color: Rgba) -> Retained<NSColor> {
    NSColor::colorWithSRGBRed_green_blue_alpha(
        f64::from(color.r),
        f64::from(color.g),
        f64::from(color.b),
        f64::from(color.a),
    )
}

/// The system font weight nearest a weight from 100 to 900.
fn font_weight(weight: f32) -> NSFontWeight {
    // SAFETY: The weight constants are immutable values AppKit exports.
    unsafe {
        match weight {
            weight if weight >= 700.0 => NSFontWeightBold,
            weight if weight >= 600.0 => NSFontWeightSemibold,
            weight if weight >= 500.0 => NSFontWeightMedium,
            _ => NSFontWeightRegular,
        }
    }
}

#[cfg(test)]
pub(in crate::platform) mod tests {
    use super::*;

    #[cfg(all(test, feature = "native-tests"))]
    pub(in crate::platform) fn guide_mouse_click_preserves_keyboard_focus() {
        use gpui::{
            AppContext as _, VisualTestAppContext, WindowBounds, WindowKind, WindowOptions,
        };
        use objc2_app_kit::{
            NSBackingStoreType, NSEvent, NSEventModifierFlags, NSEventType, NSPanel,
            NSWindowStyleMask,
        };

        let mtm = MainThreadMarker::new().expect("native fixture runs on the main thread");
        let mut cx = VisualTestAppContext::new(gpui_platform::current_platform(false));
        let opening = cx.update(|cx| {
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(-10000.0), px(-10000.0)),
                        size(px(400.0), px(114.0)),
                    ))),
                    titlebar: None,
                    focus: false,
                    show: true,
                    kind: WindowKind::PopUp,
                    ..WindowOptions::default()
                },
                |window, cx| {
                    MacosSetupGuideHost.configure_window(window, px(16.0));
                    cx.new(|_| gpui::EmptyView)
                },
            )
        });
        cx.run_until_parked();
        let guide = futures_lite::future::block_on(opening).expect("native guide opens");
        let panel = guide
            .update(&mut cx, |_, window, _| {
                let handle = window.window_handle().expect("native window handle");
                let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
                    panic!("AppKit window");
                };
                // SAFETY: GPUI owns the live rendering view throughout this fixture.
                let view = unsafe { &*handle.ns_view.as_ptr().cast::<NSView>() };
                view.window().expect("guide's native window")
            })
            .expect("guide is open");
        let input_window = NSPanel::initWithContentRect_styleMask_backing_defer(
            NSPanel::alloc(mtm),
            NSRect::new(NSPoint::new(-10000.0, -10000.0), NSSize::new(400.0, 300.0)),
            NSWindowStyleMask::Titled | NSWindowStyleMask::NonactivatingPanel,
            NSBackingStoreType::Buffered,
            false,
        );
        // SAFETY: The fixture retains the window until after closing it.
        unsafe { input_window.setReleasedWhenClosed(false) };
        input_window.orderFront(None);
        input_window.makeKeyWindow();
        assert!(input_window.isKeyWindow(), "input window starts with focus");

        for event_type in [NSEventType::LeftMouseDown, NSEventType::LeftMouseUp] {
            let event = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
                event_type,
                NSPoint::new(100.0, 40.0),
                NSEventModifierFlags::empty(),
                0.0,
                panel.windowNumber(),
                None,
                0,
                1,
                1.0,
            )
            .expect("native mouse event");
            panel.sendEvent(&event);
        }
        let input_kept_focus = input_window.isKeyWindow();
        let guide_took_focus = panel.isKeyWindow();
        guide
            .update(&mut cx, |_, window, _| window.remove_window())
            .expect("guide closes");
        // GPUI queues the native close on AppKit's dispatcher. Keep its App alive until that
        // callback finishes, before a later native fixture pumps the run loop.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
        while panel.isVisible() && std::time::Instant::now() < deadline {
            objc2_foundation::NSRunLoop::currentRunLoop().runUntilDate(
                &objc2_foundation::NSDate::dateWithTimeIntervalSinceNow(0.01),
            );
        }
        assert!(!panel.isVisible(), "the native guide finishes closing");
        input_window.close();
        cx.update(|cx| cx.quit());

        assert!(
            input_kept_focus && !guide_took_focus,
            "clicking the guide must preserve keyboard focus in the input window"
        );
    }

    fn window(owner: i32, layer: i64, x: f64, y: f64, width: f64, height: f64) -> ListedWindow {
        ListedWindow {
            owner,
            layer,
            alpha: 1.0,
            frame: NSRect::new(NSPoint::new(x, y), NSSize::new(width, height)),
        }
    }

    const SETTINGS: i32 = 40;
    const OTHER: i32 = 41;

    #[test]
    fn system_settings_counts_as_frontmost_only_above_other_application_windows() {
        let settings = window(SETTINGS, 0, 100.0, 80.0, 700.0, 600.0);
        let other = window(OTHER, 0, 0.0, 0.0, 900.0, 700.0);
        let menu_bar = window(OTHER, 24, 0.0, 0.0, 1440.0, 30.0);

        assert_eq!(
            frontmost_window(&[menu_bar, settings, other], &[SETTINGS]),
            Some(settings.frame)
        );
        assert_eq!(
            frontmost_window(&[menu_bar, other, settings], &[SETTINGS]),
            None
        );
        assert_eq!(frontmost_window(&[menu_bar], &[SETTINGS]), None);
    }

    #[test]
    fn the_largest_system_settings_window_is_the_list_beside_its_alerts() {
        let alert = window(SETTINGS, 0, 300.0, 200.0, 260.0, 180.0);
        let settings = window(SETTINGS, 0, 100.0, 80.0, 700.0, 600.0);

        assert_eq!(
            frontmost_window(&[alert, settings], &[SETTINGS]),
            Some(settings.frame)
        );
    }

    /// The file panel that adds apps is wider than the window, so the guide must know its frame.
    #[test]
    fn a_file_panel_is_found_among_menus_and_sheets() {
        let settings = window(SETTINGS, 0, 270.0, 154.0, 740.0, 624.0);
        let panel = window(SETTINGS, 8, 316.0, 142.0, 880.0, 448.0);
        let sheet = window(SETTINGS, 0, 400.0, 200.0, 480.0, 500.0);
        let menu = window(SETTINGS, 101, 900.0, 500.0, 300.0, 400.0);
        let other = window(OTHER, 0, 0.0, 0.0, 1500.0, 900.0);

        let found = panel_frame(
            &[menu, panel, sheet, settings, other],
            &[SETTINGS],
            settings.frame,
        );
        assert_eq!(
            found,
            Some(Bounds::new(
                point(px(316.0), px(142.0)),
                size(px(880.0), px(448.0))
            ))
        );
        assert_eq!(
            panel_frame(&[menu, sheet, settings, other], &[SETTINGS], settings.frame),
            None
        );
    }

    #[test]
    fn a_message_behind_system_settings_does_not_show() {
        const MESSAGE: i32 = 42;
        let settings = window(SETTINGS, 0, 270.0, 154.0, 740.0, 624.0);
        let message = window(MESSAGE, 0, 590.0, 200.0, 260.0, 300.0);
        let aside = window(MESSAGE, 0, 1100.0, 200.0, 260.0, 300.0);
        for (windows, shows) in [
            (vec![message, settings], true),
            (vec![settings, message], false),
            (vec![settings, aside], true),
            (vec![settings], false),
        ] {
            assert_eq!(shows_message(&windows, &[MESSAGE], &[SETTINGS]), shows);
        }
    }

    #[test]
    fn invisible_and_tiny_windows_never_cover_system_settings() {
        let settings = window(SETTINGS, 0, 100.0, 80.0, 700.0, 600.0);
        let mut invisible = window(OTHER, 0, 0.0, 0.0, 900.0, 700.0);
        invisible.alpha = 0.0;
        let tiny = window(OTHER, 0, 0.0, 0.0, 10.0, 10.0);

        for irrelevant in [
            invisible,
            tiny,
            window(OTHER, 0, 0.0, 0.0, 39.0, 100.0),
            window(OTHER, 0, 0.0, 0.0, 100.0, 39.0),
        ] {
            assert_eq!(
                frontmost_window(&[irrelevant, settings], &[SETTINGS]),
                Some(settings.frame)
            );
        }
        for (width, height) in [(40.0, 100.0), (100.0, 40.0), (40.0, 40.0)] {
            assert_eq!(
                frontmost_window(
                    &[window(OTHER, 0, 0.0, 0.0, width, height), settings],
                    &[SETTINGS]
                ),
                None
            );
        }
        assert_eq!(
            frontmost_window(&[invisible, tiny, settings], &[SETTINGS]),
            Some(settings.frame)
        );
    }

    #[test]
    fn the_content_column_lies_beside_the_sidebar() {
        let window = Bounds::new(point(px(300.0), px(100.0)), size(px(715.0), px(500.0)));
        let column = content_column(window);
        assert_eq!(column.left(), px(532.0));
        assert_eq!(column.right(), window.right());
        assert_eq!(
            (column.top(), column.bottom()),
            (window.top(), window.bottom())
        );

        let narrow = Bounds::new(point(px(0.0), px(0.0)), size(px(450.0), px(300.0)));
        assert_eq!(content_column(narrow).size.width, px(300.0));
    }

    #[test]
    fn a_frame_is_placed_on_the_display_showing_most_of_it() {
        let primary = (
            1,
            NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1440.0, 900.0)),
        );
        let right = (
            2,
            NSRect::new(NSPoint::new(1440.0, -100.0), NSSize::new(1920.0, 1080.0)),
        );
        let frame = NSRect::new(NSPoint::new(1300.0, 50.0), NSSize::new(700.0, 600.0));

        assert_eq!(
            display_relative(frame, &[primary, right]),
            Some((
                DisplayId::new(2),
                Bounds::new(point(px(-140.0), px(150.0)), size(px(700.0), px(600.0)))
            ))
        );
        assert_eq!(
            display_relative(
                NSRect::new(NSPoint::new(5000.0, 0.0), NSSize::new(10.0, 10.0)),
                &[primary]
            ),
            None
        );
    }
}
