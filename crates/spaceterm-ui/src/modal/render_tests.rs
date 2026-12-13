use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Duration,
};

use gpui::{
    Action, Bounds, Context, Entity, EntityInputHandler as _, KeyDownEvent, KeyUpEvent, Keystroke,
    Modifiers, MouseButton, MouseMoveEvent, Render, ScrollDelta, TestAppContext, TouchPhase,
    VisualTestContext, WindowBounds, WindowHandle, WindowOptions, point, rgba,
};

use super::*;
use crate::{
    Alert, AlertOutcome, AlertSuppression, ButtonMetrics, ButtonPaint, ButtonSizes, ButtonTheme,
    ButtonVariantStyle, ButtonVariants, ControlMotion, DeterminateProgress, Dialog,
    DialogCloseDecision, DialogInitialFocus, DialogOutcome, DialogPendingCompletion,
    MAX_PROGRESS_STATUS_CHARACTERS, Menu, MenuCloseReason, MenuEntry, MenuLifecycleEvent,
    MenuMetrics, MenuPaint, MenuSize, MenuSizes, MenuTheme, ModalAction, ModalActionIntent,
    ModalCloseReason, ModalDismissalError, ModalId, ModalLifecycleEvent, ModalTerminalOutcomeError,
    ModalUpdateError, ProgressCancelDecision, ProgressCancellation, ProgressCancellationCompletion,
    ProgressDialog, ProgressDialogOutcome, ProgressDialogUpdate, ProgressMetrics, ProgressPaint,
    ProgressSizes, ProgressState, ProgressTheme, TextInput, TextInputEscapeBehavior,
    TextInputKeybindingProfile, TextInputMetrics, TextInputPaint, TextInputReturnBehavior,
    TextInputTheme, TextInputVariants, TooltipLayer, install_modal_keybindings,
    install_modal_policy, install_modal_theme, install_text_input_keybindings,
};

#[gpui::test]
fn portable_modal_keybindings_install_without_a_platform_profile(cx: &mut TestAppContext) {
    cx.update(install_portable_modal_keybindings);

    for (key, action) in [
        ("tab", TraverseForward.name()),
        ("shift-tab", TraverseBackward.name()),
        ("enter", ActivateDefault.name()),
        ("escape", ActivateCancel.name()),
    ] {
        let keystroke = Keystroke::parse(key).expect("test key should parse");
        let installed = cx.update(|cx| {
            cx.all_bindings_for_input(&[keystroke])
                .iter()
                .any(|binding| binding.action().name() == action)
        });
        assert!(installed, "missing portable {key} binding for {action}");
    }

    let command_period = Keystroke::parse("cmd-.").expect("test key should parse");
    let has_platform_cancel = cx.update(|cx| {
        cx.all_bindings_for_input(&[command_period])
            .iter()
            .any(|binding| binding.action().name() == ActivatePlatformCancel.name())
    });
    assert!(!has_platform_cancel);
}

#[gpui::test]
fn linux_modal_keybinding_profile_preserves_portable_bindings_without_command_period(
    cx: &mut TestAppContext,
) {
    cx.update(install_portable_modal_keybindings);
    cx.update(|cx| install_modal_keybindings(cx, ModalKeybindingProfile::Linux));
    let command_period = Keystroke::parse("cmd-.").expect("test key should parse");

    let has_platform_cancel = cx.update(|cx| {
        cx.all_bindings_for_input(&[command_period])
            .iter()
            .any(|binding| binding.action().name() == ActivatePlatformCancel.name())
    });

    assert!(!has_platform_cancel);
    for (key, action) in [
        ("tab", TraverseForward.name()),
        ("shift-tab", TraverseBackward.name()),
        ("enter", ActivateDefault.name()),
        ("escape", ActivateCancel.name()),
    ] {
        let keystroke = Keystroke::parse(key).expect("test key should parse");
        let installed = cx.update(|cx| {
            cx.all_bindings_for_input(&[keystroke])
                .iter()
                .any(|binding| binding.action().name() == action)
        });
        assert!(installed, "missing portable {key} binding for {action}");
    }
}

#[gpui::test]
fn mac_os_modal_keybinding_profile_installs_command_period(cx: &mut TestAppContext) {
    cx.update(super::init);
    cx.update(|cx| install_modal_keybindings(cx, ModalKeybindingProfile::MacOs));
    let command_period = Keystroke::parse("cmd-.").expect("test key should parse");

    let has_platform_cancel = cx.update(|cx| {
        cx.all_bindings_for_input(&[command_period])
            .iter()
            .any(|binding| binding.action().name() == ActivatePlatformCancel.name())
    });

    assert!(has_platform_cancel);
}

fn test_button_theme() -> ButtonTheme {
    test_button_theme_scaled(1.0)
}

fn test_button_theme_scaled(factor: f32) -> ButtonTheme {
    test_button_theme_scaled_with_focus(factor, rgba(0x00aaffff))
}

fn test_button_theme_scaled_with_focus(factor: f32, focus_border: Rgba) -> ButtonTheme {
    let paint = ButtonPaint::new(rgba(0x303030ff), rgba(0xffffffff), rgba(0x606060ff));
    let style = ButtonVariantStyle::new(paint, paint, paint, paint);
    let metrics = ButtonMetrics::new(px(24.0 * factor))
        .horizontal_padding(px(8.0 * factor))
        .gap(px(6.0 * factor))
        .corner_radius(px(5.0 * factor))
        .font_size(px(12.0 * factor));
    ButtonTheme::new(
        ButtonVariants::new(style, style, style, style, style, style, style),
        ButtonSizes::new(metrics, metrics, metrics, metrics),
        focus_border,
    )
}

fn test_menu_theme() -> MenuTheme {
    let paint = MenuPaint::new(
        rgba(0xffffffff),
        rgba(0xb0b0b8ff),
        rgba(0x707078ff),
        rgba(0x404048ff),
        rgba(0xffffffff),
        rgba(0xff6677ff),
    );
    let metrics = MenuMetrics::new(px(180.0), px(26.0));
    MenuTheme::new(paint, MenuSizes::new(metrics, metrics, metrics))
}

#[test]
fn suppression_interaction_rejects_repeats_and_mismatched_releases() {
    let mut interaction = ModalSuppressionInteraction::default();

    assert!(interaction.space_down());
    assert!(!interaction.space_down());
    assert!(!interaction.pointer_down());
    assert!(!interaction.pointer_up(true));
    assert!(interaction.space_up());
    assert!(!interaction.space_up());
    assert!(interaction.pointer_down());
    assert!(!interaction.space_up());
    assert!(interaction.pointer_up(true));
    assert!(interaction.is_idle());
}

#[gpui::test]
fn alert_suppression_paints_with_the_floating_toggle_theme(cx: &mut TestAppContext) {
    let root_catalog = crate::catalog_tests::catalog(1);
    let root_background = root_catalog
        .toggle
        .paint(false, true, false, false)
        .background();
    let floating_label = rgba(0xaabbccff);
    let floating_paint = crate::TogglePaint::new(
        rgba(0x112233ff),
        rgba(0x445566ff),
        rgba(0x778899ff),
        floating_label,
    );
    let floating_values = crate::ToggleValuePaints::new(floating_paint, floating_paint);
    let floating_metrics = crate::ToggleMetrics::new(px(24.0), px(16.0), px(34.0), px(18.0));
    let floating_toggle = crate::ToggleTheme::new(
        crate::TogglePaints::new(
            floating_values,
            floating_values,
            floating_values,
            floating_values,
        ),
        crate::ToggleSizes::new(floating_metrics, floating_metrics),
        rgba(0xddeeffff),
    );
    let controls = crate::SurfaceControlThemes::new(
        root_catalog.button,
        floating_toggle,
        root_catalog.progress,
        root_catalog.segmented_control,
        root_catalog.search_field,
        root_catalog.text_input,
    );
    cx.update(|cx| {
        crate::catalog_tests::init_uniform_control_catalog(
            cx,
            root_catalog.floating(crate::FloatingSurfaceTheme::default(), controls),
        )
        .expect("distinct root and floating themes should install");
        install_modal_policy(cx, ModalDesktopPolicy::mac_os());
    });
    let (root, cx) = cx.add_window_view(|_, cx| AlertFixture {
        invoker: cx.focus_handle().tab_stop(true),
        underlay_activations: Rc::new(Cell::new(0)),
        outcome: Rc::new(RefCell::new(None)),
        presentation: None,
    });
    cx.update(|window, cx| {
        window.activate_window();
        root.update(cx, |root, cx| root.present(window, cx));
    });
    cx.run_until_parked();

    let indicator = cx
        .debug_bounds("modal-alert-suppression-indicator")
        .expect("suppression indicator should render");
    let backgrounds = cx.update(|window, _| {
        let indicator = indicator.scale(window.scale_factor());
        window
            .painted_quads()
            .into_iter()
            .filter(|quad| {
                quad.bounds
                    .intersect(&quad.content_mask.bounds)
                    .intersects(&indicator)
            })
            .map(|quad| quad.background)
            .collect::<Vec<_>>()
    });
    assert!(
        backgrounds.contains(&floating_paint.background().into()),
        "floating indicator paint was not submitted: {backgrounds:?}"
    );
    assert!(
        !backgrounds.contains(&root_background.into()),
        "root indicator paint leaked into suppression row: {backgrounds:?}"
    );
}

fn test_modal_theme(metrics: ModalMetrics) -> ModalTheme {
    ModalTheme::new(
        ModalPaint::new(
            rgba(0xffffffff),
            rgba(0xb0b0b8ff),
            rgba(0x5599ffff),
            rgba(0xffbb55ff),
            rgba(0xff6677ff),
        ),
        metrics,
    )
}

fn install_test_catalogs_with_equal_focus_colors(cx: &mut TestAppContext) {
    install_test_catalogs(cx);
    let color = rgba(0x606060ff);
    let paint = ButtonPaint::new(color, rgba(0xffffffff), color);
    let variant = ButtonVariantStyle::new(paint, paint, paint, paint);
    cx.set_global(ButtonTheme::new(
        ButtonVariants::new(
            variant, variant, variant, variant, variant, variant, variant,
        ),
        ButtonSizes::new(
            ButtonMetrics::new(px(24.0))
                .horizontal_padding(px(8.0))
                .gap(px(6.0))
                .corner_radius(px(5.0))
                .font_size(px(12.0)),
            ButtonMetrics::new(px(24.0)),
            ButtonMetrics::new(px(24.0)),
            ButtonMetrics::new(px(24.0)),
        ),
        color,
    ));
    let toggle = test_toggle_theme_with_equal_focus_colors(color);
    cx.set_global(toggle);
}

fn test_toggle_theme_with_equal_focus_colors(color: Rgba) -> crate::ToggleTheme {
    let paint = crate::TogglePaint::new(color, rgba(0xffffffff), color, rgba(0xffffffff));
    let values = crate::ToggleValuePaints::new(paint, paint);
    let metrics = crate::ToggleMetrics::new(px(24.0), px(16.0), px(34.0), px(18.0));
    crate::ToggleTheme::new(
        crate::TogglePaints::new(values, values, values, values),
        crate::ToggleSizes::new(metrics, metrics),
        color,
    )
}

fn test_progress_theme() -> ProgressTheme {
    ProgressTheme::new(
        ProgressPaint::new(rgba(0x404048ff), rgba(0x55aaffff)),
        ProgressSizes::new(
            ProgressMetrics::new(px(4.0), px(2.0), px(20.0), px(2.0)),
            ProgressMetrics::new(px(8.0), px(4.0), px(32.0), px(4.0)),
        ),
    )
}

fn install_test_catalogs(cx: &mut TestAppContext) {
    cx.set_global(test_button_theme());
    cx.set_global(test_progress_theme());
    cx.set_global(ControlMotion::Reduced);
    let toggle_paint = crate::TogglePaint::new(
        rgba(0x202020ff),
        rgba(0xffffffff),
        rgba(0x606060ff),
        rgba(0xffffffff),
    );
    let toggle_values = crate::ToggleValuePaints::new(toggle_paint, toggle_paint);
    let toggle_metrics = crate::ToggleMetrics::new(px(24.0), px(16.0), px(34.0), px(18.0));
    cx.set_global(crate::ToggleTheme::new(
        crate::TogglePaints::new(toggle_values, toggle_values, toggle_values, toggle_values),
        crate::ToggleSizes::new(toggle_metrics, toggle_metrics),
        rgba(0x606060ff),
    ));

    cx.set_global(test_menu_theme());
    cx.set_global(crate::ScrollbarTheme::new(
        rgba(0x33373878),
        rgba(0x60607978),
        rgba(0xcdcdcdff),
    ));
    let input_paint = TextInputPaint::new(
        rgba(0xffffffff),
        rgba(0x888888ff),
        rgba(0x3355aaff),
        rgba(0xffffffff),
        rgba(0x777777ff),
        rgba(0x555555ff),
    );
    cx.set_global(TextInputTheme::new(
        TextInputVariants::new(input_paint, input_paint),
        TextInputMetrics::new(px(1.0), px(2.0), Duration::from_millis(16), px(20.0)),
    ));
    cx.update(crate::button::init);
    cx.update(crate::menu::init);
    cx.update(crate::text_input::init);
    cx.update(crate::tooltip::init);
    cx.update(super::init);
    cx.update(|cx| install_text_input_keybindings(cx, TextInputKeybindingProfile::MacOs));
    cx.update(|cx| install_modal_policy(cx, ModalDesktopPolicy::mac_os()));
    cx.update(|cx| install_modal_keybindings(cx, ModalKeybindingProfile::MacOs));
    cx.update(|cx| {
        install_modal_theme(
            cx,
            test_modal_theme(ModalMetrics::new(px(360.0), px(480.0), px(640.0))),
        )
    });
}

struct WindowChromeFixture {
    drag_disabled: bool,
    application_presses: Rc<Cell<usize>>,
    closes: Rc<Cell<usize>>,
}

impl Render for WindowChromeFixture {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let closes = self.closes.clone();
        let close: crate::WindowCloseHandler = Rc::new(move |_, _| closes.set(closes.get() + 1));
        let presses = self.application_presses.clone();
        let titlebar = crate::WindowDragRegion::new(
            "modal-titlebar",
            "Move window",
            div()
                .size_full()
                .flex()
                .justify_between()
                .items_end()
                .child(
                    crate::ClientWindowControls::new(close.clone())
                        .side(crate::WindowControlSide::Left),
                )
                .child(
                    Button::new("titlebar-content", "Application control")
                        .debug_selector("titlebar-content")
                        .on_activate(move |_, _, _| presses.set(presses.get() + 1)),
                )
                .child(crate::ClientWindowControls::new(close)),
        )
        .disabled(self.drag_disabled)
        .middle_activation(true)
        .debug_selector("modal-titlebar")
        .on_event(|event, window, _| {
            match event {
                crate::WindowDragRegionEvent::MoveRequested { .. } => {
                    window.start_window_move();
                    return crate::WindowDragRegionResponse::OperatingSystemWindowMoveStarted;
                }
                crate::WindowDragRegionEvent::DoubleActivationRequested => {
                    window.titlebar_double_click()
                }
                crate::WindowDragRegionEvent::MiddleActivationRequested => {
                    window.titlebar_middle_click()
                }
                crate::WindowDragRegionEvent::SecondaryActivationRequested { position } => {
                    window.titlebar_right_click(*position)
                }
                _ => {}
            }
            crate::WindowDragRegionResponse::Continue
        });
        let presses = self.application_presses.clone();
        ModalLayer::new(
            div()
                .size_full()
                .flex()
                .flex_col()
                .child(div().h(px(40.)).w_full().flex_none().child(titlebar))
                .child(
                    div().flex_1().flex().items_end().child(
                        Button::new("application-content", "Application content")
                            .debug_selector("application-content")
                            .on_activate(move |_, _, _| presses.set(presses.get() + 1)),
                    ),
                ),
        )
    }
}

#[gpui::test]
fn modal_window_chrome_preserves_pointer_operations_and_focus(cx: &mut TestAppContext) {
    install_test_catalogs(cx);
    for family in ["alert", "dialog", "progress"] {
        for left in [false, true] {
            let presses = Rc::new(Cell::new(0));
            let closes = Rc::new(Cell::new(0));
            let (root, cx) = cx.add_window_view(|_, _| WindowChromeFixture {
                drag_disabled: false,
                application_presses: presses.clone(),
                closes: closes.clone(),
            });
            cx.simulate_decorations(gpui::Decorations::Client {
                tiling: gpui::Tiling::default(),
            });
            let buttons = [
                Some(gpui::WindowButton::Close),
                Some(gpui::WindowButton::Minimize),
                Some(gpui::WindowButton::Maximize),
            ];
            cx.simulate_button_layout(Some(gpui::WindowButtonLayout {
                left: if left { buttons } else { [None; 3] },
                right: if left { [None; 3] } else { buttons },
            }));
            cx.run_until_parked();
            cx.update(|window, cx| {
                window.activate_window();
                root.update(cx, |_, cx| {
                    let cancel = ModalAction::new(
                        "cancel",
                        "Cancel",
                        ModalActionRole::Cancel,
                        "chrome-cancel",
                    );
                    let proceed = ModalAction::new(
                        "continue",
                        "Continue",
                        ModalActionRole::Affirmative,
                        "chrome-continue",
                    );
                    match family {
                        "alert" => {
                            Alert::new(
                                ModalId::new("chrome-alert"),
                                "Chrome alert",
                                "Notice",
                                "Message",
                                vec![cancel, proceed],
                            )
                            .present(window, cx, |_, _| {})
                            .unwrap();
                        }
                        "dialog" => {
                            Dialog::new(
                                ModalId::new("chrome-dialog"),
                                "Chrome dialog",
                                "Notice",
                                vec![cancel, proceed],
                                DialogInitialFocus::Action("cancel"),
                            )
                            .present(
                                window,
                                cx,
                                |_, _, _| DialogCloseDecision::Deny {
                                    first_invalid: None,
                                },
                                |_, _| {},
                            )
                            .unwrap();
                        }
                        "progress" => {
                            ProgressDialog::new(
                                ModalId::new("chrome-progress"),
                                "Chrome progress",
                                "Working",
                                "Working",
                                ProgressState::Indeterminate,
                                ProgressCancellation::Cancellable(cancel),
                            )
                            .present(
                                window,
                                cx,
                                |_, _, _| ProgressCancelDecision::Deny,
                                |_, _| {},
                            )
                            .unwrap();
                        }
                        _ => unreachable!(),
                    }
                });
            });
            cx.run_until_parked();
            cx.simulate_keystrokes("tab");
            cx.run_until_parked();
            if family != "progress" {
                assert!(
                    cx.debug_bounds("modal-action-chrome-continue-keyboard-focus")
                        .is_some()
                );
            }
            let focused = cx.update(|window, cx| window.focused(cx).unwrap());
            for selector in [
                "window-minimize",
                "window-maximize",
                "window-close",
                "titlebar-content",
                "application-content",
            ] {
                let position = cx.debug_bounds(selector).unwrap().center();
                cx.simulate_mouse_move(position, None, Modifiers::none());
                cx.simulate_click(position, Modifiers::none());
                cx.run_until_parked();
                assert!(
                    cx.update(|window, _| focused.is_focused(window)),
                    "{family}, left={left}, {selector}"
                );
            }
            assert_eq!(
                cx.window_requests(),
                [
                    gpui::TestWindowRequest::Minimize,
                    gpui::TestWindowRequest::Zoom
                ]
            );
            assert_eq!(closes.get(), 1);
            assert_eq!(presses.get(), 0);
            let titlebar = cx.debug_bounds("modal-titlebar").unwrap();
            let start = point(
                titlebar.origin.x + titlebar.size.width * 0.25,
                titlebar.center().y,
            );
            let blocked = cx.debug_bounds("titlebar-content").unwrap().center();
            cx.simulate_mouse_down(blocked, MouseButton::Left, Modifiers::none());
            cx.simulate_mouse_move(start, MouseButton::Left, Modifiers::none());
            cx.simulate_mouse_up(start, MouseButton::Left, Modifiers::none());
            assert_eq!(
                cx.window_requests().len(),
                2,
                "blocked content must not start a window move"
            );
            cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
            // The chrome owns the stream even after the pointer leaves its region.
            cx.simulate_mouse_move(
                point(start.x, titlebar.bottom() + px(10.)),
                MouseButton::Left,
                Modifiers::none(),
            );
            cx.simulate_mouse_up(start, MouseButton::Left, Modifiers::none());
            for (button, click_count) in [
                (MouseButton::Left, 2),
                (MouseButton::Middle, 1),
                (MouseButton::Right, 1),
            ] {
                cx.simulate_event(MouseDownEvent {
                    position: start,
                    button,
                    click_count,
                    modifiers: Modifiers::none(),
                    first_mouse: false,
                });
                cx.simulate_event(MouseUpEvent {
                    position: start,
                    button,
                    click_count,
                    modifiers: Modifiers::none(),
                });
            }
            assert!(matches!(
                cx.window_requests()[2..],
                [
                    gpui::TestWindowRequest::StartWindowMove,
                    gpui::TestWindowRequest::TitlebarDoubleClick { .. },
                    gpui::TestWindowRequest::TitlebarClick {
                        button: MouseButton::Middle,
                        ..
                    },
                    gpui::TestWindowRequest::TitlebarClick {
                        button: MouseButton::Right,
                        ..
                    }
                ]
            ));
            assert!(cx.update(|window, _| focused.is_focused(window)));
            assert!(cx.update(|window, cx| crate::window_modal_is_open(window, cx)));
            let requests = cx.window_requests();
            root.update(cx, |fixture, cx| {
                fixture.drag_disabled = true;
                cx.notify();
            });
            cx.run_until_parked();
            cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
            cx.simulate_mouse_move(
                point(start.x + px(10.), start.y),
                MouseButton::Left,
                Modifiers::none(),
            );
            cx.simulate_mouse_up(start, MouseButton::Left, Modifiers::none());
            assert_eq!(
                cx.window_requests(),
                requests,
                "a disabled region must withdraw its pointer route"
            );
            assert!(cx.update(|window, _| focused.is_focused(window)));
        }
    }
}

#[gpui::test]
fn modal_window_chrome_is_occluded_only_where_the_surface_overlaps(cx: &mut TestAppContext) {
    install_test_catalogs(cx);
    let presses = Rc::new(Cell::new(0));
    let closes = Rc::new(Cell::new(0));
    let (root, cx) = cx.add_window_view(|_, _| WindowChromeFixture {
        drag_disabled: false,
        application_presses: presses.clone(),
        closes: closes.clone(),
    });
    cx.simulate_resize(size(px(360.), px(200.)));
    cx.simulate_decorations(gpui::Decorations::Client {
        tiling: gpui::Tiling::default(),
    });
    let presentation = cx.update(|window, cx| {
        window.activate_window();
        root.update(cx, |_, cx| {
            Dialog::new(
                ModalId::new("overlapping-chrome"),
                "Overlapping chrome",
                "Notice",
                vec![ModalAction::new(
                    "cancel",
                    "Cancel",
                    ModalActionRole::Cancel,
                    "overlap-cancel",
                )],
                DialogInitialFocus::Action("cancel"),
            )
            .present(
                window,
                cx,
                |_, _, _| DialogCloseDecision::Deny {
                    first_invalid: None,
                },
                |_, _| {},
            )
            .unwrap()
        })
    });
    cx.run_until_parked();
    assert_eq!(presentation.presentation_id().value(), 1);
    let surface = cx.debug_bounds("modal-surface-1").unwrap();
    let titlebar = cx.debug_bounds("modal-titlebar").unwrap();
    assert!(!surface.intersect(&titlebar).is_empty());
    let focused = cx.update(|window, cx| window.focused(cx).unwrap());
    for selector in [
        "window-minimize",
        "window-maximize",
        "window-close",
        "titlebar-content",
    ] {
        let overlap = surface.intersect(&cx.debug_bounds(selector).unwrap());
        assert!(!overlap.is_empty(), "{selector} must overlap the surface");
        cx.simulate_click(overlap.center(), Modifiers::none());
    }
    let overlap = point(surface.left() + px(5.), surface.top() + px(2.));
    for (button, click_count) in [
        (MouseButton::Left, 1),
        (MouseButton::Left, 2),
        (MouseButton::Middle, 1),
        (MouseButton::Right, 1),
    ] {
        cx.simulate_event(MouseDownEvent {
            position: overlap,
            button,
            click_count,
            modifiers: Modifiers::none(),
            first_mouse: false,
        });
        cx.simulate_mouse_move(overlap + point(px(5.), px(0.)), button, Modifiers::none());
        cx.simulate_event(MouseUpEvent {
            position: overlap,
            button,
            click_count,
            modifiers: Modifiers::none(),
        });
    }
    assert!(
        cx.window_requests().is_empty(),
        "surface presses must never reach Window Controls or the drag tracker"
    );
    assert_eq!(closes.get(), 0);
    assert_eq!(presses.get(), 0);
    let minimize = cx.debug_bounds("window-minimize").unwrap();
    let outside = point(minimize.center().x, surface.top() - px(2.));
    assert!(minimize.contains(&outside));
    cx.simulate_click(outside, Modifiers::none());
    assert_eq!(cx.window_requests(), [gpui::TestWindowRequest::Minimize]);
    let outside = point(surface.left() + px(5.), surface.top() - px(2.));
    cx.simulate_mouse_down(outside, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        outside + point(px(5.), px(0.)),
        MouseButton::Left,
        Modifiers::none(),
    );
    cx.simulate_mouse_up(outside, MouseButton::Left, Modifiers::none());
    assert_eq!(
        cx.window_requests()[1],
        gpui::TestWindowRequest::StartWindowMove
    );
    assert!(cx.update(|window, _| focused.is_focused(window)));
    assert!(cx.update(|window, cx| crate::window_modal_is_open(window, cx)));
}

struct AlertFixture {
    invoker: FocusHandle,
    underlay_activations: Rc<Cell<usize>>,
    outcome: Rc<RefCell<Option<AlertOutcome<&'static str>>>>,
    presentation: Option<super::super::ModalPresentationHandle>,
}

impl AlertFixture {
    fn present(&mut self, window: &Window, cx: &mut Context<Self>) {
        let outcome = self.outcome.clone();
        self.presentation = Some(
            Alert::new(
                ModalId::new("render-alert"),
                "Render alert",
                "Save Changes",
                "Choose whether to save the current changes.",
                vec![
                    ModalAction::new("save", "Save", ModalActionRole::Affirmative, "save")
                        .default_action(true),
                    ModalAction::new("cancel", "Cancel", ModalActionRole::Cancel, "cancel"),
                ],
            )
            .suppression(AlertSuppression::new("Do not ask again", false))
            .present(window, cx, move |result, _| {
                *outcome.borrow_mut() = Some(result);
            })
            .expect("alert should present"),
        );
    }

    fn queue_progress(
        &mut self,
        id: &'static str,
        outcomes: Rc<RefCell<Vec<ProgressDialogOutcome>>>,
        lifecycle: Rc<RefCell<Vec<ModalLifecycleEvent>>>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> super::super::ProgressDialogHandle {
        ProgressDialog::new(
            ModalId::new(id),
            "Queued progress operation",
            "Queued Progress",
            "Waiting",
            ProgressState::Indeterminate,
            ProgressCancellation::Cancellable(ModalAction::new(
                (),
                "Cancel",
                ModalActionRole::Cancel,
                format!("{id}-cancel"),
            )),
        )
        .present_with_lifecycle(
            window,
            cx,
            |_, _, _| super::super::ProgressCancelDecision::Deny,
            move |outcome, _| outcomes.borrow_mut().push(outcome),
            move |event, _| lifecycle.borrow_mut().push(*event),
        )
        .expect("ProgressDialog should queue")
    }
}

impl Render for AlertFixture {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let activations = self.underlay_activations.clone();
        let down_leaks = self.underlay_activations.clone();
        let up_leaks = self.underlay_activations.clone();
        let move_leaks = self.underlay_activations.clone();
        let wheel_leaks = self.underlay_activations.clone();
        let key_leaks = self.underlay_activations.clone();
        ModalLayer::new(TooltipLayer::new(
            div()
                .id("modal-underlay")
                .size_full()
                .track_focus(&self.invoker)
                .on_mouse_down(gpui::MouseButton::Left, move |_, _, _| {
                    down_leaks.set(down_leaks.get() + 1)
                })
                .on_mouse_up(gpui::MouseButton::Left, move |_, _, _| {
                    up_leaks.set(up_leaks.get() + 1)
                })
                .on_mouse_move(move |_, _, _| move_leaks.set(move_leaks.get() + 1))
                .on_scroll(move |_, _, _| wheel_leaks.set(wheel_leaks.get() + 1))
                .on_key_down(move |_, _, _| key_leaks.set(key_leaks.get() + 1))
                .child(
                    Button::new("modal-underlay-button", "Underlay")
                        .debug_selector("modal-underlay-button")
                        .on_activate(move |_, _, _| activations.set(activations.get() + 1)),
                ),
        ))
    }
}

struct DeferredRestorationFixture {
    invoker: Option<FocusHandle>,
    unrelated: FocusHandle,
    invoker_focuses: Rc<Cell<usize>>,
    unrelated_focuses: Rc<Cell<usize>>,
    presentation: Option<super::super::ModalPresentationHandle>,
}

impl DeferredRestorationFixture {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let invoker = cx.focus_handle().tab_stop(true);
        let unrelated = cx.focus_handle().tab_stop(true);
        let invoker_focuses = Rc::new(Cell::new(0));
        let unrelated_focuses = Rc::new(Cell::new(0));
        let observed_invoker_focuses = invoker_focuses.clone();
        let observed_unrelated_focuses = unrelated_focuses.clone();
        cx.on_focus(&invoker, window, move |_, _, _| {
            observed_invoker_focuses.set(observed_invoker_focuses.get() + 1);
        })
        .detach();
        cx.on_focus(&unrelated, window, move |_, _, _| {
            observed_unrelated_focuses.set(observed_unrelated_focuses.get() + 1);
        })
        .detach();
        Self {
            invoker: Some(invoker),
            unrelated,
            invoker_focuses,
            unrelated_focuses,
            presentation: None,
        }
    }

    fn present(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.presentation = Some(
            Alert::new(
                ModalId::new("deferred-restoration-alert"),
                "Deferred focus restoration",
                "Continue?",
                "Focus restoration waits for Operating-System Window activation.",
                vec![
                    ModalAction::new(
                        "continue",
                        "Continue",
                        ModalActionRole::Affirmative,
                        "deferred-restoration-continue",
                    )
                    .default_action(true),
                ],
            )
            .present(window, cx, |_, _| {})
            .expect("deferred-restoration Alert should present"),
        );
    }
}

impl Render for DeferredRestorationFixture {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let invoker = self.invoker.clone();
        ModalLayer::new(
            div()
                .size_full()
                .when_some(invoker, |underlay, invoker| {
                    underlay.child(
                        div()
                            .id("deferred-restoration-invoker")
                            .h(px(24.0))
                            .track_focus(&invoker),
                    )
                })
                .child(
                    div()
                        .id("deferred-restoration-unrelated")
                        .h(px(24.0))
                        .track_focus(&self.unrelated),
                ),
        )
    }
}

struct ActionGeometryFixture {
    actions: Vec<ModalAction<&'static str>>,
    presentation: Option<super::super::ModalPresentationHandle>,
}

impl ActionGeometryFixture {
    fn present(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.presentation = Some(
            Alert::new(
                ModalId::new("action-geometry"),
                "Action geometry",
                "Adaptive Actions",
                "Every required action remains reachable.",
                self.actions.clone(),
            )
            .present(window, cx, |_, _| {})
            .expect("geometry Alert should present"),
        );
    }
}

impl Render for ActionGeometryFixture {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        ModalLayer::new(div().size_full())
    }
}

struct CompactWarningFixture {
    presentation: Option<super::super::ModalPresentationHandle>,
}

impl CompactWarningFixture {
    fn present(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.presentation = Some(
            Alert::new(
                ModalId::new("compact-warning"),
                "Warning Alert preview",
                "Replace Existing Settings?",
                "The existing workspace settings will be replaced.",
                vec![
                    ModalAction::new(
                        "replace",
                        "Replace",
                        ModalActionRole::Affirmative,
                        "compact-warning-replace",
                    )
                    .default_action(true),
                    ModalAction::new(
                        "cancel",
                        "Cancel",
                        ModalActionRole::Cancel,
                        "compact-warning-cancel",
                    ),
                ],
            )
            .intent(super::super::AlertIntent::Warning)
            .detail("You can safely cancel this preview. No settings are changed.")
            .suppression(AlertSuppression::new(
                "Do not show this warning again",
                false,
            ))
            .present(window, cx, |_, _| {})
            .expect("compact warning Alert should present"),
        );
    }
}

impl Render for CompactWarningFixture {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        ModalLayer::new(div().size_full())
    }
}

struct DialogGeometryBody {
    tall: bool,
}

impl Render for DialogGeometryBody {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .debug_selector(|| "geometry-dialog-body-content".to_owned())
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .debug_selector(|| "geometry-dialog-body-start".to_owned())
                    .w_full()
                    .min_w_0()
                    .h(px(28.0))
                    .child("Localized form content begins here."),
            )
            .when(self.tall, |body| body.child(div().w_full().h(px(360.0))))
            .child(
                div()
                    .debug_selector(|| "geometry-dialog-body-end".to_owned())
                    .w_full()
                    .min_w_0()
                    .h(px(28.0))
                    .child("Every required field remains vertically reachable."),
            )
    }
}

struct DialogGeometryFixture {
    body: Entity<DialogGeometryBody>,
    title: SharedString,
    description: SharedString,
    actions: Vec<ModalAction<&'static str>>,
    size: DialogSize,
    presentation: Option<super::super::DialogCompletion>,
}

impl DialogGeometryFixture {
    fn present(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.presentation = Some(
            Dialog::new(
                ModalId::new("dialog-geometry"),
                "Dialog constrained geometry",
                self.title.clone(),
                self.actions.clone(),
                DialogInitialFocus::Action("cancel"),
            )
            .description(self.description.clone())
            .size(self.size)
            .body(self.body.clone())
            .present(
                window,
                cx,
                |_, _, _| DialogCloseDecision::Deny {
                    first_invalid: None,
                },
                |_, _| {},
            )
            .expect("geometry Dialog should present"),
        );
    }
}

impl Render for DialogGeometryFixture {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        ModalLayer::new(div().size_full())
    }
}

struct LongAlertGeometryFixture {
    title: SharedString,
    message: SharedString,
    presentation: Option<super::super::ModalPresentationHandle>,
}

impl LongAlertGeometryFixture {
    fn present(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.presentation = Some(
            Alert::new(
                ModalId::new("long-alert-geometry"),
                "Long localized Alert geometry",
                self.title.clone(),
                self.message.clone(),
                vec![
                    ModalAction::new(
                        "continue",
                        "继续执行完整的本地化操作并保留所有当前设置",
                        ModalActionRole::Affirmative,
                        "long-alert-continue",
                    )
                    .default_action(true),
                    ModalAction::new(
                        "cancel",
                        "取消此操作而不丢失任何已输入的信息",
                        ModalActionRole::Cancel,
                        "long-alert-cancel",
                    ),
                ],
            )
            .present(window, cx, |_, _| {})
            .expect("long Alert should present"),
        );
    }
}

impl Render for LongAlertGeometryFixture {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        ModalLayer::new(div().size_full())
    }
}

fn open_action_geometry_window(
    cx: &mut TestAppContext,
    viewport: gpui::Size<gpui::Pixels>,
    direction: TextDirection,
    metrics: ModalMetrics,
    button_scale: f32,
    actions: Vec<ModalAction<&'static str>>,
) -> WindowHandle<ActionGeometryFixture> {
    install_test_catalogs(cx);
    cx.set_global(ModalDesktopPolicy::mac_os().with_text_direction(direction));
    cx.set_global(test_button_theme_scaled(button_scale));
    cx.set_global(test_modal_theme(metrics));
    cx.foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.0), px(0.0)),
                        viewport,
                    ))),
                    ..WindowOptions::default()
                },
                |_, cx| {
                    cx.new(|_| ActionGeometryFixture {
                        actions,
                        presentation: None,
                    })
                },
            )
        }))
        .unwrap_or_else(|error| panic!("action geometry window failed: {error}"))
}

struct AlertIntentFixture {
    intent: super::super::AlertIntent,
    /// The Alert asks a destructive decision instead of acknowledging.
    destructive: bool,
    presentation: Option<super::super::ModalPresentationHandle>,
}

impl AlertIntentFixture {
    fn present(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.presentation = Some(
            Alert::new(
                ModalId::new("intent-treatment"),
                "Intent treatment",
                "Notice",
                "The semantic intent is presented without a caller accessory.",
                if self.destructive {
                    vec![
                        ModalAction::new(
                            "delete",
                            "Delete",
                            ModalActionRole::Affirmative,
                            "intent-delete",
                        )
                        .with_intent(ModalActionIntent::Destructive),
                        ModalAction::new(
                            "cancel",
                            "Cancel",
                            ModalActionRole::Cancel,
                            "intent-cancel",
                        ),
                    ]
                } else {
                    vec![
                        ModalAction::new("ok", "OK", ModalActionRole::Affirmative, "intent-ok")
                            .default_action(true),
                    ]
                },
            )
            .intent(self.intent)
            .present(window, cx, |_, _| {})
            .expect("intent Alert should present"),
        );
    }
}

impl Render for AlertIntentFixture {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        ModalLayer::new(div().size_full())
    }
}

struct ProgressGeometryFixture {
    handle: Option<super::super::ProgressDialogHandle>,
}

impl ProgressGeometryFixture {
    fn present(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.handle = Some(
            ProgressDialog::new(
                ModalId::new("stable-progress-geometry"),
                "Stable progress geometry",
                "Updating Project",
                "Starting",
                ProgressState::Indeterminate,
                ProgressCancellation::Cancellable(ModalAction::new(
                    (),
                    "Cancel",
                    ModalActionRole::Cancel,
                    "stable-cancel",
                )),
            )
            .present(
                window,
                cx,
                |_, _, _| ProgressCancelDecision::Deny,
                |_, _| {},
            )
            .expect("progress geometry should present"),
        );
    }
}

impl Render for ProgressGeometryFixture {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        ModalLayer::new(div().size_full())
    }
}

fn open_alert_intent_window(
    cx: &mut TestAppContext,
    intent: super::super::AlertIntent,
) -> WindowHandle<AlertIntentFixture> {
    open_alert_intent_window_with(cx, intent, false)
}

fn open_alert_intent_window_with(
    cx: &mut TestAppContext,
    intent: super::super::AlertIntent,
    destructive: bool,
) -> WindowHandle<AlertIntentFixture> {
    install_test_catalogs(cx);
    cx.foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.0), px(0.0)),
                        size(px(600.0), px(500.0)),
                    ))),
                    ..WindowOptions::default()
                },
                move |_, cx| {
                    cx.new(|_| AlertIntentFixture {
                        intent,
                        destructive,
                        presentation: None,
                    })
                },
            )
        }))
        .unwrap_or_else(|error| panic!("intent Alert window failed: {error}"))
}

fn bounds_contains(outer: Bounds<gpui::Pixels>, inner: Bounds<gpui::Pixels>) -> bool {
    inner.left() >= outer.left()
        && inner.right() <= outer.right()
        && inner.top() >= outer.top()
        && inner.bottom() <= outer.bottom()
}

fn bounds_horizontally_contain(outer: Bounds<gpui::Pixels>, inner: Bounds<gpui::Pixels>) -> bool {
    inner.left() >= outer.left() && inner.right() <= outer.right()
}

type AlertWindow<'a> = (
    Entity<AlertFixture>,
    Rc<Cell<usize>>,
    Rc<RefCell<Option<AlertOutcome<&'static str>>>>,
    &'a mut VisualTestContext,
);

fn alert_window(cx: &mut TestAppContext) -> AlertWindow<'_> {
    install_test_catalogs(cx);
    let underlay = Rc::new(Cell::new(0));
    let outcome = Rc::new(RefCell::new(None));
    let root_underlay = underlay.clone();
    let root_outcome = outcome.clone();
    let (root, cx) = cx.add_window_view(move |_, cx| AlertFixture {
        invoker: cx.focus_handle().tab_stop(true),
        underlay_activations: root_underlay,
        outcome: root_outcome,
        presentation: None,
    });
    cx.update(|window, cx| {
        window.activate_window();
        let invoker = root.read(cx).invoker.clone();
        invoker.focus(window, cx);
        root.update(cx, |root, cx| root.present(window, cx));
    });
    cx.run_until_parked();
    (root, underlay, outcome, cx)
}

#[gpui::test]
fn standard_default_action_paints_bounded_macos_emphasis(cx: &mut TestAppContext) {
    let window = open_action_geometry_window(
        cx,
        size(px(600.0), px(500.0)),
        TextDirection::LeftToRight,
        ModalMetrics::new(px(440.0), px(480.0), px(640.0)),
        1.0,
        vec![
            ModalAction::new(
                "secondary",
                "Later",
                ModalActionRole::Auxiliary,
                "standard-secondary",
            )
            .with_emphasis(ModalActionEmphasis::Standard),
            ModalAction::new(
                "default",
                "Continue",
                ModalActionRole::Affirmative,
                "standard-default",
            )
            .with_emphasis(ModalActionEmphasis::Standard)
            .default_action(true),
        ],
    );
    let root = window.root(cx).expect("geometry root should exist");
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    cx.update(|window, cx| root.update(cx, |root, cx| root.present(window, cx)));
    cx.run_until_parked();
    let default = cx
        .debug_bounds("modal-action-standard-default")
        .expect("standard default should render");
    let emphasis = cx
        .debug_bounds("modal-action-default-emphasis-standard-default")
        .expect("macOS default emphasis should render");

    assert!(
        bounds_contains(emphasis, default)
            && cx
                .debug_bounds("modal-action-default-emphasis-standard-secondary")
                .is_none(),
        "standard default emphasis {emphasis:?} did not distinguish default {default:?}"
    );
}

#[gpui::test]
fn modal_keyboard_focus_ring_remains_distinct_from_filled_default_emphasis(
    cx: &mut TestAppContext,
) {
    install_test_catalogs_with_equal_focus_colors(cx);
    cx.set_global(test_modal_theme(ModalMetrics::new(
        px(360.0),
        px(480.0),
        px(640.0),
    )));
    let outcome = Rc::new(RefCell::new(None));
    let root_outcome = outcome.clone();
    let (root, cx) = cx.add_window_view(move |_, cx| AlertFixture {
        invoker: cx.focus_handle().tab_stop(true),
        underlay_activations: Rc::new(Cell::new(0)),
        outcome: root_outcome,
        presentation: None,
    });
    cx.update(|window, cx| {
        window.activate_window();
        root.update(cx, |root, cx| {
            let outcome = root.outcome.clone();
            root.presentation = Some(
                Alert::new(
                    ModalId::new("equal-focus-alert"),
                    "Equal focus colors",
                    "Save Changes",
                    "Keyboard focus must remain visible without a color difference.",
                    vec![
                        ModalAction::new(
                            "save",
                            "Save",
                            ModalActionRole::Affirmative,
                            "equal-focus-save",
                        )
                        .default_action(true),
                    ],
                )
                .suppression(AlertSuppression::new("Do not ask again", false))
                .present(window, cx, move |result, _| {
                    *outcome.borrow_mut() = Some(result);
                })
                .expect("equal-color Alert should present"),
            );
        });
    });
    cx.run_until_parked();

    let action = cx
        .debug_bounds("modal-action-equal-focus-save")
        .expect("default action should render");
    let action_focus = cx
        .debug_bounds("modal-action-equal-focus-save-keyboard-focus")
        .expect("focused action should add inner geometry");
    let default_emphasis = cx
        .debug_bounds("modal-action-default-emphasis-equal-focus-save")
        .expect("default designation should remain independently represented");
    let suppression = cx
        .debug_bounds("modal-alert-suppression-indicator")
        .expect("suppression checkbox should render");
    let equal = gpui::Hsla::from(rgba(0x606060ff));
    let painted_ring = |cx: &mut VisualTestContext, ring: Bounds<Pixels>| {
        cx.update(|window, _| {
            let ring = ring.scale(window.scale_factor());
            window.painted_quads().iter().any(|quad| {
                quad.border_color == equal
                    && quad.bounds == ring
                    && !quad.bounds.intersect(&quad.content_mask.bounds).is_empty()
            })
        })
    };
    assert!(action_focus.left() < action.left() && action_focus.right() > action.right());
    assert!(
        painted_ring(cx, action_focus),
        "equal-color action focus must paint an outset ring"
    );
    let suppression_was_unfocused = cx
        .debug_bounds("modal-alert-suppression-keyboard-focus")
        .is_none();

    cx.simulate_keystrokes("shift-tab");
    cx.run_until_parked();
    let suppression_focus = cx
        .debug_bounds("modal-alert-suppression-keyboard-focus")
        .expect("focused suppression should ring its checkbox");

    let retained_default_emphasis =
        cx.debug_bounds("modal-action-default-emphasis-equal-focus-save");
    assert!(
        cx.debug_bounds("modal-action-equal-focus-save-keyboard-focus")
            .is_none()
    );
    assert!(
        painted_ring(cx, suppression_focus),
        "equal-color suppression focus must paint an outset ring"
    );

    assert!(
        suppression_was_unfocused
            && bounds_contains(action_focus, action)
            && bounds_contains(suppression_focus, suppression)
            && suppression != suppression_focus
            && retained_default_emphasis == Some(default_emphasis),
        "suppression_was_unfocused={suppression_was_unfocused}, action={action:?}, action_focus={action_focus:?}, suppression={suppression:?}, suppression_focus={suppression_focus:?}, default_emphasis={default_emphasis:?}, retained_default_emphasis={retained_default_emphasis:?}"
    );
}

#[gpui::test]
fn compact_warning_keeps_content_and_safe_actions_visible_together(cx: &mut TestAppContext) {
    install_test_catalogs(cx);
    cx.set_global(test_modal_theme(ModalMetrics::new(
        px(360.0),
        px(480.0),
        px(640.0),
    )));
    let window = cx
        .foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.0), px(0.0)),
                        size(px(800.0), px(700.0)),
                    ))),
                    ..WindowOptions::default()
                },
                |_, cx| cx.new(|_| CompactWarningFixture { presentation: None }),
            )
        }))
        .unwrap_or_else(|error| panic!("compact warning window failed: {error}"));
    let root = window.root(cx).expect("compact warning root should exist");
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    cx.update(|window, cx| root.update(cx, |root, cx| root.present(window, cx)));
    cx.run_until_parked();

    let body = cx
        .debug_bounds("modal-body-viewport")
        .expect("warning body should render");
    let footer = cx
        .debug_bounds("modal-footer-1")
        .expect("warning footer should render");
    let message = cx
        .debug_bounds("modal-alert-message")
        .expect("warning message should render");
    let suppression = cx
        .debug_bounds("modal-alert-suppression")
        .expect("warning suppression should render");
    let cancel = cx
        .debug_bounds("modal-action-compact-warning-cancel")
        .expect("warning Cancel should render");
    let replace = cx
        .debug_bounds("modal-action-compact-warning-replace")
        .expect("warning Replace should render");

    assert!(
        bounds_contains(body, message)
            && bounds_contains(body, suppression)
            && bounds_contains(footer, cancel)
            && bounds_contains(footer, replace)
            && cancel.left() < replace.left(),
        "body={body:?}, message={message:?}, suppression={suppression:?}, footer={footer:?}, cancel={cancel:?}, replace={replace:?}"
    );
}

/// An Alert's title sits 8 pt above its message, so the two read as one block.
#[gpui::test]
fn alert_title_sits_eight_points_above_its_message(cx: &mut TestAppContext) {
    install_test_catalogs(cx);
    cx.set_global(test_modal_theme(ModalMetrics::new(
        px(360.0),
        px(480.0),
        px(640.0),
    )));
    let window = cx
        .foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            cx.open_window(WindowOptions::default(), |_, cx| {
                cx.new(|_| CompactWarningFixture { presentation: None })
            })
        }))
        .unwrap_or_else(|error| panic!("compact warning window failed: {error}"));
    let root = window.root(cx).expect("compact warning root should exist");
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    cx.update(|window, cx| root.update(cx, |root, cx| root.present(window, cx)));
    cx.run_until_parked();

    let title = cx
        .debug_bounds("modal-header-title")
        .expect("the title should render");
    let message = cx
        .debug_bounds("modal-alert-message")
        .expect("the message should render");
    assert_eq!(message.top() - title.bottom(), px(8.0));
}

/// Visible Alert detail is part of what a person reads before deciding, so assistive technology
/// reads it too, after the message and inside the Alert.
#[gpui::test]
fn alert_detail_is_published_as_text_after_the_message(cx: &mut TestAppContext) {
    use crate::a11y_testing::A11yTree;

    install_test_catalogs(cx);
    let window = cx
        .foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            cx.open_window(WindowOptions::default(), |_, cx| {
                cx.new(|_| CompactWarningFixture { presentation: None })
            })
        }))
        .unwrap_or_else(|error| panic!("compact warning window failed: {error}"));
    let root = window.root(cx).expect("compact warning root should exist");
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    cx.update(|window, cx| root.update(cx, |root, cx| root.present(window, cx)));
    cx.run_until_parked();

    let tree = A11yTree::read(&mut cx);
    let alert = tree.node("Warning Alert preview");
    let detail = tree.text("You can safely cancel this preview. No settings are changed.");
    let reading = tree.descendants(alert);
    let position = |node| {
        reading
            .iter()
            .position(|candidate| std::ptr::eq(*candidate, node))
            .expect("the node should be inside the Alert")
    };
    assert!(tree.exposed(detail));
    assert!(
        position(tree.text("The existing workspace settings will be replaced.")) < position(detail),
        "the detail follows the message"
    );
}

/// A title-only Alert asks its question in the heading alone, so assistive technology hears the
/// title and decisions without an empty message, and the default decision still answers Return.
#[gpui::test]
fn title_only_alert_presents_its_heading_and_decisions_without_a_message(cx: &mut TestAppContext) {
    use crate::a11y_testing::A11yTree;

    install_test_catalogs(cx);
    let outcome = Rc::new(RefCell::new(None));
    let root_outcome = outcome.clone();
    let (root, cx) = cx.add_window_view(move |_, cx| AlertFixture {
        invoker: cx.focus_handle().tab_stop(true),
        underlay_activations: Rc::new(Cell::new(0)),
        outcome: root_outcome,
        presentation: None,
    });
    cx.update(|window, cx| {
        window.activate_window();
        root.update(cx, |root, cx| {
            let outcome = root.outcome.clone();
            root.presentation = Some(
                Alert::new(
                    ModalId::new("title-only-alert"),
                    "Quit confirmation",
                    "Quit SpaceTerm?",
                    "",
                    vec![
                        ModalAction::new("quit", "Quit", ModalActionRole::Affirmative, "quit")
                            .default_action(true),
                        ModalAction::new("cancel", "Cancel", ModalActionRole::Cancel, "cancel"),
                    ],
                )
                .present(window, cx, move |result, _| {
                    *outcome.borrow_mut() = Some(result);
                })
                .expect("a title-only Alert should present"),
            );
        });
    });
    cx.run_until_parked();

    let tree = A11yTree::read(cx);
    let alert = tree.node("Quit confirmation");
    let labels = tree
        .descendants(alert)
        .into_iter()
        .filter(|node| node["aria"]["role"] == "Label")
        .map(|node| node["aria"]["value"].as_str().unwrap_or_default())
        .collect::<Vec<_>>();
    assert!(tree.exposed(alert));
    assert!(
        alert["aria"]["description"].is_null(),
        "description={}",
        alert["aria"]["description"]
    );
    assert_eq!(labels, ["Quit SpaceTerm?"]);
    assert!(cx.debug_bounds("modal-alert-message").is_none());
    assert!(
        cx.debug_bounds("modal-body-viewport").is_none(),
        "a title-only Alert draws no empty body row"
    );
    assert!(
        cx.debug_bounds("modal-alert-intent-mark-informational")
            .is_none(),
        "a title-only Alert draws no intent mark"
    );
    assert!(tree.exposed(tree.node("Quit")) && tree.exposed(tree.node("Cancel")));
    assert!(
        cx.debug_bounds("modal-action-quit-keyboard-focus")
            .is_some()
    );

    press_return(cx);
    assert!(
        matches!(
            *outcome.borrow(),
            Some(AlertOutcome::Activated {
                action_id: "quit",
                source: ModalActivationSource::Return,
                suppression_selected: None,
            })
        ),
        "Return should activate the focused default decision"
    );
}

/// A destructive decision already signals danger, so the Alert draws no intent mark beside its
/// message. A failure without a destructive decision keeps its mark.
#[gpui::test]
fn destructive_alert_relies_on_its_decision_instead_of_an_intent_mark(cx: &mut TestAppContext) {
    let window = open_alert_intent_window_with(cx, super::super::AlertIntent::Critical, true);
    let root = window.root(cx).expect("intent Alert root should exist");
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    cx.update(|window, cx| root.update(cx, |root, cx| root.present(window, cx)));
    cx.run_until_parked();

    assert!(cx.debug_bounds("modal-alert-message").is_some());
    assert!(
        cx.debug_bounds("modal-alert-intent-mark-critical")
            .is_none()
    );
}

#[test]
fn alert_intent_presentations_use_distinct_markers_and_semantic_paint() {
    let paint = test_modal_theme(ModalMetrics::new(px(360.0), px(480.0), px(640.0))).paint;
    let informational = alert_intent_presentation(super::super::AlertIntent::Informational, paint);
    let warning = alert_intent_presentation(super::super::AlertIntent::Warning, paint);
    let critical = alert_intent_presentation(super::super::AlertIntent::Critical, paint);

    assert_eq!(informational.icon.unicode(), IconName::Info.unicode());
    assert_eq!(warning.icon.unicode(), IconName::TriangleAlert.unicode());
    assert_eq!(critical.icon.unicode(), IconName::CircleAlert.unicode());
    assert!(
        informational.accent != warning.accent
            && warning.accent != critical.accent
            && informational.accent != critical.accent
    );
}

#[gpui::test]
fn modal_action_layout_follows_floating_button_metrics(cx: &mut TestAppContext) {
    let window = open_action_geometry_window(
        cx,
        size(px(560.0), px(700.0)),
        TextDirection::LeftToRight,
        ModalMetrics::new(px(360.0), px(480.0), px(640.0)),
        1.0,
        vec![
            ModalAction::new(
                "continue",
                "Continue to workspace",
                ModalActionRole::Affirmative,
                "host-continue",
            )
            .default_action(true),
            ModalAction::new(
                "cancel",
                "Return to workspace",
                ModalActionRole::Cancel,
                "host-cancel",
            ),
        ],
    );
    cx.update(|cx| {
        let catalog = crate::catalog_tests::catalog(1);
        let style = catalog.button.paints(ButtonVariant::Secondary);
        let metrics = ButtonMetrics::new(px(28.0)).horizontal_padding(px(64.0));
        let floating_button = ButtonTheme::new(
            ButtonVariants::new(style, style, style, style, style, style, style),
            ButtonSizes::new(metrics, metrics, metrics, metrics),
            rgba(0x5599ffff),
        );
        let controls = crate::SurfaceControlThemes::new(
            floating_button,
            catalog.toggle,
            catalog.progress,
            catalog.segmented_control,
            catalog.search_field,
            catalog.text_input,
        );
        crate::catalog_tests::init_uniform_control_catalog(
            cx,
            catalog.floating(crate::FloatingSurfaceTheme::default(), controls),
        )
        .expect("host-specific catalog should install");
    });
    let root = window.root(cx).expect("geometry root should exist");
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    cx.update(|window, cx| root.update(cx, |root, cx| root.present(window, cx)));
    cx.run_until_parked();
    let footer = cx
        .debug_bounds("modal-footer-1")
        .expect("footer should render");
    let proceed = cx
        .debug_bounds("modal-action-host-continue")
        .expect("continue should render");
    let cancel = cx
        .debug_bounds("modal-action-host-cancel")
        .expect("cancel should render");
    assert!(
        bounds_contains(footer, proceed)
            && bounds_contains(footer, cancel)
            && (proceed.bottom() <= cancel.top() || cancel.bottom() <= proceed.top()),
        "floating actions must stack without clipping: footer={footer:?}, continue={proceed:?}, cancel={cancel:?}"
    );

    cx.update(|_, cx| {
        let mut catalog = crate::catalog_tests::catalog(2);
        let controls = crate::SurfaceControlThemes::new(
            catalog.button,
            catalog.toggle,
            catalog.progress,
            catalog.segmented_control,
            catalog.search_field,
            catalog.text_input,
        );
        catalog.button = test_button_theme_scaled(3.0);
        crate::catalog_tests::replace_uniform_control_catalog(
            cx,
            catalog.floating(crate::FloatingSurfaceTheme::default(), controls),
        )
        .expect("open modal should accept replacement metrics");
    });
    cx.run_until_parked();
    let footer = cx
        .debug_bounds("modal-footer-1")
        .expect("footer should remain");
    let proceed = cx
        .debug_bounds("modal-action-host-continue")
        .expect("continue should remain");
    let cancel = cx
        .debug_bounds("modal-action-host-cancel")
        .expect("cancel should remain");
    assert!(
        bounds_contains(footer, proceed)
            && bounds_contains(footer, cancel)
            && proceed.top() == cancel.top(),
        "smaller floating actions must share a row despite larger Window metrics: footer={footer:?}, continue={proceed:?}, cancel={cancel:?}"
    );
}

#[gpui::test]
fn long_cjk_decision_labels_wrap_inside_growing_hitboxes(cx: &mut TestAppContext) {
    let window = open_action_geometry_window(
        cx,
        size(px(560.0), px(700.0)),
        TextDirection::LeftToRight,
        ModalMetrics::new(px(440.0), px(480.0), px(640.0)),
        1.0,
        vec![
            ModalAction::new(
                "save",
                concat!(
                    "変更内容を安全に保存して作業を続ける前に、",
                    "関連するすべての設定と未保存の情報を確認し、",
                    "現在のワークスペースに影響する変更内容をもう一度確認してから、",
                    "この操作を完了する",
                ),
                ModalActionRole::Affirmative,
                "cjk-save",
            )
            .default_action(true),
            ModalAction::new(
                "replace",
                "既存の設定を確認してから置き換える",
                ModalActionRole::Auxiliary,
                "cjk-replace",
            ),
            ModalAction::new(
                "cancel",
                "変更を破棄せずにこの操作を取り消す",
                ModalActionRole::Cancel,
                "cjk-cancel",
            ),
        ],
    );
    let root = window.root(cx).expect("geometry root should exist");
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    cx.update(|window, cx| root.update(cx, |root, cx| root.present(window, cx)));
    cx.run_until_parked();
    let footer = cx
        .debug_bounds("modal-footer-1")
        .expect("footer should render");
    let actions = [
        "modal-action-cjk-save",
        "modal-action-cjk-replace",
        "modal-action-cjk-cancel",
    ]
    .map(|selector| cx.debug_bounds(selector).expect("CJK action should render"));
    let ordinary_height = px(24.0);

    assert!(
        actions
            .iter()
            .all(|action| bounds_contains(footer, *action))
            && actions
                .iter()
                .any(|action| action.size.height > ordinary_height),
        "CJK action hitboxes {actions:?} did not wrap inside {footer:?}"
    );
}

#[gpui::test]
fn right_to_left_horizontal_footer_mirrors_decision_order(cx: &mut TestAppContext) {
    let window = open_action_geometry_window(
        cx,
        size(px(640.0), px(700.0)),
        TextDirection::RightToLeft,
        ModalMetrics::new(px(440.0), px(480.0), px(640.0)),
        1.0,
        vec![
            ModalAction::new("save", "Save", ModalActionRole::Affirmative, "rtl-save")
                .default_action(true),
            ModalAction::new("cancel", "Cancel", ModalActionRole::Cancel, "rtl-cancel"),
        ],
    );
    let root = window.root(cx).expect("geometry root should exist");
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    cx.update(|window, cx| root.update(cx, |root, cx| root.present(window, cx)));
    cx.run_until_parked();
    let save = cx
        .debug_bounds("modal-action-rtl-save")
        .expect("Save should render");
    let cancel = cx
        .debug_bounds("modal-action-rtl-cancel")
        .expect("Cancel should render");

    assert!(
        save.left() < cancel.left(),
        "RTL bounds were save={save:?}, cancel={cancel:?}"
    );
}

#[gpui::test]
fn left_to_right_horizontal_footer_anchors_decisions_at_logical_trailing(cx: &mut TestAppContext) {
    let metrics = ModalMetrics::new(px(440.0), px(480.0), px(640.0));
    let window = open_action_geometry_window(
        cx,
        size(px(640.0), px(700.0)),
        TextDirection::LeftToRight,
        metrics,
        1.0,
        vec![
            ModalAction::new(
                "save",
                "Save",
                ModalActionRole::Affirmative,
                "ltr-edge-save",
            )
            .default_action(true),
            ModalAction::new(
                "cancel",
                "Cancel",
                ModalActionRole::Cancel,
                "ltr-edge-cancel",
            ),
        ],
    );
    let root = window.root(cx).expect("geometry root should exist");
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    cx.update(|window, cx| root.update(cx, |root, cx| root.present(window, cx)));
    cx.run_until_parked();
    let footer = cx
        .debug_bounds("modal-footer-1")
        .expect("footer should render");
    let save = cx
        .debug_bounds("modal-action-ltr-edge-save")
        .expect("Save should render");
    let trailing_gap = footer.right() - save.right();

    assert!(
        trailing_gap >= metrics.surface_padding
            && trailing_gap <= metrics.surface_padding + px(1.0),
        "LTR decisions had trailing gap {trailing_gap:?} inside {footer:?}"
    );
}

#[gpui::test]
fn right_to_left_horizontal_footer_anchors_decisions_at_logical_trailing(cx: &mut TestAppContext) {
    let metrics = ModalMetrics::new(px(440.0), px(480.0), px(640.0));
    let window = open_action_geometry_window(
        cx,
        size(px(640.0), px(700.0)),
        TextDirection::RightToLeft,
        metrics,
        1.0,
        vec![
            ModalAction::new(
                "save",
                "Save",
                ModalActionRole::Affirmative,
                "rtl-edge-save",
            )
            .default_action(true),
            ModalAction::new(
                "cancel",
                "Cancel",
                ModalActionRole::Cancel,
                "rtl-edge-cancel",
            ),
        ],
    );
    let root = window.root(cx).expect("geometry root should exist");
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    cx.update(|window, cx| root.update(cx, |root, cx| root.present(window, cx)));
    cx.run_until_parked();
    let footer = cx
        .debug_bounds("modal-footer-1")
        .expect("footer should render");
    let save = cx
        .debug_bounds("modal-action-rtl-edge-save")
        .expect("Save should render");
    let trailing_gap = save.left() - footer.left();

    assert!(
        trailing_gap >= metrics.surface_padding
            && trailing_gap <= metrics.surface_padding + px(1.0),
        "RTL decisions had trailing gap {trailing_gap:?} inside {footer:?}"
    );
}

#[gpui::test]
fn short_compact_dialog_follows_content_below_its_height_cap(cx: &mut TestAppContext) {
    install_test_catalogs(cx);
    let metrics = ModalMetrics::new(px(360.0), px(480.0), px(640.0));
    cx.set_global(test_modal_theme(metrics));
    let window = cx
        .foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.0), px(0.0)),
                        size(px(800.0), px(700.0)),
                    ))),
                    ..WindowOptions::default()
                },
                |_, cx| {
                    let body = cx.new(|_| DialogGeometryBody { tall: false });
                    cx.new(|_| DialogGeometryFixture {
                        body,
                        title: "Compact Dialog".into(),
                        description: "A short scoped task.".into(),
                        actions: vec![
                            ModalAction::new(
                                "save",
                                "Save",
                                ModalActionRole::Affirmative,
                                "short-dialog-save",
                            )
                            .default_action(true),
                            ModalAction::new(
                                "cancel",
                                "Cancel",
                                ModalActionRole::Cancel,
                                "short-dialog-cancel",
                            ),
                        ],
                        size: DialogSize::Compact,
                        presentation: None,
                    })
                },
            )
        }))
        .unwrap_or_else(|error| panic!("short Dialog window failed: {error}"));
    let root = window.root(cx).expect("short Dialog root should exist");
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    cx.update(|window, cx| root.update(cx, |root, cx| root.present(window, cx)));
    cx.run_until_parked();
    let surface = cx
        .debug_bounds("modal-surface-1")
        .expect("Dialog surface should render");
    let header = cx
        .debug_bounds("modal-header")
        .expect("Dialog header should render");
    let body = cx
        .debug_bounds("modal-body-viewport")
        .expect("Dialog body should render");
    let footer = cx
        .debug_bounds("modal-footer-1")
        .expect("Dialog footer should render");

    assert!(
        surface.size.height < metrics.dialog_height_cap()
            && bounds_contains(surface, header)
            && bounds_contains(surface, body)
            && bounds_contains(surface, footer)
            && header.bottom() <= body.top()
            && body.bottom() <= footer.top(),
        "surface={surface:?}, header={header:?}, body={body:?}, footer={footer:?}, cap={:?}",
        metrics.dialog_height_cap()
    );
}

#[gpui::test]
fn short_progress_dialog_follows_content_below_its_height_cap(cx: &mut TestAppContext) {
    install_test_catalogs(cx);
    let metrics = ModalMetrics::new(px(360.0), px(480.0), px(640.0));
    cx.set_global(test_modal_theme(metrics));
    let window = cx
        .foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.0), px(0.0)),
                        size(px(800.0), px(700.0)),
                    ))),
                    ..WindowOptions::default()
                },
                |_, cx| cx.new(|_| ProgressGeometryFixture { handle: None }),
            )
        }))
        .unwrap_or_else(|error| panic!("short ProgressDialog window failed: {error}"));
    let root = window
        .root(cx)
        .expect("short ProgressDialog root should exist");
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    cx.update(|window, cx| root.update(cx, |root, cx| root.present(window, cx)));
    cx.run_until_parked();
    let surface = cx
        .debug_bounds("modal-surface-1")
        .expect("ProgressDialog surface should render");
    let header = cx
        .debug_bounds("modal-header")
        .expect("ProgressDialog header should render");
    let body = cx
        .debug_bounds("modal-body-viewport")
        .expect("ProgressDialog body should render");
    let status = cx
        .debug_bounds("modal-progress-status")
        .expect("ProgressDialog status should render");
    let detail = cx
        .debug_bounds("modal-progress-detail")
        .expect("ProgressDialog detail region should render");
    let footer = cx
        .debug_bounds("modal-footer-1")
        .expect("ProgressDialog footer should render");

    assert!(
        surface.size.height < metrics.progress_height_cap()
            && bounds_contains(surface, header)
            && bounds_contains(surface, body)
            && bounds_contains(surface, footer)
            && bounds_contains(body, status)
            && bounds_contains(body, detail),
        "surface={surface:?}, header={header:?}, body={body:?}, status={status:?}, detail={detail:?}, footer={footer:?}, cap={:?}",
        metrics.progress_height_cap()
    );
}

/// A Dialog body taller than its viewport shows the overlay scrollbar briefly before anyone
/// scrolls, so the person can tell there is more below.
#[gpui::test]
fn an_overflowing_dialog_body_shows_its_scrollbar_before_scrolling(cx: &mut TestAppContext) {
    install_test_catalogs(cx);
    cx.set_global(test_modal_theme(ModalMetrics::new(
        px(360.0),
        px(480.0),
        px(640.0),
    )));
    let window = cx
        .foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.0), px(0.0)),
                        size(px(480.0), px(320.0)),
                    ))),
                    ..WindowOptions::default()
                },
                |_, cx| {
                    let body = cx.new(|_| DialogGeometryBody { tall: true });
                    cx.new(|_| DialogGeometryFixture {
                        body,
                        title: "Review".into(),
                        description: "Everything below needs a look.".into(),
                        actions: vec![ModalAction::new(
                            "cancel",
                            "Done",
                            ModalActionRole::Cancel,
                            "overflowing-dialog-done",
                        )],
                        size: DialogSize::Compact,
                        presentation: None,
                    })
                },
            )
        }))
        .unwrap_or_else(|error| panic!("overflowing Dialog window failed: {error}"));
    let root = window
        .root(cx)
        .expect("overflowing Dialog root should exist");
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    cx.update(|window, cx| root.update(cx, |root, cx| root.present(window, cx)));
    cx.run_until_parked();

    let body = cx
        .debug_bounds("modal-body-viewport")
        .expect("Dialog body should render");
    let end = cx
        .debug_bounds("geometry-dialog-body-end")
        .expect("body end should render");
    assert!(end.bottom() > body.bottom(), "the body overflows");
    let thumb = cx
        .debug_bounds("modal-body-scrollbar-thumb")
        .expect("an overflowing body shows its scrollbar without scrolling");
    assert!(bounds_contains(body, thumb));
}

#[gpui::test]
fn constrained_scaled_dialog_reaches_long_header_body_and_every_action_vertically(
    cx: &mut TestAppContext,
) {
    install_test_catalogs(cx);
    let metrics = ModalMetrics::new(px(360.0), px(480.0), px(640.0)).scaled(1.5);
    cx.set_global(test_button_theme_scaled(1.5));
    cx.set_global(test_modal_theme(metrics));
    let window = cx
        .foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.0), px(0.0)),
                        size(px(320.0), px(240.0)),
                    ))),
                    ..WindowOptions::default()
                },
                |_, cx| {
                    let body = cx.new(|_| DialogGeometryBody { tall: true });
                    cx.new(|_| DialogGeometryFixture {
                        body,
                        title: "保存する前にすべての設定内容を確認してください".into(),
                        description:
                            "入力した値を保持したまま、必要な項目と選択肢を最後まで確認できます。"
                                .into(),
                        actions: vec![
                            ModalAction::new(
                                "save",
                                "すべての変更内容を安全に保存して続ける",
                                ModalActionRole::Affirmative,
                                "constrained-dialog-save",
                            )
                            .default_action(true),
                            ModalAction::new(
                                "review",
                                "既存の設定をもう一度詳しく確認する",
                                ModalActionRole::Auxiliary,
                                "constrained-dialog-review",
                            ),
                            ModalAction::new(
                                "cancel",
                                "入力内容を失わずにこの操作を取り消す",
                                ModalActionRole::Cancel,
                                "constrained-dialog-cancel",
                            ),
                        ],
                        size: DialogSize::Compact,
                        presentation: None,
                    })
                },
            )
        }))
        .unwrap_or_else(|error| panic!("constrained Dialog window failed: {error}"));
    let root = window
        .root(cx)
        .expect("constrained Dialog root should exist");
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    cx.update(|window, cx| root.update(cx, |root, cx| root.present(window, cx)));
    cx.run_until_parked();
    let surface = cx
        .debug_bounds("modal-surface-1")
        .expect("Dialog surface should render");
    let header = cx
        .debug_bounds("modal-header")
        .expect("Dialog header should render");
    let body = cx
        .debug_bounds("modal-body-viewport")
        .expect("Dialog body should render");
    let footer = cx
        .debug_bounds("modal-footer-1")
        .expect("Dialog footer should render");
    assert!(
        bounds_contains(surface, header)
            && bounds_contains(surface, body)
            && bounds_contains(surface, footer)
            && body.size.height > px(0.0)
            && header.bottom() <= body.top()
            && body.bottom() <= footer.top(),
        "surface={surface:?}, header={header:?}, body={body:?}, footer={footer:?}"
    );

    let mut header_top_reached = [false; 2];
    let mut header_bottom_reached = [false; 2];
    for _ in 0..20 {
        for ((top_reached, bottom_reached), selector) in header_top_reached
            .iter_mut()
            .zip(header_bottom_reached.iter_mut())
            .zip(["modal-header-title", "modal-header-description"])
        {
            let content = cx
                .debug_bounds(selector)
                .expect("header content should render");
            assert!(
                bounds_horizontally_contain(header, content),
                "{selector} escaped horizontally: {content:?} outside {header:?}"
            );
            *top_reached |= content.top() >= header.top() && content.top() < header.bottom();
            *bottom_reached |=
                content.bottom() > header.top() && content.bottom() <= header.bottom();
        }
        cx.simulate_event(ScrollEvent {
            position: header.center(),
            delta: ScrollDelta::Pixels(point(px(0.0), px(-12.0))),
            modifiers: Modifiers::default(),
            touch_phase: TouchPhase::Moved,
            source: gpui::ScrollSource::Pointer,
        });
        cx.run_until_parked();
    }

    let mut body_top_reached = [false; 2];
    let mut body_bottom_reached = [false; 2];
    for _ in 0..40 {
        for ((top_reached, bottom_reached), selector) in body_top_reached
            .iter_mut()
            .zip(body_bottom_reached.iter_mut())
            .zip(["geometry-dialog-body-start", "geometry-dialog-body-end"])
        {
            let content = cx
                .debug_bounds(selector)
                .expect("body marker should render");
            assert!(
                bounds_horizontally_contain(body, content),
                "{selector} escaped horizontally: {content:?} outside {body:?}"
            );
            *top_reached |= content.top() >= body.top() && content.top() < body.bottom();
            *bottom_reached |= content.bottom() > body.top() && content.bottom() <= body.bottom();
        }
        cx.simulate_event(ScrollEvent {
            position: body.center(),
            delta: ScrollDelta::Pixels(point(px(0.0), px(-12.0))),
            modifiers: Modifiers::default(),
            touch_phase: TouchPhase::Moved,
            source: gpui::ScrollSource::Pointer,
        });
        cx.run_until_parked();
    }
    let thumb = cx
        .debug_bounds("modal-body-scrollbar-thumb")
        .expect("a scrolled Dialog body should reveal the overlay scrollbar");
    assert!(
        bounds_contains(body, thumb),
        "the body scrollbar escaped its viewport: {thumb:?} outside {body:?}"
    );
    assert_eq!(
        crate::a11y_testing::A11yTree::read(&mut cx).node("Dialog content")["aria"]["role"],
        "ScrollBar"
    );

    let action_selectors = [
        "modal-action-constrained-dialog-save",
        "modal-action-constrained-dialog-review",
        "modal-action-constrained-dialog-cancel",
    ];
    let mut actions_reached = [false; 3];
    for step in 0..24 {
        for (reached, selector) in actions_reached.iter_mut().zip(action_selectors) {
            let action = cx
                .debug_bounds(selector)
                .expect("Dialog action should render");
            assert!(
                bounds_horizontally_contain(footer, action),
                "{selector} escaped horizontally: {action:?} outside {footer:?}"
            );
            *reached |= bounds_contains(footer, action);
        }
        let direction = if step < 12 { 64.0 } else { -64.0 };
        cx.simulate_event(ScrollEvent {
            position: footer.center(),
            delta: ScrollDelta::Pixels(point(px(0.0), px(direction))),
            modifiers: Modifiers::default(),
            touch_phase: TouchPhase::Moved,
            source: gpui::ScrollSource::Pointer,
        });
        cx.run_until_parked();
    }

    assert!(
        header_top_reached.into_iter().all(|reached| reached)
            && header_bottom_reached.into_iter().all(|reached| reached)
            && body_top_reached.into_iter().all(|reached| reached)
            && body_bottom_reached.into_iter().all(|reached| reached)
            && actions_reached.into_iter().all(|reached| reached),
        "header_top={header_top_reached:?}, header_bottom={header_bottom_reached:?}, body_top={body_top_reached:?}, body_bottom={body_bottom_reached:?}, actions={actions_reached:?}"
    );
}

#[gpui::test]
fn constrained_scaled_alert_reaches_long_title_message_and_actions_vertically(
    cx: &mut TestAppContext,
) {
    install_test_catalogs(cx);
    let metrics = ModalMetrics::new(px(360.0), px(480.0), px(640.0)).scaled(1.5);
    cx.set_global(test_button_theme_scaled(1.5));
    cx.set_global(test_modal_theme(metrics));
    let window = cx.foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.0), px(0.0)),
                        size(px(300.0), px(230.0)),
                    ))),
                    ..WindowOptions::default()
                },
                |_, cx| {
                    cx.new(|_| LongAlertGeometryFixture {
                        title: "続行する前に重要な変更内容をすべて確認してください".into(),
                        message: "この操作には複数の重要な手順が含まれています。表示されている情報を最後まで確認してから、続行するか取り消すかを選択してください。入力済みの情報は取り消しても保持されます。"
                            .into(),
                        presentation: None,
                    })
                },
            )
        }))
        .unwrap_or_else(|error| panic!("constrained Alert window failed: {error}"));
    let root = window
        .root(cx)
        .expect("constrained Alert root should exist");
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    cx.update(|window, cx| root.update(cx, |root, cx| root.present(window, cx)));
    cx.run_until_parked();
    let surface = cx
        .debug_bounds("modal-surface-1")
        .expect("Alert surface should render");
    let header = cx
        .debug_bounds("modal-header")
        .expect("Alert header should render");
    let body = cx
        .debug_bounds("modal-body-viewport")
        .expect("Alert body should render");
    let footer = cx
        .debug_bounds("modal-footer-1")
        .expect("Alert footer should render");
    assert!(
        bounds_contains(surface, header)
            && bounds_contains(surface, body)
            && bounds_contains(surface, footer)
            && body.size.height > px(0.0),
        "surface={surface:?}, header={header:?}, body={body:?}, footer={footer:?}"
    );

    let mut title_top_reached = false;
    let mut title_bottom_reached = false;
    for _ in 0..20 {
        let title = cx
            .debug_bounds("modal-header-title")
            .expect("Alert title should render");
        assert!(bounds_horizontally_contain(header, title));
        title_top_reached |= title.top() >= header.top() && title.top() < header.bottom();
        title_bottom_reached |= title.bottom() > header.top() && title.bottom() <= header.bottom();
        cx.simulate_event(ScrollEvent {
            position: header.center(),
            delta: ScrollDelta::Pixels(point(px(0.0), px(-12.0))),
            modifiers: Modifiers::default(),
            touch_phase: TouchPhase::Moved,
            source: gpui::ScrollSource::Pointer,
        });
        cx.run_until_parked();
    }

    let mut message_top_reached = false;
    let mut message_bottom_reached = false;
    for _ in 0..32 {
        let message = cx
            .debug_bounds("modal-alert-message")
            .expect("Alert message should render");
        assert!(
            bounds_horizontally_contain(body, message),
            "message escaped horizontally: {message:?} outside {body:?}"
        );
        message_top_reached |= message.top() >= body.top() && message.top() < body.bottom();
        message_bottom_reached |=
            message.bottom() > body.top() && message.bottom() <= body.bottom();
        cx.simulate_event(ScrollEvent {
            position: body.center(),
            delta: ScrollDelta::Pixels(point(px(0.0), px(-12.0))),
            modifiers: Modifiers::default(),
            touch_phase: TouchPhase::Moved,
            source: gpui::ScrollSource::Pointer,
        });
        cx.run_until_parked();
    }

    let selectors = [
        "modal-action-long-alert-continue",
        "modal-action-long-alert-cancel",
    ];
    let mut actions_reached = [false; 2];
    for _ in 0..12 {
        for (reached, selector) in actions_reached.iter_mut().zip(selectors) {
            let action = cx
                .debug_bounds(selector)
                .expect("Alert action should render");
            assert!(bounds_horizontally_contain(footer, action));
            *reached |= bounds_contains(footer, action);
        }
        cx.simulate_event(ScrollEvent {
            position: footer.center(),
            delta: ScrollDelta::Pixels(point(px(0.0), px(-64.0))),
            modifiers: Modifiers::default(),
            touch_phase: TouchPhase::Moved,
            source: gpui::ScrollSource::Pointer,
        });
        cx.run_until_parked();
    }

    assert!(
        title_top_reached
            && title_bottom_reached
            && message_top_reached
            && message_bottom_reached
            && actions_reached.into_iter().all(|reached| reached),
        "title_top={title_top_reached}, title_bottom={title_bottom_reached}, message_top={message_top_reached}, message_bottom={message_bottom_reached}, actions={actions_reached:?}"
    );
}

#[gpui::test]
fn tiny_width_keeps_wrapped_action_hitboxes_inside_the_footer(cx: &mut TestAppContext) {
    let window = open_action_geometry_window(
        cx,
        size(px(220.0), px(600.0)),
        TextDirection::LeftToRight,
        ModalMetrics::new(px(440.0), px(480.0), px(640.0)),
        1.0,
        vec![
            ModalAction::new(
                "continue",
                "Continue safely",
                ModalActionRole::Affirmative,
                "tiny-continue",
            )
            .default_action(true),
            ModalAction::new(
                "cancel",
                "Cancel operation",
                ModalActionRole::Cancel,
                "tiny-cancel",
            ),
        ],
    );
    let root = window.root(cx).expect("geometry root should exist");
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    cx.update(|window, cx| root.update(cx, |root, cx| root.present(window, cx)));
    cx.run_until_parked();
    let surface = cx
        .debug_bounds("modal-surface-1")
        .expect("tiny modal surface");
    assert_eq!(surface.size.width, px(188.0));
    assert!(surface.left() >= px(16.0) && surface.right() <= px(204.0));
    let footer = cx
        .debug_bounds("modal-footer-1")
        .expect("footer should render");
    let actions = ["modal-action-tiny-continue", "modal-action-tiny-cancel"].map(|selector| {
        cx.debug_bounds(selector)
            .expect("tiny action should render")
    });

    assert!(
        actions
            .into_iter()
            .all(|action| bounds_contains(footer, action)),
        "tiny action bounds {actions:?} escaped {footer:?}"
    );
}

#[gpui::test]
fn scaled_metrics_keep_actions_wrapped_and_reachable(cx: &mut TestAppContext) {
    let metrics = ModalMetrics::new(px(440.0), px(480.0), px(640.0)).scaled(1.75);
    let window = open_action_geometry_window(
        cx,
        size(px(900.0), px(1000.0)),
        TextDirection::LeftToRight,
        metrics,
        1.75,
        vec![
            ModalAction::new(
                "continue",
                "Continue with the complete operation",
                ModalActionRole::Affirmative,
                "scaled-continue",
            )
            .default_action(true),
            ModalAction::new(
                "cancel",
                "Cancel without losing entered values",
                ModalActionRole::Cancel,
                "scaled-cancel",
            ),
        ],
    );
    let root = window.root(cx).expect("geometry root should exist");
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    cx.update(|window, cx| root.update(cx, |root, cx| root.present(window, cx)));
    cx.run_until_parked();
    let footer = cx
        .debug_bounds("modal-footer-1")
        .expect("footer should render");
    let actions = ["modal-action-scaled-continue", "modal-action-scaled-cancel"].map(|selector| {
        cx.debug_bounds(selector)
            .expect("scaled action should render")
    });

    assert!(
        actions
            .iter()
            .all(|action| bounds_contains(footer, *action))
            && actions.iter().all(|action| action.size.height >= px(42.0)),
        "scaled action bounds {actions:?} escaped {footer:?}"
    );
}

#[gpui::test]
fn short_height_footer_scroll_reaches_every_action_without_horizontal_escape(
    cx: &mut TestAppContext,
) {
    let window = open_action_geometry_window(
        cx,
        size(px(520.0), px(180.0)),
        TextDirection::LeftToRight,
        ModalMetrics::new(px(440.0), px(480.0), px(640.0)),
        1.0,
        vec![
            ModalAction::new(
                "save",
                "Save all localized changes and continue",
                ModalActionRole::Affirmative,
                "short-save",
            )
            .default_action(true),
            ModalAction::new(
                "replace",
                "Review and replace the existing configuration",
                ModalActionRole::Auxiliary,
                "short-replace",
            ),
            ModalAction::new(
                "cancel",
                "Cancel while retaining all entered values",
                ModalActionRole::Cancel,
                "short-cancel",
            ),
        ],
    );
    let root = window.root(cx).expect("geometry root should exist");
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    cx.update(|window, cx| root.update(cx, |root, cx| root.present(window, cx)));
    cx.run_until_parked();
    let surface = cx
        .debug_bounds("modal-surface-1")
        .expect("short modal surface");
    assert!(surface.top() >= px(16.0) && surface.bottom() <= px(180.0));
    assert!(surface.size.height <= px(148.0));
    let selectors = [
        "modal-action-short-save",
        "modal-action-short-replace",
        "modal-action-short-cancel",
    ];
    let mut reached = [false; 3];
    for _ in 0..24 {
        let footer = cx
            .debug_bounds("modal-footer-1")
            .expect("footer should render");
        for (reached, selector) in reached.iter_mut().zip(selectors) {
            let action = cx.debug_bounds(selector).expect("action should render");
            assert!(
                action.left() >= footer.left() && action.right() <= footer.right(),
                "{selector} escaped horizontally: {action:?} outside {footer:?}"
            );
            *reached |= bounds_contains(footer, action);
        }
        cx.simulate_event(ScrollEvent {
            position: footer.center(),
            delta: ScrollDelta::Pixels(point(px(0.0), px(-20.0))),
            modifiers: Modifiers::default(),
            touch_phase: TouchPhase::Moved,
            source: gpui::ScrollSource::Pointer,
        });
        cx.run_until_parked();
    }

    assert!(
        reached.into_iter().all(|reached| reached),
        "reached={reached:?}"
    );
}

#[gpui::test]
fn determinate_fraction_and_indeterminate_activity_preserve_modal_geometry(
    cx: &mut TestAppContext,
) {
    install_test_catalogs(cx);
    let window = cx
        .foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.0), px(0.0)),
                        size(px(600.0), px(500.0)),
                    ))),
                    ..WindowOptions::default()
                },
                |_, cx| cx.new(|_| ProgressGeometryFixture { handle: None }),
            )
        }))
        .unwrap_or_else(|error| panic!("progress geometry window failed: {error}"));
    let root = window
        .root(cx)
        .expect("progress geometry root should exist");
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    cx.update(|window, cx| root.update(cx, |root, cx| root.present(window, cx)));
    cx.run_until_parked();
    let track = cx
        .debug_bounds("modal-progress-track")
        .expect("progress track should render");
    let stable_before = (
        cx.debug_bounds("modal-surface-1")
            .expect("progress surface should render"),
        cx.debug_bounds("modal-header")
            .expect("progress header should render"),
        cx.debug_bounds("modal-body-viewport")
            .expect("progress body should render"),
        cx.debug_bounds("modal-progress-status")
            .expect("progress status should render"),
        cx.debug_bounds("modal-progress-detail")
            .expect("progress detail region should render"),
        track,
        cx.debug_bounds("modal-footer-1")
            .expect("progress footer should render"),
    );
    let indeterminate = cx
        .debug_bounds("modal-progress-activity")
        .expect("indeterminate activity should render");
    let handle = root
        .read_with(&cx, |root, _| root.handle.clone())
        .expect("progress handle should be retained");
    cx.update(|window, cx| {
        handle
            .update(
                ProgressDialogUpdate::new()
                    .status("Processing the next bounded stage")
                    .detail(Some("The operation remains cancellable."))
                    .progress(ProgressState::Determinate(
                        DeterminateProgress::new(0.35)
                            .expect("thirty-five percent should be finite"),
                    )),
                window,
                cx,
            )
            .expect("determinate progress should update");
    });
    cx.run_until_parked();
    let determinate = cx
        .debug_bounds("modal-progress-indicator")
        .expect("determinate indicator should render");
    let expected_width = track.size.width * 0.35;
    let stable_after = (
        cx.debug_bounds("modal-surface-1")
            .expect("progress surface should remain"),
        cx.debug_bounds("modal-header")
            .expect("progress header should remain"),
        cx.debug_bounds("modal-body-viewport")
            .expect("progress body should remain"),
        cx.debug_bounds("modal-progress-status")
            .expect("progress status should remain"),
        cx.debug_bounds("modal-progress-detail")
            .expect("progress detail region should remain"),
        cx.debug_bounds("modal-progress-track")
            .expect("progress track should remain"),
        cx.debug_bounds("modal-footer-1")
            .expect("progress footer should remain"),
    );

    assert!(
        stable_after == stable_before
            && indeterminate.size.width == track.size.width
            && (determinate.size.width - expected_width).abs() < px(1.0)
            && determinate.size.width < indeterminate.size.width,
        "before={stable_before:?}, after={stable_after:?}, track={track:?}, indeterminate={indeterminate:?}, determinate={determinate:?}"
    );
}

#[gpui::test]
fn maximum_status_update_preserves_surface_track_and_cancel_bounds(cx: &mut TestAppContext) {
    install_test_catalogs(cx);
    let window = cx
        .foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.0), px(0.0)),
                        size(px(600.0), px(500.0)),
                    ))),
                    ..WindowOptions::default()
                },
                |_, cx| cx.new(|_| ProgressGeometryFixture { handle: None }),
            )
        }))
        .unwrap_or_else(|error| panic!("progress geometry window failed: {error}"));
    let root = window
        .root(cx)
        .expect("progress geometry root should exist");
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    cx.update(|window, cx| root.update(cx, |root, cx| root.present(window, cx)));
    cx.run_until_parked();
    let before = (
        cx.debug_bounds("modal-surface-1")
            .expect("surface should render"),
        cx.debug_bounds("modal-progress-track")
            .expect("track should render"),
        cx.debug_bounds("modal-action-stable-cancel")
            .expect("Cancel should render"),
    );
    let handle = root
        .read_with(&cx, |root, _| root.handle.clone())
        .expect("progress handle should be retained");
    let maximum_multiline_status = "进\n".repeat(MAX_PROGRESS_STATUS_CHARACTERS / 2);
    cx.update(|window, cx| {
        handle
            .update(
                ProgressDialogUpdate::new().status(maximum_multiline_status),
                window,
                cx,
            )
            .expect("maximum accepted status should update");
    });
    cx.run_until_parked();
    let after = (
        cx.debug_bounds("modal-surface-1")
            .expect("surface should remain"),
        cx.debug_bounds("modal-progress-track")
            .expect("track should remain"),
        cx.debug_bounds("modal-action-stable-cancel")
            .expect("Cancel should remain"),
    );

    assert_eq!(after, before);
}

#[gpui::test]
fn modal_initial_focus_and_space_activate_the_policy_target(cx: &mut TestAppContext) {
    let (_, _, outcome, cx) = alert_window(cx);

    cx.simulate_event(KeyDownEvent {
        keystroke: Keystroke::parse("space").unwrap_or_default(),
        prefer_character_input: false,
        is_held: false,
    });
    cx.simulate_event(KeyUpEvent {
        keystroke: Keystroke::parse("space").unwrap_or_default(),
    });
    cx.run_until_parked();

    assert!(
        matches!(
            outcome.borrow().as_ref(),
            Some(AlertOutcome::Activated {
                action_id: "save",
                source: ModalActivationSource::Space,
                ..
            })
        ),
        "unexpected outcome: {:?}",
        outcome.borrow().as_ref()
    );
}

#[gpui::test]
fn destructive_alert_focuses_safe_cancel_and_return_activates_it(cx: &mut TestAppContext) {
    install_test_catalogs(cx);
    let outcome = Rc::new(RefCell::new(None));
    let root_outcome = outcome.clone();
    let (root, cx) = cx.add_window_view(move |_, cx| AlertFixture {
        invoker: cx.focus_handle().tab_stop(true),
        underlay_activations: Rc::new(Cell::new(0)),
        outcome: root_outcome,
        presentation: None,
    });
    cx.update(|window, cx| {
        window.activate_window();
        let focus = root.read(cx).invoker.clone();
        focus.focus(window, cx);
        root.update(cx, |root, cx| {
            let outcome = root.outcome.clone();
            root.presentation = Some(
                Alert::new(
                    ModalId::new("destructive-alert-focus"),
                    "Delete selected workspace",
                    "Delete Workspace",
                    "This action cannot be undone.",
                    vec![
                        ModalAction::new(
                            "delete",
                            "Delete",
                            ModalActionRole::Affirmative,
                            "destructive-alert-delete",
                        )
                        .with_intent(ModalActionIntent::Destructive),
                        ModalAction::new(
                            "cancel",
                            "Cancel",
                            ModalActionRole::Cancel,
                            "destructive-alert-cancel",
                        ),
                    ],
                )
                .present(window, cx, move |result, _| {
                    *outcome.borrow_mut() = Some(result);
                })
                .expect("destructive Alert should present"),
            );
        });
    });
    cx.run_until_parked();

    assert!(
        cx.debug_bounds("modal-action-destructive-alert-cancel-keyboard-focus")
            .is_some()
    );
    press_return(cx);

    assert!(matches!(
        outcome.borrow().as_ref(),
        Some(AlertOutcome::Activated {
            action_id: "cancel",
            source: ModalActivationSource::Return,
            ..
        })
    ));
}

#[gpui::test]
fn cancellable_progress_focuses_cancel_and_space_requests_cancellation(cx: &mut TestAppContext) {
    install_test_catalogs(cx);
    let outcome = Rc::new(RefCell::new(None));
    let root_outcome = outcome.clone();
    let (root, cx) = cx.add_window_view(move |_, cx| AlertFixture {
        invoker: cx.focus_handle().tab_stop(true),
        underlay_activations: Rc::new(Cell::new(0)),
        outcome: Rc::new(RefCell::new(None)),
        presentation: None,
    });
    cx.update(|window, cx| {
        window.activate_window();
        let focus = root.read(cx).invoker.clone();
        focus.focus(window, cx);
        root.update(cx, |_, cx| {
            ProgressDialog::new(
                ModalId::new("cancellable-progress-focus"),
                "Cancelling file update",
                "Updating Files",
                "Working",
                ProgressState::Indeterminate,
                ProgressCancellation::Cancellable(ModalAction::new(
                    "cancel",
                    "Cancel",
                    ModalActionRole::Cancel,
                    "cancellable-progress-cancel",
                )),
            )
            .present(
                window,
                cx,
                |_, _, _| ProgressCancelDecision::Allow,
                move |result, _| *root_outcome.borrow_mut() = Some(result),
            )
            .expect("cancellable ProgressDialog should present");
        });
    });
    cx.run_until_parked();

    press_space(cx);

    assert_eq!(
        *outcome.borrow(),
        Some(ProgressDialogOutcome::Cancelled {
            source: ModalActivationSource::Space,
        })
    );
}

#[gpui::test]
fn initially_disabled_progress_cancellation_is_inert_then_focuses_and_routes_after_enable(
    cx: &mut TestAppContext,
) {
    install_test_catalogs(cx);
    let requests = Rc::new(RefCell::new(Vec::new()));
    let outcomes = Rc::new(RefCell::new(Vec::new()));
    let root_requests = requests.clone();
    let root_outcomes = outcomes.clone();
    let (root, cx) = cx.add_window_view(|_, cx| AlertFixture {
        invoker: cx.focus_handle().tab_stop(true),
        underlay_activations: Rc::new(Cell::new(0)),
        outcome: Rc::new(RefCell::new(None)),
        presentation: None,
    });
    let handle = cx.update(|window, cx| {
        window.activate_window();
        root.update(cx, |_, cx| {
            ProgressDialog::new(
                ModalId::new("initially-disabled-progress"),
                "Cancellation starts unavailable",
                "Preparing Work",
                "Waiting",
                ProgressState::Indeterminate,
                ProgressCancellation::Cancellable(
                    ModalAction::new(
                        (),
                        "Cancel",
                        ModalActionRole::Cancel,
                        "initially-disabled-cancel",
                    )
                    .enabled(false),
                ),
            )
            .present(
                window,
                cx,
                move |source, _, _| {
                    root_requests.borrow_mut().push(source);
                    ProgressCancelDecision::Allow
                },
                move |outcome, _| root_outcomes.borrow_mut().push(outcome),
            )
            .expect("initially disabled cancellable ProgressDialog should present")
        })
    });
    cx.run_until_parked();
    let cancel = cx
        .debug_bounds("modal-action-initially-disabled-cancel")
        .expect("disabled Cancel action should render");

    cx.simulate_click(cancel.center(), Modifiers::default());
    cx.simulate_keystrokes("escape");
    press_space(cx);
    let initial = cx.update(|window, cx| {
        (
            super::super::core::tests::active_progress(window, cx),
            super::super::core::tests::active_progress_presentation_facts(window, cx),
            super::super::window_modal_is_open(window, cx),
        )
    });

    cx.update(|window, cx| {
        handle
            .update(
                ProgressDialogUpdate::new().cancellation_enabled(true),
                window,
                cx,
            )
            .expect("retained handle should enable cancellation");
    });
    cx.run_until_parked();
    press_space(cx);
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    assert!(
        requests.borrow().as_slice() == [ModalActivationSource::Space]
            && outcomes.borrow().as_slice()
                == [ProgressDialogOutcome::Cancelled {
                    source: ModalActivationSource::Space,
                }]
            && initial.0.is_some_and(|(_, progress, generation)| {
                progress.cancellation_capable && !progress.cancellation_enabled && generation == 0
            })
            && initial.1 == Some((false, 1))
            && initial.2
            && !cx.update(|window, cx| super::super::window_modal_is_open(window, cx))
    );
}

#[gpui::test]
fn programmatic_progress_should_omit_an_empty_action_footer(cx: &mut TestAppContext) {
    install_test_catalogs(cx);
    let (root, cx) = cx.add_window_view(|_, cx| AlertFixture {
        invoker: cx.focus_handle().tab_stop(true),
        underlay_activations: Rc::new(Cell::new(0)),
        outcome: Rc::new(RefCell::new(None)),
        presentation: None,
    });
    let handle = cx.update(|window, cx| {
        window.activate_window();
        root.update(cx, |_, cx| {
            ProgressDialog::<()>::new(
                ModalId::new("programmatic-progress-no-footer"),
                "Completing required work",
                "Completing Work",
                "Working",
                ProgressState::Indeterminate,
                ProgressCancellation::programmatic_only(Duration::from_secs(30)),
            )
            .present(
                window,
                cx,
                |_, _, _| ProgressCancelDecision::Deny,
                |_, _| {},
            )
            .expect("programmatic ProgressDialog should present")
        })
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("modal-surface-1").is_some());
    assert!(
        cx.debug_bounds("modal-footer-1").is_none(),
        "a ProgressDialog without actions must not reserve an empty footer"
    );
    cx.update(|window, cx| {
        handle
            .complete(window, cx)
            .expect("progress should complete");
    });
}

#[gpui::test]
fn programmatic_progress_surface_owns_contained_focus_without_underlay_escape(
    cx: &mut TestAppContext,
) {
    install_test_catalogs(cx);
    let (root, cx) = cx.add_window_view(|_, cx| AlertFixture {
        invoker: cx.focus_handle().tab_stop(true),
        underlay_activations: Rc::new(Cell::new(0)),
        outcome: Rc::new(RefCell::new(None)),
        presentation: None,
    });
    let invoker = root.read_with(cx, |root, _| root.invoker.clone());
    let handle = cx.update(|window, cx| {
        window.activate_window();
        invoker.focus(window, cx);
        root.update(cx, |_, cx| {
            ProgressDialog::<()>::new(
                ModalId::new("programmatic-progress-focus"),
                "Completing required work",
                "Completing Work",
                "Working",
                ProgressState::Indeterminate,
                ProgressCancellation::programmatic_only(Duration::from_secs(30)),
            )
            .present(
                window,
                cx,
                |_, _, _| ProgressCancelDecision::Deny,
                |_, _| {},
            )
            .expect("programmatic ProgressDialog should present")
        })
    });
    cx.run_until_parked();

    let initial_is_contained = cx.update(|window, cx| {
        super::super::core::focused_modal_parent(window, cx).is_some()
            && !invoker.is_focused(window)
    });
    cx.simulate_keystrokes("tab shift-tab escape");
    press_space(cx);
    let remains_contained = cx.update(|window, cx| {
        super::super::core::focused_modal_parent(window, cx).is_some()
            && !invoker.is_focused(window)
            && super::super::window_modal_is_open(window, cx)
    });

    assert!(initial_is_contained && remains_contained);
    cx.update(|window, cx| {
        handle
            .complete(window, cx)
            .expect("programmatic ProgressDialog should complete");
    });
}

#[gpui::test]
fn modal_survives_when_the_caller_does_not_retain_its_dismissal_handle(cx: &mut TestAppContext) {
    install_test_catalogs(cx);
    let (root, cx) = cx.add_window_view(|_, cx| AlertFixture {
        invoker: cx.focus_handle().tab_stop(true),
        underlay_activations: Rc::new(Cell::new(0)),
        outcome: Rc::new(RefCell::new(None)),
        presentation: None,
    });
    cx.update(|window, cx| {
        root.update(cx, |root, cx| {
            let outcome = root.outcome.clone();
            Alert::new(
                ModalId::new("unretained-alert"),
                "Unretained alert",
                "Unretained Alert",
                "The window-owned presentation must retain itself.",
                vec![
                    ModalAction::new("ok", "OK", ModalActionRole::Affirmative, "ok")
                        .default_action(true),
                ],
            )
            .present(window, cx, move |result, _| {
                *outcome.borrow_mut() = Some(result);
            })
            .expect("alert should present");
        });
    });
    cx.run_until_parked();

    assert!(cx.update(|window, cx| super::super::window_modal_is_open(window, cx)));
    assert!(cx.debug_bounds("modal-surface-1").is_some());
}

#[gpui::test]
fn alert_suppression_is_keyboard_reachable_and_returned(cx: &mut TestAppContext) {
    install_test_catalogs(cx);
    let outcome = Rc::new(RefCell::new(None));
    let root_outcome = outcome.clone();
    let (root, cx) = cx.add_window_view(move |_, cx| AlertFixture {
        invoker: cx.focus_handle().tab_stop(true),
        underlay_activations: Rc::new(Cell::new(0)),
        outcome: root_outcome,
        presentation: None,
    });
    cx.update(|window, cx| {
        root.update(cx, |root, cx| {
            let outcome = root.outcome.clone();
            root.presentation = Some(
                Alert::new(
                    ModalId::new("suppression-alert"),
                    "Suppression alert",
                    "Save Changes",
                    "Choose whether to save the current changes.",
                    vec![
                        ModalAction::new("save", "Save", ModalActionRole::Affirmative, "save")
                            .default_action(true),
                    ],
                )
                .suppression(AlertSuppression::new("Do not ask again", false))
                .present(window, cx, move |result, _| {
                    *outcome.borrow_mut() = Some(result);
                })
                .expect("suppression alert should present"),
            );
        });
    });
    cx.run_until_parked();

    cx.simulate_keystrokes("shift-tab");
    cx.run_until_parked();
    press_space(cx);
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();

    assert!(
        matches!(
            outcome.borrow().as_ref(),
            Some(AlertOutcome::Activated {
                action_id: "save",
                source: ModalActivationSource::Return,
                suppression_selected: Some(true),
                ..
            })
        ),
        "unexpected outcome: {:?}",
        outcome.borrow().as_ref()
    );
}

#[gpui::test]
fn stale_progress_handle_clone_cannot_overwrite_a_newer_update(cx: &mut TestAppContext) {
    install_test_catalogs(cx);
    let (root, cx) = cx.add_window_view(|_, cx| AlertFixture {
        invoker: cx.focus_handle().tab_stop(true),
        underlay_activations: Rc::new(Cell::new(0)),
        outcome: Rc::new(RefCell::new(None)),
        presentation: None,
    });
    let handle = cx.update(|window, cx| {
        root.update(cx, |_, cx| {
            ProgressDialog::<()>::new(
                ModalId::new("stale-progress-update"),
                "Updating files",
                "Updating Files",
                "Starting",
                ProgressState::Indeterminate,
                ProgressCancellation::programmatic_only(Duration::from_secs(30)),
            )
            .present(
                window,
                cx,
                |_, _, _| super::super::ProgressCancelDecision::Deny,
                |_, _| {},
            )
            .expect("progress should present")
        })
    });
    let stale = handle.clone();
    cx.update(|window, cx| {
        handle
            .update(ProgressDialogUpdate::new().status("Newer"), window, cx)
            .expect("first update should succeed");
    });

    let result = cx
        .update(|window, cx| stale.update(ProgressDialogUpdate::new().status("Older"), window, cx));

    assert_eq!(
        result,
        Err(ModalUpdateError::StaleUpdate {
            attempted: 0,
            current: 1,
        })
    );
}

#[gpui::test]
fn active_programmatic_progress_rejects_cancellation_and_keeps_escape_inert(
    cx: &mut TestAppContext,
) {
    install_test_catalogs(cx);
    let progress_outcome = Rc::new(RefCell::new(None));
    let root_progress_outcome = progress_outcome.clone();
    let (root, cx) = cx.add_window_view(|_, cx| AlertFixture {
        invoker: cx.focus_handle().tab_stop(true),
        underlay_activations: Rc::new(Cell::new(0)),
        outcome: Rc::new(RefCell::new(None)),
        presentation: None,
    });
    let handle = cx.update(|window, cx| {
        root.update(cx, |_, cx| {
            ProgressDialog::<()>::new(
                ModalId::new("active-programmatic-progress"),
                "Completing required work",
                "Completing Work",
                "Working",
                ProgressState::Indeterminate,
                ProgressCancellation::programmatic_only(Duration::from_secs(30)),
            )
            .present(
                window,
                cx,
                |_, _, _| ProgressCancelDecision::Deny,
                move |outcome, _| *root_progress_outcome.borrow_mut() = Some(outcome),
            )
            .expect("programmatic progress should present")
        })
    });
    cx.run_until_parked();

    let update_result = cx.update(|window, cx| {
        handle.update(
            ProgressDialogUpdate::new().cancellation_enabled(true),
            window,
            cx,
        )
    });
    cx.run_until_parked();
    let before_escape = cx.update(|window, cx| {
        (
            super::super::core::tests::active_progress(window, cx),
            super::super::core::tests::active_progress_presentation_facts(window, cx),
            super::super::window_modal_is_open(window, cx),
        )
    });
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    assert!(
        update_result == Err(ModalUpdateError::CancellationNotSupported)
            && before_escape.0.is_some_and(|(_, progress, generation)| {
                !progress.cancellation_capable && !progress.cancellation_enabled && generation == 0
            })
            && before_escape.1 == Some((false, 0))
            && before_escape.2
            && cx.debug_bounds("modal-action-cancel").is_none()
            && progress_outcome.borrow().is_none()
            && cx.update(|window, cx| super::super::window_modal_is_open(window, cx))
    );
}

#[gpui::test]
fn programmatic_progress_completion_restores_ordinary_predecessor_focus(cx: &mut TestAppContext) {
    install_test_catalogs(cx);
    let (root, cx) = cx.add_window_view(|_, cx| AlertFixture {
        invoker: cx.focus_handle().tab_stop(true),
        underlay_activations: Rc::new(Cell::new(0)),
        outcome: Rc::new(RefCell::new(None)),
        presentation: None,
    });
    let invoker = root.read_with(cx, |root, _| root.invoker.clone());
    let handle = cx.update(|window, cx| {
        window.activate_window();
        invoker.focus(window, cx);
        root.update(cx, |_, cx| {
            ProgressDialog::<()>::new(
                ModalId::new("predecessor-progress"),
                "Restoring predecessor focus",
                "Working",
                "Waiting",
                ProgressState::Indeterminate,
                ProgressCancellation::programmatic_only(Duration::from_secs(30)),
            )
            .present(
                window,
                cx,
                |_, _, _| ProgressCancelDecision::Deny,
                |_, _| {},
            )
            .expect("programmatic ProgressDialog should present")
        })
    });
    cx.run_until_parked();

    cx.update(|window, cx| {
        handle
            .complete(window, cx)
            .expect("programmatic ProgressDialog should complete");
    });
    cx.run_until_parked();

    assert!(cx.update(|window, _| invoker.is_focused(window)));
}

#[gpui::test]
fn inactive_modal_close_defers_exact_predecessor_restoration_until_reactivation(
    cx: &mut TestAppContext,
) {
    install_test_catalogs(cx);
    let (root, cx) = cx.add_window_view(DeferredRestorationFixture::new);
    let (invoker, invoker_focuses, unrelated_focuses) = root.read_with(cx, |root, _| {
        (
            root.invoker.clone().expect("rendered invoker should exist"),
            root.invoker_focuses.clone(),
            root.unrelated_focuses.clone(),
        )
    });
    let presentation = cx.update(|window, cx| {
        window.activate_window();
        invoker.focus(window, cx);
        root.update(cx, |root, cx| root.present(window, cx));
        root.read(cx)
            .presentation
            .clone()
            .expect("Alert presentation should be retained")
    });
    cx.run_until_parked();
    let focus_count_before_close = invoker_focuses.get();

    cx.deactivate_window();
    cx.update(|window, cx| {
        presentation
            .dismiss(window, cx)
            .expect("inactive Alert should dismiss");
    });
    cx.run_until_parked();
    let focus_count_while_inactive = invoker_focuses.get();
    let invoker_focused_while_inactive = cx.update(|window, _| invoker.is_focused(window));

    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();

    assert!(
        focus_count_while_inactive == focus_count_before_close
            && invoker_focuses.get() == focus_count_before_close + 1
            && unrelated_focuses.get() == 0
            && !invoker_focused_while_inactive
            && cx.update(|window, _| invoker.is_focused(window)),
    );
}

#[gpui::test]
fn removed_predecessor_is_not_restored_or_replaced_by_unrelated_focus(cx: &mut TestAppContext) {
    install_test_catalogs(cx);
    let (root, cx) = cx.add_window_view(DeferredRestorationFixture::new);
    let (invoker, unrelated, unrelated_focuses) = root.read_with(cx, |root, _| {
        (
            root.invoker.clone().expect("rendered invoker should exist"),
            root.unrelated.clone(),
            root.unrelated_focuses.clone(),
        )
    });
    let removed_invoker = invoker.downgrade();
    let presentation = cx.update(|window, cx| {
        window.activate_window();
        invoker.focus(window, cx);
        root.update(cx, |root, cx| root.present(window, cx));
        root.read(cx)
            .presentation
            .clone()
            .expect("Alert presentation should be retained")
    });
    cx.run_until_parked();
    root.update(cx, |root, cx| {
        root.invoker = None;
        cx.notify();
    });
    cx.run_until_parked();

    cx.deactivate_window();
    cx.update(|window, cx| {
        presentation
            .dismiss(window, cx)
            .expect("inactive Alert should dismiss after invoker removal");
    });
    cx.run_until_parked();
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();

    assert!(
        removed_invoker.upgrade().is_some()
            && !cx.update(|window, _| invoker.is_focused(window))
            && unrelated_focuses.get() == 0
            && !cx.update(|window, _| unrelated.is_focused(window)),
    );
}

#[gpui::test]
fn queued_programmatic_progress_rejects_cancellation_and_stays_inert_after_promotion(
    cx: &mut TestAppContext,
) {
    let (root, _, _, cx) = alert_window(cx);
    let blocker = root
        .read_with(cx, |root, _| root.presentation.clone())
        .expect("active Alert should be retained");
    let progress_outcome = Rc::new(RefCell::new(None));
    let root_progress_outcome = progress_outcome.clone();
    let handle = cx.update(|window, cx| {
        root.update(cx, |_, cx| {
            ProgressDialog::<()>::new(
                ModalId::new("queued-programmatic-progress"),
                "Completing queued required work",
                "Completing Queued Work",
                "Waiting",
                ProgressState::Indeterminate,
                ProgressCancellation::programmatic_only(Duration::from_secs(30)),
            )
            .present(
                window,
                cx,
                |_, _, _| ProgressCancelDecision::Deny,
                move |outcome, _| *root_progress_outcome.borrow_mut() = Some(outcome),
            )
            .expect("programmatic progress should queue")
        })
    });
    let update_result = cx.update(|window, cx| {
        handle.update(
            ProgressDialogUpdate::new().cancellation_enabled(true),
            window,
            cx,
        )
    });
    cx.update(|window, cx| {
        blocker.dismiss(window, cx).expect("blocker should close");
    });
    cx.run_until_parked();
    let promoted = cx.update(|window, cx| {
        (
            super::super::core::tests::active_progress(window, cx),
            super::super::core::tests::active_progress_presentation_facts(window, cx),
        )
    });
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    assert_eq!(
        (
            update_result,
            promoted.0.map(|(presentation, progress, generation)| (
                presentation,
                progress.cancellation_capable,
                progress.cancellation_enabled,
                generation,
            )),
            promoted.1,
            *progress_outcome.borrow(),
            cx.update(|window, cx| super::super::window_modal_is_open(window, cx)),
        ),
        (
            Err(ModalUpdateError::CancellationNotSupported),
            Some((handle.presentation_id(), false, false, 0)),
            Some((false, 0)),
            None,
            true,
        )
    );
}

#[gpui::test]
fn active_programmatic_only_deadline_expires_once_at_exact_interval(cx: &mut TestAppContext) {
    install_test_catalogs(cx);
    let outcomes = Rc::new(RefCell::new(Vec::new()));
    let lifecycle = Rc::new(RefCell::new(Vec::new()));
    let root_outcomes = outcomes.clone();
    let root_lifecycle = lifecycle.clone();
    let (root, cx) = cx.add_window_view(|_, cx| AlertFixture {
        invoker: cx.focus_handle().tab_stop(true),
        underlay_activations: Rc::new(Cell::new(0)),
        outcome: Rc::new(RefCell::new(None)),
        presentation: None,
    });
    let handle = cx.update(|window, cx| {
        window.activate_window();
        root.update(cx, |_, cx| {
            ProgressDialog::<()>::new(
                ModalId::new("active-programmatic-deadline"),
                "Active bounded operation",
                "Active Operation",
                "Working",
                ProgressState::Indeterminate,
                ProgressCancellation::programmatic_only(Duration::from_secs(5)),
            )
            .present_with_lifecycle(
                window,
                cx,
                |_, _, _| ProgressCancelDecision::Deny,
                move |outcome, _| root_outcomes.borrow_mut().push(outcome),
                move |event, _| root_lifecycle.borrow_mut().push(*event),
            )
            .expect("programmatic-only ProgressDialog should present")
        })
    });
    cx.run_until_parked();

    assert_eq!(
        lifecycle.borrow().as_slice(),
        [ModalLifecycleEvent::Opened(handle.presentation_id())]
    );
    assert!(outcomes.borrow().is_empty());

    cx.executor()
        .advance_clock(Duration::from_secs(5) - Duration::from_millis(1));
    cx.run_until_parked();

    assert!(outcomes.borrow().is_empty());
    assert_eq!(
        lifecycle.borrow().as_slice(),
        [ModalLifecycleEvent::Opened(handle.presentation_id())]
    );
    assert!(cx.update(|window, cx| super::super::window_modal_is_open(window, cx)));

    cx.executor().advance_clock(Duration::from_millis(1));
    cx.run_until_parked();
    let stale_update = cx.update(|window, cx| {
        handle.update(ProgressDialogUpdate::new().status("Too late"), window, cx)
    });
    let duplicate_terminal = cx.update(|window, cx| handle.complete(window, cx));
    cx.executor().advance_clock(Duration::from_secs(5));
    cx.run_until_parked();

    assert_eq!(
        (
            outcomes.borrow().clone(),
            lifecycle.borrow().clone(),
            stale_update,
            duplicate_terminal,
            cx.update(|window, cx| super::super::window_modal_is_open(window, cx)),
        ),
        (
            vec![ProgressDialogOutcome::DeadlineExpired],
            vec![
                ModalLifecycleEvent::Opened(handle.presentation_id()),
                ModalLifecycleEvent::Closing(handle.presentation_id()),
                ModalLifecycleEvent::Closed(
                    handle.presentation_id(),
                    ModalCloseReason::DeadlineExpired,
                ),
            ],
            Err(ModalUpdateError::Closed),
            Err(ModalTerminalOutcomeError::AlreadyDelivered),
            false,
        )
    );
}

#[gpui::test]
fn queued_progress_programmatic_only_deadline_starts_at_promotion(cx: &mut TestAppContext) {
    let (root, _, _, cx) = alert_window(cx);
    let blocker = root
        .read_with(cx, |root, _| root.presentation.clone())
        .expect("active Alert should be retained");
    let outcomes = Rc::new(RefCell::new(Vec::new()));
    let lifecycle = Rc::new(RefCell::new(Vec::new()));
    let root_outcomes = outcomes.clone();
    let root_lifecycle = lifecycle.clone();
    let handle = cx.update(|window, cx| {
        root.update(cx, |_, cx| {
            ProgressDialog::<()>::new(
                ModalId::new("queued-programmatic-deadline"),
                "Queued bounded operation",
                "Queued Operation",
                "Waiting",
                ProgressState::Indeterminate,
                ProgressCancellation::programmatic_only(Duration::from_secs(5)),
            )
            .present_with_lifecycle(
                window,
                cx,
                |_, _, _| ProgressCancelDecision::Deny,
                move |outcome, _| root_outcomes.borrow_mut().push(outcome),
                move |event, _| root_lifecycle.borrow_mut().push(*event),
            )
            .expect("programmatic-only ProgressDialog should queue")
        })
    });

    cx.executor().advance_clock(Duration::from_secs(6));
    cx.run_until_parked();

    assert!(outcomes.borrow().is_empty());
    assert!(lifecycle.borrow().is_empty());
    assert!(cx.update(|window, cx| super::super::window_modal_is_open(window, cx)));

    cx.update(|window, cx| {
        blocker.dismiss(window, cx).expect("blocker should close");
    });
    cx.run_until_parked();

    assert!(outcomes.borrow().is_empty());
    assert_eq!(
        lifecycle.borrow().as_slice(),
        [ModalLifecycleEvent::Opened(handle.presentation_id())]
    );

    cx.executor()
        .advance_clock(Duration::from_secs(5) - Duration::from_millis(1));
    cx.run_until_parked();

    assert!(outcomes.borrow().is_empty());
    assert_eq!(
        lifecycle.borrow().as_slice(),
        [ModalLifecycleEvent::Opened(handle.presentation_id())]
    );
    assert!(cx.update(|window, cx| super::super::window_modal_is_open(window, cx)));

    cx.executor().advance_clock(Duration::from_millis(1));
    cx.run_until_parked();
    let duplicate_terminal = cx.update(|window, cx| handle.fail(window, cx));
    cx.executor().advance_clock(Duration::from_secs(5));
    cx.run_until_parked();

    assert_eq!(
        (
            outcomes.borrow().clone(),
            lifecycle.borrow().clone(),
            duplicate_terminal,
            cx.update(|window, cx| super::super::window_modal_is_open(window, cx)),
        ),
        (
            vec![ProgressDialogOutcome::DeadlineExpired],
            vec![
                ModalLifecycleEvent::Opened(handle.presentation_id()),
                ModalLifecycleEvent::Closing(handle.presentation_id()),
                ModalLifecycleEvent::Closed(
                    handle.presentation_id(),
                    ModalCloseReason::DeadlineExpired,
                ),
            ],
            Err(ModalTerminalOutcomeError::AlreadyDelivered),
            false,
        )
    );
}

#[gpui::test]
fn queued_initially_disabled_progress_enables_and_routes_escape_after_promotion(
    cx: &mut TestAppContext,
) {
    let (root, _, _, cx) = alert_window(cx);
    let blocker = root
        .read_with(cx, |root, _| root.presentation.clone())
        .expect("active Alert should be retained");
    let requests = Rc::new(Cell::new(0));
    let outcomes = Rc::new(RefCell::new(Vec::new()));
    let root_requests = requests.clone();
    let root_outcomes = outcomes.clone();
    let handle = cx.update(|window, cx| {
        root.update(cx, |_, cx| {
            ProgressDialog::new(
                ModalId::new("queued-initially-disabled-progress"),
                "Queued cancellation starts unavailable",
                "Queued Work",
                "Waiting",
                ProgressState::Indeterminate,
                ProgressCancellation::Cancellable(
                    ModalAction::new(
                        (),
                        "Cancel",
                        ModalActionRole::Cancel,
                        "queued-initially-disabled-cancel",
                    )
                    .enabled(false),
                ),
            )
            .present(
                window,
                cx,
                move |_, _, _| {
                    root_requests.set(root_requests.get() + 1);
                    ProgressCancelDecision::Allow
                },
                move |outcome, _| root_outcomes.borrow_mut().push(outcome),
            )
            .expect("initially disabled ProgressDialog should queue")
        })
    });
    cx.update(|window, cx| {
        handle
            .update(
                ProgressDialogUpdate::new()
                    .status("Enabled while queued")
                    .cancellation_enabled(true),
                window,
                cx,
            )
            .expect("queued cancellation should enable");
        blocker.dismiss(window, cx).expect("blocker should close");
    });
    cx.run_until_parked();
    let promoted = cx.update(|window, cx| {
        (
            super::super::core::tests::active_progress(window, cx)
                .expect("updated ProgressDialog should promote"),
            super::super::core::tests::active_progress_presentation_facts(window, cx),
        )
    });

    cx.simulate_keystrokes("escape escape");
    cx.run_until_parked();

    assert!(
        promoted.0.0 == handle.presentation_id()
            && promoted.0.1.status.as_ref() == "Enabled while queued"
            && promoted.0.1.cancellation_capable
            && promoted.0.1.cancellation_enabled
            && promoted.0.2 == 1
            && promoted.1 == Some((true, 1))
            && requests.get() == 1
            && outcomes.borrow().as_slice()
                == [ProgressDialogOutcome::Cancelled {
                    source: ModalActivationSource::Escape,
                }]
            && !cx.update(|window, cx| super::super::window_modal_is_open(window, cx))
    );
}

#[gpui::test]
fn queued_progress_update_should_transfer_runtime_and_generation_on_promotion(
    cx: &mut TestAppContext,
) {
    let (root, _, _, cx) = alert_window(cx);
    let blocker = root
        .read_with(cx, |root, _| root.presentation.clone())
        .expect("active Alert should be retained");
    let outcomes = Rc::new(RefCell::new(Vec::new()));
    let lifecycle = Rc::new(RefCell::new(Vec::new()));
    let handle = cx.update(|window, cx| {
        root.update(cx, |root, cx| {
            root.queue_progress(
                "queued-progress-update",
                outcomes.clone(),
                lifecycle.clone(),
                window,
                cx,
            )
        })
    });
    let stale = handle.clone();
    let determinate = DeterminateProgress::new(0.625).expect("progress should normalize");
    cx.update(|window, cx| {
        handle
            .update(
                ProgressDialogUpdate::new()
                    .status("Updated while queued")
                    .detail(Some("Retained detail"))
                    .progress(ProgressState::Determinate(determinate))
                    .cancellation_enabled(false),
                window,
                cx,
            )
            .expect("queued update should succeed");
    });
    let stale_result = cx.update(|window, cx| {
        stale.update(ProgressDialogUpdate::new().status("Obsolete"), window, cx)
    });
    cx.update(|window, cx| {
        blocker.dismiss(window, cx).expect("blocker should close");
    });
    cx.run_until_parked();
    let promoted = cx.update(|window, cx| {
        super::super::core::tests::active_progress(window, cx)
            .expect("updated ProgressDialog should promote")
    });
    cx.update(|window, cx| {
        handle
            .update(
                ProgressDialogUpdate::new().status("Updated after promotion"),
                window,
                cx,
            )
            .expect("promoted handle should retain its update generation");
    });

    assert!(
        stale_result
            == Err(ModalUpdateError::StaleUpdate {
                attempted: 0,
                current: 1,
            })
            && promoted.0 == handle.presentation_id()
            && promoted.1.status.as_ref() == "Updated while queued"
            && promoted.1.detail.as_ref().map(|detail| detail.as_ref()) == Some("Retained detail")
            && promoted.1.progress == ProgressState::Determinate(determinate)
            && !promoted.1.cancellation_enabled
            && promoted.2 == 1
            && lifecycle.borrow().as_slice()
                == [ModalLifecycleEvent::Opened(handle.presentation_id())]
            && outcomes.borrow().is_empty()
    );
}

#[gpui::test]
fn queued_progress_complete_should_deliver_completed_and_only_closed_once(cx: &mut TestAppContext) {
    let (root, _, _, cx) = alert_window(cx);
    let outcomes = Rc::new(RefCell::new(Vec::new()));
    let lifecycle = Rc::new(RefCell::new(Vec::new()));
    let handle = cx.update(|window, cx| {
        root.update(cx, |root, cx| {
            root.queue_progress(
                "queued-progress-complete",
                outcomes.clone(),
                lifecycle.clone(),
                window,
                cx,
            )
        })
    });
    cx.update(|window, cx| {
        handle
            .complete(window, cx)
            .expect("queued completion should succeed");
    });
    let duplicate = cx.update(|window, cx| handle.fail(window, cx));

    assert_eq!(
        (
            outcomes.borrow().clone(),
            lifecycle.borrow().clone(),
            duplicate,
        ),
        (
            vec![ProgressDialogOutcome::Completed],
            vec![ModalLifecycleEvent::Closed(
                handle.presentation_id(),
                super::super::ModalCloseReason::Programmatic,
            )],
            Err(ModalTerminalOutcomeError::AlreadyDelivered),
        )
    );
}

#[gpui::test]
fn queued_progress_fail_should_deliver_failed_and_only_closed(cx: &mut TestAppContext) {
    let (root, _, _, cx) = alert_window(cx);
    let outcomes = Rc::new(RefCell::new(Vec::new()));
    let lifecycle = Rc::new(RefCell::new(Vec::new()));
    let handle = cx.update(|window, cx| {
        root.update(cx, |root, cx| {
            root.queue_progress(
                "queued-progress-fail",
                outcomes.clone(),
                lifecycle.clone(),
                window,
                cx,
            )
        })
    });
    cx.update(|window, cx| {
        handle
            .fail(window, cx)
            .expect("queued failure should succeed");
    });

    assert_eq!(
        (outcomes.borrow().clone(), lifecycle.borrow().clone(),),
        (
            vec![ProgressDialogOutcome::Failed],
            vec![ModalLifecycleEvent::Closed(
                handle.presentation_id(),
                super::super::ModalCloseReason::Programmatic,
            )],
        )
    );
}

#[gpui::test]
fn queued_progress_dismiss_should_deliver_dismissal_and_only_closed(cx: &mut TestAppContext) {
    let (root, _, _, cx) = alert_window(cx);
    let outcomes = Rc::new(RefCell::new(Vec::new()));
    let lifecycle = Rc::new(RefCell::new(Vec::new()));
    let handle = cx.update(|window, cx| {
        root.update(cx, |root, cx| {
            root.queue_progress(
                "queued-progress-dismiss",
                outcomes.clone(),
                lifecycle.clone(),
                window,
                cx,
            )
        })
    });
    cx.update(|window, cx| {
        handle
            .dismiss(window, cx)
            .expect("queued dismissal should succeed");
    });

    assert_eq!(
        (outcomes.borrow().clone(), lifecycle.borrow().clone(),),
        (
            vec![ProgressDialogOutcome::ProgrammaticDismissal],
            vec![ModalLifecycleEvent::Closed(
                handle.presentation_id(),
                super::super::ModalCloseReason::Programmatic,
            )],
        )
    );
}

struct ActiveAlertCaller;

impl ActiveAlertCaller {
    fn present(
        &mut self,
        outcome: Rc<RefCell<Option<AlertOutcome<&'static str>>>>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        Alert::new(
            ModalId::new("removed-active-alert-caller"),
            "Caller-owned alert",
            "Caller-owned Alert",
            "This alert closes when its caller is removed.",
            vec![
                ModalAction::new(
                    "save",
                    "Save",
                    ModalActionRole::Affirmative,
                    "removed-active-alert-save",
                )
                .default_action(true),
                ModalAction::new(
                    "cancel",
                    "Cancel",
                    ModalActionRole::Cancel,
                    "removed-active-alert-cancel",
                ),
            ],
        )
        .suppression(AlertSuppression::new("Do not ask again", false))
        .present(window, cx, move |result, _| {
            *outcome.borrow_mut() = Some(result);
        })
        .expect("caller-owned Alert should present");
    }
}

#[gpui::test]
fn caller_removal_cancels_active_suppression_press(cx: &mut TestAppContext) {
    let (root, _, _, cx) = alert_window(cx);
    let first = root
        .read_with(cx, |root, _| root.presentation.clone())
        .expect("fixture alert should have a handle");
    cx.update(|window, cx| {
        first
            .dismiss(window, cx)
            .expect("fixture alert should dismiss");
    });
    cx.run_until_parked();

    let outcome = Rc::new(RefCell::new(None));
    let caller_outcome = outcome.clone();
    let caller = cx.update(|window, cx| {
        let caller = cx.new(|_| ActiveAlertCaller);
        caller.update(cx, |caller, cx| caller.present(caller_outcome, window, cx));
        caller
    });
    cx.run_until_parked();
    let suppression = cx
        .debug_bounds("modal-alert-suppression")
        .expect("caller-owned suppression should render");
    cx.simulate_mouse_down(
        suppression.center(),
        MouseButton::Left,
        Modifiers::default(),
    );

    drop(caller);
    cx.update(|_, _| {});
    cx.run_until_parked();
    cx.simulate_mouse_up(
        suppression.center(),
        MouseButton::Left,
        Modifiers::default(),
    );

    assert!(matches!(
        outcome.borrow().as_ref(),
        Some(AlertOutcome::Dismissed {
            reason: super::super::ModalCloseReason::OwnerRemoved,
            suppression_selected: Some(false),
        })
    ));
}

struct QueuedProgressCaller;

impl QueuedProgressCaller {
    fn present(
        &mut self,
        outcomes: Rc<RefCell<Vec<ProgressDialogOutcome>>>,
        lifecycle: Rc<RefCell<Vec<ModalLifecycleEvent>>>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> super::super::ProgressDialogHandle {
        ProgressDialog::<()>::new(
            ModalId::new("removed-caller-progress"),
            "Caller-owned queued operation",
            "Queued Operation",
            "Waiting",
            ProgressState::Indeterminate,
            ProgressCancellation::programmatic_only(Duration::from_secs(30)),
        )
        .present_with_lifecycle(
            window,
            cx,
            |_, _, _| super::super::ProgressCancelDecision::Deny,
            move |outcome, _| outcomes.borrow_mut().push(outcome),
            move |event, _| lifecycle.borrow_mut().push(*event),
        )
        .expect("caller-owned ProgressDialog should queue")
    }
}

#[gpui::test]
fn caller_removal_should_resolve_exact_queued_progress_without_opening(cx: &mut TestAppContext) {
    let (_, _, _, cx) = alert_window(cx);
    let outcomes = Rc::new(RefCell::new(Vec::new()));
    let lifecycle = Rc::new(RefCell::new(Vec::new()));
    let (caller, handle) = cx.update(|window, cx| {
        let caller = cx.new(|_| QueuedProgressCaller);
        let handle = caller.update(cx, |caller, cx| {
            caller.present(outcomes.clone(), lifecycle.clone(), window, cx)
        });
        (caller, handle)
    });

    drop(caller);
    cx.update(|_, _| {});
    cx.run_until_parked();
    let terminal = cx.update(|window, cx| handle.complete(window, cx));

    assert_eq!(
        (
            outcomes.borrow().clone(),
            lifecycle.borrow().clone(),
            terminal,
        ),
        (
            vec![ProgressDialogOutcome::OwnerRemoved],
            vec![ModalLifecycleEvent::Closed(
                handle.presentation_id(),
                super::super::ModalCloseReason::OwnerRemoved,
            )],
            Err(ModalTerminalOutcomeError::OwnerRemoved),
        )
    );
}

struct QueuedDialogCaller;

impl QueuedDialogCaller {
    fn present(
        &mut self,
        outcomes: Rc<RefCell<Vec<DialogOutcome<&'static str>>>>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> super::super::DialogCompletion {
        Dialog::new(
            ModalId::new("removed-caller-dialog"),
            "Caller-owned queued Dialog",
            "Queued Dialog",
            vec![
                ModalAction::new(
                    "save",
                    "Save",
                    ModalActionRole::Affirmative,
                    "removed-dialog-save",
                ),
                ModalAction::new(
                    "cancel",
                    "Cancel",
                    ModalActionRole::Cancel,
                    "removed-dialog-cancel",
                ),
            ],
            DialogInitialFocus::Action("save"),
        )
        .present(
            window,
            cx,
            |_, _, _| DialogCloseDecision::Pending,
            move |outcome, _| outcomes.borrow_mut().push(outcome),
        )
        .expect("caller-owned Dialog should queue")
    }
}

#[gpui::test]
fn caller_removal_resolves_queued_dialog_completion_exactly_once(cx: &mut TestAppContext) {
    let (_, _, _, cx) = alert_window(cx);
    let outcomes = Rc::new(RefCell::new(Vec::new()));
    let (caller, completion) = cx.update(|window, cx| {
        let caller = cx.new(|_| QueuedDialogCaller);
        let completion = caller.update(cx, |caller, cx| {
            caller.present(outcomes.clone(), window, cx)
        });
        (caller, completion)
    });

    drop(caller);
    cx.update(|_, _| {});
    cx.run_until_parked();
    let terminal = cx.update(|window, cx| completion.complete(window, None, cx));

    assert_eq!(
        (outcomes.borrow().clone(), terminal,),
        (
            vec![DialogOutcome::Dismissed(
                super::super::ModalCloseReason::OwnerRemoved,
            )],
            Err(ModalTerminalOutcomeError::OwnerRemoved),
        )
    );
}

#[gpui::test]
fn operating_system_window_removal_should_resolve_queued_progress_without_opening(
    cx: &mut TestAppContext,
) {
    let (root, _, _, cx) = alert_window(cx);
    let outcomes = Rc::new(RefCell::new(Vec::new()));
    let lifecycle = Rc::new(RefCell::new(Vec::new()));
    let handle = cx.update(|window, cx| {
        root.update(cx, |root, cx| {
            root.queue_progress(
                "removed-window-progress",
                outcomes.clone(),
                lifecycle.clone(),
                window,
                cx,
            )
        })
    });

    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();

    assert_eq!(
        (outcomes.borrow().clone(), lifecycle.borrow().clone(),),
        (
            vec![ProgressDialogOutcome::OwnerRemoved],
            vec![ModalLifecycleEvent::Closed(
                handle.presentation_id(),
                super::super::ModalCloseReason::OwnerRemoved,
            )],
        )
    );
}

#[gpui::test]
fn queued_progress_terminal_removal_should_preserve_surrounding_fifo_order(
    cx: &mut TestAppContext,
) {
    let (root, _, _, cx) = alert_window(cx);
    let blocker = root
        .read_with(cx, |root, _| root.presentation.clone())
        .expect("active Alert should be retained");
    let outcomes = Rc::new(RefCell::new(Vec::new()));
    let lifecycle = Rc::new(RefCell::new(Vec::new()));
    let progress = cx.update(|window, cx| {
        root.update(cx, |root, cx| {
            root.queue_progress(
                "fifo-progress",
                outcomes.clone(),
                lifecycle.clone(),
                window,
                cx,
            )
        })
    });
    cx.update(|window, cx| root.update(cx, |root, cx| root.present(window, cx)));
    let following = root
        .read_with(cx, |root, _| root.presentation.clone())
        .expect("following Alert should queue");

    cx.update(|window, cx| {
        progress
            .complete(window, cx)
            .expect("middle queued progress should complete");
        blocker.dismiss(window, cx).expect("blocker should close");
    });
    cx.run_until_parked();
    let current = cx.update(|window, cx| {
        super::super::core::current_modal_parent(window, cx).map(|parent| parent.presentation)
    });

    assert!(
        current == Some(following.presentation_id())
            && outcomes.borrow().as_slice() == [ProgressDialogOutcome::Completed]
            && lifecycle.borrow().as_slice()
                == [ModalLifecycleEvent::Closed(
                    progress.presentation_id(),
                    super::super::ModalCloseReason::Programmatic,
                )]
    );
}

struct PendingDialogFixture {
    requests: Rc<RefCell<Vec<&'static str>>>,
    completions: Rc<RefCell<Vec<(&'static str, DialogPendingCompletion)>>>,
    outcomes: Rc<RefCell<Vec<DialogOutcome<&'static str>>>>,
    presentation: Option<super::super::DialogCompletion>,
}

impl PendingDialogFixture {
    fn present(&mut self, window: &Window, cx: &mut Context<Self>) {
        let requests = self.requests.clone();
        let completions = self.completions.clone();
        let outcomes = self.outcomes.clone();
        self.presentation = Some(
            Dialog::new(
                ModalId::new("pending-dialog-fixture"),
                "Save changes",
                "Save Changes",
                vec![
                    ModalAction::new("save", "Save", ModalActionRole::Affirmative, "pending-save")
                        .default_action(true),
                    ModalAction::new(
                        "cancel",
                        "Cancel",
                        ModalActionRole::Cancel,
                        "pending-cancel",
                    ),
                ],
                DialogInitialFocus::Action("save"),
            )
            .present(
                window,
                cx,
                move |request, completion, _| {
                    let action = *request.action_id();
                    requests.borrow_mut().push(action);
                    completions.borrow_mut().push((action, completion));
                    DialogCloseDecision::Pending
                },
                move |outcome, _| outcomes.borrow_mut().push(outcome),
            )
            .expect("pending Dialog should present"),
        );
    }
}

impl Render for PendingDialogFixture {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        ModalLayer::new(div().size_full())
    }
}

type PendingDialogWindow<'a> = (
    Rc<RefCell<Vec<&'static str>>>,
    Rc<RefCell<Vec<(&'static str, DialogPendingCompletion)>>>,
    Rc<RefCell<Vec<DialogOutcome<&'static str>>>>,
    &'a mut VisualTestContext,
);

fn pending_dialog_window(cx: &mut TestAppContext) -> PendingDialogWindow<'_> {
    install_test_catalogs(cx);
    let requests = Rc::new(RefCell::new(Vec::new()));
    let completions = Rc::new(RefCell::new(Vec::new()));
    let outcomes = Rc::new(RefCell::new(Vec::new()));
    let root_requests = requests.clone();
    let root_completions = completions.clone();
    let root_outcomes = outcomes.clone();
    let (root, cx) = cx.add_window_view(move |_, _| PendingDialogFixture {
        requests: root_requests,
        completions: root_completions,
        outcomes: root_outcomes,
        presentation: None,
    });
    cx.update(|window, cx| {
        window.activate_window();
        root.update(cx, |root, cx| root.present(window, cx));
    });
    cx.run_until_parked();
    (requests, completions, outcomes, cx)
}

fn request_primary_and_nested_cancel(cx: &mut VisualTestContext) {
    press_return(cx);
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
}

#[gpui::test]
fn pointer_duplicate_cancel_should_not_repeat_callback_or_advance_attempt_generation(
    cx: &mut TestAppContext,
) {
    let (requests, _, _, cx) = pending_dialog_window(cx);
    press_return(cx);
    let cancel = cx
        .debug_bounds("modal-action-pending-cancel")
        .expect("Cancel should render");
    cx.simulate_click(cancel.center(), Modifiers::default());
    cx.run_until_parked();
    let generation_before_duplicate =
        cx.update(|window, cx| super::super::core::tests::close_attempt_generation(window, cx));

    cx.simulate_click(cancel.center(), Modifiers::default());
    cx.run_until_parked();
    let generation_after_duplicate =
        cx.update(|window, cx| super::super::core::tests::close_attempt_generation(window, cx));

    assert_eq!(
        (
            requests
                .borrow()
                .iter()
                .filter(|action| **action == "cancel")
                .count(),
            generation_before_duplicate,
            generation_after_duplicate,
        ),
        (1, Some(2), Some(2))
    );
}

#[gpui::test]
fn keyboard_duplicate_cancel_should_not_repeat_callback_or_advance_attempt_generation(
    cx: &mut TestAppContext,
) {
    let (requests, _, _, cx) = pending_dialog_window(cx);
    request_primary_and_nested_cancel(cx);
    let generation_before_duplicate =
        cx.update(|window, cx| super::super::core::tests::close_attempt_generation(window, cx));

    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    let generation_after_duplicate =
        cx.update(|window, cx| super::super::core::tests::close_attempt_generation(window, cx));

    assert_eq!(
        (
            requests
                .borrow()
                .iter()
                .filter(|action| **action == "cancel")
                .count(),
            generation_before_duplicate,
            generation_after_duplicate,
        ),
        (1, Some(2), Some(2))
    );
}

#[gpui::test]
fn nested_cancel_denial_should_restore_original_public_completion(cx: &mut TestAppContext) {
    let (_, completions, outcomes, cx) = pending_dialog_window(cx);
    request_primary_and_nested_cancel(cx);
    let primary = completions.borrow()[0].1.clone();
    let cancel = completions.borrow()[1].1.clone();

    cx.update(|window, cx| {
        cancel
            .deny(window, None, cx)
            .expect("nested Cancel denial should succeed");
        primary
            .allow(window, None, cx)
            .expect("original completion should remain authoritative");
    });
    cx.run_until_parked();

    assert!(matches!(
        outcomes.borrow().as_slice(),
        [DialogOutcome::Completed {
            action_id: "save",
            source: ModalActivationSource::Return,
        }]
    ));
}

#[gpui::test]
fn original_denial_should_preserve_nested_cancel_public_completion(cx: &mut TestAppContext) {
    let (_, completions, outcomes, cx) = pending_dialog_window(cx);
    request_primary_and_nested_cancel(cx);
    let primary = completions.borrow()[0].1.clone();
    let cancel = completions.borrow()[1].1.clone();

    cx.update(|window, cx| {
        primary
            .deny(window, None, cx)
            .expect("original denial should succeed");
        cancel
            .allow(window, None, cx)
            .expect("nested Cancel should remain authoritative");
    });
    cx.run_until_parked();

    assert!(matches!(
        outcomes.borrow().as_slice(),
        [DialogOutcome::Completed {
            action_id: "cancel",
            source: ModalActivationSource::Escape,
        }]
    ));
}

#[gpui::test]
fn original_allow_should_win_public_completion_race(cx: &mut TestAppContext) {
    let (_, completions, outcomes, cx) = pending_dialog_window(cx);
    request_primary_and_nested_cancel(cx);
    let primary = completions.borrow()[0].1.clone();
    let cancel = completions.borrow()[1].1.clone();

    let stale = cx.update(|window, cx| {
        primary
            .allow(window, None, cx)
            .expect("original allow should close");
        cancel.allow(window, None, cx)
    });
    cx.run_until_parked();

    assert!(
        stale == Err(ModalTerminalOutcomeError::AlreadyDelivered)
            && matches!(
                outcomes.borrow().as_slice(),
                [DialogOutcome::Completed {
                    action_id: "save",
                    source: ModalActivationSource::Return,
                }]
            )
    );
}

#[gpui::test]
fn nested_cancel_allow_should_win_public_completion_race(cx: &mut TestAppContext) {
    let (_, completions, outcomes, cx) = pending_dialog_window(cx);
    request_primary_and_nested_cancel(cx);
    let primary = completions.borrow()[0].1.clone();
    let cancel = completions.borrow()[1].1.clone();

    let stale = cx.update(|window, cx| {
        cancel
            .allow(window, None, cx)
            .expect("nested Cancel allow should close");
        primary.allow(window, None, cx)
    });
    cx.run_until_parked();

    assert!(
        stale == Err(ModalTerminalOutcomeError::AlreadyDelivered)
            && matches!(
                outcomes.borrow().as_slice(),
                [DialogOutcome::Completed {
                    action_id: "cancel",
                    source: ModalActivationSource::Escape,
                }]
            )
    );
}

#[gpui::test]
fn public_dialog_replacement_settles_before_open_and_preserves_stale_authority_and_fifo(
    cx: &mut TestAppContext,
) {
    install_test_catalogs(cx);
    let trace = Rc::new(RefCell::new(Vec::new()));
    let pending = Rc::new(RefCell::new(None));
    let result_count = Rc::new(Cell::new(0));
    let (root, cx) = cx.add_window_view(|_, cx| AlertFixture {
        invoker: cx.focus_handle().tab_stop(true),
        underlay_activations: Rc::new(Cell::new(0)),
        outcome: Rc::new(RefCell::new(None)),
        presentation: None,
    });
    let predecessor = cx.update(|window, cx| {
        let trace_for_action = trace.clone();
        let trace_for_result = trace.clone();
        let trace_for_lifecycle = trace.clone();
        let pending_for_action = pending.clone();
        let result_count = result_count.clone();
        root.update(cx, |_, cx| {
            Dialog::new(
                ModalId::new("replace-pending-dialog"),
                "Replace pending Dialog",
                "Pending Dialog",
                vec![
                    ModalAction::new(
                        "save",
                        "Save",
                        ModalActionRole::Affirmative,
                        "replace-pending-save",
                    )
                    .default_action(true),
                    ModalAction::new(
                        "cancel",
                        "Cancel",
                        ModalActionRole::Cancel,
                        "replace-pending-cancel",
                    ),
                ],
                DialogInitialFocus::Action("save"),
            )
            .present_with_lifecycle(
                window,
                cx,
                move |_, completion, _| {
                    trace_for_action.borrow_mut().push("predecessor:action");
                    *pending_for_action.borrow_mut() = Some(completion);
                    DialogCloseDecision::Pending
                },
                move |outcome, cx| {
                    assert_eq!(
                        outcome,
                        DialogOutcome::Dismissed(ModalCloseReason::Replaced)
                    );
                    trace_for_result.borrow_mut().push("predecessor:result");
                    result_count.set(result_count.get() + 1);
                    let marker = cx.new(|_| ());
                    drop(marker);
                },
                move |event, _| match event {
                    ModalLifecycleEvent::Opened(_) => {
                        trace_for_lifecycle.borrow_mut().push("predecessor:opened")
                    }
                    ModalLifecycleEvent::ActionRequested(_) => trace_for_lifecycle
                        .borrow_mut()
                        .push("predecessor:action-requested"),
                    ModalLifecycleEvent::Pending(_) => {
                        trace_for_lifecycle.borrow_mut().push("predecessor:pending")
                    }
                    ModalLifecycleEvent::Closing(_) => {
                        trace_for_lifecycle.borrow_mut().push("predecessor:closing")
                    }
                    ModalLifecycleEvent::Closed(_, ModalCloseReason::Replaced) => {
                        trace_for_lifecycle.borrow_mut().push("predecessor:closed")
                    }
                    ModalLifecycleEvent::Closed(_, _) => {}
                },
            )
            .expect("predecessor Dialog should present")
        })
    });
    cx.run_until_parked();
    press_return(cx);

    let queued_trace = trace.clone();
    let queued = cx.update(|window, cx| {
        root.update(cx, |_, cx| {
            Dialog::new(
                ModalId::new("preserved-queued-dialog"),
                "Preserved queued Dialog",
                "Queued Dialog",
                vec![
                    ModalAction::new(
                        "continue",
                        "Continue",
                        ModalActionRole::Affirmative,
                        "preserved-queued-continue",
                    ),
                    ModalAction::new(
                        "cancel",
                        "Cancel",
                        ModalActionRole::Cancel,
                        "preserved-queued-cancel",
                    ),
                ],
                DialogInitialFocus::Action("continue"),
            )
            .present_with_lifecycle(
                window,
                cx,
                |_, _, _| DialogCloseDecision::Pending,
                |_, _| {},
                move |event, _| {
                    if matches!(event, ModalLifecycleEvent::Opened(_)) {
                        queued_trace.borrow_mut().push("queued:opened");
                    }
                },
            )
            .expect("Dialog should wait behind predecessor")
        })
    });

    let replacement_trace = trace.clone();
    let replacement = cx.update(|window, cx| {
        root.update(cx, |_, cx| {
            Dialog::new(
                ModalId::new("replacement-dialog"),
                "Replacement Dialog",
                "Replacement Dialog",
                vec![
                    ModalAction::new(
                        "finish",
                        "Finish",
                        ModalActionRole::Affirmative,
                        "replacement-finish",
                    ),
                    ModalAction::new(
                        "cancel",
                        "Cancel",
                        ModalActionRole::Cancel,
                        "replacement-cancel",
                    ),
                ],
                DialogInitialFocus::Action("finish"),
            )
            .replace_active(
                window,
                cx,
                |_, _, _| DialogCloseDecision::Pending,
                |_, _| {},
                move |event, _| {
                    if matches!(event, ModalLifecycleEvent::Opened(_)) {
                        replacement_trace.borrow_mut().push("replacement:opened");
                    }
                },
            )
            .expect("public Dialog replacement should succeed")
        })
    });
    cx.run_until_parked();

    let stale_pending = pending
        .borrow()
        .clone()
        .expect("pending authority should be retained");
    let (pending_result, dismissal_result, current) = cx.update(|window, cx| {
        (
            stale_pending.allow(window, None, cx),
            predecessor.dismiss(window, cx),
            super::super::core::current_modal_parent(window, cx).map(|parent| parent.presentation),
        )
    });
    assert_eq!(result_count.get(), 1);
    assert!(matches!(
        pending_result,
        Err(ModalTerminalOutcomeError::Stale(_))
    ));
    assert!(matches!(
        dismissal_result,
        Err(ModalDismissalError::Stale(_))
    ));
    assert_eq!(current, Some(replacement.presentation_id()));
    assert_eq!(
        trace.borrow().as_slice(),
        [
            "predecessor:opened",
            "predecessor:action-requested",
            "predecessor:action",
            "predecessor:pending",
            "predecessor:closing",
            "predecessor:result",
            "predecessor:closed",
            "replacement:opened",
        ]
    );

    cx.update(|window, cx| {
        replacement
            .complete(window, None, cx)
            .expect("replacement should complete");
    });
    cx.run_until_parked();
    assert_eq!(trace.borrow().last(), Some(&"queued:opened"));
    cx.update(|window, cx| {
        queued
            .complete(window, None, cx)
            .expect("preserved queued Dialog should complete");
    });
}

struct PendingProgressFixture {
    completion: Rc<RefCell<Option<ProgressCancellationCompletion>>>,
    outcome: Rc<RefCell<Option<ProgressDialogOutcome>>>,
    handle: Option<super::super::ProgressDialogHandle>,
}

impl PendingProgressFixture {
    fn present(&mut self, window: &Window, cx: &mut Context<Self>) {
        let completion = self.completion.clone();
        let outcome = self.outcome.clone();
        self.handle = Some(
            ProgressDialog::new(
                ModalId::new("pending-progress-fixture"),
                "Cancelling operation",
                "Cancelling Operation",
                "Working",
                ProgressState::Indeterminate,
                ProgressCancellation::Cancellable(ModalAction::new(
                    "cancel",
                    "Cancel",
                    ModalActionRole::Cancel,
                    "pending-progress-cancel",
                )),
            )
            .present(
                window,
                cx,
                move |_, authority, _| {
                    *completion.borrow_mut() = Some(authority);
                    ProgressCancelDecision::Pending
                },
                move |result, _| *outcome.borrow_mut() = Some(result),
            )
            .expect("pending ProgressDialog should present"),
        );
    }
}

impl Render for PendingProgressFixture {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        ModalLayer::new(div().size_full())
    }
}

#[gpui::test]
fn disabling_reenabled_progress_cancellation_invalidates_attempt_and_owned_press(
    cx: &mut TestAppContext,
) {
    install_test_catalogs(cx);
    let requests = Rc::new(Cell::new(0));
    let completion = Rc::new(RefCell::new(None));
    let root_requests = requests.clone();
    let root_completion = completion.clone();
    let (root, cx) = cx.add_window_view(|_, cx| AlertFixture {
        invoker: cx.focus_handle().tab_stop(true),
        underlay_activations: Rc::new(Cell::new(0)),
        outcome: Rc::new(RefCell::new(None)),
        presentation: None,
    });
    let handle = cx.update(|window, cx| {
        root.update(cx, |_, cx| {
            ProgressDialog::new(
                ModalId::new("invalidate-reenabled-progress"),
                "Cancellation availability changes",
                "Updating Files",
                "Working",
                ProgressState::Indeterminate,
                ProgressCancellation::Cancellable(
                    ModalAction::new(
                        (),
                        "Cancel",
                        ModalActionRole::Cancel,
                        "invalidate-reenabled-cancel",
                    )
                    .enabled(false),
                ),
            )
            .present(
                window,
                cx,
                move |_, authority, _| {
                    root_requests.set(root_requests.get() + 1);
                    *root_completion.borrow_mut() = Some(authority);
                    ProgressCancelDecision::Pending
                },
                |_, _| {},
            )
            .expect("initially disabled cancellable ProgressDialog should present")
        })
    });
    cx.update(|window, cx| {
        handle
            .update(
                ProgressDialogUpdate::new().cancellation_enabled(true),
                window,
                cx,
            )
            .expect("cancellation should enable");
    });
    cx.run_until_parked();

    cx.simulate_keystrokes("escape escape");
    cx.run_until_parked();
    let authority = completion
        .borrow()
        .clone()
        .expect("enabled Escape should retain cancellation authority");
    cx.update(|window, cx| {
        handle
            .update(
                ProgressDialogUpdate::new().cancellation_enabled(false),
                window,
                cx,
            )
            .expect("cancellation should disable and invalidate the attempt");
    });
    let stale_attempt = cx.update(|window, cx| authority.allow(window, cx));

    cx.update(|window, cx| {
        handle
            .update(
                ProgressDialogUpdate::new().cancellation_enabled(true),
                window,
                cx,
            )
            .expect("cancellation should re-enable");
    });
    cx.run_until_parked();
    let cancel = cx
        .debug_bounds("modal-action-invalidate-reenabled-cancel")
        .expect("re-enabled Cancel action should render");
    cx.simulate_mouse_down(cancel.center(), MouseButton::Left, Modifiers::default());
    cx.update(|window, cx| {
        handle
            .update(
                ProgressDialogUpdate::new().cancellation_enabled(false),
                window,
                cx,
            )
            .expect("cancellation should disable during the owned press");
    });
    let idle =
        cx.update(|window, cx| super::super::core::tests::modal_controls_are_idle(window, cx));
    cx.simulate_mouse_up(cancel.center(), MouseButton::Left, Modifiers::default());
    cx.run_until_parked();

    assert!(
        requests.get() == 1
            && matches!(stale_attempt, Err(ModalTerminalOutcomeError::Stale(_)))
            && idle
            && cx.update(|window, cx| {
                super::super::core::tests::modal_controls_are_idle(window, cx)
                    && super::super::window_modal_is_open(window, cx)
            })
    );
}

#[gpui::test]
fn delayed_progress_cancel_allow_should_retain_escape_source(cx: &mut TestAppContext) {
    install_test_catalogs(cx);
    let completion = Rc::new(RefCell::new(None));
    let outcome = Rc::new(RefCell::new(None));
    let root_completion = completion.clone();
    let root_outcome = outcome.clone();
    let (root, cx) = cx.add_window_view(move |_, _| PendingProgressFixture {
        completion: root_completion,
        outcome: root_outcome,
        handle: None,
    });
    cx.update(|window, cx| {
        window.activate_window();
        root.update(cx, |root, cx| root.present(window, cx));
    });
    cx.run_until_parked();

    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    let authority = completion
        .borrow()
        .clone()
        .expect("Escape cancellation should retain completion authority");
    cx.update(|window, cx| {
        authority
            .allow(window, cx)
            .expect("delayed cancellation should allow");
    });
    cx.run_until_parked();

    assert_eq!(
        *outcome.borrow(),
        Some(ProgressDialogOutcome::Cancelled {
            source: ModalActivationSource::Escape,
        })
    );
}

#[gpui::test]
fn public_progress_replacement_rejects_cancellation_terminal_and_update_authority(
    cx: &mut TestAppContext,
) {
    install_test_catalogs(cx);
    let trace = Rc::new(RefCell::new(Vec::new()));
    let cancellation = Rc::new(RefCell::new(None));
    let successor_cancel_requests = Rc::new(Cell::new(0));
    let (root, cx) = cx.add_window_view(|_, cx| AlertFixture {
        invoker: cx.focus_handle().tab_stop(true),
        underlay_activations: Rc::new(Cell::new(0)),
        outcome: Rc::new(RefCell::new(None)),
        presentation: None,
    });
    let predecessor = cx.update(|window, cx| {
        let trace_for_cancel = trace.clone();
        let trace_for_result = trace.clone();
        let trace_for_lifecycle = trace.clone();
        let cancellation = cancellation.clone();
        root.update(cx, |_, cx| {
            ProgressDialog::new(
                ModalId::new("replace-pending-progress"),
                "Replace pending progress",
                "Pending Progress",
                "Working",
                ProgressState::Indeterminate,
                ProgressCancellation::Cancellable(ModalAction::new(
                    "cancel",
                    "Cancel",
                    ModalActionRole::Cancel,
                    "replace-pending-progress-cancel",
                )),
            )
            .present_with_lifecycle(
                window,
                cx,
                move |_, completion, _| {
                    trace_for_cancel.borrow_mut().push("predecessor:cancel");
                    *cancellation.borrow_mut() = Some(completion);
                    ProgressCancelDecision::Pending
                },
                move |outcome, _| {
                    assert_eq!(outcome, ProgressDialogOutcome::Replaced);
                    trace_for_result.borrow_mut().push("predecessor:result");
                },
                move |event, _| match event {
                    ModalLifecycleEvent::Opened(_) => {
                        trace_for_lifecycle.borrow_mut().push("predecessor:opened")
                    }
                    ModalLifecycleEvent::ActionRequested(_) => trace_for_lifecycle
                        .borrow_mut()
                        .push("predecessor:action-requested"),
                    ModalLifecycleEvent::Pending(_) => {
                        trace_for_lifecycle.borrow_mut().push("predecessor:pending")
                    }
                    ModalLifecycleEvent::Closing(_) => {
                        trace_for_lifecycle.borrow_mut().push("predecessor:closing")
                    }
                    ModalLifecycleEvent::Closed(_, ModalCloseReason::Replaced) => {
                        trace_for_lifecycle.borrow_mut().push("predecessor:closed")
                    }
                    ModalLifecycleEvent::Closed(_, _) => {}
                },
            )
            .expect("predecessor ProgressDialog should present")
        })
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    let stale_update = predecessor.clone();
    let cancel_bounds = cx
        .debug_bounds("modal-action-replace-pending-progress-cancel")
        .expect("predecessor Cancel should render");
    cx.simulate_mouse_down(
        cancel_bounds.center(),
        MouseButton::Left,
        Modifiers::default(),
    );

    let replacement_trace = trace.clone();
    let successor_cancel_requests_for_callback = successor_cancel_requests.clone();
    let replacement = cx.update(|window, cx| {
        root.update(cx, |_, cx| {
            ProgressDialog::new(
                ModalId::new("replacement-progress"),
                "Replacement progress",
                "Replacement Progress",
                "Continuing",
                ProgressState::Indeterminate,
                ProgressCancellation::Cancellable(ModalAction::new(
                    "cancel",
                    "Cancel",
                    ModalActionRole::Cancel,
                    "replacement-progress-cancel",
                )),
            )
            .replace_active(
                window,
                cx,
                move |_, _, _| {
                    successor_cancel_requests_for_callback
                        .set(successor_cancel_requests_for_callback.get() + 1);
                    ProgressCancelDecision::Deny
                },
                |_, _| {},
                move |event, _| {
                    if matches!(event, ModalLifecycleEvent::Opened(_)) {
                        replacement_trace.borrow_mut().push("replacement:opened");
                    }
                },
            )
            .expect("public ProgressDialog replacement should succeed")
        })
    });
    let controls_are_idle =
        cx.update(|window, cx| super::super::core::tests::modal_controls_are_idle(window, cx));
    cx.run_until_parked();
    let replacement_cancel = cx
        .debug_bounds("modal-action-replacement-progress-cancel")
        .expect("replacement Cancel should render");
    cx.simulate_mouse_up(
        replacement_cancel.center(),
        MouseButton::Left,
        Modifiers::default(),
    );
    cx.run_until_parked();

    let stale_cancellation = cancellation
        .borrow()
        .clone()
        .expect("pending cancellation authority should be retained");
    let (cancel_result, completion_result, dismissal_result, update_result, current) =
        cx.update(|window, cx| {
            (
                stale_cancellation.allow(window, cx),
                predecessor.complete(window, cx),
                predecessor.dismiss(window, cx),
                stale_update.update(
                    ProgressDialogUpdate::new().status("Stale status"),
                    window,
                    cx,
                ),
                super::super::core::current_modal_parent(window, cx)
                    .map(|parent| parent.presentation),
            )
        });

    assert!(controls_are_idle);
    assert_eq!(successor_cancel_requests.get(), 0);
    assert!(matches!(
        cancel_result,
        Err(ModalTerminalOutcomeError::Stale(_))
    ));
    assert!(matches!(
        completion_result,
        Err(ModalTerminalOutcomeError::Stale(_))
    ));
    assert!(matches!(
        dismissal_result,
        Err(ModalTerminalOutcomeError::Stale(_))
    ));
    assert!(matches!(update_result, Err(ModalUpdateError::Stale(_))));
    assert_eq!(current, Some(replacement.presentation_id()));
    assert_eq!(
        trace.borrow().as_slice(),
        [
            "predecessor:opened",
            "predecessor:action-requested",
            "predecessor:cancel",
            "predecessor:pending",
            "predecessor:closing",
            "predecessor:result",
            "predecessor:closed",
            "replacement:opened",
        ]
    );

    cx.update(|window, cx| {
        replacement
            .complete(window, cx)
            .expect("replacement ProgressDialog should complete");
    });
}

#[gpui::test]
fn modal_escape_activates_only_the_safe_cancel_action(cx: &mut TestAppContext) {
    let (root, _, outcome, cx) = alert_window(cx);

    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    assert!(
        matches!(
            outcome.borrow().as_ref(),
            Some(AlertOutcome::Activated {
                action_id: "cancel",
                source: ModalActivationSource::Escape,
                ..
            })
        ),
        "unexpected outcome: {:?}",
        outcome.borrow().as_ref()
    );
    let invoker = root.read_with(cx, |root, _| root.invoker.clone());
    assert!(cx.update(|window, _| invoker.is_focused(window)));
}

#[gpui::test]
fn modal_return_activates_the_explicit_default(cx: &mut TestAppContext) {
    let (_, _, outcome, cx) = alert_window(cx);

    press_return(cx);

    assert!(matches!(
        outcome.borrow().as_ref(),
        Some(AlertOutcome::Activated {
            action_id: "save",
            source: ModalActivationSource::Return,
            ..
        })
    ));
}

#[gpui::test]
fn focused_modal_action_takes_return_precedence_over_explicit_default(cx: &mut TestAppContext) {
    let (_, _, outcome, cx) = alert_window(cx);
    cx.simulate_keystrokes("shift-tab");
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("modal-action-cancel-keyboard-focus")
            .is_some()
    );

    press_return(cx);

    assert!(matches!(
        outcome.borrow().as_ref(),
        Some(AlertOutcome::Activated {
            action_id: "cancel",
            source: ModalActivationSource::Return,
            ..
        })
    ));
}

#[gpui::test]
fn modal_command_period_activates_the_safe_cancel(cx: &mut TestAppContext) {
    let (_, _, outcome, cx) = alert_window(cx);

    cx.simulate_keystrokes("cmd-.");
    cx.run_until_parked();

    assert!(matches!(
        outcome.borrow().as_ref(),
        Some(AlertOutcome::Activated {
            action_id: "cancel",
            source: ModalActivationSource::CommandPeriod,
            ..
        })
    ));
}

enum DialogBodyParentOperation {
    Complete(super::super::DialogCompletion),
    Replace(gpui::WeakEntity<DialogBodyButtonFixture>),
}

struct DialogBodyButton {
    activations: Rc<Cell<usize>>,
    successor: Rc<RefCell<Option<super::super::DialogCompletion>>>,
    operation: Rc<RefCell<Option<DialogBodyParentOperation>>>,
    controls_are_idle: Rc<Cell<Option<bool>>>,
}

impl Render for DialogBodyButton {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let activations = self.activations.clone();
        let successor = self.successor.clone();
        let operation = self.operation.clone();
        let controls_are_idle = self.controls_are_idle.clone();
        let parent_release = canvas(
            |_, _, _| (),
            move |_, _, window, _| {
                window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                    if !phase.capture() || event.button != MouseButton::Left {
                        return;
                    }
                    if let Some(operation) = operation.borrow_mut().take() {
                        match operation {
                            DialogBodyParentOperation::Complete(completion) => completion
                                .complete(window, None, cx)
                                .expect("active Dialog should complete before body release"),
                            DialogBodyParentOperation::Replace(root) => {
                                root.update(cx, |root, cx| root.replace_active(window, cx))
                                    .expect("Dialog fixture should survive active replacement");
                            }
                        }
                        controls_are_idle.set(Some(
                            super::super::core::tests::modal_controls_are_idle(window, cx),
                        ));
                    }
                });
            },
        )
        .absolute()
        .inset_0();
        div().relative().child(parent_release).child(
            Button::new("dialog-body-button", "Body action")
                .debug_selector("dialog-body-button")
                .on_activate(move |_, window, cx| {
                    activations.set(activations.get() + 1);
                    let successor = successor.borrow().clone();
                    if let Some(successor) = successor {
                        successor
                            .complete(window, None, cx)
                            .expect("body callback should be able to complete the successor");
                    }
                }),
        )
    }
}

struct DialogBodyButtonFixture {
    body: Entity<DialogBodyButton>,
    active: Option<super::super::DialogCompletion>,
    successor: Rc<RefCell<Option<super::super::DialogCompletion>>>,
    successor_outcome: Rc<RefCell<Option<DialogOutcome<&'static str>>>>,
}

impl DialogBodyButtonFixture {
    fn present(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.active = Some(
            Dialog::new(
                ModalId::new("dialog-body-button-predecessor"),
                "Dialog body button predecessor",
                "Body Button",
                vec![ModalAction::new(
                    "cancel",
                    "Cancel",
                    ModalActionRole::Cancel,
                    "dialog-body-button-predecessor-cancel",
                )],
                DialogInitialFocus::Action("cancel"),
            )
            .body(self.body.clone())
            .present(
                window,
                cx,
                |_, _, _| DialogCloseDecision::Deny {
                    first_invalid: None,
                },
                |_, _| {},
            )
            .expect("Dialog with public body Button should present"),
        );
    }

    fn replace_active(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> super::super::DialogCompletion {
        let outcome = self.successor_outcome.clone();
        let successor = Dialog::new(
            ModalId::new("dialog-body-button-successor"),
            "Dialog body button successor",
            "Successor",
            vec![ModalAction::new(
                "cancel",
                "Cancel",
                ModalActionRole::Cancel,
                "dialog-body-button-successor-cancel",
            )],
            DialogInitialFocus::Action("cancel"),
        )
        .body(self.body.clone())
        .replace_active(
            window,
            cx,
            |_, _, _| DialogCloseDecision::Deny {
                first_invalid: None,
            },
            move |result, _| *outcome.borrow_mut() = Some(result),
            |_, _| {},
        )
        .expect("successor Dialog should replace the active predecessor");
        *self.successor.borrow_mut() = Some(successor.clone());
        successor
    }
}

impl Render for DialogBodyButtonFixture {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        ModalLayer::new(div().size_full())
    }
}

type DialogBodyButtonWindow<'a> = (
    Entity<DialogBodyButtonFixture>,
    Rc<Cell<usize>>,
    Rc<RefCell<Option<DialogBodyParentOperation>>>,
    Rc<Cell<Option<bool>>>,
    Rc<RefCell<Option<DialogOutcome<&'static str>>>>,
    &'a mut VisualTestContext,
);

fn dialog_body_button_window(cx: &mut TestAppContext) -> DialogBodyButtonWindow<'_> {
    install_test_catalogs(cx);
    let activations = Rc::new(Cell::new(0));
    let successor = Rc::new(RefCell::new(None));
    let operation = Rc::new(RefCell::new(None));
    let controls_are_idle = Rc::new(Cell::new(None));
    let successor_outcome = Rc::new(RefCell::new(None));
    let root_activations = activations.clone();
    let root_successor = successor.clone();
    let root_operation = operation.clone();
    let root_controls_are_idle = controls_are_idle.clone();
    let root_successor_outcome = successor_outcome.clone();
    let (root, cx) = cx.add_window_view(move |_, cx| DialogBodyButtonFixture {
        body: cx.new(|_| DialogBodyButton {
            activations: root_activations,
            successor: root_successor.clone(),
            operation: root_operation,
            controls_are_idle: root_controls_are_idle,
        }),
        active: None,
        successor: root_successor,
        successor_outcome: root_successor_outcome,
    });
    cx.update(|window, cx| {
        window.activate_window();
        root.update(cx, |root, cx| root.present(window, cx));
    });
    cx.run_until_parked();
    (
        root,
        activations,
        operation,
        controls_are_idle,
        successor_outcome,
        cx,
    )
}

#[gpui::test]
fn dialog_programmatic_completion_disarms_public_body_button_before_release(
    cx: &mut TestAppContext,
) {
    let (root, activations, operation, controls_are_idle, _, cx) = dialog_body_button_window(cx);
    let button = cx
        .debug_bounds("dialog-body-button")
        .expect("public Dialog body Button should render");
    cx.simulate_mouse_down(button.center(), MouseButton::Left, Modifiers::default());
    let completion = root
        .read_with(cx, |root, _| root.active.clone())
        .expect("active Dialog completion should be retained");

    *operation.borrow_mut() = Some(DialogBodyParentOperation::Complete(completion));
    cx.simulate_mouse_up(button.center(), MouseButton::Left, Modifiers::default());
    cx.run_until_parked();

    assert!(
        controls_are_idle.get() == Some(true)
            && activations.get() == 0
            && !cx.update(|window, cx| super::super::window_modal_is_open(window, cx)),
        "a release from the completed Dialog frame invoked its public body Button"
    );
}

#[gpui::test]
fn dialog_active_replacement_disarms_public_body_button_before_release(cx: &mut TestAppContext) {
    let (root, activations, operation, controls_are_idle, successor_outcome, cx) =
        dialog_body_button_window(cx);
    let button = cx
        .debug_bounds("dialog-body-button")
        .expect("predecessor public Dialog body Button should render");
    cx.simulate_mouse_down(button.center(), MouseButton::Left, Modifiers::default());

    *operation.borrow_mut() = Some(DialogBodyParentOperation::Replace(root.downgrade()));
    cx.simulate_mouse_up(button.center(), MouseButton::Left, Modifiers::default());
    cx.run_until_parked();
    let successor = root
        .read_with(cx, |root, _| root.successor.borrow().clone())
        .expect("successor should replace the predecessor before body release");
    let current = cx.update(|window, cx| {
        super::super::core::current_modal_parent(window, cx).map(|parent| parent.presentation)
    });

    assert!(
        controls_are_idle.get() == Some(true)
            && activations.get() == 0
            && successor_outcome.borrow().is_none()
            && current == Some(successor.presentation_id()),
        "a predecessor body Button release invoked its callback or completed the successor"
    );
}

#[gpui::test]
fn modal_owner_removal_disarms_and_resolves_the_active_alert_once(cx: &mut TestAppContext) {
    let (_, _, outcome, cx) = alert_window(cx);
    let cancel = cx
        .debug_bounds("modal-action-cancel")
        .expect("cancel action should render");
    cx.simulate_mouse_down(cancel.center(), MouseButton::Left, Modifiers::default());

    let idle_after_removal =
        cx.update(|window, cx| super::super::core::tests::retire_modal_owner(window, cx));
    cx.simulate_mouse_up(cancel.center(), MouseButton::Left, Modifiers::default());
    cx.run_until_parked();

    assert!(
        idle_after_removal
            && matches!(
                outcome.borrow().as_ref(),
                Some(AlertOutcome::Dismissed {
                    reason: super::super::ModalCloseReason::OwnerRemoved,
                    ..
                })
            )
    );
}

#[gpui::test]
fn operating_system_window_owner_removal_cancels_suppression_press(cx: &mut TestAppContext) {
    let (_, _, outcome, cx) = alert_window(cx);
    let suppression = cx
        .debug_bounds("modal-alert-suppression")
        .expect("suppression should render");
    cx.simulate_mouse_down(
        suppression.center(),
        MouseButton::Left,
        Modifiers::default(),
    );

    let idle_after_removal =
        cx.update(|window, cx| super::super::core::tests::retire_modal_owner(window, cx));
    cx.simulate_mouse_up(
        suppression.center(),
        MouseButton::Left,
        Modifiers::default(),
    );
    cx.run_until_parked();

    assert!(
        idle_after_removal
            && matches!(
                outcome.borrow().as_ref(),
                Some(AlertOutcome::Dismissed {
                    reason: super::super::ModalCloseReason::OwnerRemoved,
                    suppression_selected: Some(false),
                })
            )
    );
}

#[gpui::test]
fn modal_deactivation_retains_presentation_and_cancels_pressed_action(cx: &mut TestAppContext) {
    let (_, underlay, outcome, cx) = alert_window(cx);
    let cancel = cx
        .debug_bounds("modal-action-cancel")
        .expect("cancel action should render");
    let surface = cx
        .debug_bounds("modal-surface-1")
        .expect("modal surface should render");
    let outside = point(surface.left() - px(4.0), surface.top());

    cx.simulate_mouse_down(cancel.center(), MouseButton::Left, Modifiers::default());
    cx.deactivate_window();
    let idle_after_deactivation =
        cx.update(|window, cx| super::super::core::tests::modal_controls_are_idle(window, cx));
    cx.simulate_mouse_up(cancel.center(), MouseButton::Left, Modifiers::default());
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    cx.simulate_mouse_down(outside, MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_move(cancel.center(), MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_up(cancel.center(), MouseButton::Left, Modifiers::default());
    cx.run_until_parked();

    assert!(
        idle_after_deactivation
            && outcome.borrow().is_none()
            && underlay.get() == 0
            && cx.update(|window, cx| super::super::window_modal_is_open(window, cx))
    );
}

#[gpui::test]
fn suppression_press_is_cancelled_across_operating_system_window_reactivation(
    cx: &mut TestAppContext,
) {
    let (_, _, outcome, cx) = alert_window(cx);
    let suppression = cx
        .debug_bounds("modal-alert-suppression")
        .expect("suppression should render");

    cx.simulate_mouse_down(
        suppression.center(),
        MouseButton::Left,
        Modifiers::default(),
    );
    cx.deactivate_window();
    cx.update(|window, _| window.activate_window());
    cx.simulate_mouse_up(
        suppression.center(),
        MouseButton::Left,
        Modifiers::default(),
    );
    press_return(cx);

    assert!(matches!(
        outcome.borrow().as_ref(),
        Some(AlertOutcome::Activated {
            action_id: "save",
            suppression_selected: Some(false),
            ..
        })
    ));
}

#[gpui::test]
fn suppression_press_cannot_cross_queued_presentation_replacement(cx: &mut TestAppContext) {
    let (root, _, first_outcome, cx) = alert_window(cx);
    let second_outcome = Rc::new(RefCell::new(None));
    let queued_outcome = second_outcome.clone();
    cx.update(|window, cx| {
        root.update(cx, |_, cx| {
            Alert::new(
                ModalId::new("replacement-alert"),
                "Replacement alert",
                "Save Changes",
                "Choose whether to save the current changes.",
                vec![
                    ModalAction::new(
                        "save",
                        "Save",
                        ModalActionRole::Affirmative,
                        "replacement-save",
                    )
                    .default_action(true),
                    ModalAction::new(
                        "cancel",
                        "Cancel",
                        ModalActionRole::Cancel,
                        "replacement-cancel",
                    ),
                ],
            )
            .suppression(AlertSuppression::new("Do not ask again", false))
            .present(window, cx, move |result, _| {
                *queued_outcome.borrow_mut() = Some(result);
            })
            .expect("replacement alert should queue");
        })
    });
    let suppression = cx
        .debug_bounds("modal-alert-suppression")
        .expect("suppression should render");
    cx.simulate_mouse_down(
        suppression.center(),
        MouseButton::Left,
        Modifiers::default(),
    );
    let first_handle = root
        .read_with(cx, |root, _| root.presentation.clone())
        .expect("first alert handle should remain");
    cx.update(|window, cx| {
        first_handle
            .dismiss(window, cx)
            .expect("first alert should dismiss");
    });
    cx.run_until_parked();

    cx.simulate_mouse_up(
        suppression.center(),
        MouseButton::Left,
        Modifiers::default(),
    );
    press_return(cx);

    assert!(
        matches!(
            first_outcome.borrow().as_ref(),
            Some(AlertOutcome::Dismissed {
                suppression_selected: Some(false),
                ..
            })
        ) && matches!(
            second_outcome.borrow().as_ref(),
            Some(AlertOutcome::Activated {
                action_id: "save",
                suppression_selected: Some(false),
                ..
            })
        )
    );
}

#[gpui::test]
fn modal_queue_should_keep_tooltip_suppression_continuous_until_the_final_close(
    cx: &mut TestAppContext,
) {
    let (root, _, _, cx) = alert_window(cx);
    let first = root
        .read_with(cx, |root, _| root.presentation.clone())
        .expect("first alert should be retained");
    cx.update(|window, cx| root.update(cx, |root, cx| root.present(window, cx)));
    let second = root
        .read_with(cx, |root, _| root.presentation.clone())
        .expect("queued alert should be retained");

    cx.update(|window, cx| {
        first.dismiss(window, cx).expect("first alert should close");
    });
    cx.run_until_parked();
    assert!(cx.update(|window, cx| { crate::tooltip::window_tooltips_suppressed(window, cx) }));

    cx.update(|window, cx| {
        second
            .dismiss(window, cx)
            .expect("second alert should close");
    });
    cx.run_until_parked();

    assert!(!cx.update(|window, cx| { crate::tooltip::window_tooltips_suppressed(window, cx) }));
}

struct DialogTooltipBody;

impl Render for DialogTooltipBody {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Button::new("dialog-tooltip-target", "Dialog help")
            .debug_selector("dialog-tooltip-target")
            .on_activate(|_, _, _| {})
            .tooltip(
                crate::Tooltip::new("dialog-tooltip", "Help for this dialog")
                    .debug_selector("dialog-owned-tooltip"),
            )
    }
}

struct DialogTooltipFixture;

impl Render for DialogTooltipFixture {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        ModalLayer::new(TooltipLayer::new(
            div().size_full().child(
                Button::new("dialog-tooltip-underlay", "Background help")
                    .debug_selector("dialog-tooltip-underlay")
                    .on_activate(|_, _, _| {})
                    .tooltip(
                        crate::Tooltip::new("underlay-tooltip", "Help behind the dialog")
                            .debug_selector("dialog-underlay-tooltip"),
                    ),
            ),
        ))
    }
}

#[gpui::test]
fn dialog_owned_tooltip_should_render_while_underlay_tooltip_stays_suppressed(
    cx: &mut TestAppContext,
) {
    install_test_catalogs(cx);
    cx.set_global(crate::TooltipTheme::new(
        crate::TooltipPaint::new(rgba(0xffffffff), rgba(0xaaaaaaff), rgba(0xccccccff)),
        crate::TooltipMetrics::new(px(320.0)),
    ));
    let (root, cx) = cx.add_window_view(|_, _| DialogTooltipFixture);
    let completion = cx.update(|window, cx| {
        window.activate_window();
        root.update(cx, |_, cx| {
            let body = cx.new(|_| DialogTooltipBody);
            Dialog::new(
                ModalId::new("dialog-tooltip-owner"),
                "Dialog with help",
                "Dialog Help",
                vec![ModalAction::new(
                    (),
                    "Close",
                    ModalActionRole::Cancel,
                    "dialog-tooltip-close",
                )],
                DialogInitialFocus::Action(()),
            )
            .body(body)
            .present(window, cx, |_, _, _| DialogCloseDecision::Allow, |_, _| {})
            .expect("Dialog with tooltip should present")
        })
    });
    cx.run_until_parked();
    let underlay = cx
        .debug_bounds("dialog-tooltip-underlay")
        .expect("underlay control should render");
    cx.simulate_mouse_move(underlay.center(), None, Modifiers::default());
    cx.executor().advance_clock(Duration::from_millis(600));
    cx.run_until_parked();
    assert!(cx.debug_bounds("dialog-underlay-tooltip").is_none());

    let target = cx
        .debug_bounds("dialog-tooltip-target")
        .expect("Dialog body control should render");
    cx.simulate_mouse_move(target.center(), None, Modifiers::default());
    cx.executor().advance_clock(Duration::from_millis(600));
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("dialog-owned-tooltip").is_some(),
        "a modal body control must retain its own hover help"
    );
    cx.update(|window, cx| {
        completion
            .complete(window, None, cx)
            .expect("Dialog should complete");
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("dialog-owned-tooltip").is_none());
}

#[gpui::test]
fn replacing_a_dialog_retires_pending_and_visible_tooltips(cx: &mut TestAppContext) {
    install_test_catalogs(cx);
    cx.set_global(crate::TooltipTheme::new(
        crate::TooltipPaint::new(rgba(0xffffffff), rgba(0xaaaaaaff), rgba(0xccccccff)),
        crate::TooltipMetrics::new(px(320.0)),
    ));
    let (root, cx) = cx.add_window_view(|_, _| DialogTooltipFixture);
    let body = cx.update(|_, cx| cx.new(|_| DialogTooltipBody));
    let dialog = || {
        Dialog::new(
            ModalId::new("replaced-tooltip-dialog"),
            "Dialog with help",
            "Dialog Help",
            vec![ModalAction::new(
                (),
                "Close",
                ModalActionRole::Cancel,
                "dialog-tooltip-close",
            )],
            DialogInitialFocus::Action(()),
        )
        .body(body.clone())
    };
    cx.update(|window, cx| {
        window.activate_window();
        root.update(cx, |_, cx| {
            dialog()
                .present(window, cx, |_, _, _| DialogCloseDecision::Allow, |_, _| {})
                .expect("first Dialog should present");
        });
    });
    cx.run_until_parked();
    let target = cx
        .debug_bounds("dialog-tooltip-target")
        .expect("first Dialog target should render");
    cx.simulate_mouse_move(target.center(), None, Modifiers::default());
    cx.executor().advance_clock(Duration::from_millis(250));

    cx.update(|window, cx| {
        root.update(cx, |_, cx| {
            dialog()
                .replace_active(
                    window,
                    cx,
                    |_, _, _| DialogCloseDecision::Allow,
                    |_, _| {},
                    |_, _| {},
                )
                .expect("Dialog should replace its pending tooltip owner");
        });
    });
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_millis(300));
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("dialog-owned-tooltip").is_none(),
        "the predecessor's hover timer must not show help in the successor"
    );

    let successor = cx
        .debug_bounds("dialog-tooltip-target")
        .expect("successor Dialog should retain the same body entity");
    cx.simulate_mouse_move(point(px(0.0), px(0.0)), None, Modifiers::default());
    cx.simulate_mouse_move(successor.center(), None, Modifiers::default());
    cx.executor().advance_clock(Duration::from_millis(600));
    cx.run_until_parked();
    assert!(cx.debug_bounds("dialog-owned-tooltip").is_some());

    cx.update(|window, cx| {
        root.update(cx, |_, cx| {
            dialog()
                .replace_active(
                    window,
                    cx,
                    |_, _, _| DialogCloseDecision::Allow,
                    |_, _| {},
                    |_, _| {},
                )
                .expect("Dialog should replace its visible tooltip owner");
        });
    });
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("dialog-owned-tooltip").is_none(),
        "a visible tooltip must retire even while modal suppression stays active"
    );
}

struct TransientMenuFixture {
    underlay_presses: Rc<Cell<usize>>,
    menu_activations: Rc<Cell<usize>>,
}

impl Render for TransientMenuFixture {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let underlay_presses = self.underlay_presses.clone();
        let menu_activations = self.menu_activations.clone();
        ModalLayer::new(div().size_full().bg(rgba(0xffffffff)).on_mouse_down(
            MouseButton::Left,
            move |_, _, _| {
                underlay_presses.set(underlay_presses.get() + 1);
            },
        ))
        .transient(
            div().absolute().top(px(40.0)).left(px(40.0)).child(
                Menu::new(
                    "root-transient-menu",
                    "Transient options",
                    vec![MenuEntry::action("Choose option", ())],
                )
                .debug_selector("root-transient-menu-trigger")
                .on_activate(move |_, _, _| {
                    menu_activations.set(menu_activations.get() + 1);
                }),
            ),
        )
    }
}

#[gpui::test]
fn root_transient_slot_stays_above_content_and_supports_a_deferred_menu(cx: &mut TestAppContext) {
    install_test_catalogs(cx);
    let underlay_presses = Rc::new(Cell::new(0));
    let menu_activations = Rc::new(Cell::new(0));
    let fixture_underlay = underlay_presses.clone();
    let fixture_menu = menu_activations.clone();
    let (_, cx) = cx.add_window_view(move |_, _| TransientMenuFixture {
        underlay_presses: fixture_underlay,
        menu_activations: fixture_menu,
    });
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    let trigger = cx
        .debug_bounds("root-transient-menu-trigger")
        .expect("transient Menu should render above the ordinary content");
    cx.simulate_click(trigger.center(), Modifiers::default());
    cx.run_until_parked();
    assert!(cx.update(|window, cx| crate::menu::window_menu_is_open(window, cx)));

    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!((menu_activations.get(), underlay_presses.get()), (1, 0));
}

#[gpui::test]
fn outside_release_disarms_modal_action_before_blocking_underlay_input(cx: &mut TestAppContext) {
    let (_, underlay, outcome, cx) = alert_window(cx);
    let cancel = cx
        .debug_bounds("modal-action-cancel")
        .expect("cancel action should render");
    let surface = cx
        .debug_bounds("modal-surface-1")
        .expect("modal surface should render");
    let outside = point(surface.left() - px(4.0), surface.top());

    cx.simulate_mouse_down(cancel.center(), MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_move(outside, MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_up(outside, MouseButton::Left, Modifiers::default());
    let idle_after_outside =
        cx.update(|window, cx| super::super::core::tests::modal_controls_are_idle(window, cx));
    cx.simulate_mouse_down(outside, MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_move(cancel.center(), MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_up(cancel.center(), MouseButton::Left, Modifiers::default());
    cx.run_until_parked();

    assert!(
        idle_after_outside && outcome.borrow().is_none() && underlay.get() == 0,
        "outside blocking retained a stale modal action press: {:?}",
        outcome.borrow().as_ref()
    );
}

#[gpui::test]
fn outside_matching_release_disarms_an_action_moved_off_inside_the_surface(
    cx: &mut TestAppContext,
) {
    let (_, underlay, outcome, cx) = alert_window(cx);
    let cancel = cx
        .debug_bounds("modal-action-cancel")
        .expect("cancel action should render");
    let surface = cx
        .debug_bounds("modal-surface-1")
        .expect("modal surface should render");
    let inside_surface = point(surface.left() + px(4.0), surface.top() + px(4.0));
    let outside = point(surface.left() - px(4.0), surface.top());

    cx.simulate_mouse_down(cancel.center(), MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_move(inside_surface, MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_up(outside, MouseButton::Left, Modifiers::default());
    let idle_after_release =
        cx.update(|window, cx| super::super::core::tests::modal_controls_are_idle(window, cx));
    cx.simulate_mouse_down(outside, MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_move(cancel.center(), MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_up(cancel.center(), MouseButton::Left, Modifiers::default());
    cx.run_until_parked();

    assert!(
        idle_after_release && outcome.borrow().is_none() && underlay.get() == 0,
        "outside matching release retained modal press ownership: {:?}",
        outcome.borrow().as_ref()
    );
}

#[gpui::test]
fn lost_button_move_disarms_modal_action_before_outside_blocking(cx: &mut TestAppContext) {
    let (_, underlay, outcome, cx) = alert_window(cx);
    let cancel = cx
        .debug_bounds("modal-action-cancel")
        .expect("cancel action should render");
    let surface = cx
        .debug_bounds("modal-surface-1")
        .expect("modal surface should render");
    let outside = point(surface.left() - px(4.0), surface.top());

    cx.simulate_mouse_down(cancel.center(), MouseButton::Left, Modifiers::default());
    cx.simulate_event(MouseMoveEvent {
        position: outside,
        pressed_button: None,
        modifiers: Modifiers::default(),
    });
    let idle_after_lost_button =
        cx.update(|window, cx| super::super::core::tests::modal_controls_are_idle(window, cx));
    cx.simulate_mouse_down(outside, MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_move(cancel.center(), MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_up(cancel.center(), MouseButton::Left, Modifiers::default());
    cx.run_until_parked();

    assert!(
        idle_after_lost_button && outcome.borrow().is_none() && underlay.get() == 0,
        "lost-button observation retained modal press ownership: {:?}",
        outcome.borrow().as_ref()
    );
}

#[gpui::test]
fn modal_action_replacement_does_not_inherit_the_predecessor_press(cx: &mut TestAppContext) {
    let (root, underlay, outcome, cx) = alert_window(cx);
    let first = root
        .read_with(cx, |root, _| root.presentation.clone())
        .expect("first presentation should be retained");
    let cancel = cx
        .debug_bounds("modal-action-cancel")
        .expect("first Cancel action should render");

    cx.simulate_mouse_down(cancel.center(), MouseButton::Left, Modifiers::default());
    cx.update(|window, cx| {
        first
            .dismiss(window, cx)
            .expect("first presentation should dismiss");
    });
    let idle_before_replacement =
        cx.update(|window, cx| super::super::core::tests::modal_controls_are_idle(window, cx));
    cx.update(|window, cx| root.update(cx, |root, cx| root.present(window, cx)));
    cx.run_until_parked();
    let replacement_cancel = cx
        .debug_bounds("modal-action-cancel")
        .expect("replacement Cancel action should render");
    let replacement_surface = cx
        .debug_bounds("modal-surface-2")
        .expect("replacement surface should render");
    let outside = point(
        replacement_surface.left() - px(4.0),
        replacement_surface.top(),
    );
    cx.simulate_mouse_up(
        replacement_cancel.center(),
        MouseButton::Left,
        Modifiers::default(),
    );
    cx.simulate_mouse_down(outside, MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_move(
        replacement_cancel.center(),
        MouseButton::Left,
        Modifiers::default(),
    );
    cx.simulate_mouse_up(
        replacement_cancel.center(),
        MouseButton::Left,
        Modifiers::default(),
    );
    cx.run_until_parked();

    assert!(
        idle_before_replacement
            && matches!(
                outcome.borrow().as_ref(),
                Some(AlertOutcome::Dismissed {
                    reason: super::super::ModalCloseReason::Programmatic,
                    ..
                })
            )
            && underlay.get() == 0
            && cx.update(|window, cx| super::super::window_modal_is_open(window, cx))
    );
}

#[gpui::test]
fn progress_action_disablement_disarms_before_the_next_render(cx: &mut TestAppContext) {
    install_test_catalogs(cx);
    let requests = Rc::new(Cell::new(0));
    let root_requests = requests.clone();
    let (root, cx) = cx.add_window_view(|_, cx| AlertFixture {
        invoker: cx.focus_handle().tab_stop(true),
        underlay_activations: Rc::new(Cell::new(0)),
        outcome: Rc::new(RefCell::new(None)),
        presentation: None,
    });
    let handle = cx.update(|window, cx| {
        root.update(cx, |_, cx| {
            ProgressDialog::new(
                ModalId::new("disable-progress-action"),
                "Disable progress action",
                "Disabling Action",
                "Working",
                ProgressState::Indeterminate,
                ProgressCancellation::Cancellable(ModalAction::new(
                    (),
                    "Cancel",
                    ModalActionRole::Cancel,
                    "disable-cancel",
                )),
            )
            .present(
                window,
                cx,
                move |_, _, _| {
                    root_requests.set(root_requests.get() + 1);
                    ProgressCancelDecision::Deny
                },
                |_, _| {},
            )
            .expect("progress should present")
        })
    });
    cx.run_until_parked();
    let cancel = cx
        .debug_bounds("modal-action-disable-cancel")
        .expect("progress Cancel action should render");

    cx.simulate_mouse_down(cancel.center(), MouseButton::Left, Modifiers::default());
    cx.update(|window, cx| {
        handle
            .update(
                ProgressDialogUpdate::new().cancellation_enabled(false),
                window,
                cx,
            )
            .expect("cancellation should disable");
    });
    let idle_after_disablement =
        cx.update(|window, cx| super::super::core::tests::modal_controls_are_idle(window, cx));
    cx.simulate_mouse_up(cancel.center(), MouseButton::Left, Modifiers::default());
    cx.run_until_parked();
    cx.update(|window, cx| {
        handle
            .update(
                ProgressDialogUpdate::new().cancellation_enabled(true),
                window,
                cx,
            )
            .expect("cancellation should re-enable");
    });
    cx.run_until_parked();
    let cancel = cx
        .debug_bounds("modal-action-disable-cancel")
        .expect("re-enabled Cancel action should render");
    let surface = cx
        .debug_bounds("modal-surface-1")
        .expect("modal surface should render");
    let outside = point(surface.left() - px(4.0), surface.top());
    cx.simulate_mouse_down(outside, MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_move(cancel.center(), MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_up(cancel.center(), MouseButton::Left, Modifiers::default());
    cx.run_until_parked();

    assert!(
        idle_after_disablement
            && requests.get() == 0
            && cx.update(|window, cx| {
                super::super::core::tests::modal_controls_are_idle(window, cx)
                    && super::super::window_modal_is_open(window, cx)
            })
    );
}

#[gpui::test]
fn modal_scrim_blocks_underlay_pointer_click_through(cx: &mut TestAppContext) {
    let (_, underlay, _, cx) = alert_window(cx);
    let underlay_bounds = cx
        .debug_bounds("modal-underlay-button")
        .expect("underlay should be painted");

    cx.simulate_click(underlay_bounds.center(), Modifiers::default());

    assert_eq!(underlay.get(), 0);
}

#[gpui::test]
fn alert_static_content_click_keeps_keyboard_focus(cx: &mut TestAppContext) {
    let (_, _, _, cx) = alert_window(cx);
    cx.simulate_keystrokes("tab tab");
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("modal-action-cancel-keyboard-focus")
            .is_some(),
        "Tab traversal should reach the non-first Cancel action"
    );

    for selector in ["modal-header-title", "modal-alert-message"] {
        let target = cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} should render"));
        cx.simulate_click(target.center(), Modifiers::default());
        cx.run_until_parked();

        let cancel_focused = cx
            .debug_bounds("modal-action-cancel-keyboard-focus")
            .is_some();
        let suppression_focused = cx
            .debug_bounds("modal-alert-suppression-keyboard-focus")
            .is_some();
        assert!(
            cancel_focused && !suppression_focused,
            "click on {selector} moved keyboard focus: cancel_focused={cancel_focused}, suppression_focused={suppression_focused}"
        );
    }
}

#[gpui::test]
fn modal_scrim_blocks_underlay_move_wheel_and_keyboard_input(cx: &mut TestAppContext) {
    let (_, underlay, _, cx) = alert_window(cx);
    let underlay_bounds = cx
        .debug_bounds("modal-underlay-button")
        .expect("underlay should be painted");
    let outside = underlay_bounds.center();

    cx.simulate_event(MouseMoveEvent {
        position: outside,
        pressed_button: None,
        modifiers: Modifiers::default(),
    });
    cx.simulate_event(ScrollEvent {
        position: outside,
        delta: ScrollDelta::Pixels(point(px(0.0), px(-20.0))),
        modifiers: Modifiers::default(),
        touch_phase: TouchPhase::Moved,
        source: gpui::ScrollSource::Pointer,
    });
    cx.simulate_keystrokes("a");
    cx.run_until_parked();

    assert_eq!(underlay.get(), 0);
}

struct DialogCompletionFocusFixture {
    invoker: FocusHandle,
    successor: FocusHandle,
    newer_owner: FocusHandle,
    show_successor: bool,
    completion: Option<super::super::DialogCompletion>,
    outcome: Rc<RefCell<Option<DialogOutcome<&'static str>>>>,
}

impl DialogCompletionFocusFixture {
    fn present(&mut self, window: &Window, cx: &mut Context<Self>) {
        let outcome = self.outcome.clone();
        self.completion = Some(
            Dialog::new(
                ModalId::new("programmatic-completion-dialog"),
                "Programmatic completion focus",
                "Complete Dialog",
                vec![
                    ModalAction::new(
                        "save",
                        "Save",
                        ModalActionRole::Affirmative,
                        "completion-save",
                    ),
                    ModalAction::new(
                        "cancel",
                        "Cancel",
                        ModalActionRole::Cancel,
                        "completion-cancel",
                    ),
                ],
                DialogInitialFocus::Action("save"),
            )
            .present(
                window,
                cx,
                |_, _, _| DialogCloseDecision::Pending,
                move |result, _| *outcome.borrow_mut() = Some(result),
            )
            .expect("Dialog should present"),
        );
    }

    fn queue_completion(
        &mut self,
        id: &'static str,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> super::super::DialogCompletion {
        Dialog::new(
            ModalId::new(id),
            "Queued programmatic completion focus",
            "Queued Dialog",
            vec![
                ModalAction::new("save", "Save", ModalActionRole::Affirmative, "queued-save"),
                ModalAction::new("cancel", "Cancel", ModalActionRole::Cancel, "queued-cancel"),
            ],
            DialogInitialFocus::Action("save"),
        )
        .present(
            window,
            cx,
            |_, _, _| DialogCloseDecision::Pending,
            |_, _| {},
        )
        .expect("Dialog should queue")
    }
}

impl Render for DialogCompletionFocusFixture {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        ModalLayer::new(
            div()
                .size_full()
                .child(div().track_focus(&self.invoker))
                .when(self.show_successor, |root| {
                    root.child(div().track_focus(&self.successor))
                })
                .child(div().track_focus(&self.newer_owner)),
        )
    }
}

fn dialog_completion_focus_window(
    cx: &mut TestAppContext,
) -> (Entity<DialogCompletionFocusFixture>, &mut VisualTestContext) {
    install_test_catalogs(cx);
    let (root, cx) = cx.add_window_view(|_, cx| DialogCompletionFocusFixture {
        invoker: cx.focus_handle().tab_stop(true),
        successor: cx.focus_handle().tab_stop(true),
        newer_owner: cx.focus_handle().tab_stop(true),
        show_successor: true,
        completion: None,
        outcome: Rc::new(RefCell::new(None)),
    });
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    (root, cx)
}

#[gpui::test]
fn dialog_programmatic_completion_focuses_a_live_successor(cx: &mut TestAppContext) {
    let (root, cx) = dialog_completion_focus_window(cx);
    let (invoker, successor) =
        root.read_with(cx, |root, _| (root.invoker.clone(), root.successor.clone()));
    cx.update(|window, cx| {
        invoker.focus(window, cx);
        root.update(cx, |root, cx| root.present(window, cx));
    });
    cx.run_until_parked();
    let completion = root
        .read_with(cx, |root, _| root.completion.clone())
        .expect("completion should be retained");

    cx.update(|window, cx| {
        completion
            .complete(window, Some(successor.clone()), cx)
            .expect("Dialog should complete");
    });
    cx.run_until_parked();

    assert!(cx.update(|window, _| successor.is_focused(window)));
    assert_eq!(
        root.read_with(cx, |root, _| root.outcome.borrow().clone()),
        Some(DialogOutcome::ProgrammaticallyCompleted)
    );
}

#[gpui::test]
fn queued_dialog_successor_is_restored_after_the_active_predecessor_closes(
    cx: &mut TestAppContext,
) {
    let (root, cx) = dialog_completion_focus_window(cx);
    let (invoker, successor) =
        root.read_with(cx, |root, _| (root.invoker.clone(), root.successor.clone()));
    let (active, queued) = cx.update(|window, cx| {
        invoker.focus(window, cx);
        root.update(cx, |root, cx| {
            root.present(window, cx);
            let queued = root.queue_completion("queued-successor", window, cx);
            let active = root
                .completion
                .clone()
                .expect("active completion should exist");
            (active, queued)
        })
    });
    cx.run_until_parked();

    cx.update(|window, cx| {
        queued
            .complete(window, Some(successor.clone()), cx)
            .expect("queued Dialog should complete");
        active
            .complete(window, None, cx)
            .expect("active predecessor should complete");
    });
    cx.run_until_parked();

    assert!(cx.update(|window, _| successor.is_focused(window)));
}

#[gpui::test]
fn queued_dialog_removed_successor_is_not_restored(cx: &mut TestAppContext) {
    let (root, cx) = dialog_completion_focus_window(cx);
    let (invoker, successor) =
        root.read_with(cx, |root, _| (root.invoker.clone(), root.successor.clone()));
    let (active, queued) = cx.update(|window, cx| {
        invoker.focus(window, cx);
        root.update(cx, |root, cx| {
            root.present(window, cx);
            let queued = root.queue_completion("queued-removed-successor", window, cx);
            let active = root
                .completion
                .clone()
                .expect("active completion should exist");
            (active, queued)
        })
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        queued
            .complete(window, Some(successor.clone()), cx)
            .expect("queued Dialog should complete");
    });
    root.update(cx, |root, cx| {
        root.show_successor = false;
        cx.notify();
    });
    cx.run_until_parked();

    cx.update(|window, cx| {
        active
            .complete(window, None, cx)
            .expect("active predecessor should complete");
    });
    cx.run_until_parked();

    assert!(!cx.update(|window, _| successor.is_focused(window)));
}

#[gpui::test]
fn later_active_dialog_successor_supersedes_a_queued_dialog_successor(cx: &mut TestAppContext) {
    let (root, cx) = dialog_completion_focus_window(cx);
    let (invoker, queued_successor, active_successor) = root.read_with(cx, |root, _| {
        (
            root.invoker.clone(),
            root.successor.clone(),
            root.newer_owner.clone(),
        )
    });
    let (active, queued) = cx.update(|window, cx| {
        invoker.focus(window, cx);
        root.update(cx, |root, cx| {
            root.present(window, cx);
            let queued = root.queue_completion("queued-superseded-successor", window, cx);
            let active = root
                .completion
                .clone()
                .expect("active completion should exist");
            (active, queued)
        })
    });
    cx.run_until_parked();

    cx.update(|window, cx| {
        queued
            .complete(window, Some(queued_successor.clone()), cx)
            .expect("queued Dialog should complete");
        active
            .complete(window, Some(active_successor.clone()), cx)
            .expect("active predecessor should complete");
    });
    cx.run_until_parked();

    assert!(
        cx.update(|window, _| active_successor.is_focused(window))
            && !cx.update(|window, _| queued_successor.is_focused(window))
    );
}

struct OtherOperatingSystemWindowRoot;

impl Render for OtherOperatingSystemWindowRoot {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

#[gpui::test]
fn dialog_programmatic_completion_rejects_another_operating_system_window(cx: &mut TestAppContext) {
    let (root, cx) = dialog_completion_focus_window(cx);
    cx.update(|window, cx| root.update(cx, |root, cx| root.present(window, cx)));
    cx.run_until_parked();
    let completion = root
        .read_with(cx, |root, _| root.completion.clone())
        .expect("completion should be retained");
    let other_window = cx
        .foreground_executor()
        .clone()
        .block_test(cx.update(|_, cx| {
            cx.open_window(WindowOptions::default(), |_, cx| {
                cx.new(|_| OtherOperatingSystemWindowRoot)
            })
        }))
        .expect("second Operating-System Window should open");

    let result = cx.update(|_, cx| {
        cx.update_window(other_window.into(), |_, window, cx| {
            completion.complete(window, None, cx)
        })
        .expect("second Operating-System Window should remain available")
    });

    assert!(matches!(
        result,
        Err(ModalTerminalOutcomeError::Stale(error))
            if error.attempted() == completion.presentation_id() && error.current().is_none()
    ));
}

#[gpui::test]
fn dialog_programmatic_completion_ignores_a_removed_successor(cx: &mut TestAppContext) {
    let (root, cx) = dialog_completion_focus_window(cx);
    let (invoker, successor) =
        root.read_with(cx, |root, _| (root.invoker.clone(), root.successor.clone()));
    cx.update(|window, cx| {
        invoker.focus(window, cx);
        root.update(cx, |root, cx| root.present(window, cx));
    });
    cx.run_until_parked();
    root.update(cx, |root, cx| {
        root.show_successor = false;
        cx.notify();
    });
    cx.run_until_parked();
    let completion = root
        .read_with(cx, |root, _| root.completion.clone())
        .expect("completion should be retained");

    cx.update(|window, cx| {
        completion
            .complete(window, Some(successor.clone()), cx)
            .expect("Dialog should complete");
    });
    cx.run_until_parked();

    assert!(!cx.update(|window, _| successor.is_focused(window)));
    assert!(!cx.update(|window, _| invoker.is_focused(window)));
}

#[gpui::test]
fn dialog_programmatic_completion_does_not_steal_from_a_newer_focus_owner(cx: &mut TestAppContext) {
    let (root, cx) = dialog_completion_focus_window(cx);
    let (invoker, successor, newer_owner) = root.read_with(cx, |root, _| {
        (
            root.invoker.clone(),
            root.successor.clone(),
            root.newer_owner.clone(),
        )
    });
    cx.update(|window, cx| {
        invoker.focus(window, cx);
        root.update(cx, |root, cx| root.present(window, cx));
    });
    cx.run_until_parked();
    let completion = root
        .read_with(cx, |root, _| root.completion.clone())
        .expect("completion should be retained");

    cx.update(|window, cx| {
        completion
            .complete(window, Some(successor.clone()), cx)
            .expect("Dialog should complete");
        newer_owner.focus(window, cx);
    });
    cx.run_until_parked();

    assert!(cx.update(|window, _| newer_owner.is_focused(window)));
    assert!(!cx.update(|window, _| successor.is_focused(window)));
}

struct DialogRevealBody {
    first: Entity<TextInput>,
    second: Entity<TextInput>,
}

impl Render for DialogRevealBody {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .child(div().h(px(28.0)).flex_shrink_0().child(self.first.clone()))
            .child(div().h(px(360.0)).flex_shrink_0())
            .child(div().h(px(28.0)).flex_shrink_0().child(self.second.clone()))
    }
}

struct DialogRevealFixture {
    body: Entity<DialogRevealBody>,
    initial: FocusHandle,
    invalid: FocusHandle,
    deny_with_invalid: bool,
    presentation: Option<super::super::DialogCompletion>,
}

impl DialogRevealFixture {
    fn present(&mut self, window: &Window, cx: &mut Context<Self>) {
        let invalid = self.invalid.clone();
        let deny_with_invalid = self.deny_with_invalid;
        self.presentation = Some(
            Dialog::new(
                ModalId::new("dialog-focus-reveal"),
                "Dialog focus reveal",
                "Focus Reveal",
                vec![
                    ModalAction::new(
                        "save",
                        "Save",
                        ModalActionRole::Affirmative,
                        "focus-reveal-save",
                    )
                    .default_action(true),
                    ModalAction::new(
                        "cancel",
                        "Cancel",
                        ModalActionRole::Cancel,
                        "focus-reveal-cancel",
                    ),
                ],
                DialogInitialFocus::Body(self.initial.clone()),
            )
            .body(self.body.clone())
            .present(
                window,
                cx,
                move |_, _, _| DialogCloseDecision::Deny {
                    first_invalid: deny_with_invalid.then(|| invalid.clone()),
                },
                |_, _| {},
            )
            .expect("focus-reveal Dialog should present"),
        );
    }
}

impl Render for DialogRevealFixture {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        ModalLayer::new(div().size_full())
    }
}

fn open_dialog_reveal_window(
    cx: &mut TestAppContext,
    initial_is_second: bool,
    deny_with_invalid: bool,
) -> WindowHandle<DialogRevealFixture> {
    install_test_catalogs(cx);
    cx.foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.0), px(0.0)),
                        size(px(320.0), px(240.0)),
                    ))),
                    ..WindowOptions::default()
                },
                move |window, cx| {
                    let first = cx.new(|cx| {
                        TextInput::new("reveal-first", "Reveal first", "", window, cx)
                            .debug_selector("dialog-reveal-first")
                            .return_behavior(TextInputReturnBehavior::Propagate)
                    });
                    let second = cx.new(|cx| {
                        TextInput::new("reveal-second", "Reveal second", "", window, cx)
                            .debug_selector("dialog-reveal-second")
                            .return_behavior(TextInputReturnBehavior::Propagate)
                    });
                    let first_focus = first.read(cx).focus_handle();
                    let second_focus = second.read(cx).focus_handle();
                    let initial = if initial_is_second {
                        second_focus.clone()
                    } else {
                        first_focus
                    };
                    cx.new(|cx| DialogRevealFixture {
                        body: cx.new(|_| DialogRevealBody { first, second }),
                        initial,
                        invalid: second_focus,
                        deny_with_invalid,
                        presentation: None,
                    })
                },
            )
        }))
        .unwrap_or_else(|error| panic!("focus-reveal Dialog window failed: {error}"))
}

#[gpui::test]
fn dialog_initial_body_focus_reveals_a_text_input_below_the_visible_body(cx: &mut TestAppContext) {
    let window = open_dialog_reveal_window(cx, true, false);
    let root = window.root(cx).expect("focus-reveal root should exist");
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    cx.update(|window, cx| {
        window.activate_window();
        root.update(cx, |root, cx| root.present(window, cx));
    });
    cx.run_until_parked();

    let viewport = cx
        .debug_bounds("modal-body-viewport")
        .expect("Dialog body viewport should render");
    let target = cx
        .debug_bounds("dialog-reveal-second")
        .expect("initial TextInput should render");
    let focused = root.read_with(&cx, |root, _| root.initial.clone());

    assert!(
        cx.update(|window, _| focused.is_focused(window)) && bounds_contains(viewport, target),
        "focused initial target {target:?} was outside body viewport {viewport:?}"
    );
}

#[gpui::test]
fn dialog_denied_validation_reveals_a_clipped_invalid_text_input(cx: &mut TestAppContext) {
    let window = open_dialog_reveal_window(cx, false, true);
    let root = window.root(cx).expect("focus-reveal root should exist");
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    cx.update(|window, cx| {
        window.activate_window();
        root.update(cx, |root, cx| root.present(window, cx));
    });
    cx.run_until_parked();

    cx.simulate_keystrokes("shift-tab");
    cx.run_until_parked();
    press_return(&mut cx);

    let viewport = cx
        .debug_bounds("modal-body-viewport")
        .expect("Dialog body viewport should render");
    let target = cx
        .debug_bounds("dialog-reveal-second")
        .expect("invalid TextInput should render");
    let invalid = root.read_with(&cx, |root, _| root.invalid.clone());

    assert!(
        cx.update(|window, _| invalid.is_focused(window)) && bounds_contains(viewport, target),
        "focused invalid target {target:?} was outside body viewport {viewport:?}"
    );
}

struct DialogCustomRevealBody {
    first: FocusHandle,
    second: FocusHandle,
}

impl Render for DialogCustomRevealBody {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .child(crate::DialogFocusTarget::new(
                div()
                    .debug_selector(|| "dialog-custom-reveal-first".to_owned())
                    .h(px(28.0))
                    .flex_shrink_0()
                    .track_focus(&self.first)
                    .child("First custom control"),
                self.first.clone(),
            ))
            .child(div().h(px(360.0)).flex_shrink_0())
            .child(crate::DialogFocusTarget::new(
                div()
                    .debug_selector(|| "dialog-custom-reveal-second".to_owned())
                    .h(px(28.0))
                    .flex_shrink_0()
                    .track_focus(&self.second)
                    .child("Second custom control"),
                self.second.clone(),
            ))
    }
}

struct DialogCustomRevealFixture {
    body: Entity<DialogCustomRevealBody>,
    initial: FocusHandle,
    invalid: FocusHandle,
    deny_with_invalid: bool,
    presentation: Option<super::super::DialogCompletion>,
}

impl DialogCustomRevealFixture {
    fn present(&mut self, window: &Window, cx: &mut Context<Self>) {
        let invalid = self.invalid.clone();
        let deny_with_invalid = self.deny_with_invalid;
        self.presentation = Some(
            Dialog::new(
                ModalId::new("dialog-custom-focus-reveal"),
                "Custom Dialog focus reveal",
                "Custom Focus Reveal",
                vec![
                    ModalAction::new(
                        "save",
                        "Save",
                        ModalActionRole::Affirmative,
                        "custom-focus-reveal-save",
                    )
                    .default_action(true),
                    ModalAction::new(
                        "cancel",
                        "Cancel",
                        ModalActionRole::Cancel,
                        "custom-focus-reveal-cancel",
                    ),
                ],
                DialogInitialFocus::Body(self.initial.clone()),
            )
            .body(self.body.clone())
            .present(
                window,
                cx,
                move |_, _, _| DialogCloseDecision::Deny {
                    first_invalid: deny_with_invalid.then(|| invalid.clone()),
                },
                |_, _| {},
            )
            .expect("custom focus-reveal Dialog should present"),
        );
    }
}

impl Render for DialogCustomRevealFixture {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        ModalLayer::new(div().size_full())
    }
}

fn open_dialog_custom_reveal_window(
    cx: &mut TestAppContext,
    initial_is_second: bool,
    deny_with_invalid: bool,
) -> WindowHandle<DialogCustomRevealFixture> {
    install_test_catalogs(cx);
    cx.foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.0), px(0.0)),
                        size(px(320.0), px(240.0)),
                    ))),
                    ..WindowOptions::default()
                },
                move |_, cx| {
                    let first = cx.focus_handle().tab_stop(true);
                    let second = cx.focus_handle().tab_stop(true);
                    let initial = if initial_is_second {
                        second.clone()
                    } else {
                        first.clone()
                    };
                    cx.new(|cx| DialogCustomRevealFixture {
                        body: cx.new(|_| DialogCustomRevealBody {
                            first: first.clone(),
                            second: second.clone(),
                        }),
                        initial,
                        invalid: second,
                        deny_with_invalid,
                        presentation: None,
                    })
                },
            )
        }))
        .unwrap_or_else(|error| panic!("custom focus-reveal Dialog window failed: {error}"))
}

#[gpui::test]
fn dialog_initial_body_focus_reveals_an_adapted_custom_control_below_the_visible_body(
    cx: &mut TestAppContext,
) {
    let window = open_dialog_custom_reveal_window(cx, true, false);
    let root = window
        .root(cx)
        .expect("custom focus-reveal root should exist");
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    cx.update(|window, cx| {
        window.activate_window();
        root.update(cx, |root, cx| root.present(window, cx));
    });
    cx.run_until_parked();

    let viewport = cx
        .debug_bounds("modal-body-viewport")
        .expect("Dialog body viewport should render");
    let target = cx
        .debug_bounds("dialog-custom-reveal-second")
        .expect("initial custom control should render");
    let focused = root.read_with(&cx, |root, _| root.initial.clone());

    assert!(
        cx.update(|window, _| focused.is_focused(window)) && bounds_contains(viewport, target),
        "focused initial custom target {target:?} was outside body viewport {viewport:?}"
    );
}

#[gpui::test]
fn dialog_denied_validation_reveals_an_adapted_clipped_custom_control(cx: &mut TestAppContext) {
    let window = open_dialog_custom_reveal_window(cx, false, true);
    let root = window
        .root(cx)
        .expect("custom focus-reveal root should exist");
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    cx.update(|window, cx| {
        window.activate_window();
        root.update(cx, |root, cx| root.present(window, cx));
    });
    cx.run_until_parked();

    cx.simulate_keystrokes("shift-tab");
    cx.run_until_parked();
    press_return(&mut cx);

    let viewport = cx
        .debug_bounds("modal-body-viewport")
        .expect("Dialog body viewport should render");
    let target = cx
        .debug_bounds("dialog-custom-reveal-second")
        .expect("invalid custom control should render");
    let invalid = root.read_with(&cx, |root, _| root.invalid.clone());

    assert!(
        cx.update(|window, _| invalid.is_focused(window)) && bounds_contains(viewport, target),
        "focused invalid custom target {target:?} was outside body viewport {viewport:?}"
    );
}

struct DialogFooterRevealFixture {
    presentation: Option<super::super::DialogCompletion>,
}

impl DialogFooterRevealFixture {
    fn present(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.presentation = Some(
            Dialog::new(
                ModalId::new("dialog-footer-focus-reveal"),
                "Dialog footer focus reveal",
                "Footer Focus Reveal",
                vec![
                    ModalAction::new(
                        "save",
                        "Save all localized changes and continue safely",
                        ModalActionRole::Affirmative,
                        "footer-reveal-save",
                    )
                    .default_action(true),
                    ModalAction::new(
                        "review",
                        "Review every entered setting before continuing",
                        ModalActionRole::Auxiliary,
                        "footer-reveal-review",
                    ),
                    ModalAction::new(
                        "replace",
                        "Replace the existing configuration after review",
                        ModalActionRole::Auxiliary,
                        "footer-reveal-replace",
                    ),
                    ModalAction::new(
                        "cancel",
                        "Cancel while retaining all entered information",
                        ModalActionRole::Cancel,
                        "footer-reveal-cancel",
                    ),
                ],
                DialogInitialFocus::Action("save"),
            )
            .present(
                window,
                cx,
                |_, _, _| DialogCloseDecision::Deny {
                    first_invalid: None,
                },
                |_, _| {},
            )
            .expect("footer focus-reveal Dialog should present"),
        );
    }
}

impl Render for DialogFooterRevealFixture {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        ModalLayer::new(div().size_full())
    }
}

#[gpui::test]
fn vertical_dialog_footer_traversal_reveals_each_focused_action_in_both_directions(
    cx: &mut TestAppContext,
) {
    install_test_catalogs(cx);
    let window = cx
        .foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(0.0), px(0.0)),
                        size(px(300.0), px(180.0)),
                    ))),
                    ..WindowOptions::default()
                },
                |_, cx| cx.new(|_| DialogFooterRevealFixture { presentation: None }),
            )
        }))
        .unwrap_or_else(|error| panic!("footer focus-reveal window failed: {error}"));
    let root = window
        .root(cx)
        .expect("footer focus-reveal root should exist");
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    cx.update(|window, cx| {
        window.activate_window();
        root.update(cx, |root, cx| root.present(window, cx));
    });
    cx.run_until_parked();

    let steps = [
        (
            None,
            "modal-action-footer-reveal-save",
            "modal-action-footer-reveal-save-keyboard-focus",
        ),
        (
            Some("tab"),
            "modal-action-footer-reveal-review",
            "modal-action-footer-reveal-review-keyboard-focus",
        ),
        (
            Some("tab"),
            "modal-action-footer-reveal-replace",
            "modal-action-footer-reveal-replace-keyboard-focus",
        ),
        (
            Some("tab"),
            "modal-action-footer-reveal-cancel",
            "modal-action-footer-reveal-cancel-keyboard-focus",
        ),
        (
            Some("tab"),
            "modal-action-footer-reveal-save",
            "modal-action-footer-reveal-save-keyboard-focus",
        ),
        (
            Some("shift-tab"),
            "modal-action-footer-reveal-cancel",
            "modal-action-footer-reveal-cancel-keyboard-focus",
        ),
        (
            Some("shift-tab"),
            "modal-action-footer-reveal-replace",
            "modal-action-footer-reveal-replace-keyboard-focus",
        ),
        (
            Some("shift-tab"),
            "modal-action-footer-reveal-review",
            "modal-action-footer-reveal-review-keyboard-focus",
        ),
        (
            Some("shift-tab"),
            "modal-action-footer-reveal-save",
            "modal-action-footer-reveal-save-keyboard-focus",
        ),
    ];
    for (key, action_selector, focus_selector) in steps {
        if let Some(key) = key {
            cx.simulate_keystrokes(key);
            cx.run_until_parked();
        }
        let footer = cx
            .debug_bounds("modal-footer-1")
            .expect("Dialog footer should render");
        let action = cx
            .debug_bounds(action_selector)
            .expect("focused footer action should render");
        assert!(
            cx.debug_bounds(focus_selector).is_some() && bounds_contains(footer, action),
            "focused action {action_selector} at {action:?} was outside footer viewport {footer:?}"
        );
    }
}

struct DialogFocusBody {
    first: Entity<TextInput>,
    second: Entity<TextInput>,
    show_second: bool,
}

impl Render for DialogFocusBody {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(div().h(px(28.0)).child(self.first.clone()))
            .when(self.show_second, |body| {
                body.child(div().h(px(28.0)).child(self.second.clone()))
            })
    }
}

struct DialogFocusFixture {
    invoker: FocusHandle,
    body: Entity<DialogFocusBody>,
    requests: Rc<RefCell<Vec<&'static str>>>,
    deny_with_first_invalid: bool,
    presentation: Option<super::super::DialogCompletion>,
}

impl DialogFocusFixture {
    fn present(&mut self, window: &Window, cx: &mut Context<Self>) {
        let initial = self.body.read(cx).first.read(cx).focus_handle();
        let first_invalid = self.deny_with_first_invalid.then(|| initial.clone());
        let requests = self.requests.clone();
        self.presentation = Some(
            Dialog::new(
                ModalId::new("dialog-focus"),
                "Dialog focus traversal",
                "Focus Traversal",
                vec![
                    ModalAction::new(
                        "options",
                        "Options",
                        ModalActionRole::Auxiliary,
                        "focus-options",
                    ),
                    ModalAction::new("cancel", "Cancel", ModalActionRole::Cancel, "focus-cancel"),
                    ModalAction::new("save", "Save", ModalActionRole::Affirmative, "focus-save")
                        .default_action(true),
                ],
                DialogInitialFocus::Body(initial),
            )
            .body(self.body.clone())
            .present(
                window,
                cx,
                move |request, _, _| {
                    requests.borrow_mut().push(*request.action_id());
                    DialogCloseDecision::Deny {
                        first_invalid: first_invalid.clone(),
                    }
                },
                |_, _| {},
            )
            .expect("focus Dialog should present"),
        );
    }
}

impl Render for DialogFocusFixture {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        ModalLayer::new(
            div()
                .size_full()
                .track_focus(&self.invoker)
                .child("Dialog underlay"),
        )
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DialogFocusTarget {
    Underlay,
    First,
    Second,
    Options,
    Cancel,
    Save,
    Other,
}

fn dialog_focus_target(
    root: &Entity<DialogFocusFixture>,
    window: &mut Window,
    cx: &mut App,
) -> DialogFocusTarget {
    let (invoker, body) = root.read_with(cx, |root, _| (root.invoker.clone(), root.body.clone()));
    let (first, second) = body.read_with(cx, |body, cx| {
        (
            body.first.read(cx).focus_handle(),
            body.second.read(cx).focus_handle(),
        )
    });
    if invoker.is_focused(window) {
        DialogFocusTarget::Underlay
    } else if first.is_focused(window) {
        DialogFocusTarget::First
    } else if second.is_focused(window) {
        DialogFocusTarget::Second
    } else {
        DialogFocusTarget::Other
    }
}

fn press_space(cx: &mut VisualTestContext) {
    let keystroke = Keystroke::parse("space").unwrap_or_default();
    cx.simulate_event(KeyDownEvent {
        keystroke: keystroke.clone(),
        prefer_character_input: false,
        is_held: false,
    });
    cx.simulate_event(KeyUpEvent { keystroke });
    cx.run_until_parked();
}

fn press_return(cx: &mut VisualTestContext) {
    let keystroke = Keystroke::parse("enter").unwrap_or_default();
    cx.simulate_event(KeyDownEvent {
        keystroke: keystroke.clone(),
        prefer_character_input: false,
        is_held: false,
    });
    cx.simulate_event(KeyUpEvent { keystroke });
    cx.run_until_parked();
}

fn observe_dialog_focus_target(
    root: &Entity<DialogFocusFixture>,
    cx: &mut VisualTestContext,
) -> DialogFocusTarget {
    let known = cx.update(|window, cx| dialog_focus_target(root, window, cx));
    if known != DialogFocusTarget::Other {
        return known;
    }
    let (requests, before) = root.read_with(cx, |root, _| {
        (root.requests.clone(), root.requests.borrow().len())
    });
    press_space(cx);
    match requests.borrow().get(before).copied() {
        Some("options") => DialogFocusTarget::Options,
        Some("cancel") => DialogFocusTarget::Cancel,
        Some("save") => DialogFocusTarget::Save,
        _ => DialogFocusTarget::Other,
    }
}

fn dialog_focus_window(
    cx: &mut TestAppContext,
    direction: TextDirection,
) -> (Entity<DialogFocusFixture>, &mut VisualTestContext) {
    install_test_catalogs(cx);
    cx.set_global(ModalDesktopPolicy::mac_os().with_text_direction(direction));
    let requests = Rc::new(RefCell::new(Vec::new()));
    let root_requests = requests.clone();
    let (root, cx) = cx.add_window_view(move |window, cx| {
        let first = cx.new(|cx| {
            TextInput::new("focus-first", "First field", "", window, cx)
                .return_behavior(TextInputReturnBehavior::Propagate)
        });
        let second = cx.new(|cx| {
            TextInput::new("focus-second", "Second field", "", window, cx)
                .return_behavior(TextInputReturnBehavior::Propagate)
        });
        DialogFocusFixture {
            invoker: cx.focus_handle().tab_stop(true),
            body: cx.new(|_| DialogFocusBody {
                first,
                second,
                show_second: true,
            }),
            requests: root_requests,
            deny_with_first_invalid: false,
            presentation: None,
        }
    });
    cx.update(|window, cx| {
        window.activate_window();
        let focus = root.read(cx).invoker.clone();
        focus.focus(window, cx);
        root.update(cx, |root, cx| root.present(window, cx));
    });
    cx.run_until_parked();
    (root, cx)
}

#[gpui::test]
fn dialog_denial_refocuses_the_original_initial_field_without_mutating_values(
    cx: &mut TestAppContext,
) {
    install_test_catalogs(cx);
    let requests = Rc::new(RefCell::new(Vec::new()));
    let root_requests = requests.clone();
    let (root, cx) = cx.add_window_view(move |window, cx| {
        let first = cx.new(|cx| {
            TextInput::new("denial-first", "First field", "alpha", window, cx)
                .return_behavior(TextInputReturnBehavior::Propagate)
        });
        let second = cx.new(|cx| {
            TextInput::new("denial-second", "Second field", "beta", window, cx)
                .return_behavior(TextInputReturnBehavior::Propagate)
        });
        DialogFocusFixture {
            invoker: cx.focus_handle().tab_stop(true),
            body: cx.new(|_| DialogFocusBody {
                first,
                second,
                show_second: true,
            }),
            requests: root_requests,
            deny_with_first_invalid: true,
            presentation: None,
        }
    });
    cx.update(|window, cx| {
        window.activate_window();
        let focus = root.read(cx).invoker.clone();
        focus.focus(window, cx);
        root.update(cx, |root, cx| root.present(window, cx));
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("tab");
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();

    let (first, second) = root.read_with(cx, |root, cx| {
        let body = root.body.read(cx);
        (body.first.clone(), body.second.clone())
    });
    let first_focus = first.read_with(cx, |input, _| input.focus_handle());
    let values_are_unchanged = first.read_with(cx, |input, _| input.value() == "alpha")
        && second.read_with(cx, |input, _| input.value() == "beta");
    assert!(cx.update(|window, _| first_focus.is_focused(window)) && values_are_unchanged);
}

#[gpui::test]
fn dialog_tab_order_includes_all_body_and_decision_stops_in_both_directions(
    cx: &mut TestAppContext,
) {
    let (root, cx) = dialog_focus_window(cx, TextDirection::LeftToRight);
    let mut actual = vec![observe_dialog_focus_target(&root, cx)];
    for key in [
        "tab",
        "tab",
        "tab",
        "tab",
        "tab",
        "shift-tab",
        "shift-tab",
        "shift-tab",
        "shift-tab",
        "shift-tab",
    ] {
        cx.simulate_keystrokes(key);
        cx.run_until_parked();
        actual.push(observe_dialog_focus_target(&root, cx));
    }

    assert_eq!(
        actual,
        vec![
            DialogFocusTarget::First,
            DialogFocusTarget::Second,
            DialogFocusTarget::Options,
            DialogFocusTarget::Cancel,
            DialogFocusTarget::Save,
            DialogFocusTarget::First,
            DialogFocusTarget::Save,
            DialogFocusTarget::Cancel,
            DialogFocusTarget::Options,
            DialogFocusTarget::Second,
            DialogFocusTarget::First,
        ]
    );
}

#[gpui::test]
fn right_to_left_dialog_tab_order_follows_logical_policy_not_button_geometry(
    cx: &mut TestAppContext,
) {
    let (root, cx) = dialog_focus_window(cx, TextDirection::RightToLeft);
    let mut actual = vec![observe_dialog_focus_target(&root, cx)];
    for key in [
        "tab",
        "tab",
        "tab",
        "tab",
        "tab",
        "shift-tab",
        "shift-tab",
        "shift-tab",
        "shift-tab",
        "shift-tab",
    ] {
        cx.simulate_keystrokes(key);
        cx.run_until_parked();
        actual.push(observe_dialog_focus_target(&root, cx));
    }

    assert_eq!(
        actual,
        vec![
            DialogFocusTarget::First,
            DialogFocusTarget::Second,
            DialogFocusTarget::Options,
            DialogFocusTarget::Cancel,
            DialogFocusTarget::Save,
            DialogFocusTarget::First,
            DialogFocusTarget::Save,
            DialogFocusTarget::Cancel,
            DialogFocusTarget::Options,
            DialogFocusTarget::Second,
            DialogFocusTarget::First,
        ]
    );
}

struct DialogCustomClickBody {
    first: FocusHandle,
    second: FocusHandle,
}

impl Render for DialogCustomClickBody {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(crate::DialogFocusTarget::new(
                div()
                    .debug_selector(|| "dialog-custom-click-first".to_owned())
                    .h(px(28.0))
                    .track_focus(&self.first)
                    .child("First custom control"),
                self.first.clone(),
            ))
            .child(crate::DialogFocusTarget::new(
                div()
                    .debug_selector(|| "dialog-custom-click-second".to_owned())
                    .h(px(28.0))
                    .track_focus(&self.second)
                    .child("Second custom control"),
                self.second.clone(),
            ))
    }
}

struct DialogCustomClickFixture {
    body: Entity<DialogCustomClickBody>,
    presentation: Option<super::super::DialogCompletion>,
}

impl DialogCustomClickFixture {
    fn present(&mut self, window: &Window, cx: &mut Context<Self>) {
        let initial = self.body.read(cx).second.clone();
        self.presentation = Some(
            Dialog::new(
                ModalId::new("dialog-custom-click"),
                "Custom Dialog click focus",
                "Custom Click Focus",
                vec![
                    ModalAction::new(
                        "save",
                        "Save",
                        ModalActionRole::Affirmative,
                        "custom-click-save",
                    )
                    .default_action(true),
                    ModalAction::new(
                        "cancel",
                        "Cancel",
                        ModalActionRole::Cancel,
                        "custom-click-cancel",
                    ),
                ],
                DialogInitialFocus::Body(initial),
            )
            .body(self.body.clone())
            .present(
                window,
                cx,
                |_, _, _| DialogCloseDecision::Deny {
                    first_invalid: None,
                },
                |_, _| {},
            )
            .expect("custom click Dialog should present"),
        );
    }
}

impl Render for DialogCustomClickFixture {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        ModalLayer::new(div().size_full())
    }
}

// The adapted controls rely on GPUI's default click-to-focus, which the modal surface suppresses
// only for presses that no descendant has already claimed.
#[gpui::test]
fn dialog_static_content_click_keeps_body_keyboard_focus(cx: &mut TestAppContext) {
    install_test_catalogs(cx);
    let (root, cx) = cx.add_window_view(|_, cx| DialogCustomClickFixture {
        body: cx.new(|cx| DialogCustomClickBody {
            first: cx.focus_handle().tab_stop(true),
            second: cx.focus_handle().tab_stop(true),
        }),
        presentation: None,
    });
    cx.update(|window, cx| {
        window.activate_window();
        root.update(cx, |root, cx| root.present(window, cx));
    });
    cx.run_until_parked();
    let (first, second) = root.read_with(cx, |root, cx| {
        let body = root.body.read(cx);
        (body.first.clone(), body.second.clone())
    });
    let focused = |cx: &mut VisualTestContext| {
        cx.update(|window, _| (first.is_focused(window), second.is_focused(window)))
    };
    let initial = focused(cx);

    let title = cx
        .debug_bounds("modal-header-title")
        .expect("Dialog title should render");
    cx.simulate_click(title.center(), Modifiers::default());
    cx.run_until_parked();
    let after_static_click = focused(cx);

    let control = cx
        .debug_bounds("dialog-custom-click-first")
        .expect("first custom control should render");
    cx.simulate_click(control.center(), Modifiers::default());
    cx.run_until_parked();
    let after_control_click = focused(cx);

    assert_eq!(
        (initial, after_static_click, after_control_click),
        ((false, true), (false, true), (true, false))
    );
}

#[gpui::test]
fn dialog_repairs_disabled_and_removed_body_focus_to_the_first_live_tab_stop(
    cx: &mut TestAppContext,
) {
    let (root, cx) = dialog_focus_window(cx, TextDirection::LeftToRight);
    let body = root.read_with(cx, |root, _| root.body.clone());
    let first = body.read_with(cx, |body, _| body.first.clone());
    first.update(cx, |input, cx| input.set_enabled(false, cx));
    cx.run_until_parked();
    let after_disable = cx.update(|window, cx| dialog_focus_target(&root, window, cx));

    body.update(cx, |body, cx| {
        body.show_second = false;
        cx.notify();
    });
    cx.run_until_parked();
    let after_remove = observe_dialog_focus_target(&root, cx);

    assert_eq!(
        (after_disable, after_remove),
        (DialogFocusTarget::Second, DialogFocusTarget::Options)
    );
}

struct AlertFocusFixture {
    invoker: FocusHandle,
    outcome: Rc<RefCell<Option<AlertOutcome<&'static str>>>>,
    presentation: Option<super::super::ModalPresentationHandle>,
}

impl AlertFocusFixture {
    fn present(&mut self, window: &Window, cx: &mut Context<Self>) {
        *self.outcome.borrow_mut() = None;
        let outcome = self.outcome.clone();
        self.presentation = Some(
            Alert::new(
                ModalId::new("alert-focus"),
                "Alert focus traversal",
                "Focus Traversal",
                "Every Alert control remains keyboard reachable.",
                vec![
                    ModalAction::new(
                        "save",
                        "Save",
                        ModalActionRole::Affirmative,
                        "alert-focus-save",
                    )
                    .default_action(true),
                    ModalAction::new(
                        "cancel",
                        "Cancel",
                        ModalActionRole::Cancel,
                        "alert-focus-cancel",
                    ),
                    ModalAction::new(
                        "options",
                        "Options",
                        ModalActionRole::Auxiliary,
                        "alert-focus-options",
                    ),
                ],
            )
            .suppression(AlertSuppression::new("Do not ask again", false))
            .present(window, cx, move |result, _| {
                *outcome.borrow_mut() = Some(result);
            })
            .expect("focus Alert should present"),
        );
    }
}

impl Render for AlertFocusFixture {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        ModalLayer::new(
            div()
                .size_full()
                .track_focus(&self.invoker)
                .child("Alert underlay"),
        )
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum AlertFocusTarget {
    Underlay,
    Suppression,
    Options,
    Cancel,
    Save,
}

fn observe_alert_focus_target(
    root: &Entity<AlertFocusFixture>,
    keys: &[&str],
    cx: &mut VisualTestContext,
) -> AlertFocusTarget {
    cx.update(|window, cx| root.update(cx, |root, cx| root.present(window, cx)));
    cx.run_until_parked();
    for key in keys {
        cx.simulate_keystrokes(key);
        cx.run_until_parked();
    }
    if cx.update(|window, cx| root.read(cx).invoker.is_focused(window)) {
        return AlertFocusTarget::Underlay;
    }

    press_space(cx);
    let outcome = root.read_with(cx, |root, _| root.outcome.borrow().clone());
    let target = match outcome {
        Some(AlertOutcome::Activated {
            action_id: "options",
            ..
        }) => AlertFocusTarget::Options,
        Some(AlertOutcome::Activated {
            action_id: "cancel",
            ..
        }) => AlertFocusTarget::Cancel,
        Some(AlertOutcome::Activated {
            action_id: "save", ..
        }) => AlertFocusTarget::Save,
        None => AlertFocusTarget::Suppression,
        Some(other) => panic!("unexpected Alert focus outcome: {other:?}"),
    };
    if cx.update(|window, cx| super::super::window_modal_is_open(window, cx)) {
        let presentation = root
            .read_with(cx, |root, _| root.presentation.clone())
            .expect("open Alert should retain its presentation");
        cx.update(|window, cx| {
            presentation
                .dismiss(window, cx)
                .expect("observed Alert should dismiss");
        });
        cx.run_until_parked();
    }
    target
}

#[gpui::test]
fn alert_tab_order_includes_suppression_and_decisions_without_underlay_escape(
    cx: &mut TestAppContext,
) {
    install_test_catalogs(cx);
    let outcome = Rc::new(RefCell::new(None));
    let root_outcome = outcome.clone();
    let (root, cx) = cx.add_window_view(move |_, cx| AlertFocusFixture {
        invoker: cx.focus_handle().tab_stop(true),
        outcome: root_outcome,
        presentation: None,
    });
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();

    let actual = vec![
        observe_alert_focus_target(&root, &[], cx),
        observe_alert_focus_target(&root, &["tab"], cx),
        observe_alert_focus_target(&root, &["tab", "tab"], cx),
        observe_alert_focus_target(&root, &["tab", "tab", "tab"], cx),
        observe_alert_focus_target(&root, &["tab", "tab", "tab", "tab"], cx),
        observe_alert_focus_target(&root, &["shift-tab"], cx),
        observe_alert_focus_target(&root, &["shift-tab", "shift-tab"], cx),
        observe_alert_focus_target(&root, &["shift-tab", "shift-tab", "shift-tab"], cx),
        observe_alert_focus_target(
            &root,
            &["shift-tab", "shift-tab", "shift-tab", "shift-tab"],
            cx,
        ),
    ];

    assert_eq!(
        actual,
        vec![
            AlertFocusTarget::Save,
            AlertFocusTarget::Suppression,
            AlertFocusTarget::Options,
            AlertFocusTarget::Cancel,
            AlertFocusTarget::Save,
            AlertFocusTarget::Cancel,
            AlertFocusTarget::Options,
            AlertFocusTarget::Suppression,
            AlertFocusTarget::Save,
        ]
    );
}

#[gpui::test]
fn right_to_left_alert_tab_order_keeps_suppression_and_logical_decisions_contained(
    cx: &mut TestAppContext,
) {
    install_test_catalogs(cx);
    cx.set_global(ModalDesktopPolicy::mac_os().with_text_direction(TextDirection::RightToLeft));
    let outcome = Rc::new(RefCell::new(None));
    let root_outcome = outcome.clone();
    let (root, cx) = cx.add_window_view(move |_, cx| AlertFocusFixture {
        invoker: cx.focus_handle().tab_stop(true),
        outcome: root_outcome,
        presentation: None,
    });
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();

    let actual = vec![
        observe_alert_focus_target(&root, &[], cx),
        observe_alert_focus_target(&root, &["tab"], cx),
        observe_alert_focus_target(&root, &["tab", "tab"], cx),
        observe_alert_focus_target(&root, &["tab", "tab", "tab"], cx),
        observe_alert_focus_target(&root, &["tab", "tab", "tab", "tab"], cx),
        observe_alert_focus_target(&root, &["shift-tab"], cx),
        observe_alert_focus_target(&root, &["shift-tab", "shift-tab"], cx),
        observe_alert_focus_target(&root, &["shift-tab", "shift-tab", "shift-tab"], cx),
        observe_alert_focus_target(
            &root,
            &["shift-tab", "shift-tab", "shift-tab", "shift-tab"],
            cx,
        ),
    ];

    assert_eq!(
        actual,
        vec![
            AlertFocusTarget::Save,
            AlertFocusTarget::Suppression,
            AlertFocusTarget::Options,
            AlertFocusTarget::Cancel,
            AlertFocusTarget::Save,
            AlertFocusTarget::Cancel,
            AlertFocusTarget::Options,
            AlertFocusTarget::Suppression,
            AlertFocusTarget::Save,
        ]
    );
}

struct CompositionDialogBody {
    input: Entity<TextInput>,
}

impl Render for CompositionDialogBody {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().h(px(28.0)).child(self.input.clone())
    }
}

struct CompositionDialogFixture {
    input: Entity<TextInput>,
    body: Entity<CompositionDialogBody>,
    requests: Rc<RefCell<Vec<(&'static str, ModalActivationSource)>>>,
    outcome: Rc<RefCell<Option<DialogOutcome<&'static str>>>>,
    lifecycle: Rc<RefCell<Vec<ModalLifecycleEvent>>>,
    presentation: Option<super::super::DialogCompletion>,
}

impl CompositionDialogFixture {
    fn present(&mut self, window: &Window, cx: &mut Context<Self>) {
        let requests = self.requests.clone();
        let outcome = self.outcome.clone();
        let lifecycle = self.lifecycle.clone();
        self.presentation = Some(
            Dialog::new(
                ModalId::new("composition-dialog"),
                "Dialog input composition",
                "Edit Name",
                vec![
                    ModalAction::new(
                        "save",
                        "Save",
                        ModalActionRole::Affirmative,
                        "composition-save",
                    )
                    .default_action(true),
                    ModalAction::new(
                        "cancel",
                        "Cancel",
                        ModalActionRole::Cancel,
                        "composition-cancel",
                    ),
                ],
                DialogInitialFocus::Body(self.input.read(cx).focus_handle()),
            )
            .body(self.body.clone())
            .present_with_lifecycle(
                window,
                cx,
                move |request, _, _| {
                    requests
                        .borrow_mut()
                        .push((*request.action_id(), request.source()));
                    DialogCloseDecision::Allow
                },
                move |result, _| *outcome.borrow_mut() = Some(result),
                move |event, _| lifecycle.borrow_mut().push(*event),
            )
            .expect("composition Dialog should present"),
        );
    }
}

impl Render for CompositionDialogFixture {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        ModalLayer::new(div().size_full())
    }
}

#[gpui::test]
fn focused_dialog_text_input_receives_printable_key_input(cx: &mut TestAppContext) {
    install_test_catalogs(cx);
    let requests = Rc::new(RefCell::new(Vec::new()));
    let outcome = Rc::new(RefCell::new(None));
    let lifecycle = Rc::new(RefCell::new(Vec::new()));
    let (root, cx) = cx.add_window_view(move |window, cx| {
        let input = cx.new(|cx| TextInput::new("printable-input", "Name", "", window, cx));
        let body = cx.new(|_| CompositionDialogBody {
            input: input.clone(),
        });
        CompositionDialogFixture {
            input,
            body,
            requests,
            outcome,
            lifecycle,
            presentation: None,
        }
    });
    cx.update(|window, cx| {
        window.activate_window();
        root.update(cx, |root, cx| root.present(window, cx));
    });
    cx.run_until_parked();
    let input = root.read_with(cx, |root, _| root.input.clone());

    cx.simulate_input("a");
    cx.run_until_parked();

    assert_eq!(
        cx.update(|window, cx| {
            (
                input.read(cx).focus_handle().is_focused(window),
                input.read(cx).value().to_owned(),
            )
        }),
        (true, "a".to_owned()),
    );
}

#[gpui::test]
fn return_commits_dialog_input_composition_before_a_later_default_submission(
    cx: &mut TestAppContext,
) {
    install_test_catalogs(cx);
    let requests = Rc::new(RefCell::new(Vec::new()));
    let outcome = Rc::new(RefCell::new(None));
    let lifecycle = Rc::new(RefCell::new(Vec::new()));
    let root_requests = requests.clone();
    let root_outcome = outcome.clone();
    let root_lifecycle = lifecycle.clone();
    let (root, cx) = cx.add_window_view(move |window, cx| {
        let input = cx.new(|cx| {
            TextInput::new("composition-input", "Name", "", window, cx)
                .return_behavior(TextInputReturnBehavior::Propagate)
                .escape_behavior(TextInputEscapeBehavior::Propagate)
        });
        let body = cx.new(|_| CompositionDialogBody {
            input: input.clone(),
        });
        CompositionDialogFixture {
            input,
            body,
            requests: root_requests,
            outcome: root_outcome,
            lifecycle: root_lifecycle,
            presentation: None,
        }
    });
    cx.update(|window, cx| {
        window.activate_window();
        root.update(cx, |root, cx| root.present(window, cx));
    });
    cx.run_until_parked();
    let input = root.read_with(cx, |root, _| root.input.clone());
    cx.update(|window, cx| {
        input.update(cx, |input, cx| {
            input.replace_and_mark_text_in_range(None, "日本", None, window, cx);
        });
    });

    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(
        input.read_with(cx, |input, _| input.composition().is_none())
            && requests.borrow().is_empty()
            && outcome.borrow().is_none()
            && cx.update(|window, cx| super::super::window_modal_is_open(window, cx))
    );

    cx.simulate_keystrokes("enter");
    cx.run_until_parked();

    assert_eq!(
        (requests.borrow().clone(), outcome.borrow().clone()),
        (
            vec![("save", ModalActivationSource::Return)],
            Some(DialogOutcome::Completed {
                action_id: "save",
                source: ModalActivationSource::Return,
            }),
        )
    );
}

#[gpui::test]
fn escape_cancels_dialog_input_composition_before_later_safe_cancel(cx: &mut TestAppContext) {
    install_test_catalogs(cx);
    let requests = Rc::new(RefCell::new(Vec::new()));
    let outcome = Rc::new(RefCell::new(None));
    let lifecycle = Rc::new(RefCell::new(Vec::new()));
    let root_requests = requests.clone();
    let root_outcome = outcome.clone();
    let root_lifecycle = lifecycle.clone();
    let (root, cx) = cx.add_window_view(move |window, cx| {
        let input = cx.new(|cx| {
            TextInput::new("escape-composition-input", "Name", "", window, cx)
                .escape_behavior(TextInputEscapeBehavior::Propagate)
        });
        let body = cx.new(|_| CompositionDialogBody {
            input: input.clone(),
        });
        CompositionDialogFixture {
            input,
            body,
            requests: root_requests,
            outcome: root_outcome,
            lifecycle: root_lifecycle,
            presentation: None,
        }
    });
    cx.update(|window, cx| {
        window.activate_window();
        root.update(cx, |root, cx| root.present(window, cx));
    });
    cx.run_until_parked();
    let (input, presentation) = root.read_with(cx, |root, _| {
        (
            root.input.clone(),
            root.presentation
                .as_ref()
                .expect("Dialog completion should be retained")
                .presentation_id(),
        )
    });
    cx.update(|window, cx| {
        input.update(cx, |input, cx| {
            input.replace_and_mark_text_in_range(None, "日本", None, window, cx);
        });
    });

    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(
        input.read_with(cx, |input, _| input.composition().is_none())
            && requests.borrow().is_empty()
            && outcome.borrow().is_none()
            && lifecycle.borrow().as_slice() == [ModalLifecycleEvent::Opened(presentation)]
            && cx.update(|window, cx| super::super::window_modal_is_open(window, cx)),
    );

    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    assert_eq!(
        (
            requests.borrow().clone(),
            outcome.borrow().clone(),
            lifecycle.borrow().clone(),
            cx.update(|window, cx| super::super::window_modal_is_open(window, cx)),
        ),
        (
            vec![("cancel", ModalActivationSource::Escape)],
            Some(DialogOutcome::Completed {
                action_id: "cancel",
                source: ModalActivationSource::Escape,
            }),
            vec![
                ModalLifecycleEvent::Opened(presentation),
                ModalLifecycleEvent::ActionRequested(presentation),
                ModalLifecycleEvent::Closing(presentation),
                ModalLifecycleEvent::Closed(presentation, ModalCloseReason::Cancelled),
            ],
            false,
        ),
    );
}

struct OwnedDialogMenuBody {
    lifecycle_owner: Rc<RefCell<Option<WeakEntity<DialogMenuFixture>>>>,
    trace: Rc<RefCell<Vec<&'static str>>>,
}

impl Render for OwnedDialogMenuBody {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let lifecycle_owner = self.lifecycle_owner.clone();
        let trace = self.trace.clone();
        Menu::new(
            "dialog-owned-menu",
            "Dialog options",
            vec![MenuEntry::action("Choose option", ())],
        )
        .size(MenuSize::Small)
        .debug_selector("dialog-owned-menu-trigger")
        .on_activate(|_, _, _| {})
        .on_lifecycle(move |event, cx| {
            if matches!(event, MenuLifecycleEvent::Closed(MenuCloseReason::Replaced))
                && let Some(owner) = lifecycle_owner.borrow().clone()
            {
                trace.borrow_mut().push("menu-closed");
                let _ = owner.update(cx, |fixture, _| fixture.menu_closed += 1);
            }
        })
    }
}

struct DialogMenuFixture {
    body: Entity<OwnedDialogMenuBody>,
    presentation: Option<super::super::DialogCompletion>,
    allow_actions: bool,
    outcome: Rc<RefCell<Option<DialogOutcome<&'static str>>>>,
    menu_closed: usize,
    /// The owned Menu's close, the Dialog's outcome, and a successor's opening, in delivery order.
    trace: Rc<RefCell<Vec<&'static str>>>,
    /// Whether the window still presented a Menu when the Dialog delivered its outcome.
    menu_open_at_outcome: Rc<Cell<Option<bool>>>,
}

impl DialogMenuFixture {
    fn present(&mut self, window: &Window, cx: &mut Context<Self>) {
        let allow_actions = self.allow_actions;
        let outcome = self.outcome.clone();
        let trace = self.trace.clone();
        let menu_open_at_outcome = self.menu_open_at_outcome.clone();
        let window_handle = window.window_handle();
        self.presentation = Some(
            Dialog::new(
                ModalId::new("dialog-owned-menu-fixture"),
                "Dialog with options",
                "Edit Options",
                vec![
                    ModalAction::new("save", "Save", ModalActionRole::Affirmative, "dialog-save")
                        .default_action(true),
                    ModalAction::new("cancel", "Cancel", ModalActionRole::Cancel, "dialog-cancel"),
                ],
                DialogInitialFocus::Action("save"),
            )
            .body(self.body.clone())
            .present(
                window,
                cx,
                move |_, _, _| {
                    if allow_actions {
                        DialogCloseDecision::Allow
                    } else {
                        DialogCloseDecision::Deny {
                            first_invalid: None,
                        }
                    }
                },
                move |result, cx| {
                    trace.borrow_mut().push("dialog-outcome");
                    menu_open_at_outcome.set(
                        window_handle
                            .update(cx, |_, window, cx| {
                                crate::menu::window_menu_is_open(window, cx)
                            })
                            .ok(),
                    );
                    *outcome.borrow_mut() = Some(result);
                },
            )
            .expect("dialog should present"),
        );
    }
}

impl Render for DialogMenuFixture {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        ModalLayer::new(TooltipLayer::new(
            div().size_full().child(
                Menu::new(
                    "underlay-menu",
                    "Underlay options",
                    vec![MenuEntry::action("Underlay action", ())],
                )
                .size(MenuSize::Small)
                .debug_selector("underlay-menu-trigger")
                .on_activate(|_, _, _| {}),
            ),
        ))
    }
}

fn dialog_menu_window(
    cx: &mut TestAppContext,
) -> (Entity<DialogMenuFixture>, &mut VisualTestContext) {
    install_test_catalogs(cx);
    let lifecycle_owner = Rc::new(RefCell::new(None));
    let body_lifecycle_owner = lifecycle_owner.clone();
    let trace = Rc::new(RefCell::new(Vec::new()));
    let body_trace = trace.clone();
    let (root, cx) = cx.add_window_view(move |_, cx| DialogMenuFixture {
        body: cx.new(|_| OwnedDialogMenuBody {
            lifecycle_owner: body_lifecycle_owner,
            trace: body_trace,
        }),
        presentation: None,
        allow_actions: false,
        outcome: Rc::new(RefCell::new(None)),
        menu_closed: 0,
        trace,
        menu_open_at_outcome: Rc::new(Cell::new(None)),
    });
    *lifecycle_owner.borrow_mut() = Some(root.downgrade());
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    (root, cx)
}

#[gpui::test]
fn unrelated_menu_should_be_dismissed_before_the_first_modal_opens(cx: &mut TestAppContext) {
    let (root, cx) = dialog_menu_window(cx);
    let trigger = cx
        .debug_bounds("underlay-menu-trigger")
        .expect("underlay menu trigger should render");
    cx.simulate_click(trigger.center(), Modifiers::default());
    cx.run_until_parked();
    assert!(cx.update(|window, cx| crate::menu::window_menu_is_open(window, cx)));

    cx.update(|window, cx| root.update(cx, |root, cx| root.present(window, cx)));
    cx.run_until_parked();

    assert!(!cx.update(|window, cx| crate::menu::window_menu_is_open(window, cx)));
    assert!(cx.debug_bounds("modal-surface-1").is_some());
}

#[gpui::test]
fn dialog_owned_menu_escape_should_restore_inside_the_dialog_without_closing_it(
    cx: &mut TestAppContext,
) {
    let (root, cx) = dialog_menu_window(cx);
    cx.update(|window, cx| root.update(cx, |root, cx| root.present(window, cx)));
    cx.run_until_parked();
    let previous_focus = cx.update(|window, cx| window.focused(cx)).unwrap();
    let trigger = cx
        .debug_bounds("dialog-owned-menu-trigger")
        .expect("dialog menu trigger should render");
    cx.simulate_click(trigger.center(), Modifiers::default());
    cx.run_until_parked();
    assert!(
        cx.update(|window, cx| { crate::menu::window_menu_is_owned_by_current_modal(window, cx) })
    );

    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(cx.update(|window, cx| super::super::window_modal_is_open(window, cx)));
    assert!(!cx.update(|window, cx| crate::menu::window_menu_is_open(window, cx)));
    assert!(cx.update(|window, _| previous_focus.is_focused(window)));

    cx.simulate_keystrokes("space");
    cx.run_until_parked();
    assert!(!cx.update(|window, cx| crate::menu::window_menu_is_open(window, cx)));
}

#[gpui::test]
fn programmatic_dialog_completion_closes_owned_menu_before_parent(cx: &mut TestAppContext) {
    let (root, cx) = dialog_menu_window(cx);
    cx.update(|window, cx| root.update(cx, |root, cx| root.present(window, cx)));
    cx.run_until_parked();
    let trigger = cx
        .debug_bounds("dialog-owned-menu-trigger")
        .expect("dialog menu trigger should render");
    cx.simulate_click(trigger.center(), Modifiers::default());
    cx.run_until_parked();
    let completion = root
        .read_with(cx, |root, _| root.presentation.clone())
        .expect("Dialog completion should be retained");

    cx.update(|window, cx| {
        completion
            .complete(window, None, cx)
            .expect("Dialog should complete programmatically");
    });
    cx.run_until_parked();
    let duplicate = cx.update(|window, cx| completion.complete(window, None, cx));

    assert_eq!(duplicate, Err(ModalTerminalOutcomeError::AlreadyDelivered));
    assert!(!cx.update(|window, cx| crate::menu::window_menu_is_open(window, cx)));
    assert!(!cx.update(|window, cx| super::super::window_modal_is_open(window, cx)));
    assert_eq!(
        root.read_with(cx, |root, _| root.outcome.borrow().clone()),
        Some(DialogOutcome::ProgrammaticallyCompleted)
    );
    assert_eq!(
        root.read_with(cx, |root, _| root.trace.borrow().clone()),
        ["menu-closed", "dialog-outcome"]
    );
}

#[gpui::test]
fn programmatic_dialog_completion_defers_owned_menu_lifecycle_beyond_caller_update(
    cx: &mut TestAppContext,
) {
    let (root, cx) = dialog_menu_window(cx);
    cx.update(|window, cx| root.update(cx, |root, cx| root.present(window, cx)));
    cx.run_until_parked();
    let trigger = cx
        .debug_bounds("dialog-owned-menu-trigger")
        .expect("dialog menu trigger should render");
    cx.simulate_click(trigger.center(), Modifiers::default());
    cx.run_until_parked();

    cx.update(|window, cx| {
        root.update(cx, |root, cx| {
            root.presentation
                .clone()
                .expect("Dialog completion should be retained")
                .complete(window, None, cx)
                .expect("Dialog should complete programmatically");
            assert_eq!(root.menu_closed, 0);
        });
    });
    cx.run_until_parked();

    assert_eq!(root.read_with(cx, |root, _| root.menu_closed), 1);
    assert!(!cx.update(|window, cx| crate::menu::window_menu_is_open(window, cx)));
    assert!(!cx.update(|window, cx| super::super::window_modal_is_open(window, cx)));
}

#[gpui::test]
fn public_dialog_replacement_retires_owned_menu_before_successor_open(cx: &mut TestAppContext) {
    let (root, cx) = dialog_menu_window(cx);
    cx.update(|window, cx| root.update(cx, |root, cx| root.present(window, cx)));
    cx.run_until_parked();
    let trigger = cx
        .debug_bounds("dialog-owned-menu-trigger")
        .expect("dialog menu trigger should render");
    cx.simulate_click(trigger.center(), Modifiers::default());
    cx.run_until_parked();
    assert!(cx.update(|window, cx| crate::menu::window_menu_is_open(window, cx)));
    let trace = root.read_with(cx, |root, _| root.trace.clone());
    let successor_trace = trace.clone();

    let replacement = cx.update(|window, cx| {
        root.update(cx, |_, cx| {
            Dialog::new(
                ModalId::new("owned-menu-replacement-dialog"),
                "Owned Menu replacement Dialog",
                "Replacement Dialog",
                vec![
                    ModalAction::new(
                        "finish",
                        "Finish",
                        ModalActionRole::Affirmative,
                        "owned-menu-replacement-finish",
                    ),
                    ModalAction::new(
                        "cancel",
                        "Cancel",
                        ModalActionRole::Cancel,
                        "owned-menu-replacement-cancel",
                    ),
                ],
                DialogInitialFocus::Action("finish"),
            )
            .replace_active(
                window,
                cx,
                |_, _, _| DialogCloseDecision::Pending,
                |_, _| {},
                move |event, _| {
                    if matches!(event, ModalLifecycleEvent::Opened(_)) {
                        successor_trace.borrow_mut().push("successor-opened");
                    }
                },
            )
            .expect("Dialog should replace owned-Menu predecessor")
        })
    });
    cx.run_until_parked();

    assert!(!cx.update(|window, cx| crate::menu::window_menu_is_open(window, cx)));
    assert!(cx.update(|window, cx| super::super::window_modal_is_open(window, cx)));
    assert_eq!(
        root.read_with(cx, |root, _| root.outcome.borrow().clone()),
        Some(DialogOutcome::Dismissed(ModalCloseReason::Replaced))
    );
    assert_eq!(
        *trace.borrow(),
        ["menu-closed", "dialog-outcome", "successor-opened"]
    );
    cx.update(|window, cx| {
        replacement
            .complete(window, None, cx)
            .expect("replacement Dialog should complete");
    });
}

#[gpui::test]
fn queued_dialog_programmatic_completion_delivers_without_opening(cx: &mut TestAppContext) {
    let (root, _, _, cx) = alert_window(cx);
    let outcome = Rc::new(RefCell::new(None));
    let result_outcome = outcome.clone();
    let completion = cx.update(|window, cx| {
        root.update(cx, |_, cx| {
            Dialog::new(
                ModalId::new("queued-programmatic-dialog"),
                "Queued programmatic completion",
                "Queued Dialog",
                vec![
                    ModalAction::new(
                        "save",
                        "Save",
                        ModalActionRole::Affirmative,
                        "queued-dialog-save",
                    ),
                    ModalAction::new(
                        "cancel",
                        "Cancel",
                        ModalActionRole::Cancel,
                        "queued-dialog-cancel",
                    ),
                ],
                DialogInitialFocus::Action("save"),
            )
            .present(
                window,
                cx,
                |_, _, _| DialogCloseDecision::Pending,
                move |result, _| *result_outcome.borrow_mut() = Some(result),
            )
            .expect("Dialog should queue")
        })
    });

    cx.update(|window, cx| {
        completion
            .complete(window, None, cx)
            .expect("queued Dialog should complete");
    });
    cx.run_until_parked();

    assert_eq!(
        outcome.borrow().clone(),
        Some(DialogOutcome::ProgrammaticallyCompleted)
    );
    assert!(cx.update(|window, cx| super::super::window_modal_is_open(window, cx)));
    assert!(cx.debug_bounds("modal-surface-2").is_none());
}

#[gpui::test]
fn command_period_closes_owned_menu_before_allowed_parent_cancellation(cx: &mut TestAppContext) {
    let (root, cx) = dialog_menu_window(cx);
    root.update(cx, |root, _| root.allow_actions = true);
    cx.update(|window, cx| root.update(cx, |root, cx| root.present(window, cx)));
    cx.run_until_parked();
    let trigger = cx
        .debug_bounds("dialog-owned-menu-trigger")
        .expect("dialog menu trigger should render");
    cx.simulate_click(trigger.center(), Modifiers::default());
    cx.run_until_parked();

    cx.simulate_keystrokes("cmd-.");
    cx.run_until_parked();

    assert!(!cx.update(|window, cx| crate::menu::window_menu_is_open(window, cx)));
    assert!(!cx.update(|window, cx| super::super::window_modal_is_open(window, cx)));
    assert_eq!(
        root.read_with(cx, |root, _| root.outcome.borrow().clone()),
        Some(DialogOutcome::Completed {
            action_id: "cancel",
            source: ModalActivationSource::CommandPeriod,
        })
    );
    assert_eq!(
        root.read_with(cx, |root, _| root.menu_open_at_outcome.get()),
        Some(false)
    );
}

#[gpui::test]
fn underlay_menu_attempt_should_be_blocked_while_a_modal_is_open(cx: &mut TestAppContext) {
    let (root, cx) = dialog_menu_window(cx);
    let underlay = cx
        .debug_bounds("underlay-menu-trigger")
        .expect("underlay menu trigger should render");
    cx.update(|window, cx| root.update(cx, |root, cx| root.present(window, cx)));
    cx.run_until_parked();

    cx.simulate_click(underlay.center(), Modifiers::default());
    cx.run_until_parked();

    assert!(!cx.update(|window, cx| crate::menu::window_menu_is_open(window, cx)));
}

#[test]
fn surface_contains_includes_edges_and_rejects_scrim() {
    let geometry = ModalSurfaceGeometry {
        origin_x: px(10.0),
        origin_y: px(20.0),
        size: size(px(100.0), px(80.0)),
    };

    for (x, y) in [
        (10.0, 20.0),
        (110.0, 20.0),
        (10.0, 100.0),
        (110.0, 100.0),
        (10.0, 60.0),
        (110.0, 60.0),
        (60.0, 20.0),
        (60.0, 100.0),
        (60.0, 60.0),
    ] {
        assert!(
            surface_contains(geometry, point(px(x), px(y))),
            "inside ({x}, {y})"
        );
    }
    for (x, y) in [(9.0, 20.0), (111.0, 60.0), (60.0, 19.0), (60.0, 101.0)] {
        assert!(
            !surface_contains(geometry, point(px(x), px(y))),
            "outside ({x}, {y})"
        );
    }
}

#[test]
fn modal_default_and_cancel_resolution_uses_semantics_not_position() {
    let mut actions = vec![
        ModalRenderAction {
            label: "Cancel".into(),
            role: ModalActionRole::Cancel,
            intent: ModalActionIntent::Ordinary,
            emphasis: ModalActionEmphasis::Standard,
            enabled: true,
            is_default: false,
            debug_identity: "cancel".into(),
        },
        ModalRenderAction {
            label: "Save".into(),
            role: ModalActionRole::Affirmative,
            intent: ModalActionIntent::Ordinary,
            emphasis: ModalActionEmphasis::Standard,
            enabled: true,
            is_default: true,
            debug_identity: "save".into(),
        },
    ];

    assert_eq!(
        (
            enabled_action(Some(1), &actions),
            enabled_action(Some(0), &actions)
        ),
        (Some(1), Some(0))
    );
    assert_eq!(safe_cancel_action(Some(0), &actions), Some(0));
    assert_eq!(safe_cancel_action(Some(1), &actions), None);
    assert_eq!(safe_cancel_action(None, &actions), None);
    assert_eq!(safe_cancel_action(Some(2), &actions), None);
    assert_eq!(enabled_action(None, &actions), None);
    assert_eq!(enabled_action(Some(2), &actions), None);

    actions[0].intent = ModalActionIntent::Destructive;
    assert_eq!(safe_cancel_action(Some(0), &actions), None);
    actions[0].intent = ModalActionIntent::Ordinary;
    actions[0].enabled = false;
    assert_eq!(safe_cancel_action(Some(0), &actions), None);
    actions[1].enabled = false;
    assert_eq!(enabled_action(Some(1), &actions), None);
}

#[gpui::test]
fn modals_publish_a_modal_dialog_and_hide_the_underlay(cx: &mut TestAppContext) {
    use crate::a11y_testing::{A11yTree, perform};
    use gpui::accesskit::Action;

    let (root, _underlay, outcome, cx) = alert_window(cx);
    let tree = A11yTree::read(cx);
    let alert = tree.node("Render alert");
    assert_eq!(alert["aria"]["role"], "AlertDialog");
    assert_eq!(alert["aria"]["modal"], true);
    assert_eq!(
        alert["aria"]["description"],
        "Choose whether to save the current changes."
    );
    assert!(tree.exposed(alert));
    assert!(tree.exposed(tree.node("Save")));
    assert!(!tree.exposed(tree.node("Underlay")));

    perform(cx, tree.node("Cancel"), Action::Click);
    let tree = A11yTree::read(cx);
    assert!(tree.find("Render alert").is_none());
    assert!(tree.exposed(tree.node("Underlay")));
    assert!(outcome.borrow().is_some());
    let invoker = root.read_with(cx, |root, _| root.invoker.clone());
    assert!(cx.update(|window, _| invoker.is_focused(window)));
}

#[gpui::test]
fn modals_without_a_focusable_control_report_the_dialog_as_focused(cx: &mut TestAppContext) {
    use crate::a11y_testing::A11yTree;

    install_test_catalogs(cx);
    let (root, cx) = cx.add_window_view(|_, _| ProgressGeometryFixture { handle: None });
    cx.update(|window, cx| {
        window.activate_window();
        root.update(cx, |root, cx| {
            root.handle = Some(
                ProgressDialog::new(
                    ModalId::new("programmatic-progress"),
                    "Programmatic progress",
                    "Updating Project",
                    "Starting",
                    ProgressState::Indeterminate,
                    ProgressCancellation::<()>::programmatic_only(Duration::from_secs(30)),
                )
                .present(
                    window,
                    cx,
                    |_, _, _| ProgressCancelDecision::Deny,
                    |_, _| {},
                )
                .expect("programmatic progress should present"),
            );
        });
    });

    let tree = A11yTree::read(cx);
    assert_eq!(
        tree.focused().unwrap()["aria"]["label"],
        "Programmatic progress"
    );

    cx.simulate_keystrokes("tab");
    let tree = A11yTree::read(cx);
    assert_eq!(
        tree.focused().unwrap()["aria"]["label"],
        "Programmatic progress"
    );
}

#[gpui::test]
fn alert_suppression_publishes_a_checkbox_that_toggles_on_request(cx: &mut TestAppContext) {
    use crate::a11y_testing::{A11yTree, perform, supports};
    use gpui::accesskit::Action;

    let (_, _, outcome, cx) = alert_window(cx);
    let tree = A11yTree::read(cx);
    let suppression = tree.node("Do not ask again");
    assert_eq!(suppression["aria"]["role"], "CheckBox");
    assert_eq!(suppression["aria"]["toggled"], "False");
    assert!(supports(suppression, Action::Click));

    perform(cx, suppression, Action::Click);
    let tree = A11yTree::read(cx);
    assert_eq!(tree.node("Do not ask again")["aria"]["toggled"], "True");

    perform(cx, tree.node("Save"), Action::Click);
    assert!(matches!(
        outcome.borrow().as_ref(),
        Some(AlertOutcome::Activated {
            action_id: "save",
            suppression_selected: Some(true),
            ..
        })
    ));
}

struct AvailabilityFixture {
    invoker: FocusHandle,
    body: Entity<DialogFocusBody>,
}

impl Render for AvailabilityFixture {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        ModalLayer::new(
            div()
                .size_full()
                .track_focus(&self.invoker)
                .child("Availability underlay"),
        )
    }
}

/// Presents a Dialog whose body is one focused field and whose default Save starts available only
/// when `save_available`. Returns the body, the Dialog's retained authority, and every action the
/// Dialog requested, which it denies so the Dialog stays open.
fn availability_dialog_window(
    cx: &mut TestAppContext,
    save_available: bool,
) -> (
    Entity<DialogFocusBody>,
    super::super::DialogCompletion,
    Rc<RefCell<Vec<&'static str>>>,
    &mut VisualTestContext,
) {
    install_test_catalogs(cx);
    let (root, cx) = cx.add_window_view(|window, cx| {
        let first = cx.new(|cx| {
            TextInput::new("availability-host", "Host", "", window, cx)
                .return_behavior(TextInputReturnBehavior::Propagate)
        });
        let second = cx.new(|cx| TextInput::new("availability-unused", "Unused", "", window, cx));
        AvailabilityFixture {
            invoker: cx.focus_handle().tab_stop(true),
            body: cx.new(|_| DialogFocusBody {
                first,
                second,
                show_second: false,
            }),
        }
    });
    let requests = Rc::new(RefCell::new(Vec::new()));
    let dialog_requests = requests.clone();
    let completion = cx.update(|window, cx| {
        window.activate_window();
        root.update(cx, |root, cx| {
            let field = root.body.read(cx).first.read(cx).focus_handle();
            Dialog::new(
                ModalId::new("availability"),
                "Action availability",
                "Availability",
                vec![
                    ModalAction::new(
                        "save",
                        "Save",
                        ModalActionRole::Affirmative,
                        "availability-save",
                    )
                    .default_action(true)
                    .enabled(save_available),
                    ModalAction::new(
                        "cancel",
                        "Cancel",
                        ModalActionRole::Cancel,
                        "availability-cancel",
                    ),
                ],
                DialogInitialFocus::Body(field),
            )
            .body(root.body.clone())
            .present(
                window,
                cx,
                move |request, _, _| {
                    dialog_requests.borrow_mut().push(*request.action_id());
                    DialogCloseDecision::Deny {
                        first_invalid: None,
                    }
                },
                |_, _| {},
            )
            .expect("a Dialog whose default starts unavailable should present")
        })
    });
    cx.run_until_parked();
    let body = root.read_with(cx, |root, _| root.body.clone());
    (body, completion, requests, cx)
}

/// Typing the first character of a form makes its default available in place: the Dialog stays
/// the same presentation, the field keeps focus and its caret, and the action keeps its
/// accessibility node, which assistive technology then reads as available.
#[gpui::test]
fn dialog_default_becomes_available_in_place_keeping_field_focus_and_caret(
    cx: &mut TestAppContext,
) {
    use crate::a11y_testing::{A11yTree, node_id};

    let (body, completion, requests, cx) = availability_dialog_window(cx, false);
    let field = body.read_with(cx, |body, _| body.first.clone());
    let field_focus = field.read_with(cx, |input, _| input.focus_handle());
    let presentation = completion.presentation_id();
    let before = A11yTree::read(cx).node("Save").clone();

    cx.simulate_input("a");
    cx.simulate_keystrokes("left");
    // An unavailable default ignores Return.
    press_return(cx);
    cx.update(|window, cx| completion.set_action_enabled(&"save", true, window, cx))
        .expect("the presented Dialog should make Save available");
    cx.run_until_parked();
    cx.simulate_input("b");

    let after = A11yTree::read(cx).node("Save").clone();
    let value = field.read_with(cx, |input, _| input.value().to_owned());
    let focused = cx.update(|window, _| field_focus.is_focused(window));
    let current = cx.update(|window, cx| {
        super::super::current_modal_parent(window, cx).map(|parent| parent.presentation)
    });
    press_return(cx);

    assert_eq!(
        current,
        Some(presentation),
        "the same Dialog stays presented"
    );
    assert!(focused, "the field keeps keyboard focus");
    assert_eq!(value, "ba", "typing continues at the caret the person left");
    assert_eq!(before["aria"]["disabled"], true);
    assert_ne!(after["aria"]["disabled"], true);
    assert_eq!(
        node_id(&before),
        node_id(&after),
        "Save keeps its accessibility node"
    );
    assert_eq!(
        requests.borrow().as_slice(),
        ["save"],
        "Return chooses Save only once it is available"
    );
}

/// An action made unavailable dispatches nothing from that moment, including a press already
/// underway, and the safe Cancel path can't be made unavailable.
#[gpui::test]
fn an_unavailable_dialog_action_dispatches_nothing_from_pointer_or_return(cx: &mut TestAppContext) {
    let (_, completion, requests, cx) = availability_dialog_window(cx, true);
    let save = cx
        .debug_bounds("modal-action-availability-save")
        .expect("Save should render")
        .center();

    cx.simulate_mouse_down(save, MouseButton::Left, Modifiers::none());
    cx.update(|window, cx| completion.set_action_enabled(&"save", false, window, cx))
        .expect("the presented Dialog should make Save unavailable");
    cx.simulate_mouse_up(save, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    cx.simulate_click(save, Modifiers::none());
    cx.run_until_parked();
    press_return(cx);
    let refused =
        cx.update(|window, cx| completion.set_action_enabled(&"cancel", false, window, cx));
    let unknown = cx.update(|window, cx| completion.set_action_enabled(&"other", true, window, cx));

    assert!(
        requests.borrow().is_empty(),
        "an unavailable action can't be chosen"
    );
    assert!(cx.update(|window, cx| super::super::window_modal_is_open(window, cx)));
    assert_eq!(
        refused,
        Err(ModalUpdateError::Invalid(
            super::super::ModalValidationError::MissingSafeDismissal
        ))
    );
    assert_eq!(unknown, Err(ModalUpdateError::UnknownAction));
}

#[gpui::test]
fn alert_intents_render_bounded_semantic_treatments_without_accessories(cx: &mut TestAppContext) {
    for (intent, name, treatment_selector, marker_selector) in [
        (
            crate::AlertIntent::Informational,
            "informational",
            "modal-alert-intent-informational",
            "modal-alert-intent-mark-informational",
        ),
        (
            crate::AlertIntent::Warning,
            "warning",
            "modal-alert-intent-warning",
            "modal-alert-intent-mark-warning",
        ),
        (
            crate::AlertIntent::Critical,
            "critical",
            "modal-alert-intent-critical",
            "modal-alert-intent-mark-critical",
        ),
    ] {
        let window = open_alert_intent_window(cx, intent);
        let root = window.root(cx).expect("intent Alert root should exist");
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        cx.update(|window, cx| root.update(cx, |root, cx| root.present(window, cx)));
        cx.run_until_parked();
        let treatment = cx
            .debug_bounds(treatment_selector)
            .expect("intent treatment");
        let marker = cx.debug_bounds(marker_selector).expect("intent marker");
        assert!(
            bounds_contains(treatment, marker) && marker.size.width > px(0.0),
            "{name}"
        );
        let message = cx
            .debug_bounds("modal-alert-message")
            .expect("intent message");
        let viewport = cx
            .debug_bounds("modal-body-viewport")
            .expect("body viewport");
        assert_eq!(
            treatment.top() - viewport.top(),
            px(8.0),
            "{name} must not reserve an accessory row"
        );
        assert!(
            bounds_contains(treatment, message),
            "{name} message must share the treatment"
        );
    }
}

/// An Alert presented while its window is inactive, as at launch, keeps the keyboard when the
/// window's content focuses something behind it: the Alert takes focus back once the window is
/// active, so Tab stays inside it and Return reaches its default.
#[gpui::test]
fn alert_reclaims_keyboard_focus_that_content_behind_it_took(cx: &mut TestAppContext) {
    install_test_catalogs(cx);
    let (root, cx) = cx.add_window_view(|_, cx| AlertFixture {
        invoker: cx.focus_handle().tab_stop(true),
        underlay_activations: Rc::new(Cell::new(0)),
        outcome: Rc::new(RefCell::new(None)),
        presentation: None,
    });
    let invoker = root.read_with(cx, |root, _| root.invoker.clone());
    let outcome = root.read_with(cx, |root, _| root.outcome.clone());
    cx.update(|window, cx| {
        root.update(cx, |root, cx| {
            let outcome = root.outcome.clone();
            root.presentation = Some(
                Alert::new(
                    ModalId::new("launch-alert"),
                    "Launch alert",
                    "Launch Alert",
                    "Content behind takes focus after this presents.",
                    vec![
                        ModalAction::new(
                            "again",
                            "Try Again",
                            ModalActionRole::Affirmative,
                            "again",
                        )
                        .default_action(true),
                        ModalAction::new("quit", "Quit", ModalActionRole::Cancel, "quit"),
                    ],
                )
                .present(window, cx, move |result, _| {
                    *outcome.borrow_mut() = Some(result);
                })
                .expect("Alert should present"),
            );
        });
    });
    cx.run_until_parked();
    cx.update(|window, cx| invoker.focus(window, cx));
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    cx.simulate_keystrokes("tab shift-tab");
    cx.run_until_parked();
    let contained = cx.update(|window, _| !invoker.is_focused(window));
    press_return(cx);
    assert!(contained, "Tab stays inside the Alert");
    assert!(
        matches!(
            outcome.borrow().as_ref(),
            Some(AlertOutcome::Activated {
                action_id: "again",
                ..
            })
        ),
        "Return activates the default"
    );
}
