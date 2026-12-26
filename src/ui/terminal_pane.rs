mod report;
pub(super) mod upload_capsule;
mod uploads;

use super::pane_lifecycle::PaneLifecycleDependencies;
use super::terminal_focus::TerminalFocusBlocker;
use crate::ui::appearance::gpui_color;
use std::cell::Cell;
use std::ops::Range;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[cfg(test)]
use super::appearance::chrome;
use super::chrome_icons::IconRole;
use super::chrome_typography::{ChromeTextStyleExt as _, ChromeTypography, TextRole};
use super::render_lifecycle::{RenderLifecycle, ScaleChange, SurfaceVisibility};
use super::terminal_context_menu::{TerminalContextMenuCommand, terminal_context_menu_entries};
use super::terminal_element::{
    TerminalGridCache, TerminalGridConfiguration, TerminalGridPresentation, TerminalPadding,
};
use super::terminal_focus::{TerminalFocusCoordinator, TerminalFocusFacts, TerminalProductFocus};
use super::terminal_graphics::{GraphicsAttemptToken, TerminalGraphicsCache};
use super::terminal_ime::{PreeditLayout, PreeditPosition, TerminalIme, layout_preedit};
use super::{
    ClearTerminalScreenAndScrollback, CloseTerminalFind, CopySelection, DecreaseTerminalFontSize,
    ExportTerminalDiagnostics, FindNext, FindPrevious, FocusNextTerminalFindControl,
    FocusPreviousTerminalFindControl, IncreaseTerminalFontSize, OpenTerminalFind, PasteClipboard,
    ResetTerminalFontSize, ScrollPageDown, ScrollPageUp, ScrollToBottom, ScrollToTop,
    TERMINAL_FIND_KEY_CONTEXT, TERMINAL_KEY_CONTEXT, TERMINAL_PERMISSION_REQUEST_KEY_CONTEXT,
};
use super::{DeclinePermissionRequest, SetUpPermissionRequest};
use crate::appearance::Color;
use crate::close_confirmation::PaneCloseFacts;
use crate::domain::{PaneId, TabId, WorkspaceId};
use crate::platform::permission_access::{AccessibilityScope, SystemPermission};
use crate::platform::terminal_accessibility::{
    AccessibilityFocusSender, TerminalAccessibilityAdapter, TerminalAccessibilityAdapterFactory,
    TerminalAccessibilityUpdate,
};
use crate::platform::window_visibility::{WindowVisibility, WindowVisibilitySource};
use crate::terminal::attention::AttentionState;
use crate::terminal::attention_runtime::AttentionPaneId;
use crate::terminal::geometry::{
    BackingPosition, BackingScale, CellGridPosition, CellGridSize, LogicalCellSize,
    LogicalPosition, LogicalSize, TerminalGeometry,
};
#[cfg(test)]
use crate::terminal::key_input::UnhandledKeyEvent;
use crate::terminal::native_services::clipboard::{FileClipboard, SelectionPublication};
use crate::terminal::native_services::file_preview::{FilePreviewPanel, FilePreviewPresenter};
use crate::terminal::native_services::{
    NativeServiceAdapters, TerminalContextMenuState, activated_link, revalidated_context_link,
};
use crate::terminal::secure_input::SecureInputPane;
use crate::terminal::wheel_phase::resolve_wheel_phase;
use crate::terminal::{
    AccessibilityGeometry, AccessibilityNotification, AccessibilityNotifications, AttentionFacts,
    DiagnosticBundle, DiagnosticKeyEventKind, FilePreviewTarget, FindDirection,
    FindQueryGeneration, InputModifiers, KeyAction, KeyInput, KeyTranslation, NativeContextActions,
    NativeServiceCapabilities, NativeServiceOrigin, NativeServiceStatus, PaneTerminalState,
    PasteConfirmation, PasteDecision, PastePayload, PasteRequestOutcome, PasteResolution,
    PhysicalKey, PointerButton, PointerInput, PointerPhase, ScreenSnapshot, ScrollbackMovement,
    SelectionCopy, SelectionCopyError, ShiftSelectionPolicy, SurfacePosition,
    TerminalAccessibilityModel, TerminalFailure, TerminalKeyInputAdapter,
    TerminalKeyInputEventKind, TerminalLocalFileCapabilities, TerminalSessionEvent,
    TerminalSessionHandle, UnhandledKeyDiagnostic, WheelInput, WheelPhase,
    WorkspaceTerminalSessionFactory,
};
#[cfg(test)]
use gpui::ClipboardItem;
use gpui::prelude::*;
use gpui::{
    AnyElement, App, Bounds, Context, Entity, EntityInputHandler, EventEmitter, ExternalPaths,
    FocusHandle, IntoElement, KeyDownEvent, KeyUpEvent, ModifiersChangedEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Render, ScrollDelta, ScrollEvent,
    SharedString, Task, TextRun, UTF16Selection, Window, div, point, px, relative, size,
};
use spaceterm_ui::{
    Alert, AlertIntent, AlertOutcome, Button, ButtonRole, ButtonSize, ButtonVariant, ContextMenu,
    ContextMenuTarget, EditCopy, EditPaste, FloatingRole, FloatingShell, Icon, IconButton,
    IconName, MenuLifecycleEvent, MenuSize, ModalAction, ModalActionRole, ModalId,
    ModalPresentationHandle, OverlayScrollbar, OverlayScrollbarEvent, ScrollMetrics, TextInput,
    TextInputEvent, TextInputTabBehavior, TextInputVariant, Tooltip, window_modal_is_open,
};

const MIN_FONT_SIZE: f32 = 8.0;
const MAX_FONT_SIZE: f32 = 32.0;
const FONT_SIZE_STEP: f32 = 1.0;
const TERMINAL_SIDE_INSET: f32 = 2.0;
const TERMINAL_BOTTOM_INSET: f32 = 2.0;
/// The terminal paints this margin with its edge-cell backgrounds, up to the Pane rim.
const TERMINAL_PADDING: TerminalPadding =
    TerminalPadding::new(px(TERMINAL_SIDE_INSET), px(TERMINAL_BOTTOM_INSET));
const MIN_COLS: u16 = 2;
const MIN_ROWS: u16 = 2;
const MAX_PANE_TITLE_CHARACTERS: usize = 256;
const PRESENTATION_BLINK_INTERVAL: Duration = Duration::from_millis(600);
const VISUAL_BELL_DURATION: Duration = Duration::from_millis(120);
/// Gap within which two Escape presses leave Operating-System Window fullscreen. A single Escape is
/// terminal input, so only a deliberate pair exits.
const DOUBLE_ESCAPE_FULLSCREEN_WINDOW: Duration = Duration::from_millis(500);
/// How long a Permission Request notice shows an offer before it accepts an answer. Any key can
/// reach a program in an enhanced keyboard mode, so without the delay a program could raise a
/// request just before a click or keystroke meant for itself and redirect it to the notice.
pub(crate) const PERMISSION_REQUEST_ARMING_DELAY: Duration = Duration::from_millis(500);

/// Pending first half of a double-Escape fullscreen exit.
#[derive(Default)]
struct FullscreenEscapeSequence {
    first_press: Option<Instant>,
}

impl FullscreenEscapeSequence {
    /// Records one Escape press, reporting whether it completes the pair.
    fn escape_pressed(&mut self, now: Instant) -> bool {
        let paired = self.first_press.is_some_and(|first| {
            now.checked_duration_since(first)
                .is_some_and(|elapsed| elapsed <= DOUBLE_ESCAPE_FULLSCREEN_WINDOW)
        });
        self.first_press = if paired { None } else { Some(now) };
        paired
    }

    fn reset(&mut self) {
        self.first_press = None;
    }
}

/// The physical keys a Terminal Session received a press for but no release yet. A program
/// reporting key events must only see releases of presses it received, across Terminal Input Focus
/// changes.
#[derive(Default)]
struct DeliveredKeyPresses {
    session_identity: u64,
    keys: Vec<PhysicalKey>,
}

impl DeliveredKeyPresses {
    fn press(&mut self, session_identity: u64, key: PhysicalKey) {
        if self.session_identity != session_identity {
            self.keys.clear();
            self.session_identity = session_identity;
        }
        if !self.keys.contains(&key) {
            self.keys.push(key);
        }
    }

    /// Ends a press, reporting whether the session received it.
    fn release(&mut self, session_identity: u64, key: PhysicalKey) -> bool {
        if self.session_identity != session_identity {
            return false;
        }
        let Some(index) = self.keys.iter().position(|pressed| *pressed == key) else {
            return false;
        };
        self.keys.swap_remove(index);
        true
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) enum StatusIntent {
    #[default]
    Information,
    Warning,
    Error,
}

impl StatusIntent {
    #[cfg(any(test, feature = "developer-tools"))]
    pub(super) const ALL: [Self; 3] = [Self::Information, Self::Warning, Self::Error];

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Information => "Information",
            Self::Warning => "Warning",
            Self::Error => "Error",
        }
    }

    /// The intent's semantic color among `colors`.
    pub(crate) const fn color(self, colors: &crate::appearance::ChromeColors) -> Color {
        match self {
            Self::Information => colors.info,
            Self::Warning => colors.warning,
            Self::Error => colors.error,
        }
    }

    /// The glyph that leads a notice of this intent.
    pub(crate) const fn glyph(self, differentiate_without_color: bool) -> IconName {
        match self {
            Self::Information => IconName::Info,
            Self::Error if differentiate_without_color => IconName::CircleAlert,
            Self::Warning | Self::Error => IconName::TriangleAlert,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct SurfaceActivity {
    application_active: bool,
    operating_system_window_key: bool,
}

fn terminal_surface_active(product_focus: TerminalProductFocus, activity: SurfaceActivity) -> bool {
    product_focus.active_workspace
        && product_focus.active_tab
        && activity.operating_system_window_key
}

#[derive(Clone, Eq, PartialEq)]
pub(crate) enum TerminalPaneEvent {
    FocusRequested,
    TitleChanged(SharedString),
    CaptionChanged,
    SurfaceBackgroundChanged,
    AttentionChanged {
        unread_count: u32,
    },
    Exited,
    /// The server created work for this Pane's Active Client from this Pane's Terminal
    /// Session, and asks to show it.
    Reveal(spaceterm_core::hierarchy::Placement),
}

impl std::fmt::Debug for TerminalPaneEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::FocusRequested => "TerminalPaneEvent::FocusRequested",
            Self::TitleChanged(_) => "TerminalPaneEvent::TitleChanged",
            Self::CaptionChanged => "TerminalPaneEvent::CaptionChanged",
            Self::SurfaceBackgroundChanged => "TerminalPaneEvent::SurfaceBackgroundChanged",
            Self::AttentionChanged { .. } => "TerminalPaneEvent::AttentionChanged",
            Self::Exited => "TerminalPaneEvent::Exited",
            Self::Reveal(_) => "TerminalPaneEvent::Reveal",
        })
    }
}

/// Whether a Terminal Session took a paste request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PasteTaken {
    /// It wrote the paste, or holds it for the person's confirmation.
    Taken,
    /// It refused the paste for now, so asking again later can work.
    Later,
    /// It refused the paste for good.
    Never,
}

impl PasteTaken {
    fn of(outcome: &Result<Result<PasteRequestOutcome, String>, async_channel::RecvError>) -> Self {
        use crate::terminal::native_services::paste::PasteRejection;
        match outcome {
            Ok(Ok(
                PasteRequestOutcome::Written
                | PasteRequestOutcome::Unconfirmed
                | PasteRequestOutcome::ConfirmationRequired(_),
            )) => Self::Taken,
            Ok(Ok(PasteRequestOutcome::Rejected(
                PasteRejection::TerminalUnfocused
                | PasteRejection::EarlierPasteUnsettled
                | PasteRejection::ConfirmationPending,
            ))) => Self::Later,
            Ok(Ok(PasteRequestOutcome::Rejected(_)) | Err(_)) | Err(_) => Self::Never,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct PasteRequestGuard {
    session_identity: u64,
    focus_epoch: u64,
    hierarchy_generation: u64,
    input_generation: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct HoveredTerminalLink {
    generation: crate::terminal::PresentationGeneration,
    cell: CellGridPosition,
    target: crate::terminal::HyperlinkTarget,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct PreeditLayoutKey {
    marked_revision: u64,
    start_row: usize,
    start_column: usize,
    columns: usize,
    caret_utf16: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RecoveryAction {
    Presentation,
    RendererResources,
    StartSession,
    CopySelection,
    ExportDiagnostics,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct RecoveryToken {
    revision: u64,
    action: RecoveryAction,
    generation: crate::terminal::PresentationGeneration,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct OperationToken {
    id: u64,
    state_revision: u64,
    generation: crate::terminal::PresentationGeneration,
    recovery: Option<RecoveryToken>,
}

/// Owns a Pane's server presentation and event task retirement.
struct PaneTerminalSessionLifecycle {
    session_factory: WorkspaceTerminalSessionFactory,
    current_directory: Option<crate::terminal::metadata::CurrentDirectory>,
    local_file_capabilities: TerminalLocalFileCapabilities,
    session: Option<Box<dyn TerminalSessionHandle>>,
    session_start_attempted: bool,
    session_epoch: u64,
    accepted_screen_generation: Option<crate::terminal::PresentationGeneration>,
    /// The newest Terminal Metadata published in the server's inventory.
    metadata: Option<Arc<crate::terminal::metadata::TerminalMetadataSnapshot>>,
    /// The server Session run whose published metadata this Pane presents.
    core_run: Option<CoreSessionRun>,
    /// The Terminal Session takes no input because its server connection is interrupted.
    connection_interrupted: bool,
    native_service_session_identity: u64,
    _event_task: Option<Task<()>>,
    _accessibility_task: Option<Task<()>>,
    _clipboard_task: Option<Task<()>>,
}

impl PaneTerminalSessionLifecycle {
    fn new(session_factory: WorkspaceTerminalSessionFactory) -> Self {
        Self {
            // The owning server reports the directory the shell actually starts in.
            current_directory: None,
            local_file_capabilities: session_factory.local_file_capabilities(),
            session_factory,
            session: None,
            session_start_attempted: false,
            session_epoch: 0,
            accepted_screen_generation: None,
            metadata: None,
            core_run: None,
            connection_interrupted: false,
            native_service_session_identity: 0,
            _event_task: None,
            _accessibility_task: None,
            _clipboard_task: None,
        }
    }

    fn retire_events(&mut self) {
        self.session_epoch = self.session_epoch.wrapping_add(1);
        self._event_task.take();
        self._accessibility_task.take();
        self._clipboard_task.take();
        if let Some(session) = &self.session {
            session.focus(false);
        }
    }

    fn close(&mut self) {
        self.retire_events();
        if self.session.take().is_some() {
            self.native_service_session_identity =
                self.native_service_session_identity.wrapping_add(1);
        }
    }

    fn attach(
        &mut self,
        started: crate::terminal::StartedTerminalSession,
        window_handle: gpui::AnyWindowHandle,
        cx: &mut Context<TerminalPane>,
    ) {
        self.native_service_session_identity = self.native_service_session_identity.wrapping_add(1);
        self.session = Some(started.handle);
        let receiver = started.events;
        let accessibility_receiver = started.accessibility;
        let session_epoch = self.session_epoch;
        let clipboard_receiver = started.clipboard;
        self._clipboard_task = Some(cx.spawn(async move |this, cx| {
            while let Ok(request) = clipboard_receiver.recv().await {
                let Ok(Ok(performed)) = cx.update_window(window_handle, |_, window, cx| {
                    this.update(cx, |pane, cx| {
                        let focused = pane.terminal_session.session_epoch == session_epoch
                            && pane.synchronize_terminal_input_focus(window, cx);
                        let preferences = cx
                            .try_global::<super::appearance_runtime::AppearanceRuntime>()
                            .map(|runtime| runtime.settings.snapshot().candidate.clipboard)
                            .unwrap_or_default();
                        request.perform(preferences, pane.text_clipboard.as_ref(), focused, cx)
                    })
                }) else {
                    break;
                };
                // Replies stay in request order; a read is bounded by its request deadline.
                performed.await;
            }
        }));
        self._event_task = Some(cx.spawn(async move |this, cx| {
            while let Ok(event) = receiver.recv().await {
                let mut events = vec![event];
                while let Ok(event) = receiver.try_recv() {
                    events.push(event);
                }
                if this
                    .update(cx, |this, cx| {
                        let mut changed = false;
                        for event in events {
                            changed |= this.handle_session_event(session_epoch, event, cx);
                        }
                        // The bounded event queue can drop `SelectionCopyReady` behind newer
                        // screens, so each wake takes a settled copy.
                        this.publish_settled_copy(cx);
                        changed |= this.sync_client_effects(cx);
                        if changed && this.render_lifecycle.can_present() {
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        }));
        self._accessibility_task = Some(cx.spawn(async move |this, cx| {
            while let Ok(mut accessibility) = accessibility_receiver.recv().await {
                while let Ok(newer) = accessibility_receiver.try_recv() {
                    accessibility = newer;
                }
                if this
                    .update(cx, |this, cx| {
                        this.handle_session_accessibility(session_epoch, accessibility);
                        if this.render_lifecycle.can_present() {
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        }));
    }

    fn start(
        &mut self,
        geometry: TerminalGeometry,
        appearance: crate::terminal::TerminalAppearanceUpdate,
    ) -> Option<Result<crate::terminal::StartedTerminalSession, TerminalFailure>> {
        if self.session_start_attempted || self.session_factory.is_pending() {
            return None;
        }
        self.session_start_attempted = true;
        Some(
            self.session_factory
                .start(geometry, appearance)
                .map_err(|_| TerminalFailure::platform("start-terminal-session-worker")),
        )
    }
}

impl Drop for PaneTerminalSessionLifecycle {
    fn drop(&mut self) {
        self.close();
    }
}

struct PasteConfirmationOwnership {
    _owner: Entity<()>,
    presentation: ModalPresentationHandle,
    focus_entered: bool,
}

pub(crate) struct TerminalPane {
    terminal_session: PaneTerminalSessionLifecycle,
    readiness: super::terminal_readiness::Readiness,
    readiness_requested: bool,
    window_handle: gpui::AnyWindowHandle,
    text_clipboard: Rc<dyn crate::terminal::native_services::clipboard::TextClipboard>,
    native_service_focus_epoch: Cell<u64>,
    native_service_hierarchy_generation: u64,
    screen: Arc<ScreenSnapshot>,
    screen_session_epoch: u64,
    last_valid_screen: Arc<ScreenSnapshot>,
    last_valid_screen_session_epoch: u64,
    accessibility: Arc<TerminalAccessibilityModel>,
    pending_accessibility: Option<(u64, Arc<TerminalAccessibilityModel>)>,
    accessibility_element: Box<dyn TerminalAccessibilityAdapter>,
    accessibility_focus_sender: AccessibilityFocusSender,
    native_focus: NativeFocusAuthority,
    /// Accessible models at or below this Session epoch's generation predate a cleared server
    /// presentation, so they never repopulate a Takeover Screen.
    accessibility_floor: Option<(u64, crate::terminal::PresentationGeneration)>,
    _accessibility_focus_task: Task<()>,
    pending_accessibility_notifications: AccessibilityNotifications,
    accessibility_needs_presentation: bool,
    render_lifecycle: RenderLifecycle,
    pane_state: PaneTerminalState,
    pending_recovery: Option<RecoveryToken>,
    recovery_retry_requested: Option<RecoveryToken>,
    /// The Copy Selection retry whose copy waits for Scrollback rows.
    deferred_copy_recovery: Option<RecoveryToken>,
    state_revision: u64,
    next_operation_id: u64,
    latest_presentation_operation: Option<u64>,
    latest_export_operation: Option<u64>,
    diagnostics: DiagnosticBundle,
    status: Option<String>,
    status_intent: StatusIntent,
    /// What the person typed that the Pane kept after its Terminal Session ran on, until the
    /// person copies it or the Session ends. Its status returns whenever no other status shows.
    unsent: Option<crate::terminal::core_session::unsent::UnsentNotice>,
    fallback_title: SharedString,
    title: SharedString,
    focus_handle: FocusHandle,
    find_input: Option<Entity<TextInput>>,
    find_generation: FindQueryGeneration,
    product_focus: TerminalProductFocus,
    focus_coordinator: TerminalFocusCoordinator,
    terminal_input_focus: bool,
    input_method_focus: bool,
    input_generation: u64,
    input_method_generation: Option<u64>,
    surface_active: bool,
    application_active: bool,
    attention: AttentionState,
    attention_visual: bool,
    attention_generation: u64,
    native_attention_pane: Option<AttentionPaneId>,
    hidden_input: bool,
    secure_input_pane: SecureInputPane,
    lifecycle_dependencies: PaneLifecycleDependencies,
    operating_system_window_key: bool,
    font_family: SharedString,
    appearance: Arc<crate::appearance::ResolvedAppearance>,
    requested_terminal_generation: crate::appearance::AppearanceGeneration,
    surface_background: Color,
    terminal_fonts: super::appearance::TerminalFonts,
    zoom_delta: f32,
    font_size: f32,
    line_height: f32,
    cell_width: Pixels,
    backing_scale: BackingScale,
    last_geometry: Option<TerminalGeometry>,
    grid_bounds: Option<Bounds<Pixels>>,
    presented_input_geometry: Option<PresentedInputGeometry>,
    pressed_button: Option<PointerButton>,
    selection_copy_pending: bool,
    pointer_modifiers: InputModifiers,
    shift_selection: ShiftSelectionPolicy,
    wheel_accumulator: WheelAccumulator,
    scrollbar: Entity<OverlayScrollbar<u64>>,
    render_cache: Entity<TerminalGridCache>,
    fallback_render_cache: Entity<TerminalGridCache>,
    grid_presentation: TerminalGridPresentation,
    graphics_cache: Entity<TerminalGraphicsCache>,
    selection_pasteboard: SelectionPublication,
    file_clipboard: Rc<dyn FileClipboard>,
    key_input_adapter: Box<dyn TerminalKeyInputAdapter>,
    ime: TerminalIme,
    preedit_layout: Option<PreeditLayout>,
    preedit_layout_key: Option<PreeditLayoutKey>,
    marked_revision: u64,
    delivered_key_presses: DeliveredKeyPresses,
    pending_file_insertion: Option<(PastePayload, u64)>,
    /// The newest Paste whose Clipboard or PRIMARY read has not completed. Replacing or dropping it
    /// discards that read.
    pending_paste_read: Option<Task<()>>,
    pending_paste: Option<PasteConfirmation>,
    // Releasing the caller retires the Modal with its Paste Payload, including on Pane close.
    paste_confirmation_owner: Option<PasteConfirmationOwnership>,
    /// Permissions a Permission Request asked for that the person has not answered. The Pane
    /// keeps them while granted, so it offers a setup again if a grant is later withdrawn.
    requested_permissions: Vec<SystemPermission>,
    /// Whether App control was off while a program's request for it waited, from macOS 27.3. A grant
    /// then answers that request, and otherwise the program needs more than the chosen apps.
    app_control_was_off: bool,
    /// Whether a program asked for more App control together with a permission the person set up
    /// first, whose guide takes the Pane's focus and so ends the request.
    more_apps_wait: bool,
    /// The requested permissions the notice offers now: those a tool started now would not receive
    /// and no running Permission Setup holds.
    permission_request: Vec<SystemPermission>,
    /// What the notice asks about `permission_request`.
    permission_offer: PermissionOffer,
    /// Permissions the person began to set up from this Pane, from macOS 27.3. The Pane offers to
    /// continue a setup they left early.
    continued_permissions: Vec<SystemPermission>,
    /// Permissions the person chose Not Now for; later requests for them stay silent.
    declined_permissions: Vec<SystemPermission>,
    /// The offer the notice shows now and when it began, while the notice shows.
    permission_request_showing: Option<PermissionRequestShowing>,
    core_permission_grant: Option<crate::terminal::session::ClientEffectGrant>,
    /// Re-reads the offer whenever the Permission Setup or an authorization changes, from the
    /// first request on.
    _permission_setup: Option<gpui::Subscription>,
    fullscreen_escape: FullscreenEscapeSequence,
    hovered_link: Option<HoveredTerminalLink>,
    pressed_link: Option<(
        crate::terminal::PresentationGeneration,
        crate::terminal::HyperlinkTarget,
    )>,
    file_preview: FilePreviewPresenter<Box<dyn FilePreviewPanel>>,
    context_menu: Option<TerminalContextMenuState>,
    blink_phase_visible: bool,
    blink_generation: u64,
    _blink_task: Option<Task<()>>,
    _attention_task: Option<Task<()>>,
    visibility_source: Option<Box<dyn WindowVisibilitySource>>,
    _visibility_task: Option<Task<()>>,
    /// The uploads this Pane's drops started, while any remains to show.
    uploads: Option<crate::terminal::pane_upload_view::PaneUploads>,
    /// The transfers behind them, each until it is placed or cancelled.
    upload_transfers: Vec<uploads::UploadTransfer>,
    next_upload: u64,
    /// Staged paths of finished uploads that wait for Terminal Input Focus, each with the
    /// Terminal Session its files were dropped on.
    pending_upload_pastes: Vec<(PastePayload, uploads::PasteTarget)>,
    /// One of them is with the Terminal Session, which takes one paste request at a time.
    upload_paste_in_flight: bool,
    /// The first was refused for now, so the queue waits for a wake instead of asking on every
    /// redraw.
    upload_paste_blocked: bool,

    /// Lets the queue ask again a while after its first paste was refused for now.
    _upload_paste_retry: Option<Task<()>>,
    /// Wakes the Pane when the upload capsule is due to appear or leave.
    _upload_wake: Option<Task<()>>,
    /// While set, assistive technology hears that the uploads finished. The task clears it.
    upload_finished_announcement: Option<Task<()>>,
}

impl TerminalPane {
    #[cfg(test)]
    pub(crate) fn new(
        session_factory: WorkspaceTerminalSessionFactory,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::with_adapters(
            session_factory,
            crate::terminal::testing::test_terminal_key_input_adapter(),
            &crate::platform::terminal_accessibility::testing::RecordingAccessibilityFactory::default(),
            crate::terminal::native_services::testing::adapters(),
            PaneLifecycleDependencies::testing(),
            window,
            cx,
        )
    }

    /// A Pane presenting `session_factory`'s Terminal Session with the host's adapters.
    pub(crate) fn with_adapters(
        session_factory: WorkspaceTerminalSessionFactory,
        key_input_adapter: Box<dyn TerminalKeyInputAdapter>,
        accessibility_adapter_factory: &dyn TerminalAccessibilityAdapterFactory,
        native_service_adapters: NativeServiceAdapters,
        lifecycle_dependencies: PaneLifecycleDependencies,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let readiness = super::terminal_readiness::Readiness::for_window(window, cx);
        let (visibility_sender, visibility_receiver) = async_channel::bounded(1);
        let visibility_source = lifecycle_dependencies.visibility.capture(
            window,
            Box::new(move || {
                let _ = visibility_sender.try_send(());
            }),
        );
        let visibility_task = cx.spawn_in(window, async move |this, cx| {
            while visibility_receiver.recv().await.is_ok() {
                while visibility_receiver.try_recv().is_ok() {}
                if this
                    .update_in(cx, |pane, window, cx| {
                        pane.refresh_surface(window, cx);
                    })
                    .is_err()
                {
                    break;
                }
            }
        });
        let focus_handle = cx.focus_handle();
        let appearance = super::appearance_runtime::current(cx);
        let terminal_fonts =
            super::appearance::TerminalFonts::prepare(&appearance.terminal.typography);
        let font_family = terminal_fonts.regular.family.clone();
        let font_size = appearance.terminal.typography.cell_size;
        let line_height = appearance.terminal.typography.line_height;
        let cell_width = measure_prepared_cell_width(window, &terminal_fonts.regular, font_size);
        let backing_scale = BackingScale::new(window.scale_factor()).unwrap_or(BackingScale::ONE);
        let fallback_title: SharedString =
            normalized_pane_title("", &session_factory.fallback_title()).into();
        let scrollbar = cx.new(|_| {
            OverlayScrollbar::<u64>::new("terminal-scrollbar").accessibility_name("Scrollback")
        });
        let render_cache = cx.new(|_| TerminalGridCache::new());
        let fallback_render_cache = cx.new(|_| TerminalGridCache::new());
        let graphics_cache = cx.new(|_| TerminalGraphicsCache::default());
        cx.on_release(|pane, cx| {
            pane.close();
            pane.graphics_cache.update(cx, |cache, cx| cache.clear(cx));
        })
        .detach();
        let screen =
            ScreenSnapshot::empty_with_appearance(&crate::terminal::TerminalAppearanceUpdate::new(
                appearance.generation,
                Arc::clone(&appearance.terminal),
            ));
        let accessibility = Arc::new(TerminalAccessibilityModel::from_screen(&screen));
        let accessibility_element = accessibility_adapter_factory.create(
            window,
            accessibility.as_ref().clone(),
            &appearance.terminal.typography.regular,
            px(font_size),
        );
        let (accessibility_focus_sender, accessibility_focus_receiver) =
            AccessibilityFocusSender::channel();
        let accessibility_focus_task = cx.spawn_in(window, async move |this, cx| {
            while let Ok(authority) = accessibility_focus_receiver.recv().await {
                if this
                    .update_in(cx, |pane, window, cx| {
                        if pane.native_focus_authority() == Some(authority) {
                            pane.request_focus(window, cx);
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        });
        let mut render_lifecycle = RenderLifecycle::new(SurfaceVisibility {
            application_active: false,
            key_window: false,
            minimized: false,
            occluded: true,
            live_resize: false,
            workspace_visible: false,
            pane_visible: false,
        });
        let _ = render_lifecycle.update_scale(window.scale_factor());
        cx.subscribe_in(
            &scrollbar,
            window,
            |pane, _, event: &OverlayScrollbarEvent<u64>, window, cx| match event {
                OverlayScrollbarEvent::InteractionStarted => pane.request_focus(window, cx),
                OverlayScrollbarEvent::OffsetRequested(rows) => {
                    if let Some(session) = &pane.terminal_session.session {
                        session.scroll_to(*rows, pane.screen.generation);
                    }
                }
            },
        )
        .detach();
        cx.observe_window_bounds(window, |pane, window, cx| {
            pane.readiness.invalidate_layout();
            pane.update_backing_scale(window.scale_factor(), window, cx);
        })
        .detach();
        cx.observe_window_activation(window, |pane, window, cx| {
            pane.refresh_surface(window, cx);
            cx.notify();
        })
        .detach();
        cx.observe_global_in::<super::appearance_runtime::InstalledAppearance>(
            window,
            |pane, window, cx| {
                pane.refresh_appearance(window, cx);
            },
        )
        .detach();
        // A Tab draws the Pane as a cached view.
        super::cached_view::redraw_on_presentation_change(cx);
        cx.on_focus(&focus_handle, window, |pane, window, cx| {
            cx.emit(TerminalPaneEvent::FocusRequested);
            pane.refresh_surface(window, cx);
            cx.notify();
        })
        .detach();
        cx.on_blur(&focus_handle, window, |pane, window, cx| {
            pane.refresh_surface(window, cx);
            cx.notify();
        })
        .detach();
        // GPUI resolves bound actions before raw key listeners, so those keystrokes must also
        // interrupt a pending bare-Escape pair.
        cx.observe_keystrokes(|pane, event, _, _| {
            if event.action.is_some() {
                pane.fullscreen_escape.reset();
            }
        })
        .detach();

        Self {
            terminal_session: PaneTerminalSessionLifecycle::new(session_factory),
            readiness,
            readiness_requested: false,
            window_handle: window.window_handle(),
            text_clipboard: native_service_adapters.text_clipboard,
            native_service_focus_epoch: Cell::new(0),
            native_service_hierarchy_generation: 0,
            screen_session_epoch: 0,
            last_valid_screen: Arc::clone(&screen),
            last_valid_screen_session_epoch: 0,
            surface_background: screen.background,
            screen,
            accessibility,
            pending_accessibility: None,
            accessibility_element,
            accessibility_focus_sender,
            native_focus: NativeFocusAuthority::default(),
            accessibility_floor: None,
            _accessibility_focus_task: accessibility_focus_task,
            pending_accessibility_notifications: AccessibilityNotifications::default(),
            accessibility_needs_presentation: false,
            render_lifecycle,
            pane_state: PaneTerminalState::default(),
            pending_recovery: None,
            recovery_retry_requested: None,
            deferred_copy_recovery: None,
            state_revision: 0,
            next_operation_id: 0,
            latest_presentation_operation: None,
            latest_export_operation: None,
            diagnostics: DiagnosticBundle::default(),
            status: None,
            status_intent: StatusIntent::Information,
            unsent: None,
            title: fallback_title.clone(),
            fallback_title,
            focus_handle,
            find_input: None,
            find_generation: FindQueryGeneration::default(),
            product_focus: TerminalProductFocus::default(),
            focus_coordinator: TerminalFocusCoordinator::default(),
            terminal_input_focus: false,
            input_method_focus: false,
            input_generation: 0,
            input_method_generation: None,
            surface_active: false,
            application_active: false,
            attention: AttentionState::default(),
            attention_visual: false,
            attention_generation: 0,
            native_attention_pane: Some(
                lifecycle_dependencies
                    .attention
                    .register_pane(Some(window.window_handle())),
            ),
            hidden_input: false,
            secure_input_pane: lifecycle_dependencies.secure_input.register_pane(),
            lifecycle_dependencies,
            operating_system_window_key: window.is_window_active(),
            font_family,
            requested_terminal_generation: appearance.generation,
            appearance,
            terminal_fonts,
            zoom_delta: 0.0,
            font_size,
            line_height,
            cell_width,
            backing_scale,
            last_geometry: None,
            grid_bounds: None,
            presented_input_geometry: None,
            pressed_button: None,
            selection_copy_pending: false,
            pointer_modifiers: InputModifiers::default(),
            shift_selection: ShiftSelectionPolicy::default(),
            wheel_accumulator: WheelAccumulator::default(),
            scrollbar,
            render_cache,
            fallback_render_cache,
            grid_presentation: TerminalGridPresentation::new(),
            graphics_cache,
            selection_pasteboard: SelectionPublication::new(
                native_service_adapters.selection_clipboard,
            ),
            file_clipboard: native_service_adapters.file_clipboard,
            key_input_adapter,
            ime: TerminalIme::default(),
            preedit_layout: None,
            preedit_layout_key: None,
            marked_revision: 0,
            delivered_key_presses: DeliveredKeyPresses::default(),
            pending_file_insertion: None,
            pending_paste_read: None,
            pending_paste: None,
            paste_confirmation_owner: None,
            requested_permissions: Vec::new(),
            app_control_was_off: false,
            more_apps_wait: false,
            permission_request: Vec::new(),
            permission_offer: PermissionOffer::default(),
            continued_permissions: Vec::new(),
            declined_permissions: Vec::new(),
            permission_request_showing: None,
            core_permission_grant: None,
            _permission_setup: None,
            fullscreen_escape: FullscreenEscapeSequence::default(),
            hovered_link: None,
            pressed_link: None,
            file_preview: FilePreviewPresenter::new(native_service_adapters.file_preview.create()),
            context_menu: None,
            blink_phase_visible: true,
            blink_generation: 0,
            _blink_task: None,
            _attention_task: None,
            visibility_source,
            _visibility_task: Some(visibility_task),
            uploads: None,
            upload_transfers: Vec::new(),
            next_upload: 0,
            pending_upload_pastes: Vec::new(),
            upload_paste_in_flight: false,
            upload_paste_blocked: false,
            _upload_paste_retry: None,
            _upload_wake: None,
            upload_finished_announcement: None,
        }
    }

    pub(crate) fn focus(&self, window: &mut Window, cx: &mut App) {
        self.advance_native_service_focus_epoch();
        self.focus_handle.focus(window, cx);
    }

    fn request_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let focus_changes = !self.focus_handle.is_focused(window);
        self.focus(window, cx);
        // GPUI delivers focus callbacks only for active windows and changed focus.
        if !focus_changes || !window.is_window_active() {
            cx.emit(TerminalPaneEvent::FocusRequested);
        }
    }

    fn focus_find(&mut self, window: &mut Window, cx: &mut App) {
        let Some(input) = &self.find_input else {
            return;
        };
        input.read(cx).focus_handle().focus(window, cx);
    }

    fn advance_native_service_focus_epoch(&self) {
        self.native_service_focus_epoch
            .set(self.native_service_focus_epoch.get().wrapping_add(1));
    }

    pub(crate) fn set_product_focus(
        &mut self,
        product_focus: TerminalProductFocus,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.product_focus == product_focus {
            return false;
        }
        self.native_service_hierarchy_generation =
            self.native_service_hierarchy_generation.wrapping_add(1);
        if self.product_focus.focused_pane && !product_focus.focused_pane {
            self.end_find_state();
        }
        let native_service_blocked = !product_focus.active_workspace
            || !product_focus.active_tab
            || !product_focus.focused_pane
            || product_focus.blocker.is_some();
        let pane_inactive = !product_focus.active_workspace
            || !product_focus.active_tab
            || !product_focus.focused_pane;
        if pane_inactive {
            self.file_preview.dismiss();
        }
        let own_paste_modal = self.paste_confirmation_owner.is_some()
            && product_focus.blocker == Some(TerminalFocusBlocker::Modal)
            && !pane_inactive;
        if native_service_blocked && !own_paste_modal {
            self.cancel_pending_paste();
        }
        if native_service_blocked {
            self.pending_file_insertion = None;
            self.context_menu = None;
        }
        let was_presentable = self.render_lifecycle.can_present();
        self.product_focus = product_focus;
        self.readiness.dirty(cx.entity_id());
        let pane_visible = product_focus.active_tab && product_focus.pane_visible;
        let _ = self
            .render_lifecycle
            .update_product_visibility(product_focus.active_workspace, pane_visible);
        self.sync_session_presentability(was_presentable);
        if was_presentable && !self.render_lifecycle.can_present() {
            // Hidden Tabs and zoomed-out Panes leave the render tree, so cleanup
            // must happen at the visibility transition without another render.
            self.evict_presentation_resources(cx);
        }
        if !self.render_lifecycle.effects().animations_active {
            self.stop_surface_animations();
        }
        if native_service_blocked {
            self.apply_terminal_input_focus(false);
        }
        true
    }

    pub(crate) fn synchronize_native_service_hierarchy_generation(&mut self, generation: u64) {
        self.native_service_hierarchy_generation = generation;
    }

    pub(crate) fn set_accessibility_hierarchy(&mut self, presented: bool) {
        if self.native_focus.presented != presented {
            self.native_focus.current(None);
            self.native_focus.presented = presented;
        }
        self.accessibility_element.set_hierarchy(presented);
    }

    fn open_find(&mut self, _: &OpenTerminalFind, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(input) = &self.find_input {
            input.update(cx, |input, cx| input.select_all(cx));
        } else {
            self.present_find(String::new(), window, cx);
        }
        self.focus_find(window, cx);
        cx.notify();
    }

    /// Opens Find searching for `query`, leaving the keyboard where it is.
    fn present_find(&mut self, query: String, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| {
            TextInput::new(
                "terminal-find-input",
                "Terminal Find",
                query.clone(),
                window,
                cx,
            )
            .placeholder("Find")
            .variant(TextInputVariant::Bare)
            .tab_behavior(TextInputTabBehavior::Propagate)
            .debug_selector("terminal-find-input")
        });
        let input_id = input.entity_id();
        cx.subscribe_in(
            &input,
            window,
            move |pane, input, event: &TextInputEvent, window, cx| {
                let is_current = input.entity_id() == input_id
                    && pane
                        .find_input
                        .as_ref()
                        .is_some_and(|current| current.entity_id() == input_id);
                if !is_current {
                    return;
                }
                match event {
                    TextInputEvent::ValueChanged(_) => {
                        pane.find_query_changed(input.read(cx).value().to_owned());
                    }
                    TextInputEvent::Submitted => {
                        pane.find_next(&FindNext, window, cx);
                    }
                    TextInputEvent::Cancelled | TextInputEvent::CompositionCancelled => {
                        cx.defer_in(window, move |pane, window, cx| {
                            if pane
                                .find_input
                                .as_ref()
                                .is_some_and(|current| current.entity_id() == input_id)
                            {
                                pane.close_find(&CloseTerminalFind, window, cx);
                            }
                        });
                    }
                    TextInputEvent::FocusGained => {
                        pane.advance_native_service_focus_epoch();
                        let _ = pane.sync_terminal_input_focus(window, cx);
                        cx.notify();
                    }
                    TextInputEvent::TabForwardRequested => window.focus_next(cx),
                    TextInputEvent::TabBackwardRequested => window.focus_prev(cx),
                    TextInputEvent::FocusLost
                    | TextInputEvent::CompositionStarted
                    | TextInputEvent::CompositionCommitted
                    | TextInputEvent::ContextMenuOpened
                    | TextInputEvent::ContextMenuClosed => {}
                }
            },
        )
        .detach();
        self.find_input = Some(input);
        self.find_query_changed(query);
    }

    /// This Pane's own part of this client's view, for the next window: its font-size zoom and
    /// its Find text while Find is open. Its server-owned reading stays with the Pane's
    /// connection.
    pub(crate) fn remembered(&self, cx: &App) -> crate::ui::remembered_view::RememberedPane {
        crate::ui::remembered_view::RememberedPane {
            font_zoom: self.zoom_delta,
            find: self
                .find_input
                .as_ref()
                .map(|input| input.read(cx).value().to_owned()),
        }
    }

    /// Presents the font-size zoom and Find another window left of this Pane. Find opens without
    /// taking the keyboard.
    pub(crate) fn restore_remembered(
        &mut self,
        remembered: &crate::ui::remembered_view::RememberedPane,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if remembered.font_zoom != 0.0 {
            self.set_font_size(
                self.appearance.terminal.typography.cell_size + remembered.font_zoom,
                window,
                cx,
            );
        }
        if let Some(query) = &remembered.find
            && self.find_input.is_none()
        {
            self.present_find(query.clone(), window, cx);
            cx.notify();
        }
    }

    fn find_next(&mut self, _: &FindNext, _window: &mut Window, cx: &mut Context<Self>) {
        if self.find_input.is_none() {
            cx.propagate();
            return;
        }
        if let Some(session) = &self.terminal_session.session {
            session.navigate_find(self.find_generation, FindDirection::Next);
        }
    }

    fn find_previous(&mut self, _: &FindPrevious, _window: &mut Window, cx: &mut Context<Self>) {
        if self.find_input.is_none() {
            cx.propagate();
            return;
        }
        if let Some(session) = &self.terminal_session.session {
            session.navigate_find(self.find_generation, FindDirection::Previous);
        }
    }

    fn close_find(&mut self, _: &CloseTerminalFind, window: &mut Window, cx: &mut Context<Self>) {
        if self.find_input.is_none() {
            return;
        }
        self.end_find_state();
        self.advance_native_service_focus_epoch();
        self.focus_handle.focus(window, cx);
        let _ = self.sync_terminal_input_focus(window, cx);
        cx.notify();
    }

    fn end_find_state(&mut self) {
        if self.find_input.take().is_none() {
            return;
        }
        self.find_generation = self.find_generation.next();
        if let Some(session) = &self.terminal_session.session {
            session.end_find(self.find_generation);
        }
    }

    fn find_query_changed(&mut self, query: String) {
        if self.find_input.is_none() {
            return;
        }
        self.find_generation = self.find_generation.next();
        if let Some(session) = &self.terminal_session.session {
            session.set_find_query(self.find_generation, query);
        }
    }

    fn current_activity(&self, window: &Window, cx: &App) -> SurfaceActivity {
        SurfaceActivity {
            application_active: self.lifecycle_dependencies.activity.is_active(cx),
            operating_system_window_key: window.is_window_active(),
        }
    }

    fn update_application_activity(&mut self, activity: SurfaceActivity, cx: &mut Context<Self>) {
        self.application_active = activity.application_active;
        self.operating_system_window_key = activity.operating_system_window_key;
        let runtime = &self.lifecycle_dependencies.attention;
        let schedules =
            runtime.update_application_activation(activity.application_active, Instant::now());
        runtime.schedule(schedules, cx);
        self.lifecycle_dependencies
            .secure_input
            .update_application_activation(activity.application_active);
    }

    fn apply_attention(
        &self,
        pane: AttentionPaneId,
        effects: crate::terminal::attention::AttentionEffects,
        cx: &mut Context<Self>,
    ) {
        let runtime = &self.lifecycle_dependencies.attention;
        let schedules = runtime.apply(pane, effects, Instant::now());
        runtime.schedule(schedules, cx);
    }

    fn refresh_surface(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.native_attention_pane.is_none() {
            return;
        }
        let activity = self.current_activity(window, cx);
        self.update_application_activity(activity, cx);
        let (_, focus_gained) = self.sync_terminal_input_focus(window, cx);
        self.surface_active = terminal_surface_active(self.product_focus, activity);
        if focus_gained {
            self.wake_upload_pastes(cx);
            self.clear_attention(cx);
        }
        if let Some(source) = &self.visibility_source {
            self.update_runtime_visibility(source.current(), cx);
        }
    }

    #[cfg(test)]
    pub(crate) fn terminal_input_focused(&self, window: &Window, cx: &App) -> bool {
        self.terminal_input_focused_with_activity(
            window,
            self.current_activity(window, cx),
            window_modal_is_open(window, cx),
        )
    }

    fn terminal_input_focused_with_activity(
        &self,
        window: &Window,
        activity: SurfaceActivity,
        modal_open: bool,
    ) -> bool {
        self.focus_facts(window, activity, modal_open)
            .is_some_and(TerminalFocusCoordinator::is_focused)
    }

    /// Whether input method text that the host addresses to this Pane reaches its Terminal
    /// Session. Such text arrives through the input context the Pane activated, which the host
    /// keeps current while a host input method accessory such as an emoji picker holds key
    /// status, so Terminal Input Focus is not required.
    fn accepts_input_method_text(&self, window: &Window, cx: &App) -> bool {
        self.focus_facts(
            window,
            self.current_activity(window, cx),
            window_modal_is_open(window, cx),
        )
        .is_some_and(TerminalFocusCoordinator::accepts_input_method_text)
    }

    /// The ownership facts the coordinator judges, or None while the Terminal Session takes no
    /// input at all.
    fn focus_facts(
        &self,
        window: &Window,
        activity: SurfaceActivity,
        modal_open: bool,
    ) -> Option<TerminalFocusFacts> {
        if self.terminal_session.connection_interrupted
            || self.native_attention_pane.is_none()
            || !self.interactive_input_available()
        {
            return None;
        }
        Some(TerminalFocusFacts {
            active_workspace: self.product_focus.active_workspace,
            active_tab: self.product_focus.active_tab,
            focused_pane: self.product_focus.focused_pane,
            responder: self.focus_handle.is_focused(window),
            operating_system_window_key: activity.operating_system_window_key,
            application_active: activity.application_active,
            blocker: self.focus_coordinator.pane_blocker(
                self.product_focus.blocker,
                modal_open,
                self.context_menu.is_some(),
            ),
        })
    }

    fn sync_terminal_input_focus(&mut self, window: &Window, cx: &App) -> (bool, bool) {
        self.sync_terminal_input_focus_with_activity_and_modal(
            window,
            self.current_activity(window, cx),
            window_modal_is_open(window, cx),
            cx,
        )
    }

    fn sync_terminal_input_focus_with_activity_and_modal(
        &mut self,
        window: &Window,
        activity: SurfaceActivity,
        modal_open: bool,
        cx: &App,
    ) -> (bool, bool) {
        let generation = self.current_input_generation();
        if self.input_generation != generation {
            self.input_generation = generation;
            self.pending_paste_read = None;
            self.cancel_pending_paste();
            self.ime.cancel();
            self.invalidate_preedit_layout();
            self.advance_native_service_focus_epoch();
            if self.core_permission_grant.take().is_some() {
                self.requested_permissions.clear();
                self.permission_request.clear();
                self.permission_request_showing = None;
            }
        }
        self.lifecycle_dependencies
            .secure_input
            .update_application_activation(activity.application_active);
        if let Some(ownership) = &mut self.paste_confirmation_owner {
            let inside = ownership.presentation.contains_focus(window, cx);
            let entering =
                !ownership.focus_entered && self.focus_handle.is_focused(window) && modal_open;
            ownership.focus_entered |= inside;
            if !(inside || entering)
                || !activity.application_active
                || !activity.operating_system_window_key
                || !self.product_focus.active_workspace
                || !self.product_focus.active_tab
                || !self.product_focus.focused_pane
                || !matches!(
                    self.product_focus.blocker,
                    None | Some(TerminalFocusBlocker::Modal)
                )
                || self.terminal_session.connection_interrupted
            {
                self.cancel_pending_paste();
            }
        }
        let focused = self.terminal_input_focused_with_activity(window, activity, modal_open);
        let input_method = self
            .focus_facts(window, activity, modal_open)
            .is_some_and(TerminalFocusCoordinator::accepts_input_method_text);
        let focus_gained = !self.terminal_input_focus && focused;
        self.apply_interactive_focus(focused, input_method);
        (focused, focus_gained)
    }

    pub(crate) fn synchronize_terminal_input_focus(&mut self, window: &Window, cx: &App) -> bool {
        self.sync_terminal_input_focus(window, cx).0
    }

    fn apply_terminal_input_focus(&mut self, focused: bool) {
        self.apply_interactive_focus(focused, focused);
    }

    fn apply_interactive_focus(&mut self, focused: bool, input_method: bool) {
        let focus_changed = self.terminal_input_focus != focused;
        if focus_changed || self.input_method_focus != input_method {
            self.terminal_input_focus = focused;
            self.input_method_focus = input_method;
            if self.core_permission_grant.take().is_some() {
                self.requested_permissions.clear();
                self.permission_request.clear();
                self.permission_request_showing = None;
            }
            self.advance_native_service_focus_epoch();
            if focused {
                // Every route back to Terminal Input Focus ends a drop's wait for it; the
                // next redraw pastes it.
                self.upload_paste_blocked = false;
            }
            if !focused {
                self.key_input_adapter.reset();
                self.pressed_button = None;
                self.pressed_link = None;
                self.selection_copy_pending = false;
            }
            if focused {
                self.pending_accessibility_notifications
                    .insert(AccessibilityNotification::Focus);
            }
            self.reset_blink_phase();
            if !focused {
                if self.paste_confirmation_owner.is_none()
                    && let Some(confirmation) = self.pending_paste.take()
                    && let Some(session) = &self.terminal_session.session
                {
                    let _ = session.resolve_paste(confirmation.id, PasteDecision::Cancel);
                }
                self.ime.cancel();
                self.invalidate_preedit_layout();
            }
            if let Some(session) = &self.terminal_session.session {
                if !focused
                    && self.paste_confirmation_owner.is_some()
                    && let Some(confirmation) = self.pending_paste
                {
                    session.focus_paste_confirmation(confirmation.id);
                } else {
                    session.interactive_focus(focused, input_method);
                }
            }
            self.sync_secure_input();
        }
    }

    fn clear_attention(&mut self, cx: &mut Context<Self>) {
        if self.attention.unread_count() == 0 && !self.attention.visual_bell() {
            return;
        }
        let effects = self.attention.clear();
        if self.attention_visual {
            // The visual bell border is in the Pane's frame.
            cx.notify();
        }
        self.attention_visual = false;
        self.attention_generation = self.attention_generation.wrapping_add(1);
        self._attention_task.take();
        if let Some(pane) = self.native_attention_pane {
            self.apply_attention(pane, effects, cx);
        }
        cx.emit(TerminalPaneEvent::AttentionChanged { unread_count: 0 });
    }

    fn start_visual_bell(&mut self, cx: &mut Context<Self>) {
        if !self.render_lifecycle.effects().animations_active {
            return;
        }
        self.attention_generation = self.attention_generation.wrapping_add(1);
        let generation = self.attention_generation;
        self.attention_visual = true;
        self._attention_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(VISUAL_BELL_DURATION).await;
            let _ = this.update(cx, |this, cx| {
                if this.attention_generation == generation {
                    this.attention_visual = false;
                    this._attention_task.take();
                    cx.notify();
                }
            });
        }));
    }

    fn sync_secure_input(&self) {
        let hidden_input = self
            .terminal_session
            .session
            .as_ref()
            .and_then(|session| session.hidden_input())
            .unwrap_or(self.hidden_input);
        self.secure_input_pane
            .update(hidden_input, self.terminal_input_focus);
    }

    fn reset_hidden_input(&mut self) {
        self.hidden_input = false;
        self.sync_secure_input();
    }

    fn preedit_layout(&mut self) -> Option<PreeditLayout> {
        let Some(text) = self.ime.marked_text() else {
            self.preedit_layout = None;
            self.preedit_layout_key = None;
            return None;
        };
        let Some(position) = self.screen.cursor.position else {
            self.preedit_layout = None;
            self.preedit_layout_key = None;
            return None;
        };
        let Some(columns) = self.screen.rows.first().map(|row| row.len()) else {
            self.preedit_layout = None;
            self.preedit_layout_key = None;
            return None;
        };
        let caret_utf16 = self.ime.selected_range().end;
        let key = PreeditLayoutKey {
            marked_revision: self.marked_revision,
            start_row: usize::from(position.row),
            start_column: usize::from(position.column),
            columns,
            caret_utf16,
        };
        if self.preedit_layout_key.as_ref() != Some(&key) {
            self.preedit_layout = Some(layout_preedit(
                text,
                key.start_row,
                key.start_column,
                columns,
                caret_utf16,
            ));
            self.preedit_layout_key = Some(key);
        }
        self.preedit_layout.clone()
    }

    fn invalidate_preedit_layout(&mut self) {
        self.marked_revision = self.marked_revision.wrapping_add(1);
        self.preedit_layout = None;
        self.preedit_layout_key = None;
    }

    pub(crate) fn title(&self) -> SharedString {
        self.title.clone()
    }

    pub(crate) fn current_directory(&self) -> Option<crate::terminal::metadata::CurrentDirectory> {
        self.terminal_session.current_directory.clone()
    }

    /// How many times the grid and its retained cursor have painted.
    #[cfg(test)]
    pub(crate) fn grid_paint_counts(&self) -> (usize, usize) {
        self.grid_presentation.paint_counts()
    }

    pub(crate) fn surface_background(&self) -> Color {
        self.surface_background
    }

    /// Whether a pending recovery keeps the last valid Screen on display.
    fn recovery_holds_presentation(&self) -> bool {
        self.pending_recovery.is_some_and(|pending| {
            matches!(
                pending.action,
                RecoveryAction::Presentation | RecoveryAction::RendererResources
            ) && self.recovery_retry_requested != Some(pending)
        })
    }

    /// Takes the surface color from the Screen and appearance as they arrive, so the Chrome that
    /// shares the surface draws it in the same frame as the Pane.
    fn sync_surface_background(&mut self, cx: &mut Context<Self>) {
        let screen = if self.recovery_holds_presentation() {
            &self.last_valid_screen
        } else {
            &self.screen
        };
        let background =
            ScreenSnapshot::projected_for_renderer(screen, &self.appearance.terminal).background;
        if self.surface_background != background {
            self.surface_background = background;
            cx.emit(TerminalPaneEvent::SurfaceBackgroundChanged);
        }
    }

    /// A frozen picture of the screen this Pane presents now, in its own colors and font.
    pub(crate) fn snapshot(&self) -> super::pane_snapshot::PaneSnapshot {
        super::pane_snapshot::PaneSnapshot::capture(
            &ScreenSnapshot::projected_for_renderer(&self.screen, &self.appearance.terminal),
            self.terminal_fonts.regular.clone(),
        )
    }

    pub(crate) fn caption(&self) -> PaneCaptionFacts {
        use crate::terminal::metadata::{CommandState, TitleProvenance, sanitize_title};

        let metadata = self.metadata();
        let home = metadata.context.home();
        let directory = match self.current_directory() {
            Some(crate::domain::CurrentDirectory::Local(path)) => {
                presented_directory(&path.to_string_lossy(), home)
            }
            Some(crate::domain::CurrentDirectory::Remote(path)) => {
                presented_directory(path.as_str(), home)
            }
            None => presented_directory(&metadata.directory.path, home),
        };
        let running = metadata
            .command
            .as_ref()
            .filter(|command| command.state == CommandState::Running);
        let command = running
            .map(|command| sanitize_title(&command.line))
            .filter(|line| !line.is_empty());
        let label = spaceterm_core::labels::activity(
            &metadata.title.value,
            metadata.title.provenance == TitleProvenance::TerminalControl,
            command.as_deref(),
            &normalized_pane_title(&metadata.shell_name, &self.fallback_title),
        );
        let glyph = if metadata.title.provenance == TitleProvenance::TerminalControl {
            let title = sanitize_title(&metadata.title.value);
            let reported = super::terminal_status::reported_title(&title);
            metadata
                .title_glyph
                .resolve(reported.glyph)
                .map(|glyph| SharedString::from(glyph.to_owned()))
        } else {
            None
        };
        PaneCaptionFacts {
            origin: PaneOrigin::from_context(&metadata.context),
            directory: directory.into(),
            label: label.into(),
            shell: sanitize_title(&metadata.shell_name).into(),
            glyph,
            running: running.is_some(),
            progress: super::terminal_status::TerminalProgress::from_metadata(
                metadata,
                self.metadata_session_running(),
            ),
        }
    }

    /// Bind a presentation-only Pane after the server supplies its actual membership.
    pub(crate) fn bind_pending_core(
        &mut self,
        factory: WorkspaceTerminalSessionFactory,
        cx: &mut Context<Self>,
    ) {
        if !self.terminal_session.session_factory.is_pending() {
            return;
        }
        self.terminal_session = PaneTerminalSessionLifecycle::new(factory);
        // The placeholder already measured this grid without starting a presentation worker.
        // Revisit those bounds even when acceptance changes no layout dimensions.
        self.last_geometry = None;
        self.readiness_requested = true;
        self.readiness.dirty(cx.entity_id());
        cx.notify();
    }

    /// Presents this Pane through `factory` from now on, as when its paired route connects or
    /// disconnects. The previous subscription ends, and the last screen stays until the new one
    /// supplies a screen.
    pub(crate) fn rebind_core(
        &mut self,
        factory: WorkspaceTerminalSessionFactory,
        cx: &mut Context<Self>,
    ) {
        self.terminal_session.close();
        self.fallback_title = normalized_pane_title("", &factory.fallback_title()).into();
        self.terminal_session = PaneTerminalSessionLifecycle::new(factory);
        self.last_geometry = None;
        self.readiness_requested = true;
        self.readiness.dirty(cx.entity_id());
        cx.emit(TerminalPaneEvent::CaptionChanged);
        cx.notify();
    }

    fn pointer_selection_policy(&self) -> ShiftSelectionPolicy {
        if !self.reading_available() {
            ShiftSelectionPolicy::ReportToApplication
        } else {
            self.shift_selection
        }
    }

    fn reading_available(&self) -> bool {
        self.terminal_session_available()
            && self
                .terminal_session
                .session
                .as_ref()
                .is_some_and(|session| session.reading_available())
    }

    fn interactive_input_available(&self) -> bool {
        self.terminal_session_available()
            && self
                .terminal_session
                .session
                .as_ref()
                .is_some_and(|session| session.interactive_input_available())
    }

    /// The authority a native accessibility focus request must name to move focus here.
    ///
    /// A server-backed Pane grants it only while its connection presents authoritative content
    /// under control. Each new Session epoch, connection epoch, interruption, or hierarchy change
    /// issues a new authority, so a request queued before the change never applies after it.
    fn native_focus_authority(&mut self) -> Option<u64> {
        let current = (self.native_focus.presented
            && !self.terminal_session.connection_interrupted
            && self
                .terminal_session
                .session
                .as_ref()
                .is_some_and(|session| session.reading_available()))
        .then(|| {
            (
                self.terminal_session.session_epoch,
                self.current_input_generation(),
            )
        });
        self.native_focus.current(current)
    }

    fn current_input_generation(&self) -> u64 {
        self.terminal_session
            .session
            .as_ref()
            .map_or(0, |session| session.input_generation())
    }

    fn terminal_session_available(&self) -> bool {
        self.terminal_session.session.is_some()
            && !self.terminal_session.connection_interrupted
            && !matches!(self.pane_state, PaneTerminalState::Exited(_))
            && !self
                .pane_state
                .failure()
                .is_some_and(TerminalFailure::is_fatal)
    }

    pub(crate) fn close_facts(&self) -> PaneCloseFacts<'_> {
        PaneCloseFacts {
            live_session: self.terminal_session.session.is_some(),
            state: &self.pane_state,
            disconnected: self.terminal_session.connection_interrupted,
            metadata: self.metadata(),
            foreground_job: self
                .terminal_session
                .session
                .as_ref()
                .and_then(|session| session.foreground_job()),
        }
    }

    /// Whether the keyboard rests in the Pane's terminal itself. Terminal Find and the Pane's
    /// other keyboard owners sit inside the Pane and answer `false`.
    pub(crate) fn is_focused(&self, window: &Window) -> bool {
        self.focus_handle.is_focused(window)
    }

    /// Whether `focus` is this Pane's terminal or a control inside it.
    pub(crate) fn contains_focus(&self, focus: &FocusHandle, window: &Window) -> bool {
        self.focus_handle.contains(focus, window)
    }

    #[cfg(test)]
    pub(crate) const fn font_size(&self) -> f32 {
        self.font_size
    }

    pub(crate) fn close(&mut self) {
        if self.native_attention_pane.is_none() {
            return;
        }
        self.readiness_requested = false;
        self.end_find_state();
        self.paste_confirmation_owner.take();
        if let Some(confirmation) = self.pending_paste.take()
            && let Some(session) = &self.terminal_session.session
        {
            let _ = session.resolve_paste(confirmation.id, PasteDecision::Cancel);
        }
        self.blink_generation = self.blink_generation.wrapping_add(1);
        self.attention_generation = self.attention_generation.wrapping_add(1);
        self._blink_task.take();
        self._attention_task.take();
        self.terminal_session.retire_events();
        self._visibility_task.take();
        self.secure_input_pane.retire();
        if let Some(id) = self.native_attention_pane.take() {
            self.lifecycle_dependencies.attention.remove_pane(id);
        }
        self.render_lifecycle.release();
        self.visibility_source.take();
        self.context_menu = None;
        self.file_preview.dismiss();
        self.set_accessibility_hierarchy(false);
        self.terminal_session.close();
    }

    /// Pauses or resumes input while a server-backed Pane's server connection is interrupted. The
    /// Terminal Session and its last Screen stay in place, so the screen reads frozen. Input during
    /// the interruption reaches nothing and is never replayed.
    pub(crate) fn set_machine_connection_interrupted(
        &mut self,
        interrupted: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if self.terminal_session.connection_interrupted == interrupted {
            return;
        }
        let was_available = self.terminal_session_available();
        self.terminal_session.connection_interrupted = interrupted;
        if interrupted {
            self.pending_file_insertion = None;
            self.reset_hidden_input();
            self.context_menu = None;
            self.pressed_button = None;
            self.selection_copy_pending = false;
            self.pressed_link = None;
        }
        let _ = self.sync_terminal_input_focus(window, cx);
        if was_available != self.terminal_session_available() {
            cx.emit(TerminalPaneEvent::CaptionChanged);
        }
        cx.notify();
    }

    /// Forgets everything a server-backed Pane presented, because another client took control of
    /// its Terminal Session. The Terminal Session handle stays, so a later grant presents only
    /// Screens the server publishes after it. The former screen, title, accessible text, and
    /// cached frames are gone, and the next measurement supplies dimensions again. The server
    /// publishes Terminal Metadata to every client whatever control it holds, so that stays.
    /// Takes no screen at or below `generation`, because each belongs to a channel the Core
    /// ended. A later channel's screens are newer.
    pub(crate) fn refuse_screens_through(
        &mut self,
        generation: crate::terminal::PresentationGeneration,
    ) {
        let accepted = &mut self.terminal_session.accepted_screen_generation;
        *accepted = Some(accepted.map_or(generation, |accepted| accepted.max(generation)));
    }

    pub(crate) fn clear_core_presentation(&mut self, cx: &mut Context<Self>) {
        let update = crate::terminal::TerminalAppearanceUpdate::new(
            self.appearance.generation,
            Arc::clone(&self.appearance.terminal),
        );
        let mut cleared = (*ScreenSnapshot::empty_with_appearance(&update)).clone();
        // Keep the accepted generation, so a Screen the server published before this call stays
        // older than every Screen of a later grant.
        if let Some(generation) = self.terminal_session.accepted_screen_generation {
            cleared.generation = generation;
        }
        let cleared = Arc::new(cleared);
        self.screen = Arc::clone(&cleared);
        self.screen_session_epoch = self.terminal_session.session_epoch;
        self.last_valid_screen = Arc::clone(&cleared);
        self.last_valid_screen_session_epoch = self.terminal_session.session_epoch;
        self.sync_surface_background(cx);
        self.accessibility = Arc::new(TerminalAccessibilityModel::from_screen(&cleared));
        self.accessibility_floor = Some((self.terminal_session.session_epoch, cleared.generation));
        self.pending_accessibility = None;
        self.pending_accessibility_notifications
            .insert(AccessibilityNotification::Value);
        self.pending_accessibility_notifications
            .insert(AccessibilityNotification::Selection);
        self.accessibility_needs_presentation = true;
        self.end_find_state();
        self.cancel_pending_paste();
        self.context_menu = None;
        self.file_preview.dismiss();
        self.hovered_link = None;
        self.pressed_link = None;
        self.pressed_button = None;
        self.selection_copy_pending = false;
        self.ime.cancel();
        self.invalidate_preedit_layout();
        self.reset_hidden_input();
        self.evict_presentation_resources(cx);
        self.evict_readiness_cache(cx);
        self.last_geometry = None;
        self.render_lifecycle.reset_session_presentations();
        let _ = self.render_lifecycle.observe_snapshot(cleared.generation);
        self.sync_scrollbar(cx);
        if self.title != self.fallback_title {
            self.title = self.fallback_title.clone();
            cx.emit(TerminalPaneEvent::TitleChanged(self.title.clone()));
        }
        cx.emit(TerminalPaneEvent::CaptionChanged);
        cx.notify();
    }

    fn stop_surface_animations(&mut self) {
        self.reset_blink_phase();
        self.attention_generation = self.attention_generation.wrapping_add(1);
        self._attention_task.take();
        self.attention_visual = false;
    }

    fn reset_blink_phase(&mut self) {
        self.blink_generation = self.blink_generation.wrapping_add(1);
        self._blink_task.take();
        self.blink_phase_visible = true;
    }

    fn sync_presentation_blink(
        &mut self,
        surface_active: bool,
        terminal_input_focused: bool,
        cx: &mut Context<Self>,
    ) {
        let cursor_demanded =
            terminal_input_focused && self.screen.cursor.visible && self.screen.cursor.blinking;
        let demanded = surface_active && (self.screen.text_blinking || cursor_demanded);
        if demanded == self._blink_task.is_some() {
            return;
        }

        self.reset_blink_phase();
        if demanded {
            self.start_blink_timer(cx);
        }
    }

    /// Restarts the blink cycle from its visible phase after accepted input. Only a hidden
    /// cursor needs a frame; a visible one keeps its pixels, so the echo is the next frame.
    fn restart_blink_after_input(&mut self, cx: &mut Context<Self>) {
        let hidden = !self.blink_phase_visible;
        let blinking = self._blink_task.is_some();
        self.reset_blink_phase();
        if blinking {
            self.start_blink_timer(cx);
        }
        if hidden {
            cx.notify();
        }
    }

    fn start_blink_timer(&mut self, cx: &mut Context<Self>) {
        let generation = self.blink_generation;
        self._blink_task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(PRESENTATION_BLINK_INTERVAL)
                    .await;
                let Ok(continue_blinking) = this.update(cx, |this, cx| {
                    if this.blink_generation != generation
                        || !this.render_lifecycle.effects().animations_active
                    {
                        return false;
                    }
                    this.blink_phase_visible = !this.blink_phase_visible;
                    cx.notify();
                    true
                }) else {
                    break;
                };
                if !continue_blinking {
                    break;
                }
            }
        }));
    }

    fn scrollbar_metrics(&self) -> Option<ScrollMetrics<u64>> {
        let size = self.last_geometry?.grid();
        let cell = self.presented_cell_size();
        ScrollMetrics::for_rows(
            0.0,
            f32::from(size.rows) * cell.height,
            self.screen.scrollbar.total_rows,
            self.screen.scrollbar.visible_rows,
            self.screen.scrollbar.offset_rows,
        )
    }

    fn presented_cell_size(&self) -> LogicalCellSize {
        self.last_geometry.map_or_else(
            || LogicalCellSize::new(f32::from(self.cell_width), self.line_height),
            TerminalGeometry::logical_cell_size,
        )
    }

    fn sync_scrollbar(&self, cx: &mut Context<Self>) {
        if !self.render_lifecycle.can_present() {
            return;
        }
        let metrics = self.scrollbar_metrics();
        self.scrollbar
            .update(cx, |scrollbar, cx| scrollbar.sync(metrics, cx));
    }

    fn last_valid_presentation(&self) -> crate::terminal::PresentationGeneration {
        self.last_valid_screen.generation
    }

    fn present_failure(
        &mut self,
        failure: TerminalFailure,
        preserve_frame: bool,
        recovery: Option<RecoveryAction>,
    ) -> bool {
        self.present_failure_at(failure, preserve_frame, recovery, self.screen.generation)
    }

    fn present_failure_at(
        &mut self,
        failure: TerminalFailure,
        preserve_frame: bool,
        recovery: Option<RecoveryAction>,
        generation: crate::terminal::PresentationGeneration,
    ) -> bool {
        if matches!(self.pane_state, PaneTerminalState::Exited(_))
            || self
                .pane_state
                .failure()
                .is_some_and(TerminalFailure::is_fatal)
        {
            return false;
        }
        let state = PaneTerminalState::failed(
            failure.clone(),
            preserve_frame.then(|| self.last_valid_presentation()),
        );
        if self.pane_state == state
            && self.pending_recovery.is_some_and(|pending| {
                recovery == Some(pending.action) && generation == pending.generation
            })
        {
            return false;
        }
        self.state_revision = self.state_revision.wrapping_add(1);
        self.diagnostics.record(&failure);
        self.pane_state = state;
        self.pending_recovery = recovery.map(|action| RecoveryToken {
            revision: self.state_revision,
            action,
            generation,
        });
        self.recovery_retry_requested = None;
        self.status = None;
        true
    }

    fn clear_recovery(&mut self, expected: RecoveryToken) -> bool {
        if self.pending_recovery != Some(expected)
            || self.state_revision != expected.revision
            || self
                .pane_state
                .failure()
                .is_none_or(TerminalFailure::is_fatal)
        {
            return false;
        }
        self.state_revision = self.state_revision.wrapping_add(1);
        self.pending_recovery = None;
        self.recovery_retry_requested = None;
        self.pane_state = PaneTerminalState::Running;
        self.status = None;
        true
    }

    fn begin_operation(
        &mut self,
        generation: crate::terminal::PresentationGeneration,
        recovery: Option<RecoveryToken>,
    ) -> OperationToken {
        self.next_operation_id = self.next_operation_id.wrapping_add(1);
        OperationToken {
            id: self.next_operation_id,
            state_revision: self.state_revision,
            generation,
            recovery,
        }
    }

    fn operation_is_current(&self, operation: OperationToken, latest: Option<u64>) -> bool {
        latest == Some(operation.id)
            && self.state_revision == operation.state_revision
            && operation
                .recovery
                .is_none_or(|recovery| self.pending_recovery == Some(recovery))
    }

    /// The Pane's notice. It reports only what the person cannot see or feel elsewhere: an exit
    /// shows none, because the Pane leaving, or its Session Ended screen, already says so.
    fn authoritative_status(&self) -> Option<String> {
        match &self.pane_state {
            PaneTerminalState::Running => self.status.clone(),
            PaneTerminalState::Exited(_) => None,
            PaneTerminalState::Failed { failure, .. } => Some(failure.to_string()),
        }
    }

    pub(super) fn presentation_succeeded(
        &mut self,
        operation: OperationToken,
        graphics_attempt: GraphicsAttemptToken,
        screen: Arc<ScreenSnapshot>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let generation = screen.generation;
        if operation.generation != generation
            || !self.operation_is_current(operation, self.latest_presentation_operation)
        {
            return;
        }
        let graphics_presented = self
            .graphics_cache
            .update(cx, |cache, cx| cache.mark_presented(graphics_attempt, cx));
        if !graphics_presented {
            self.renderer_resource_failed(operation, graphics_attempt, cx);
            return;
        }
        self.render_lifecycle.mark_presented(generation);
        self.record_successfully_presented_screen(screen);
        if let Some(recovery) = operation.recovery
            && generation >= recovery.generation
            && matches!(
                recovery.action,
                RecoveryAction::Presentation | RecoveryAction::RendererResources
            )
            && self.clear_recovery(recovery)
        {
            cx.notify();
        }
    }

    fn record_successfully_presented_screen(&mut self, screen: Arc<ScreenSnapshot>) {
        if !Arc::ptr_eq(&screen, &self.screen)
            || self.screen_session_epoch != self.terminal_session.session_epoch
        {
            return;
        }
        if self.last_valid_screen_session_epoch != self.terminal_session.session_epoch
            || screen.generation >= self.last_valid_screen.generation
        {
            self.last_valid_screen = screen;
            self.last_valid_screen_session_epoch = self.terminal_session.session_epoch;
        }
    }

    pub(super) fn presentation_failed(
        &mut self,
        operation: OperationToken,
        graphics_attempt: GraphicsAttemptToken,
        cx: &mut Context<Self>,
    ) {
        self.graphics_cache.update(cx, |cache, cx| {
            cache.rollback(graphics_attempt, None, cx);
        });
        if !self.operation_is_current(operation, self.latest_presentation_operation) {
            return;
        }
        if self.present_failure_at(
            TerminalFailure::presentation("paint-terminal-presentation"),
            true,
            Some(RecoveryAction::Presentation),
            operation.generation,
        ) {
            cx.notify();
        }
    }

    pub(super) fn renderer_resource_failed(
        &mut self,
        operation: OperationToken,
        graphics_attempt: GraphicsAttemptToken,
        cx: &mut Context<Self>,
    ) {
        self.graphics_cache.update(cx, |cache, cx| {
            cache.rollback(graphics_attempt, None, cx);
        });
        if !self.operation_is_current(operation, self.latest_presentation_operation) {
            return;
        }
        if self.present_failure_at(
            TerminalFailure::resource("paint-terminal-graphics"),
            true,
            Some(RecoveryAction::RendererResources),
            operation.generation,
        ) {
            cx.notify();
        }
    }

    fn retry_recovery(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pending) = self.pending_recovery else {
            return;
        };
        if self.recovery_retry_requested == Some(pending) {
            return;
        }
        match pending.action {
            RecoveryAction::Presentation => {
                self.recovery_retry_requested = Some(pending);
                self.retry_presentation(window, cx);
            }
            RecoveryAction::RendererResources => {
                self.recovery_retry_requested = Some(pending);
                cx.notify();
            }
            RecoveryAction::StartSession => {
                self.recovery_retry_requested = Some(pending);
                self.terminal_session.session_start_attempted = false;
                self.last_geometry = None;
                cx.notify();
            }
            RecoveryAction::CopySelection => {
                self.copy_selection_with_recovery(Some(pending), window, cx);
            }
            RecoveryAction::ExportDiagnostics => {
                self.export_diagnostics_with_recovery(Some(pending), window, cx);
            }
        }
    }

    fn reveal_scrollbar(&self, cx: &mut Context<Self>) {
        let metrics = self.scrollbar_metrics();
        self.scrollbar
            .update(cx, |scrollbar, cx| scrollbar.reveal(metrics, cx));
    }

    fn update_grid_bounds(&mut self, bounds: Bounds<Pixels>, cx: &mut Context<Self>) {
        let geometry = terminal_geometry(
            bounds,
            self.cell_width,
            self.line_height,
            self.backing_scale,
        );
        self.grid_bounds = Some(bounds);
        if self.last_geometry == Some(geometry) {
            return;
        }
        self.last_geometry = Some(geometry);
        self.sync_scrollbar(cx);

        if let Some(session) = &self.terminal_session.session {
            session.resize(geometry);
            return;
        }

        if self.readiness.registered(cx.entity_id()) {
            self.readiness_requested = true;
            self.readiness.dirty(cx.entity_id());
        } else {
            self.start_session(geometry, cx);
        }
    }

    pub(crate) fn readiness(&self) -> &super::terminal_readiness::Readiness {
        &self.readiness
    }

    /// Whether readiness may ask this Pane's session for hidden screens to prepare.
    /// Asks the window's start queue to open this Pane's worker although nobody showed the Pane
    /// yet, so its Core can start its shell in the background.
    pub(crate) fn request_worker(&mut self, cx: &mut Context<Self>) -> bool {
        if self.readiness_requested || self.terminal_session.session.is_some() {
            return false;
        }
        self.readiness_requested = true;
        self.readiness.dirty(cx.entity_id());
        true
    }

    pub(crate) fn readiness_preparation_eligible(&self) -> bool {
        self.native_attention_pane.is_some()
            && !self.terminal_session.session_factory.is_pending()
            && (self.readiness_requested || self.terminal_session.session.is_some())
    }

    /// Asks the running session for hidden screens to prepare. Readiness grants it again after a
    /// new session starts, so a Pane without one keeps nothing.
    pub(crate) fn set_readiness_preparation(&self, prepare: bool) {
        if let Some(session) = &self.terminal_session.session {
            session.set_preparation_demand(prepare);
        }
    }

    pub(crate) fn readiness_visibility(&self) -> (bool, bool) {
        let visible = self.render_lifecycle.can_present();
        (visible, visible && self.product_focus.focused_pane)
    }

    /// Starts a presentation worker from a current validated allocation, then warms CPU text
    /// only. Output processing belongs to the server and its connection worker, not this queue.
    ///
    /// A drawn Pane uses the grid it was last drawn at, which may exceed the stage when its
    /// restored layout does. A hidden Pane uses the stage `allocation`, and none waits.
    pub(crate) fn prepare_readiness(
        &mut self,
        allocation: Option<Bounds<Pixels>>,
        may_start: bool,
        may_prepare: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (bool, bool) {
        if self.native_attention_pane.is_none()
            || self.terminal_session.session_factory.is_pending()
        {
            return (false, true);
        }
        if !self.readiness_requested && self.terminal_session.session.is_none() {
            return (false, true);
        }
        let drawn = self
            .grid_bounds
            .filter(|_| self.render_lifecycle.can_present());
        let Some(bounds) =
            drawn.or_else(|| allocation.map(|allocation| TERMINAL_PADDING.grid_bounds(allocation)))
        else {
            return (false, true);
        };
        if super::appearance_runtime::current(cx).generation != self.appearance.generation {
            self.refresh_appearance(window, cx);
        }
        self.update_backing_scale(window.scale_factor(), window, cx);
        let geometry = terminal_geometry(
            bounds,
            self.cell_width,
            self.line_height,
            self.backing_scale,
        );
        let mut started = false;
        if self.terminal_session.session.is_none() && !self.terminal_session.session_start_attempted
        {
            if !may_start {
                return (false, false);
            }
            self.last_geometry = Some(geometry);
            self.start_session(geometry, cx);
            started = true;
        } else if self.last_geometry != Some(geometry) {
            self.last_geometry = Some(geometry);
            if let Some(session) = &self.terminal_session.session {
                session.resize(geometry);
            }
        }
        if (!self.render_lifecycle.can_present() && !may_prepare)
            || self.terminal_session.connection_interrupted
            || self.screen.rows.is_empty()
        {
            return (started, true);
        }
        let screen =
            ScreenSnapshot::projected_for_renderer(&self.screen, &self.appearance.terminal);
        let cell = TerminalGeometry::fitted_cell_size(
            LogicalSize::new(f32::from(bounds.size.width), f32::from(bounds.size.height)),
            LogicalCellSize::new(f32::from(self.cell_width), self.line_height),
            geometry.grid(),
        );
        let done = self.render_cache.update(cx, |cache, _| {
            cache.prepare_background_text(
                &screen,
                &self.terminal_fonts,
                px(self.font_size),
                px(cell.width),
                px(cell.height),
                window.scale_factor(),
                window,
            )
        });
        (started, done)
    }

    pub(crate) fn readiness_cache_cost(&self, cx: &App) -> usize {
        self.render_cache
            .read(cx)
            .retained_bytes()
            .saturating_add(self.fallback_render_cache.read(cx).retained_bytes())
    }

    pub(crate) fn evict_readiness_cache(&mut self, cx: &mut Context<Self>) {
        self.render_cache.update(cx, |cache, _| cache.evict());
        self.fallback_render_cache
            .update(cx, |cache, _| cache.evict());
    }

    fn start_session(&mut self, geometry: TerminalGeometry, cx: &mut Context<Self>) {
        let update = crate::terminal::TerminalAppearanceUpdate::new(
            self.appearance.generation,
            Arc::clone(&self.appearance.terminal),
        );
        let Some(result) = self.terminal_session.start(geometry, update) else {
            return;
        };
        match result {
            Ok(started) => {
                if self
                    .recovery_retry_requested
                    .filter(|recovery| recovery.action == RecoveryAction::StartSession)
                    .is_some_and(|recovery| self.clear_recovery(recovery))
                {
                    cx.notify();
                }
                started.handle.focus(self.terminal_input_focus);
                started
                    .handle
                    .set_presentable(self.render_lifecycle.can_present());
                if let Some(input) = &self.find_input {
                    started
                        .handle
                        .set_find_query(self.find_generation, input.read(cx).value().to_owned());
                }
                self.terminal_session
                    .attach(started, self.window_handle, cx);
                self.flush_pending_file_insertion(cx);
            }
            Err(failure) => {
                self.present_failure(failure, false, Some(RecoveryAction::StartSession));
                cx.notify();
            }
        }
    }

    fn update_runtime_visibility(&mut self, native: WindowVisibility, cx: &mut Context<Self>) {
        let was_presentable = self.render_lifecycle.can_present();
        let surface = SurfaceVisibility {
            application_active: self.application_active,
            key_window: self.operating_system_window_key,
            minimized: native.minimized,
            occluded: native.occluded,
            live_resize: native.live_resize,
            workspace_visible: self.product_focus.active_workspace,
            pane_visible: self.product_focus.active_tab && self.product_focus.pane_visible,
        };
        let effects = self.render_lifecycle.update_visibility(surface);
        self.sync_session_presentability(was_presentable);
        if was_presentable && !self.render_lifecycle.can_present() {
            self.evict_presentation_resources(cx);
        }
        if !effects.animations_active {
            self.stop_surface_animations();
        }
        self.sync_presentation_blink(effects.animations_active, self.terminal_input_focus, cx);
        let accessibility_restored = !was_presentable
            && self.render_lifecycle.can_present()
            && (self.accessibility_needs_presentation
                || !self.pending_accessibility_notifications.is_empty());
        if effects.request_redraw || accessibility_restored {
            cx.notify();
        }
    }

    fn sync_session_presentability(&self, was_presentable: bool) {
        let presentable = self.render_lifecycle.can_present();
        if was_presentable != presentable
            && let Some(session) = &self.terminal_session.session
        {
            session.set_presentable(presentable);
        }
    }

    fn evict_presentation_resources(&mut self, cx: &mut Context<Self>) {
        self.latest_presentation_operation = None;
        self.grid_presentation.evict();
        self.render_cache.update(cx, |cache, _| cache.retain_text());
        self.fallback_render_cache
            .update(cx, |cache, _| cache.retain_text());
        self.readiness.dirty(cx.entity_id());
        self.graphics_cache.update(cx, |cache, cx| cache.clear(cx));
        self.grid_bounds = None;
    }

    fn sync_native_accessibility(&mut self, window: &Window, focused: bool) {
        let notifications = self.pending_accessibility_notifications.take();
        let cell = self.presented_cell_size();
        let selection_sender = self
            .terminal_session
            .session
            .as_ref()
            .and_then(|session| session.accessibility_selection_sender());
        let demand_sender = self
            .terminal_session
            .session
            .as_ref()
            .and_then(|session| session.accessibility_demand_sender());
        let focus_sender = self
            .native_focus_authority()
            .map(|authority| self.accessibility_focus_sender.with_authority(authority));
        self.pending_accessibility_notifications =
            self.accessibility_element
                .update(TerminalAccessibilityUpdate {
                    window,
                    model: self.accessibility.as_ref(),
                    bounds: self.grid_bounds,
                    cell_width: px(cell.width),
                    line_height: px(cell.height),
                    font: &self.appearance.terminal.typography.regular,
                    font_size: px(self.font_size),
                    focused,
                    notifications,
                    selection_sender,
                    demand_sender,
                    focus_sender,
                });
        self.accessibility_needs_presentation = false;
    }

    /// The newest Terminal Metadata this Pane presents, including while it is hidden.
    fn metadata(&self) -> &crate::terminal::metadata::TerminalMetadataSnapshot {
        self.terminal_session
            .metadata
            .as_deref()
            .unwrap_or(&self.screen.metadata)
    }

    fn sync_client_effects(&mut self, cx: &mut Context<Self>) -> bool {
        let requests = self
            .terminal_session
            .session
            .as_ref()
            .map(|session| session.take_client_effects())
            .unwrap_or_default();
        let mut changed = false;
        for request in requests {
            changed |= self.handle_event(TerminalSessionEvent::ClientEffect(request), cx);
        }
        changed
    }

    /// Accepts metadata no older than what this Pane already presents. Returns whether any
    /// presented fact changed.
    fn accept_metadata(
        &mut self,
        snapshot: Arc<crate::terminal::metadata::TerminalMetadataSnapshot>,
    ) -> bool {
        let previous = self.terminal_session.metadata.as_deref();
        if previous.is_some_and(|previous| snapshot.revision < previous.revision) {
            return false;
        }
        let presentation_changed =
            previous.is_none_or(|previous| previous.presentation_differs(&snapshot));
        let current = snapshot.current_directory();
        let directory_changed = self.terminal_session.current_directory != current;
        self.terminal_session.current_directory = current;
        self.terminal_session.metadata = Some(snapshot);
        presentation_changed || directory_changed
    }

    /// Whether the Terminal Session these facts describe is running. A server's Session runs
    /// whether or not this client ever presented it or controls it, as its inventory says.
    fn metadata_session_running(&self) -> bool {
        self.terminal_session.core_run.is_some()
            && !matches!(self.pane_state, PaneTerminalState::Exited(_))
    }

    /// Whether this Pane already presents `revision` of the metadata `run` published.
    pub(crate) fn presents_core_metadata(&self, run: CoreSessionRun, revision: u64) -> bool {
        self.terminal_session.core_run == Some(run)
            && self
                .terminal_session
                .metadata
                .as_ref()
                .is_some_and(|metadata| metadata.revision == revision)
    }

    /// Presents the Terminal Metadata the server published for this Pane's running Session, or
    /// nothing while none runs. This holds for a Pane this client never painted, which has no
    /// Terminal Session handle. Each Session run numbers its revisions from its own start, so
    /// another run, including one after the server restarted, replaces what this Pane showed.
    pub(crate) fn present_core_metadata(
        &mut self,
        published: Option<(
            CoreSessionRun,
            Arc<crate::terminal::metadata::TerminalMetadataSnapshot>,
        )>,
        cx: &mut Context<Self>,
    ) {
        let changed = match published {
            Some((run, snapshot)) => {
                let new_run = self.terminal_session.core_run != Some(run);
                if new_run {
                    self.terminal_session.core_run = Some(run);
                    self.terminal_session.metadata = None;
                }
                self.accept_metadata(snapshot) || new_run
            }
            None => {
                let had_run = self.terminal_session.core_run.take().is_some();
                let had_metadata = self.terminal_session.metadata.take().is_some();
                let had_directory = self.terminal_session.current_directory.take().is_some();
                had_run || had_metadata || had_directory
            }
        };
        if changed {
            cx.emit(TerminalPaneEvent::CaptionChanged);
            if self.render_lifecycle.can_present() {
                cx.notify();
            }
        }
    }

    fn handle_event(&mut self, event: TerminalSessionEvent, cx: &mut Context<Self>) -> bool {
        match event {
            TerminalSessionEvent::MetadataChanged(wakeup) => drop(wakeup),
            TerminalSessionEvent::Screen(screen) => {
                if screen.appearance_generation < self.requested_terminal_generation
                    || self
                        .terminal_session
                        .accepted_screen_generation
                        .is_some_and(|generation| screen.generation <= generation)
                {
                    return false;
                }
                let title = normalized_pane_title(&screen.title, &self.fallback_title);
                if self.title.as_ref() != title {
                    self.title = title.into();
                    cx.emit(TerminalPaneEvent::TitleChanged(self.title.clone()));
                }
                let _ = self.render_lifecycle.observe_snapshot(screen.generation);
                self.terminal_session.accepted_screen_generation = Some(screen.generation);
                self.screen = screen;
                self.sync_surface_background(cx);
                self.readiness.dirty(cx.entity_id());
                self.screen_session_epoch = self.terminal_session.session_epoch;
                const OPERATION: &str = "receive-terminal-graphics";
                match self.screen.graphics.failure {
                    Some(error) => {
                        use spaceterm_core::pane::graphics::Error;
                        let reason = match error {
                            Error::Malformed | Error::Missing => {
                                crate::terminal::failure::FailureReason::InvalidValue
                            }
                            Error::TooLarge | Error::Capacity => {
                                crate::terminal::failure::FailureReason::CapacityExceeded
                            }
                        };
                        let failure = TerminalFailure::resource(OPERATION).with_reason(reason);
                        if self.pane_state.failure() != Some(&failure) {
                            self.present_failure(failure, true, None);
                        }
                    }
                    None if self.pane_state.failure().is_some_and(|failure| {
                        failure.operation() == OPERATION && !failure.is_fatal()
                    }) =>
                    {
                        self.state_revision = self.state_revision.wrapping_add(1);
                        self.pane_state = PaneTerminalState::Running;
                        self.pending_recovery = None;
                        self.recovery_retry_requested = None;
                        self.status = None;
                    }
                    None => {}
                }

                self.sync_secure_input();
                self.reconcile_pending_accessibility();
                self.sync_scrollbar(cx);
            }
            TerminalSessionEvent::ClientEffectsReady => return self.sync_client_effects(cx),
            TerminalSessionEvent::SelectionCopyReady => self.publish_settled_copy(cx),
            TerminalSessionEvent::ClientEffect(request) => {
                if !request.grant.current() {
                    return false;
                }
                use spaceterm_core::pane::effects::Effect;
                match request.effect {
                    Effect::Bell => {
                        return self.handle_event(
                            TerminalSessionEvent::Attention(
                                crate::terminal::attention::AttentionEvent::Bell,
                            ),
                            cx,
                        );
                    }
                    Effect::CommandFinished {
                        exit_status,
                        duration_ms,
                    } => {
                        return self.handle_event(
                            TerminalSessionEvent::Attention(
                                crate::terminal::attention::AttentionEvent::CommandFinished {
                                    exit_status,
                                    duration: Duration::from_millis(duration_ms),
                                },
                            ),
                            cx,
                        );
                    }
                    Effect::PermissionSetup {
                        screen_recording,
                        accessibility,
                    } => {
                        self.core_permission_grant = Some(request.grant);
                        let request =
                            crate::terminal::permission_request::PermissionRequest::from_effect(
                                screen_recording,
                                accessibility,
                            );
                        return self.offer_permission_setup(request.permissions(), cx);
                    }
                    Effect::Reveal(reveal) => {
                        cx.emit(TerminalPaneEvent::Reveal(
                            spaceterm_core::hierarchy::Placement {
                                workspace: reveal.workspace,
                                tab: reveal.tab,
                                pane: reveal.pane,
                            },
                        ));
                        return false;
                    }
                    Effect::ClipboardRead { .. } | Effect::ClipboardWrite { .. } => return false,
                }
            }
            TerminalSessionEvent::Attention(event) => {
                let effects = self.attention.observe(
                    event,
                    AttentionFacts {
                        terminal_input_focus: self.terminal_input_focus,
                        surface_active: self.surface_active,
                        application_active: self.application_active,
                    },
                    Instant::now(),
                );
                if effects.visual_bell {
                    self.start_visual_bell(cx);
                }
                let unread_count = effects.unread_count;
                if let Some(pane) = self.native_attention_pane {
                    self.apply_attention(pane, effects, cx);
                }
                cx.emit(TerminalPaneEvent::AttentionChanged { unread_count });
            }
            TerminalSessionEvent::Line(line) => {
                self.hidden_input = line.mode.hidden_input();
                self.sync_secure_input();
            }
            TerminalSessionEvent::PasteUnconfirmed => {
                self.sync_paste_unconfirmed();
            }

            TerminalSessionEvent::Exited(status) => {
                self.context_menu = None;
                self.cancel_pending_paste();
                self.file_preview.dismiss();
                self.requested_permissions.clear();
                self.more_apps_wait = false;
                self.permission_request.clear();
                if matches!(self.pane_state, PaneTerminalState::Exited(_))
                    || self
                        .pane_state
                        .failure()
                        .is_some_and(TerminalFailure::is_fatal)
                {
                    return false;
                }
                self.hidden_input = false;
                self.sync_secure_input();
                self.state_revision = self.state_revision.wrapping_add(1);
                self.pending_recovery = None;
                self.recovery_retry_requested = None;
                self.status = None;
                self.pane_state = PaneTerminalState::exited(status);
                cx.emit(TerminalPaneEvent::Exited);
            }
            // Only the runtime that owns a shell reports a failure. Server presentations never do.
            TerminalSessionEvent::Failed(_) => {
                return false;
            }
        }
        true
    }

    fn handle_session_event(
        &mut self,
        session_epoch: u64,
        event: TerminalSessionEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        self.terminal_session.session_epoch == session_epoch && self.handle_event(event, cx)
    }

    fn handle_session_accessibility(
        &mut self,
        session_epoch: u64,
        accessibility: Arc<TerminalAccessibilityModel>,
    ) {
        if self.terminal_session.session_epoch == session_epoch {
            self.handle_ordered_accessibility(session_epoch, accessibility);
        }
    }

    fn handle_ordered_accessibility(
        &mut self,
        session_epoch: u64,
        accessibility: Arc<TerminalAccessibilityModel>,
    ) {
        if self.accessibility_predates_clear(session_epoch, &accessibility) {
            return;
        }
        match self.terminal_session.accepted_screen_generation {
            Some(screen_generation) if accessibility.generation() < screen_generation => {}
            Some(screen_generation) if accessibility.generation() == screen_generation => {
                self.pending_accessibility = None;
                self.handle_accessibility(accessibility);
            }
            _ => {
                let replace =
                    self.pending_accessibility
                        .as_ref()
                        .is_none_or(|(pending_epoch, pending)| {
                            *pending_epoch != session_epoch
                                || accessibility.generation() >= pending.generation()
                        });
                if replace {
                    self.pending_accessibility = Some((session_epoch, accessibility));
                }
            }
        }
    }

    fn accessibility_predates_clear(
        &self,
        session_epoch: u64,
        accessibility: &TerminalAccessibilityModel,
    ) -> bool {
        self.accessibility_floor.is_some_and(|(epoch, floor)| {
            epoch == session_epoch && accessibility.generation() <= floor
        })
    }

    fn reconcile_pending_accessibility(&mut self) {
        let Some((session_epoch, accessibility)) = self.pending_accessibility.take() else {
            return;
        };
        if session_epoch != self.terminal_session.session_epoch
            || self.accessibility_predates_clear(session_epoch, &accessibility)
        {
            return;
        }
        match self.terminal_session.accepted_screen_generation {
            Some(screen_generation) if accessibility.generation() < screen_generation => {}
            Some(screen_generation) if accessibility.generation() == screen_generation => {
                self.handle_accessibility(accessibility);
            }
            _ => self.pending_accessibility = Some((session_epoch, accessibility)),
        }
    }

    fn handle_accessibility(&mut self, accessibility: Arc<TerminalAccessibilityModel>) {
        self.accessibility_needs_presentation |=
            !accessibility.shares_snapshot(self.accessibility.as_ref());
        for notification in accessibility
            .notifications_since(&self.accessibility)
            .iter()
        {
            self.pending_accessibility_notifications
                .insert(notification);
        }
        self.accessibility = accessibility;
    }

    fn show_character_palette(
        &mut self,
        _: &spaceterm_ui::ShowCharacterPalette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if window.is_offering_key_equivalent() || !self.synchronize_terminal_input_focus(window, cx)
        {
            cx.propagate();
            return;
        }
        window.show_character_palette();
        self.input_method_generation = Some(self.current_input_generation());
        cx.stop_propagation();
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !window.is_offering_key_equivalent()
            && self.terminal_session_available()
            && !self.interactive_input_available()
            && self.focus_handle.is_focused(window)
            && !window_modal_is_open(window, cx)
            && self.product_focus.blocker.is_none()
        {
            cx.stop_propagation();
            return;
        }
        if !self.synchronize_terminal_input_focus(window, cx) {
            return;
        }
        if window.is_offering_key_equivalent() {
            return;
        }
        // A bare Escape pair leaves fullscreen while each press still reaches the session. Presses
        // an overlay or IME composition owns never count.
        let bare_escape = event.keystroke.key == "escape"
            && !event.is_held
            && !event.keystroke.modifiers.modified();
        let eligible_escape = bare_escape
            && self.find_input.is_none()
            && self.pending_paste.is_none()
            && self.ime.marked_text().is_none()
            && window.is_fullscreen();
        if eligible_escape {
            if self
                .fullscreen_escape
                .escape_pressed(cx.background_executor().now())
            {
                window.toggle_fullscreen();
            }
        } else {
            self.fullscreen_escape.reset();
        }
        let input = self.key_input_adapter.key_down(event);
        if self.ime.marked_text().is_some() {
            if !matches!(input, KeyTranslation::Unhandled(_)) {
                cx.stop_propagation();
            }
            return;
        }
        let press = match &input {
            KeyTranslation::Encoded(input) => Some(input.physical_key),
            KeyTranslation::TextInput(_) | KeyTranslation::Unhandled(_) => None,
        };
        if self.send_key_translation(input, cx) {
            if let Some(key) = press
                && self.terminal_session.session.is_some()
            {
                self.delivered_key_presses
                    .press(self.terminal_session.native_service_session_identity, key);
            }
            cx.stop_propagation();
        }
    }

    fn on_key_up(&mut self, event: &KeyUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.synchronize_terminal_input_focus(window, cx) {
            return;
        }
        let input = self.key_input_adapter.key_up(event);
        if let KeyTranslation::Encoded(input) = &input
            && !self.delivered_key_presses.release(
                self.terminal_session.native_service_session_identity,
                input.physical_key,
            )
        {
            cx.stop_propagation();
            return;
        }
        if self.ime.marked_text().is_some() {
            if !matches!(input, KeyTranslation::Unhandled(_)) {
                cx.stop_propagation();
            }
            return;
        }
        if self.send_key_translation(input, cx) {
            cx.stop_propagation();
        }
    }

    fn on_modifiers_changed(
        &mut self,
        event: &ModifiersChangedEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let modifiers = input_modifiers(event.modifiers);
        if self.pointer_modifiers != modifiers {
            self.pointer_modifiers = modifiers;
            cx.notify();
        }
        if !self.synchronize_terminal_input_focus(window, cx) {
            return;
        }
        if let Some(translation) = self.key_input_adapter.modifiers_changed(event) {
            self.send_key_translation(translation, cx);
        }
    }

    fn send_key_translation(
        &mut self,
        translation: KeyTranslation,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.interactive_input_available() {
            return true;
        }
        let input = match translation {
            KeyTranslation::Encoded(input) => input,
            KeyTranslation::TextInput(text) => KeyInput::text_input(text),
            KeyTranslation::Unhandled(event) => {
                let kind = match event.kind {
                    TerminalKeyInputEventKind::KeyDown => DiagnosticKeyEventKind::KeyDown,
                    TerminalKeyInputEventKind::KeyUp => DiagnosticKeyEventKind::KeyUp,
                    TerminalKeyInputEventKind::ModifiersChanged => {
                        DiagnosticKeyEventKind::FlagsChanged
                    }
                };
                self.diagnostics
                    .record_unhandled_key(UnhandledKeyDiagnostic::new(
                        kind,
                        event.action,
                        event.native_key_code,
                    ));
                return false;
            }
        };
        let resets_cursor_blink = input.action != KeyAction::Release;
        if let Some(session) = &self.terminal_session.session {
            session.key(input);
            if resets_cursor_blink {
                self.clear_attention(cx);
            }
            if resets_cursor_blink && self.screen.cursor.visible && self.screen.cursor.blinking {
                self.restart_blink_after_input(cx);
            }
        }
        true
    }

    fn increase_font_size(
        &mut self,
        _: &IncreaseTerminalFontSize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_font_size(
            self.appearance.terminal.typography.cell_size + self.zoom_delta + FONT_SIZE_STEP,
            window,
            cx,
        );
    }

    fn decrease_font_size(
        &mut self,
        _: &DecreaseTerminalFontSize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_font_size(
            self.appearance.terminal.typography.cell_size + self.zoom_delta - FONT_SIZE_STEP,
            window,
            cx,
        );
    }

    fn reset_font_size(
        &mut self,
        _: &ResetTerminalFontSize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_font_size(self.appearance.terminal.typography.cell_size, window, cx);
    }

    fn clear_screen_and_scrollback(
        &mut self,
        _: &ClearTerminalScreenAndScrollback,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(session) = &self.terminal_session.session {
            session.clear_screen_and_scrollback();
            self.clear_attention(cx);
        }
    }

    fn scroll_page_up(&mut self, _: &ScrollPageUp, _: &mut Window, cx: &mut Context<Self>) {
        self.scroll_scrollback(ScrollbackMovement::PageUp, cx);
    }

    fn scroll_page_down(&mut self, _: &ScrollPageDown, _: &mut Window, cx: &mut Context<Self>) {
        self.scroll_scrollback(ScrollbackMovement::PageDown, cx);
    }

    fn scroll_to_top(&mut self, _: &ScrollToTop, _: &mut Window, cx: &mut Context<Self>) {
        self.scroll_scrollback(ScrollbackMovement::Top, cx);
    }

    fn scroll_to_bottom(&mut self, _: &ScrollToBottom, _: &mut Window, cx: &mut Context<Self>) {
        self.scroll_scrollback(ScrollbackMovement::Bottom, cx);
    }

    /// Moves the Scrollback viewport for a Scroll Command; nothing reaches the PTY.
    fn scroll_scrollback(&mut self, movement: ScrollbackMovement, cx: &mut Context<Self>) {
        if let Some(session) = &self.terminal_session.session {
            session.scroll_scrollback(movement);
            self.reveal_scrollbar(cx);
        }
    }

    fn set_font_size(&mut self, font_size: f32, window: &mut Window, cx: &mut Context<Self>) {
        self.zoom_delta = font_size - self.appearance.terminal.typography.cell_size;
        let font_size = font_size.clamp(MIN_FONT_SIZE, MAX_FONT_SIZE);
        if self.font_size == font_size {
            return;
        }

        self.font_size = font_size;
        self.line_height = font_size * self.appearance.terminal.typography.line_height
            / self.appearance.terminal.typography.cell_size;
        self.cell_width =
            measure_prepared_cell_width(window, &self.terminal_fonts.regular, font_size);
        self.sync_scrollbar(cx);
        self.pending_accessibility_notifications
            .insert(AccessibilityNotification::Value);
        self.readiness.dirty(cx.entity_id());
        cx.notify();
    }

    fn refresh_appearance(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let next = super::appearance_runtime::current(cx);
        let changes = crate::appearance::AppearanceChangeSet::between(&self.appearance, &next);
        self.appearance = next;
        if changes.terminal_typography {
            self.terminal_fonts =
                super::appearance::TerminalFonts::prepare(&self.appearance.terminal.typography);
            self.font_family = self.terminal_fonts.regular.family.clone();
            self.font_size = (self.appearance.terminal.typography.cell_size + self.zoom_delta)
                .clamp(MIN_FONT_SIZE, MAX_FONT_SIZE);
            self.line_height = self.font_size * self.appearance.terminal.typography.line_height
                / self.appearance.terminal.typography.cell_size;
            self.cell_width =
                measure_prepared_cell_width(window, &self.terminal_fonts.regular, self.font_size);
            self.pending_accessibility_notifications
                .insert(AccessibilityNotification::Value);
            self.sync_scrollbar(cx);
        }
        if changes.terminal_protocol_colors
            || changes.terminal_interaction_colors
            || changes.terminal_rendering
            || changes.terminal_typography
        {
            self.requested_terminal_generation = self.appearance.generation;
            if let Some(session) = &self.terminal_session.session {
                session.update_appearance(crate::terminal::TerminalAppearanceUpdate::new(
                    self.appearance.generation,
                    Arc::clone(&self.appearance.terminal),
                ));
            }
        }
        self.sync_surface_background(cx);
        self.readiness.dirty(cx.entity_id());
        cx.notify();
    }

    fn update_backing_scale(&mut self, factor: f32, window: &mut Window, cx: &mut Context<Self>) {
        self.apply_backing_scale(factor, false, window, cx);
    }

    fn retry_presentation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.apply_backing_scale(window.scale_factor(), true, window, cx);
    }

    fn apply_backing_scale(
        &mut self,
        factor: f32,
        force_resources: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(backing_scale) = BackingScale::new(factor) else {
            self.present_failure(
                TerminalFailure::presentation("update-backing-scale"),
                true,
                Some(RecoveryAction::Presentation),
            );
            cx.notify();
            return;
        };
        if self.backing_scale == backing_scale && !force_resources {
            return;
        }

        self.backing_scale = backing_scale;
        self.cell_width =
            measure_prepared_cell_width(window, &self.terminal_fonts.regular, self.font_size);
        self.last_geometry = None;
        let scale_change = self.render_lifecycle.update_scale(factor);
        if force_resources || scale_change == ScaleChange::ScaleResources {
            self.render_cache
                .update(cx, |cache, _| cache.invalidate_scale_dependent());
            self.fallback_render_cache
                .update(cx, |cache, _| cache.invalidate_scale_dependent());
        }
        self.sync_scrollbar(cx);
        cx.notify();
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.context_menu.is_some() {
            cx.stop_propagation();
            return;
        }
        self.pointer_modifiers = input_modifiers(event.modifiers);
        self.focus(window, cx);
        self.clear_attention(cx);
        if !self.synchronize_terminal_input_focus(window, cx) {
            return;
        }
        if !self.interactive_input_available() {
            cx.stop_propagation();
            return;
        }
        let Some(button) = pointer_button(event.button) else {
            return;
        };
        if self.pressed_button.is_some() {
            cx.stop_propagation();
            return;
        }
        let Some(position) = self.surface_position(event.position, false) else {
            return;
        };

        if button == PointerButton::Left
            && event.modifiers.platform
            && let Some(link) = self.link_at(position)
        {
            self.pressed_link = Some((self.screen.generation, link));
            cx.stop_propagation();
            return;
        }

        if !self.reading_available()
            && pointer_uses_text_cursor(
                self.screen.mouse_tracking,
                self.pointer_modifiers.shift,
                self.pointer_selection_policy(),
            )
        {
            cx.stop_propagation();
            return;
        }

        self.pressed_button = Some(button);
        self.selection_copy_pending = self.reading_available()
            && button == PointerButton::Left
            && pointer_uses_text_cursor(
                self.screen.mouse_tracking,
                self.pointer_modifiers.shift,
                self.pointer_selection_policy(),
            );
        if let Some(session) = &self.terminal_session.session {
            session.pointer(PointerInput {
                generation: self.screen.generation,
                phase: PointerPhase::Press,
                button: Some(button),
                position,
                modifiers: self.pointer_modifiers,
                shift_selection: self.pointer_selection_policy(),
            });
        }
        cx.stop_propagation();
    }

    pub(super) fn capture_pointer_drag(pane: &Entity<Self>, window: &mut Window) {
        let motion_pane = pane.downgrade();
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
            if phase.capture() {
                let _ = motion_pane.update(cx, |pane, cx| {
                    if pane.pressed_button.is_some() || pane.pressed_link.is_some() {
                        pane.on_mouse_move(event, window, cx);
                    }
                });
            }
        });
        let release_pane = pane.downgrade();
        window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
            if phase.capture() {
                let _ = release_pane.update(cx, |pane, cx| {
                    if pane.pressed_button.is_some() || pane.pressed_link.is_some() {
                        pane.on_mouse_up(event, window, cx);
                    }
                });
            }
        });
    }

    fn on_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.context_menu.is_some() {
            cx.stop_propagation();
            return;
        }
        // Motion with a button this Pane never received pressed belongs to the element that
        // received the press, such as a Pane Caption starting a Pane drag, not to the program.
        if event.pressed_button.is_some()
            && self.pressed_button.is_none()
            && self.pressed_link.is_none()
        {
            return;
        }
        self.pointer_modifiers = input_modifiers(event.modifiers);
        if !self.interactive_input_available() {
            return;
        }
        let dragging = self.pressed_button.is_some();
        let Some(position) = self.surface_position(event.position, dragging) else {
            return;
        };
        let hovered_link = self
            .link_cell_at(position)
            .map(|(cell, target)| HoveredTerminalLink {
                generation: self.screen.generation,
                cell,
                target,
            });
        if self.hovered_link != hovered_link {
            self.hovered_link = hovered_link;
            cx.notify();
        }
        if self.terminal_session.connection_interrupted {
            cx.stop_propagation();
            return;
        }
        if self.pressed_link.is_some() {
            cx.stop_propagation();
            return;
        }
        if self.pressed_button.is_none()
            && pointer_uses_text_cursor(
                self.screen.mouse_tracking,
                self.pointer_modifiers.shift,
                self.pointer_selection_policy(),
            )
        {
            return;
        }
        if let Some(session) = &self.terminal_session.session {
            session.pointer(PointerInput {
                generation: self.screen.generation,
                phase: PointerPhase::Motion,
                button: self.pressed_button,
                position,
                modifiers: self.pointer_modifiers,
                shift_selection: self.pointer_selection_policy(),
            });
        }
        cx.stop_propagation();
    }

    fn on_mouse_up(&mut self, event: &MouseUpEvent, _window: &mut Window, cx: &mut Context<Self>) {
        if self.context_menu.is_some() {
            cx.stop_propagation();
            return;
        }
        self.pointer_modifiers = input_modifiers(event.modifiers);
        let Some(button) = pointer_button(event.button) else {
            return;
        };
        if let Some((generation, pressed)) = self.pressed_link.take() {
            if !self.interactive_input_available() {
                return;
            }
            let current = self
                .surface_position(event.position, false)
                .and_then(|position| self.link_at(position));
            if let Some(url) = activated_link(
                self.terminal_session.local_file_capabilities,
                generation,
                &pressed,
                self.screen.generation,
                current.as_ref(),
                event.modifiers.platform,
            ) {
                cx.open_url(&url);
            }
            cx.stop_propagation();
            return;
        }
        if self.pressed_button != Some(button) {
            return;
        }
        self.pressed_button = None;
        let copy_selection = std::mem::take(&mut self.selection_copy_pending);
        let Some(position) = self.surface_position(event.position, true) else {
            return;
        };

        let input = PointerInput {
            generation: self.screen.generation,
            phase: PointerPhase::Release,
            button: Some(button),
            position,
            modifiers: self.pointer_modifiers,
            shift_selection: self.pointer_selection_policy(),
        };
        let copy = self.terminal_session.session.as_ref().and_then(|session| {
            if copy_selection {
                Some(session.pointer_and_copy_selection(input))
            } else {
                session.pointer(input);
                None
            }
        });
        if let Some(copy) = copy {
            self.publish_selection_copy(copy, None, cx);
        }
        cx.stop_propagation();
    }

    fn on_mouse_up_out(
        &mut self,
        event: &MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.context_menu.is_some() {
            return;
        }
        self.on_mouse_up(event, window, cx);
    }

    fn on_scroll_wheel(
        &mut self,
        event: &ScrollEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.context_menu.is_some() {
            cx.stop_propagation();
            return;
        }
        if !self.reading_available()
            && (!self.interactive_input_available()
                || (self.screen.mouse_tracking
                    && pointer_uses_text_cursor(
                        self.screen.mouse_tracking,
                        event.modifiers.shift,
                        self.pointer_selection_policy(),
                    ))
                || (!self.screen.mouse_tracking
                    && !(self.screen.active_screen
                        == crate::terminal::ActiveScreenSnapshot::Alternate
                        && self.screen.alternate_scroll)))
        {
            return;
        }
        let Some(position) = self.surface_position(event.position, false) else {
            return;
        };
        if self.reading_available() {
            self.reveal_scrollbar(cx);
        }
        if self.terminal_session.connection_interrupted {
            cx.stop_propagation();
            return;
        }
        let cell = self.presented_cell_size();
        let delta = match event.delta {
            ScrollDelta::Pixels(delta) => point(
                f32::from(delta.x) / cell.width,
                f32::from(delta.y) / cell.height,
            ),
            ScrollDelta::Lines(delta) => point(delta.x, delta.y),
        };
        let phase = resolve_wheel_phase(
            event.touch_phase,
            self.lifecycle_dependencies.wheel.current(_window),
        );
        let (horizontal_steps, vertical_steps) =
            self.wheel_accumulator.push(delta.x, delta.y, phase);

        if (horizontal_steps != 0 || vertical_steps != 0)
            && let Some(session) = &self.terminal_session.session
        {
            session.wheel(WheelInput {
                generation: self.screen.generation,
                horizontal_steps,
                vertical_steps,
                phase,
                position,
                modifiers: input_modifiers(event.modifiers),
                shift_selection: self.pointer_selection_policy(),
            });
        }
        cx.stop_propagation();
    }

    fn copy_selection(&mut self, _: &CopySelection, window: &mut Window, cx: &mut Context<Self>) {
        self.copy_selection_with_recovery(None, window, cx);
    }

    fn edit_copy(&mut self, _: &EditCopy, window: &mut Window, cx: &mut Context<Self>) {
        if self.synchronize_terminal_input_focus(window, cx)
            && let Some(session) = self.terminal_session.session.as_ref()
        {
            let result = session.copy_or_forward(input_modifiers(gpui::Modifiers::command()));
            self.publish_selection_copy(result, None, cx);
        }
    }

    /// Publishes the copy that waited for Scrollback rows once it settled, or shows its failure.
    fn publish_settled_copy(&mut self, cx: &mut Context<Self>) {
        match self
            .terminal_session
            .session
            .as_ref()
            .map(|session| session.take_prepared_pointer_copy())
        {
            Some(Ok(Some(copy))) => {
                let recovery = self.deferred_copy_recovery.take();
                self.publish_selection_copy(Ok(Some(copy)), recovery, cx);
            }
            Some(Err(error)) => {
                self.deferred_copy_recovery = None;
                self.publish_selection_copy(Err(error), None, cx);
            }
            Some(Ok(None)) | None => {}
        }
    }

    fn copy_selection_with_recovery(
        &mut self,
        recovery: Option<RecoveryToken>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.terminal_session.session.as_ref() else {
            return;
        };
        let result = session.copy_selection();
        // A copy that waits for rows completes through `SelectionCopyReady`, which clears the
        // failure this retry answers.
        if matches!(result, Ok(None)) {
            self.deferred_copy_recovery = recovery;
        }
        self.publish_selection_copy(result, recovery, cx);
    }

    fn publish_selection_copy(
        &mut self,
        result: Result<Option<SelectionCopy>, SelectionCopyError>,
        recovery: Option<RecoveryToken>,
        cx: &mut Context<Self>,
    ) {
        if let Some(copy) = self.selection_copy_from_result(result, cx) {
            if let Err(error) = self.selection_pasteboard.write(copy, cx) {
                let _ = error;
                self.present_failure(
                    TerminalFailure::platform("write-selection-pasteboard"),
                    true,
                    Some(RecoveryAction::CopySelection),
                );
                cx.notify();
            } else if recovery.is_some_and(|recovery| self.clear_recovery(recovery)) {
                cx.notify();
            }
        }
    }

    fn ordered_selection_copy(&mut self, cx: &mut Context<Self>) -> Option<SelectionCopy> {
        let session = self.terminal_session.session.as_ref()?;
        self.selection_copy_from_result(session.copy_selection(), cx)
    }

    fn selection_copy_from_result(
        &mut self,
        result: Result<Option<SelectionCopy>, SelectionCopyError>,
        cx: &mut Context<Self>,
    ) -> Option<SelectionCopy> {
        match result {
            Ok(Some(copy)) if !copy.plain_text.is_empty() => Some(copy),
            Err(SelectionCopyError::Formatting) => {
                self.present_failure(
                    TerminalFailure::emulator("format-terminal-selection"),
                    true,
                    None,
                );
                cx.notify();
                None
            }
            Err(SelectionCopyError::RowsUnavailable) => {
                self.present_failure(
                    TerminalFailure::presentation("read-selection-scrollback"),
                    true,
                    Some(RecoveryAction::CopySelection),
                );
                cx.notify();
                None
            }
            Ok(None | Some(_)) => None,
        }
    }

    pub(crate) fn native_service_selection(
        &mut self,
        origin: NativeServiceOrigin,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<SelectionCopy> {
        self.sync_terminal_input_focus(window, cx);
        self.native_service_origin_matches(origin)
            .then(|| self.ordered_selection_copy(cx))
            .flatten()
    }

    fn edit_paste(&mut self, _: &EditPaste, window: &mut Window, cx: &mut Context<Self>) {
        if self.focus_handle.is_focused(window) {
            self.paste_clipboard(&PasteClipboard, window, cx);
        }
    }

    fn paste_clipboard(&mut self, _: &PasteClipboard, window: &mut Window, cx: &mut Context<Self>) {
        if !self.interactive_input_available() {
            return;
        }
        let terminal_input_focused = self.synchronize_terminal_input_focus(window, cx);
        let guard = self.paste_request_guard();
        let local = self
            .terminal_session
            .session_factory
            .file_insertion_capabilities();
        let files = self.file_clipboard.clone();
        self.pending_paste_read = Some(cx.spawn(async move |this, cx| {
            let Ok(Some(insertion)) = PastePayload::clipboard(
                || cx.update(|cx| files.read_files(cx)),
                || {
                    let read = cx.update(|cx| cx.read_from_clipboard_async());
                    async move { read.await.ok().flatten().and_then(|item| item.text()) }
                },
                terminal_input_focused,
                local,
            )
            .await
            else {
                return;
            };
            let _ = this.update(cx, |pane, cx| {
                if pane.paste_request_guard_is_current(guard) && !insertion.text().is_empty() {
                    pane.request_paste_text(insertion, cx);
                }
            });
        }));
    }

    pub(crate) fn insert_native_service_text(
        &mut self,
        origin: NativeServiceOrigin,
        text: String,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.sync_terminal_input_focus(window, cx);
        if !self.native_service_origin_matches(origin) || !self.terminal_input_focus {
            return false;
        }
        let Ok(insertion) = PastePayload::service_text(text, true) else {
            return false;
        };
        if insertion.text().is_empty() {
            return false;
        }
        self.request_paste_text(insertion, cx);
        true
    }

    fn insert_dropped_files(
        &mut self,
        paths: &ExternalPaths,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.insert_dropped_file_paths(paths.paths(), window, cx);
    }

    fn insert_dropped_file_paths(
        &mut self,
        paths: &[PathBuf],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.interactive_input_available() {
            return;
        }
        let insertion = match PastePayload::prepare_dropped_files(
            paths,
            self.terminal_session
                .session_factory
                .file_insertion_capabilities(),
        ) {
            Ok(Some(insertion)) => insertion,
            Ok(None) => return,
            Err(message) => {
                self.status = Some(message.to_owned());
                self.status_intent = StatusIntent::Warning;
                cx.notify();
                return;
            }
        };
        self.pending_file_insertion = Some((insertion, self.current_input_generation()));
        window.activate_window();
        self.request_focus(window, cx);
        cx.notify();
    }

    fn flush_pending_file_insertion(&mut self, cx: &mut Context<Self>) {
        if !self.terminal_input_focus || self.terminal_session.session.is_none() {
            return;
        }
        let Some((insertion, generation)) = self.pending_file_insertion.take() else {
            return;
        };
        if generation != self.current_input_generation() {
            return;
        }
        self.request_paste_text(insertion, cx);
    }

    fn native_context_actions(&self) -> NativeContextActions {
        let mut actions = NativeContextActions::from_presence(
            self.terminal_session.local_file_capabilities,
            self.screen.selection_present,
            self.current_hovered_link(),
        );
        actions.copy &= self
            .terminal_session
            .session
            .as_ref()
            .is_some_and(|session| session.selection_copy_ready());
        actions
    }

    fn context_menu_actions(&self, menu: &TerminalContextMenuState) -> NativeContextActions {
        let current = menu.link.as_ref().and_then(|_| self.link_at(menu.position));
        menu.actions(
            self.terminal_session.local_file_capabilities,
            self.screen.generation,
            self.screen.selection_present,
            current.as_ref(),
        )
    }

    fn request_context_menu(
        &mut self,
        request: &spaceterm_ui::ContextMenuOpenRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let modifiers = window.modifiers();
        let pointer_position = self.surface_position(request.position(), false);
        if pointer_position.is_some()
            && !opens_terminal_context_menu(
                PointerButton::Right,
                self.screen.mouse_tracking,
                modifiers.shift,
                self.pointer_selection_policy(),
            )
        {
            return false;
        }
        let Some(position) = self.surface_position(request.position(), true) else {
            return false;
        };

        self.pointer_modifiers = input_modifiers(modifiers);
        self.focus(window, cx);
        self.clear_attention(cx);
        if !self.synchronize_terminal_input_focus(window, cx) {
            return false;
        }

        let link = pointer_position.and_then(|position| self.link_at(position));
        let file_preview_eligible = NativeContextActions::from_presence(
            self.terminal_session.local_file_capabilities,
            false,
            link.as_ref(),
        )
        .file_preview;
        self.context_menu = Some(TerminalContextMenuState {
            generation: self.screen.generation,
            position,
            selection_present: self.screen.selection_present,
            file_preview_eligible,
            link,
        });
        self.sync_terminal_input_focus(window, cx);
        cx.notify();
        true
    }

    fn context_menu_closed(&mut self, cx: &mut Context<Self>) {
        if self.context_menu.take().is_some() {
            cx.notify();
        }
    }

    fn context_menu_available(&self) -> bool {
        self.interactive_input_available()
            && matches!(self.pane_state, PaneTerminalState::Running)
            && self.product_focus.active_workspace
            && self.product_focus.active_tab
            && self.product_focus.focused_pane
            && self.product_focus.blocker.is_none()
            && !self.focus_coordinator.native_dialog_open()
    }

    fn perform_context_menu_command(
        &mut self,
        menu: TerminalContextMenuState,
        command: TerminalContextMenuCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.context_menu = None;
        if !self.interactive_input_available() {
            return;
        }
        let current = menu.link.as_ref().and_then(|_| self.link_at(menu.position));
        let link = revalidated_context_link(
            menu.generation,
            menu.link.as_ref(),
            self.screen.generation,
            current.as_ref(),
        )
        .cloned();
        let actions = menu.actions(
            self.terminal_session.local_file_capabilities,
            self.screen.generation,
            self.screen.selection_present,
            current.as_ref(),
        );
        self.sync_terminal_input_focus(window, cx);

        match command {
            TerminalContextMenuCommand::Paste => self.paste_clipboard(&PasteClipboard, window, cx),
            TerminalContextMenuCommand::Find if self.reading_available() => {
                self.open_find(&OpenTerminalFind, window, cx)
            }
            TerminalContextMenuCommand::Copy if self.reading_available() && actions.copy => {
                if let Some(session) = &self.terminal_session.session {
                    self.publish_selection_copy(
                        session.copy_selection_at(menu.generation),
                        None,
                        cx,
                    );
                }
            }
            TerminalContextMenuCommand::OpenLink if actions.open_link => {
                if let Some(url) = link.and_then(|link| {
                    link.activation_url(self.terminal_session.local_file_capabilities)
                }) {
                    cx.open_url(&url);
                }
            }
            TerminalContextMenuCommand::FilePreview if actions.file_preview => {
                if let Some(link) = link {
                    self.preview_context_link(&link, cx);
                }
            }
            _ => {}
        }
        cx.notify();
    }

    /// Presents the File Preview of a local file that `spaceterm open --preview` named in this
    /// Pane's Terminal Session, which a worker already revalidated. It touches no file here.
    /// `false` when the Pane has no local file authority or presentation failed.
    pub(crate) fn preview_prepared_local_file(
        &mut self,
        prepared: crate::terminal::native_services::PreparedFilePreview,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.terminal_session.local_file_capabilities.are_enabled() {
            return false;
        }
        let presented = self.file_preview.preview_prepared(prepared).is_ok();
        if !presented {
            self.present_file_preview_failure(cx);
        }
        presented
    }

    fn preview_context_link(
        &mut self,
        link: &crate::terminal::HyperlinkTarget,
        cx: &mut Context<Self>,
    ) {
        let Some(target) =
            FilePreviewTarget::from_link(link, self.terminal_session.local_file_capabilities)
        else {
            self.file_preview.dismiss();
            return;
        };
        if self.file_preview.preview(&target).is_err() {
            self.present_file_preview_failure(cx);
        }
    }

    fn present_file_preview_failure(&mut self, cx: &mut Context<Self>) {
        self.present_failure(TerminalFailure::platform("preview-local-file"), true, None);
        cx.notify();
    }

    fn current_hovered_link(&self) -> Option<&crate::terminal::HyperlinkTarget> {
        hovered_link_for_generation(self.hovered_link.as_ref(), self.screen.generation)
            .map(|hovered| &hovered.target)
    }

    pub(crate) fn native_service_status(
        &mut self,
        workspace_id: WorkspaceId,
        tab_id: TabId,
        pane_id: PaneId,
        hierarchy_generation: u64,
        window: &Window,
        cx: &App,
    ) -> NativeServiceStatus {
        self.sync_terminal_input_focus(window, cx);
        let session_available = self.terminal_session.session.is_some();
        let capabilities = NativeServiceCapabilities::new(
            self.reading_available() && session_available && self.native_context_actions().copy,
            session_available && self.terminal_input_focus && self.interactive_input_available(),
        );
        let origin = session_available.then(|| {
            NativeServiceOrigin::new(
                workspace_id,
                tab_id,
                pane_id,
                self.terminal_session.native_service_session_identity,
                self.native_service_focus_epoch.get(),
                hierarchy_generation,
            )
        });
        NativeServiceStatus::new(capabilities, origin)
    }

    fn request_paste_text(&mut self, text: PastePayload, cx: &mut Context<Self>) {
        self.request_paste_text_then(text, None, cx, |_, _, _| {});
    }

    /// [`Self::request_paste_text`], then `then` learns whether the Terminal Session took the
    /// paste. A paste `bound` to a server Terminal Session reaches no other Session, and its
    /// caller asks again after [`PasteTaken::Later`], so that refusal raises no notice.
    fn request_paste_text_then(
        &mut self,
        text: PastePayload,
        bound: Option<[u8; 32]>,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, PasteTaken, &mut Context<Self>) + 'static,
    ) {
        if !self.interactive_input_available() {
            then(self, PasteTaken::Later, cx);
            return;
        }
        let Some(session) = &self.terminal_session.session else {
            then(self, PasteTaken::Later, cx);
            return;
        };
        let guard = self.paste_request_guard();
        let receiver = match bound {
            Some(terminal_session) => session.request_paste_into(text, terminal_session),
            None => session.request_paste(text),
        };
        let window_handle = self.window_handle;
        cx.spawn(async move |this, cx| {
            let outcome = receiver.recv().await;
            let _ = cx.update_window(window_handle, |_, window, cx| {
                this.update(cx, |this, cx| {
                    let taken = PasteTaken::of(&outcome);
                    if !this.paste_request_guard_is_current(guard) {
                        if let Ok(Ok(PasteRequestOutcome::ConfirmationRequired(confirmation))) =
                            outcome
                        {
                            if this.terminal_session.native_service_session_identity
                                == guard.session_identity
                                && let Some(session) = &this.terminal_session.session
                            {
                                let _ =
                                    session.resolve_paste(confirmation.id, PasteDecision::Cancel);
                            }
                            // The confirmation is withdrawn unseen, so the paste was not taken.
                            then(this, PasteTaken::Later, cx);
                            return;
                        }
                        then(this, taken, cx);
                        return;
                    }
                    // A bound paste returns the view to the screen only once it is written or its
                    // confirmation shows, so an attempt that sent nothing leaves the person's view
                    // and Selection alone. Any other paste returned it as it was asked for.
                    let return_view = |this: &Self| {
                        if bound.is_some()
                            && let Some(session) = &this.terminal_session.session
                        {
                            session.return_to_screen();
                        }
                    };
                    match outcome {
                        Ok(Ok(PasteRequestOutcome::Written)) => {
                            return_view(this);
                            this.clear_attention(cx);
                        }
                        Ok(Ok(PasteRequestOutcome::Unconfirmed)) => {}
                        Ok(Ok(PasteRequestOutcome::ConfirmationRequired(confirmation))) => {
                            this.present_paste_confirmation(confirmation, guard, window, cx);
                            return_view(this);
                        }
                        Ok(Ok(PasteRequestOutcome::Rejected(_)))
                            if taken == PasteTaken::Later && bound.is_some() => {}
                        Ok(Ok(PasteRequestOutcome::Rejected(rejection))) => {
                            if let Some(notice) = Self::paste_refusal_notice(rejection) {
                                this.status = Some(notice);
                                this.status_intent = StatusIntent::Warning;
                                cx.notify();
                            }
                        }
                        Ok(Err(_)) | Err(_) => {
                            this.status = Some("Paste failed. Nothing was sent.".to_owned());
                            this.status_intent = StatusIntent::Error;
                            cx.notify();
                        }
                    }
                    then(this, taken, cx);
                })
            });
        })
        .detach();
    }

    /// The notice for a refused paste, or none for an empty one, which looks the same as nothing,
    /// or one bound to a shell that ended.
    fn paste_refusal_notice(
        rejection: crate::terminal::native_services::paste::PasteRejection,
    ) -> Option<String> {
        use crate::terminal::native_services::paste::PasteRejection;
        // A drop for a shell that ended goes with it, as the Pane already shows.
        (!matches!(
            rejection,
            PasteRejection::Empty | PasteRejection::TerminalSessionChanged
        ))
        .then(|| rejection.to_string())
    }

    fn paste_request_guard(&self) -> PasteRequestGuard {
        PasteRequestGuard {
            session_identity: self.terminal_session.native_service_session_identity,
            focus_epoch: self.native_service_focus_epoch.get(),
            hierarchy_generation: self.native_service_hierarchy_generation,
            input_generation: self.current_input_generation(),
        }
    }

    fn sync_paste_unconfirmed(&mut self) {
        if self.interactive_input_available()
            && self
                .terminal_session
                .session
                .as_ref()
                .is_some_and(|session| session.take_paste_unconfirmed())
        {
            self.status =
                Some("Paste not confirmed. Check the shell before pasting again.".to_owned());
            self.status_intent = StatusIntent::Warning;
        }
    }

    /// The Terminal Session runs on after an idle restart refused what the person typed, or
    /// after a lost connection left it unconfirmed. The Pane says so and offers the text to
    /// copy; it sends nothing again, because the text can hold Return.
    fn sync_unsent_input(&mut self) {
        if !self.interactive_input_available() {
            return;
        }
        let change = self
            .terminal_session
            .session
            .as_ref()
            .map(|session| session.take_unsent_input())
            .unwrap_or_default();
        if change.session_left {
            self.drop_unsent();
        }
        if let Some(notice) = change.notice {
            let notice = match self.unsent.take() {
                Some(earlier) => earlier.then(notice),
                None => notice,
            };
            self.status = Some(unsent_status(&notice).to_owned());
            self.status_intent = StatusIntent::Warning;
            // Text typed only at a hidden prompt is never kept, so nothing waits to be copied.
            self.unsent = (!notice.input.text.is_empty()).then_some(notice);
        } else if self.status.is_none()
            && let Some(notice) = &self.unsent
        {
            // Kept text stays offered until the person copies it.
            self.status = Some(unsent_status(notice).to_owned());
            self.status_intent = StatusIntent::Warning;
        }
    }

    /// Forgets kept text, and its status if that shows.
    fn drop_unsent(&mut self) {
        if let Some(notice) = self.unsent.take()
            && self.status.as_deref() == Some(unsent_status(&notice))
        {
            self.status = None;
        }
    }

    /// The text Copy Typed Text copies, while its status shows.
    fn unsent_typed(&self) -> Option<String> {
        self.unsent
            .as_ref()
            .filter(|notice| self.status.as_deref() == Some(unsent_status(notice)))
            .map(|notice| notice.input.text.clone())
    }

    /// Copies the kept text and forgets it. Nothing is sent.
    fn copy_unsent(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = self.unsent_typed() {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
            self.drop_unsent();
            cx.notify();
        }
    }

    fn paste_request_guard_is_current(&self, guard: PasteRequestGuard) -> bool {
        self.terminal_session.session.is_some()
            && self.terminal_input_focus
            && self.terminal_session.native_service_session_identity == guard.session_identity
            && self.native_service_focus_epoch.get() == guard.focus_epoch
            && self.native_service_hierarchy_generation == guard.hierarchy_generation
            && self.current_input_generation() == guard.input_generation
    }

    fn native_service_origin_matches(&self, origin: NativeServiceOrigin) -> bool {
        self.terminal_session.session.is_some()
            && self.terminal_session.native_service_session_identity == origin.session_identity()
            && self.native_service_focus_epoch.get() == origin.focus_epoch()
            && self.native_service_hierarchy_generation == origin.hierarchy_generation()
    }

    fn export_diagnostics(
        &mut self,
        _: &ExportTerminalDiagnostics,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.export_diagnostics_with_recovery(None, window, cx);
    }

    fn report_failure(&self, cx: &mut Context<Self>) {
        if let Some(failure) = self.pane_state.failure() {
            cx.open_url(&report::issue_url(&self.diagnostics, failure));
        }
    }

    fn export_diagnostics_with_recovery(
        &mut self,
        recovery: Option<RecoveryToken>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.focus_coordinator.set_native_dialog_open(true);
        let _ = self.sync_terminal_input_focus(window, cx);
        cx.notify();
        let operation = self.begin_operation(self.screen.generation, recovery);
        self.latest_export_operation = Some(operation.id);
        let directory = std::env::current_dir().unwrap_or_else(|_| std::env::temp_dir());
        let receiver = cx.prompt_for_new_path(&directory, Some("SpaceTerm-diagnostics.txt"));
        let diagnostics = self.diagnostics.clone();
        let counters = std::sync::Arc::clone(&self.lifecycle_dependencies.counters);
        cx.spawn(async move |this, cx| {
            let response = receiver.await;
            let _ = this.update(cx, |this, cx| {
                this.focus_coordinator.set_native_dialog_open(false);
                cx.notify();
            });
            let Ok(Ok(Some(path))) = response else {
                return;
            };
            let exported_path = path.clone();
            let result = cx
                .background_executor()
                .spawn(async move { diagnostics.export(&exported_path, &counters.snapshot()) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.finish_export(operation, result, path, cx);
            });
        })
        .detach();
    }

    fn finish_export(
        &mut self,
        operation: OperationToken,
        result: std::io::Result<()>,
        _path: PathBuf,
        cx: &mut Context<Self>,
    ) {
        if !self.operation_is_current(operation, self.latest_export_operation) {
            return;
        }
        if result.is_ok() {
            if let Some(recovery) = operation.recovery {
                self.clear_recovery(recovery);
            }
            // The Save dialog closing is the feedback for a successful export.
        } else {
            self.present_failure_at(
                TerminalFailure::resource("export-diagnostics-file"),
                true,
                Some(RecoveryAction::ExportDiagnostics),
                operation.generation,
            );
        }
        cx.notify();
    }

    /// Offers a Permission Setup for the ungranted permissions a Permission Request asked for. Only
    /// a Local Pane offers one. Any output can carry a request, so the offer names no program and
    /// starts nothing until the person chooses Set Up.
    fn offer_permission_setup(
        &mut self,
        permissions: &[SystemPermission],
        cx: &mut Context<Self>,
    ) -> bool {
        if !self
            .terminal_session
            .session_factory
            .allows_permission_setup()
        {
            return false;
        }
        let Some(setup) = self.lifecycle_dependencies.permission_setup.clone() else {
            return false;
        };
        let mut added = false;
        for permission in permissions {
            if !self.declined_permissions.contains(permission)
                && !self.requested_permissions.contains(permission)
            {
                self.requested_permissions.push(*permission);
                self.app_control_was_off &= *permission != SystemPermission::Accessibility;
                added = true;
            }
        }
        if !added {
            return false;
        }
        if self._permission_setup.is_none() {
            setup.update(cx, |setup, cx| setup.watch_authorization(cx));
            self._permission_setup = Some(cx.observe(&setup, |pane, _, cx| {
                if pane.refresh_permission_offer(cx) {
                    cx.notify();
                }
            }));
        }
        self.refresh_permission_offer(cx)
    }

    /// Reads which requested permissions the notice offers, and reports whether that changed.
    fn refresh_permission_offer(&mut self, cx: &App) -> bool {
        if self
            .core_permission_grant
            .as_ref()
            .is_some_and(|grant| !grant.owned())
        {
            self.requested_permissions.clear();
            self.core_permission_grant = None;
        }
        let (offer, offered) = self.current_permission_offer(cx);
        if offered == self.permission_request && offer == self.permission_offer {
            return false;
        }
        self.permission_offer = offer;
        self.permission_request = offered;
        true
    }

    fn current_permission_offer(&mut self, cx: &App) -> (PermissionOffer, Vec<SystemPermission>) {
        use super::permission_setup::{
            PermissionSetupFailure as Failure, PermissionSetupStatus as Status,
        };

        let nothing = (PermissionOffer::SetUp, Vec::new());
        if self.requested_permissions.is_empty()
            && self.continued_permissions.is_empty()
            && !self.more_apps_wait
        {
            return nothing;
        }
        let Some(setup) = &self.lifecycle_dependencies.permission_setup else {
            return nothing;
        };
        let setup = setup.read(cx);
        const APP_CONTROL: SystemPermission = SystemPermission::Accessibility;
        if self.requested_permissions.contains(&APP_CONTROL) && setup.guides_with_steps() {
            if setup.app_control_is_off() {
                self.app_control_was_off = true;
            } else if self.app_control_was_off && setup.ungranted(&[APP_CONTROL]).is_empty() {
                self.requested_permissions
                    .retain(|permission| *permission != APP_CONTROL);
            }
        }
        self.more_apps_wait &= !setup.app_control_is_off()
            && setup.accessibility_scope() != Some(AccessibilityScope::AllApps);
        let busy =
            |permission| matches!(setup.status(permission), Status::Running | Status::Removing);
        let mut left = setup.ungranted(&self.continued_permissions);
        // A grant ends an ordinary setup. A switch the person began stays theirs until the old
        // access is really removed.
        self.continued_permissions.retain(|permission| {
            left.contains(permission)
                || matches!(
                    setup.status(*permission),
                    Status::Removing | Status::Failed(Failure::AccessNotRemoved)
                )
        });
        left.retain(|permission| {
            matches!(
                setup.status(*permission),
                Status::Unfinished | Status::Failed(_)
            )
        });
        let mut offered = setup.ungranted(&self.requested_permissions);
        offered.retain(|permission| !busy(*permission));
        let continues = offered.iter().all(|permission| left.contains(permission));
        for permission in left {
            if !offered.contains(&permission) {
                offered.push(permission);
            }
        }
        if offered.is_empty() {
            // App control for chosen apps is granted, yet a program can need more of it.
            let asked = self.more_apps_wait
                || self.requested_permissions.contains(&APP_CONTROL)
                || self.continued_permissions.contains(&APP_CONTROL);
            if asked
                && setup.reaches_chosen_apps()
                && !busy(APP_CONTROL)
                && !busy(SystemPermission::ScreenRecording)
            {
                return (PermissionOffer::MoreApps, vec![APP_CONTROL]);
            }
            return nothing;
        }
        let offer = if continues {
            PermissionOffer::Continue
        } else {
            PermissionOffer::SetUp
        };
        (offer, offered)
    }

    /// Records when the notice began showing its offer at `edge`, and reports whether it accepts
    /// answers. Gaining a permission or moving edge restarts the delay, because the program moves
    /// the cursor that picks the edge and could slide a button under the pointer.
    fn show_permission_request(
        &mut self,
        edge: Option<NoticeEdge>,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(edge) = edge else {
            self.permission_request_showing = None;
            return false;
        };
        match &mut self.permission_request_showing {
            Some(showing)
                if showing.edge == edge
                    && showing.kind == self.permission_offer
                    && self
                        .permission_request
                        .iter()
                        .all(|permission| showing.offer.contains(permission)) =>
            {
                showing.offer.clone_from(&self.permission_request);
            }
            _ => {
                let arming = cx.spawn(async move |pane, cx| {
                    cx.background_executor()
                        .timer(PERMISSION_REQUEST_ARMING_DELAY)
                        .await;
                    let _ = pane.update(cx, |_, cx| cx.notify());
                });
                self.permission_request_showing = Some(PermissionRequestShowing {
                    offer: self.permission_request.clone(),
                    kind: self.permission_offer,
                    edge,
                    since: cx.background_executor().now(),
                    _arming: arming,
                });
            }
        }
        self.permission_request_armed(cx)
    }

    /// Whether the notice has shown its offer long enough to accept an answer.
    fn permission_request_armed(&self, cx: &App) -> bool {
        self.permission_request_showing
            .as_ref()
            .is_some_and(|showing| {
                showing.offer == self.permission_request
                    && showing.kind == self.permission_offer
                    && cx.background_executor().now().duration_since(showing.since)
                        >= PERMISSION_REQUEST_ARMING_DELAY
            })
    }

    /// Whether the notice may act on the person's answer now. Continuing resumes what the person
    /// chose, so it needs no authority from the program.
    fn accepts_permission_answer(&self, cx: &App) -> bool {
        self.permission_request_armed(cx)
            && (self.permission_offer == PermissionOffer::Continue
                || self
                    .core_permission_grant
                    .as_ref()
                    .is_none_or(|grant| grant.owned()))
    }

    fn set_up_requested_permissions(&mut self, cx: &mut Context<Self>) {
        if !self.accepts_permission_answer(cx) {
            return;
        }
        if self.permission_offer == PermissionOffer::MoreApps {
            let answered = std::mem::take(&mut self.permission_request);
            self.more_apps_wait = false;
            self.requested_permissions
                .retain(|permission| !answered.contains(permission));
            self.continued_permissions
                .retain(|permission| !answered.contains(permission));
            if let Some(setup) = self.lifecycle_dependencies.permission_setup.clone() {
                setup.update(cx, |setup, cx| {
                    setup.change(super::permission_setup::SetupTask::AddApp, None, cx);
                });
            }
            cx.notify();
            return;
        }
        let permissions = std::mem::take(&mut self.permission_request);
        self.requested_permissions
            .retain(|permission| !permissions.contains(permission));
        if let Some(setup) = self.lifecycle_dependencies.permission_setup.clone() {
            if setup.read(cx).guides_with_steps() {
                self.continue_later(&permissions);
                self.more_apps_wait |= self
                    .requested_permissions
                    .contains(&SystemPermission::Accessibility)
                    && setup.read(cx).reaches_chosen_apps();
            }
            setup.update(cx, |setup, cx| setup.start(&permissions, cx));
        }
        cx.notify();
    }

    /// Remembers what the person began, so the notice offers it again if they leave it early.
    fn continue_later(&mut self, permissions: &[SystemPermission]) {
        for permission in permissions {
            if !self.continued_permissions.contains(permission) {
                self.continued_permissions.push(*permission);
            }
        }
    }

    /// Asks before App control changes to all apps. The confirmation takes the Pane's focus, which
    /// ends the program's request, so Cancel leaves no notice.
    fn confirm_all_apps(&mut self, window: &Window, cx: &mut Context<Self>) {
        use super::permission_setup::{AppAccess, SwitchDecision, switch_alert};

        if !self.accepts_permission_answer(cx) || self.permission_offer != PermissionOffer::MoreApps
        {
            return;
        }
        self.more_apps_wait = false;
        self.refresh_permission_offer(cx);
        let pane = cx.weak_entity();
        let presented = switch_alert(AppAccess::All).present(window, cx, move |outcome, cx| {
            if !matches!(
                outcome,
                AlertOutcome::Activated {
                    action_id: SwitchDecision::Switch,
                    ..
                }
            ) {
                return;
            }
            let _ = pane.update(cx, |pane, cx| {
                pane.continue_later(&[SystemPermission::Accessibility]);
                if let Some(setup) = pane.lifecycle_dependencies.permission_setup.clone() {
                    setup.update(cx, |setup, cx| {
                        setup.switch_access(AppAccess::All, None, cx)
                    });
                }
                pane.refresh_permission_offer(cx);
                cx.notify();
            });
        });
        if presented.is_err() {
            eprintln!("failed to present the SpaceTerm App control confirmation");
        }
    }

    #[cfg(test)]
    pub(crate) fn set_permission_setup(
        &mut self,
        setup: Entity<super::permission_setup::PermissionSetup>,
    ) {
        self.lifecycle_dependencies.permission_setup = Some(setup);
    }

    #[cfg(test)]
    pub(crate) fn permission_setup(
        &self,
    ) -> Option<Entity<super::permission_setup::PermissionSetup>> {
        self.lifecycle_dependencies.permission_setup.clone()
    }

    fn set_up_permission_request(
        &mut self,
        _: &SetUpPermissionRequest,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.permission_request.is_empty() {
            self.set_up_requested_permissions(cx);
        }
    }

    fn decline_permission_request_action(
        &mut self,
        _: &DeclinePermissionRequest,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.permission_request.is_empty() {
            self.decline_permission_request(cx);
        }
    }

    fn decline_permission_request(&mut self, cx: &mut Context<Self>) {
        if !self.permission_request_armed(cx) {
            return;
        }
        let declined = std::mem::take(&mut self.permission_request);
        self.more_apps_wait &= !declined.contains(&SystemPermission::Accessibility);
        self.requested_permissions
            .retain(|permission| !declined.contains(permission));
        self.continued_permissions
            .retain(|permission| !declined.contains(permission));
        self.declined_permissions.extend(declined);
        cx.notify();
    }

    fn cancel_pending_paste(&mut self) {
        self.paste_confirmation_owner.take();
        if let Some(confirmation) = self.pending_paste.take()
            && let Some(session) = &self.terminal_session.session
        {
            let _ = session.resolve_paste(confirmation.id, PasteDecision::Cancel);
            session.focus(false);
        }
    }

    fn present_paste_confirmation(
        &mut self,
        confirmation: PasteConfirmation,
        guard: PasteRequestGuard,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let title = format!(
            "Paste {} bytes, {} lines?",
            confirmation.byte_len, confirmation.line_count
        );
        let message = if confirmation.risk.control_bytes || confirmation.risk.closing_fence {
            "Pasting this text can change terminal behavior or run commands."
        } else {
            "Pasting multiple lines may execute commands."
        };
        let alert = Alert::new(
            ModalId::new("unsafe-paste-confirmation"),
            title.clone(),
            title,
            message,
            vec![
                ModalAction::new(
                    PasteDecision::Cancel,
                    "Cancel",
                    ModalActionRole::Cancel,
                    "cancel-unsafe-paste",
                ),
                ModalAction::new(
                    PasteDecision::Confirm,
                    "Paste",
                    ModalActionRole::Affirmative,
                    "confirm-unsafe-paste",
                )
                .default_action(true),
            ],
        )
        .intent(AlertIntent::Warning);
        let owner = cx.new(|_| ());
        let pane = cx.weak_entity();
        let window_handle = self.window_handle;
        self.pending_paste = Some(confirmation);
        // The confirmation now shows why another paste waited.
        let waiting = crate::terminal::native_services::paste::PasteRejection::ConfirmationPending;
        if self.status.as_deref() == Some(waiting.to_string().as_str()) {
            self.status = None;
        }
        let result = owner.update(cx, |_, cx| {
            alert.present(window, cx, move |outcome, cx| {
                let decision = match outcome {
                    AlertOutcome::Activated { action_id, .. } => action_id,
                    AlertOutcome::Dismissed { .. } => PasteDecision::Cancel,
                };
                let _ = cx.update_window(window_handle, |_, window, cx| {
                    pane.update(cx, |pane, cx| {
                        if pane.pending_paste == Some(confirmation) {
                            pane.resolve_pending_paste(decision, guard, window, cx);
                        }
                    })
                });
            })
        });
        if let Ok(presentation) = result {
            self.paste_confirmation_owner = Some(PasteConfirmationOwnership {
                _owner: owner,
                presentation,
                focus_entered: false,
            });
            self.apply_terminal_input_focus(false);
        } else {
            self.pending_paste = None;
            if let Some(session) = &self.terminal_session.session {
                let _ = session.resolve_paste(confirmation.id, PasteDecision::Cancel);
            }
            self.status =
                Some("Couldn\u{2019}t open paste confirmation. Nothing was sent.".to_owned());
            self.status_intent = StatusIntent::Error;
        }
        cx.notify();
    }

    fn resolve_pending_paste(
        &mut self,
        mut decision: PasteDecision,
        guard: PasteRequestGuard,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(confirmation) = self.pending_paste.take() else {
            return;
        };
        self.paste_confirmation_owner.take();
        // The Modal owns focus while answering; authority still belongs to the original Pane.
        let activity = self.current_activity(window, cx);
        if self.terminal_session.native_service_session_identity != guard.session_identity {
            cx.notify();
            return;
        }
        if self.native_attention_pane.is_none()
            || self.current_input_generation() != guard.input_generation
            || !self.product_focus.active_workspace
            || !self.product_focus.active_tab
            || !self.product_focus.focused_pane
            || !matches!(
                self.product_focus.blocker,
                None | Some(TerminalFocusBlocker::Modal)
            )
            || self.terminal_session.connection_interrupted
            || !activity.application_active
            || !activity.operating_system_window_key
        {
            decision = PasteDecision::Cancel;
        }
        let Some(session) = &self.terminal_session.session else {
            return;
        };
        let receiver = session.resolve_paste(confirmation.id, decision);
        cx.notify();
        let window_handle = self.window_handle;
        cx.spawn(async move |this, cx| {
            let outcome = receiver.recv().await;
            let _ = cx.update_window(window_handle, |_, window, cx| {
                this.update(cx, |this, cx| {
                    this.sync_terminal_input_focus(window, cx);
                    if this.terminal_session.native_service_session_identity
                        != guard.session_identity
                        || this.current_input_generation() != guard.input_generation
                        || !this.terminal_input_focus
                    {
                        return;
                    }
                    match outcome {
                        Ok(Ok(PasteResolution::Written)) => this.clear_attention(cx),
                        Ok(Ok(PasteResolution::Cancelled | PasteResolution::Unconfirmed)) => {}
                        Ok(Ok(PasteResolution::Stale)) => {
                            this.status =
                                Some("Paste confirmation expired. Nothing was sent.".to_owned());
                            this.status_intent = StatusIntent::Warning;
                            cx.notify();
                        }
                        Ok(Err(_)) | Err(_) => {
                            this.status = Some("Paste failed. Nothing was sent.".to_owned());
                            this.status_intent = StatusIntent::Error;
                            cx.notify();
                        }
                    }
                })
            });
        })
        .detach();
    }

    fn surface_position(
        &self,
        position: gpui::Point<Pixels>,
        allow_outside: bool,
    ) -> Option<SurfacePosition> {
        terminal_surface_position(
            self.grid_bounds?,
            position,
            self.last_geometry?,
            allow_outside,
        )
    }

    fn link_at(&self, position: SurfacePosition) -> Option<crate::terminal::HyperlinkTarget> {
        self.link_cell_at(position).map(|(_, link)| link)
    }

    fn link_cell_at(
        &self,
        position: SurfacePosition,
    ) -> Option<(CellGridPosition, crate::terminal::HyperlinkTarget)> {
        let cell = self
            .last_geometry?
            .cell_at_backing_position(BackingPosition::new(position.x, position.y));
        let link = self
            .screen
            .rows
            .get(usize::from(cell.row))?
            .get(usize::from(cell.col))?
            .hyperlink
            .clone()
            .filter(|link| link.is_available(self.terminal_session.local_file_capabilities))?;
        Some((cell, link.as_ref().clone()))
    }

    fn render_find_bar(&self, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let appearance = super::appearance::shared_chrome(cx);
        // Find takes keyboard and pointer input over the Pane, so it is a Notice.
        let shell = floating_shell(FloatingRole::Notice, cx);
        let floating_colors = &appearance.floating_colors;
        let input = self.find_input.as_ref()?.clone();
        let snapshot = self
            .screen
            .find
            .as_ref()
            .filter(|snapshot| snapshot.generation == self.find_generation);
        let query_too_large = input.read(cx).value().len() > crate::terminal::find::MAX_QUERY_BYTES;
        let result_label = if query_too_large {
            "Query exceeds 4,096 bytes".to_owned()
        } else if input.read(cx).value().is_empty() {
            "Find".to_owned()
        } else {
            snapshot.map_or_else(
                || "Searching…".to_owned(),
                |snapshot| {
                    if snapshot.total_matches == 0 {
                        return "No matches".to_owned();
                    }
                    format!(
                        "{}/{}",
                        snapshot
                            .current_match
                            .map_or_else(|| "–".to_owned(), |index| index.to_string()),
                        snapshot.total_matches
                    )
                },
            )
        };
        let has_results =
            !query_too_large && snapshot.is_some_and(|snapshot| snapshot.total_matches > 0);
        let pane = cx.entity().downgrade();
        let previous_pane = pane.clone();
        let next_pane = pane.clone();
        let close_pane = pane.clone();

        Some(
            shell
                .mount(
                    div()
                        .id("terminal-find-bar")
                        .role(gpui::accesskit::Role::Group)
                        .aria_label("Terminal Find")
                        .chrome_text(appearance.typography.style(TextRole::Body))
                        .debug_selector(|| "terminal-find-bar".to_owned())
                        .absolute()
                        .top(appearance.spacing(8.0))
                        .right(appearance.spacing(8.0))
                        .w(appearance.spacing(360.0))
                        .max_w(relative(0.94))
                        .min_h(appearance.spacing(32.0))
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(appearance.spacing(4.0))
                        // The field and the buttons rest directly on the surface, so the shared
                        // inset places them and gives the field its concentric radius.
                        .p(shell.content_inset())
                        .block_mouse_except_scroll()
                        .key_context(TERMINAL_FIND_KEY_CONTEXT)
                        .tab_group()
                        .on_action(|_: &FocusNextTerminalFindControl, window, cx| {
                            window.focus_next(cx);
                            cx.stop_propagation();
                        })
                        .on_action(|_: &FocusPreviousTerminalFindControl, window, cx| {
                            window.focus_prev(cx);
                            cx.stop_propagation();
                        })
                        .child(TerminalFindField {
                            input,
                            appearance: appearance.clone(),
                            corner_radius: shell.nested_radius(),
                        })
                        .child(
                            div()
                                .id("terminal-find-results")
                                .role(gpui::accesskit::Role::Status)
                                .aria_label("Terminal Find results")
                                .aria_value(SharedString::from(result_label.clone()))
                                .debug_selector(|| "terminal-find-result-label".to_owned())
                                .w(ChromeTypography::round_measurement_up(
                                    appearance.typography.measure(
                                        TextRole::Secondary,
                                        &result_label,
                                        window,
                                    ),
                                    window,
                                ))
                                .max_w_full()
                                .flex_shrink_0()
                                .truncate()
                                .chrome_text(appearance.typography.style(TextRole::Secondary))
                                .text_color(gpui_color(floating_colors.text_muted))
                                .child(result_label),
                        )
                        .child(find_icon_button(
                            "terminal-find-previous",
                            "Find Previous",
                            IconName::ChevronUp,
                            appearance.icons.metrics(IconRole::Control).glyph_size,
                            has_results,
                            move |window, cx| {
                                let _ = previous_pane.update(cx, |pane, cx| {
                                    pane.find_previous(&FindPrevious, window, cx);
                                });
                            },
                        ))
                        .child(find_icon_button(
                            "terminal-find-next",
                            "Find Next",
                            IconName::ChevronDown,
                            appearance.icons.metrics(IconRole::Control).glyph_size,
                            has_results,
                            move |window, cx| {
                                let _ = next_pane.update(cx, |pane, cx| {
                                    pane.find_next(&FindNext, window, cx);
                                });
                            },
                        ))
                        .child(find_icon_button(
                            "terminal-find-close",
                            "Close Find",
                            IconName::X,
                            appearance.icons.metrics(IconRole::Control).glyph_size,
                            true,
                            move |window, cx| {
                                let _ = close_pane.update(cx, |pane, cx| {
                                    pane.close_find(&CloseTerminalFind, window, cx);
                                });
                            },
                        )),
                )
                .into_any_element(),
        )
    }

    /// The upload capsule at the bottom right, while the Pane's uploads show it.
    fn render_upload_capsule(&self, window: &Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        use crate::terminal::pane_upload_view::CapsuleVisibility;
        let uploads = self.uploads.as_ref()?;
        let leaving = match uploads.visibility(Instant::now()) {
            CapsuleVisibility::Visible => false,
            CapsuleVisibility::Leaving { .. } => true,
            CapsuleVisibility::Hidden | CapsuleVisibility::Finished => return None,
        };
        let appearance = super::appearance::shared_chrome(cx);
        let pane_width = self
            .grid_bounds
            .map_or_else(|| window.viewport_size().width, |bounds| bounds.size.width);
        let max_width = pane_width * 0.94 - appearance.spacing(16.0);
        let cancel_pane = cx.entity().downgrade();
        let retry_pane = cx.entity().downgrade();
        Some(
            upload_capsule::UploadCapsule::new(
                uploads.view()?,
                max_width,
                appearance,
                floating_shell(FloatingRole::Notice, cx),
            )
            .leaving(leaving)
            .on_cancel(move |_, cx| {
                let _ = cancel_pane.update(cx, |pane, cx| pane.cancel_uploads(cx));
            })
            .on_try_again(move |_, cx| {
                let _ = retry_pane.update(cx, |pane, cx| pane.retry_uploads(cx));
            })
            .into_any_element(),
        )
    }
}

fn floating_shell(role: FloatingRole, cx: &App) -> FloatingShell {
    spaceterm_ui::floating_surface_theme(cx).shell(role)
}

/// Resolves the field after the Notice enters its host scope during child layout.
#[derive(IntoElement)]
struct TerminalFindField {
    input: Entity<TextInput>,
    appearance: Arc<super::appearance::ChromeAppearance>,
    corner_radius: Pixels,
}

impl gpui::RenderOnce for TerminalFindField {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let appearance = self.appearance;
        let text_style = appearance.typography.style(TextRole::Body);
        let field_height = appearance
            .spacing(24.0)
            .max(text_style.line_height + appearance.spacing(8.0));
        spaceterm_ui::field_frame(
            "terminal-find-field",
            &self.input.read(cx).focus_handle(),
            spaceterm_ui::FieldState::default(),
            self.corner_radius,
            cx,
        )
        .debug_selector(|| "terminal-find-field".to_owned())
        .relative()
        .h(field_height)
        .w(appearance.spacing(120.0))
        .max_w_full()
        .min_w(px(0.0))
        .flex_grow(1.0)
        .flex()
        .items_center()
        .px(appearance.spacing(5.0))
        .chrome_text(text_style)
        .text_color(gpui_color(
            appearance
                .host_colors(spaceterm_ui::ControlHost::Floating)
                .text,
        ))
        .whitespace_nowrap()
        .child(self.input)
    }
}

fn find_icon_button(
    id: &'static str,
    accessibility_name: &'static str,
    icon: IconName,
    icon_size: Pixels,
    enabled: bool,
    on_activate: impl Fn(&mut Window, &mut App) + 'static,
) -> AnyElement {
    IconButton::new(id, accessibility_name, move |foreground| {
        Icon::new(icon, icon_size, foreground).into_any_element()
    })
    .variant(ButtonVariant::Ghost)
    .size(ButtonSize::Small)
    .disabled(!enabled)
    .tab_stop(true)
    .debug_selector(id)
    .tooltip(
        Tooltip::new(
            SharedString::from(format!("{id}-tooltip")),
            accessibility_name,
        )
        .debug_selector(format!("{id}-tooltip")),
    )
    .on_activate(move |_, window, cx| on_activate(window, cx))
    .into_any_element()
}

#[derive(Clone, Copy, PartialEq)]
pub(super) struct PresentedInputGeometry {
    pub(super) session_epoch: u64,
    pub(super) cursor: Option<crate::terminal::CursorPositionSnapshot>,
    pub(super) selection_present: bool,
    pub(super) grid: Bounds<Pixels>,
    pub(super) cell: LogicalCellSize,
}

impl TerminalPane {
    pub(super) fn present_input_geometry(
        &mut self,
        geometry: Option<PresentedInputGeometry>,
        window: &mut Window,
    ) {
        if self.presented_input_geometry != geometry {
            self.presented_input_geometry = geometry;
            if self.focus_handle.is_focused(window) {
                window.invalidate_character_coordinates();
            }
        }
    }
}

impl EventEmitter<TerminalPaneEvent> for TerminalPane {}

impl EntityInputHandler for TerminalPane {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        if self.ime.marked_text().is_some() {
            let (text, adjusted) = self.ime.text_for_utf16_range(range)?;
            *adjusted_range = Some(adjusted);
            return Some(text);
        }
        if range.start < self.accessibility.visible_range().end
            && self.accessibility.line_for_index(range.start).is_none()
        {
            return None;
        }
        let text = self.accessibility.text_for_range(range.clone())?;
        *adjusted_range = Some(range);
        Some(text)
    }

    fn selected_text_range(
        &mut self,
        ignore_disabled_input: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        if !ignore_disabled_input && !self.accepts_input_method_text(window, cx) {
            return None;
        }
        let range = if self.ime.marked_text().is_some() {
            self.ime.selected_range()
        } else {
            self.accessibility
                .selection_range()
                .unwrap_or_else(|| self.accessibility.cursor_range())
        };
        Some(UTF16Selection {
            range,
            reversed: false,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.ime.marked_range()
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.ime.cancel();
        self.invalidate_preedit_layout();
        self.pending_accessibility_notifications
            .insert(AccessibilityNotification::Value);
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        _range: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input_generation = self.input_method_generation.take();
        if input_generation.is_some_and(|generation| generation != self.current_input_generation())
        {
            self.ime.cancel();
            self.invalidate_preedit_layout();
            return;
        }
        if !self.synchronize_terminal_input_focus(window, cx)
            && !self.accepts_input_method_text(window, cx)
        {
            self.ime.cancel();
            self.invalidate_preedit_layout();
            return;
        }
        if !text.is_empty() {
            let submitted = self
                .terminal_session
                .session
                .as_ref()
                .ok_or(crate::terminal::session::InputMethodRefusal::Unavailable)
                .and_then(|session| session.commit_input_method(text));
            match submitted {
                Ok(outcome) => {
                    self.ime.cancel();
                    self.clear_attention(cx);
                    if self.screen.cursor.visible && self.screen.cursor.blinking {
                        self.reset_blink_phase();
                    }
                    // A queued commit belongs to this Terminal Session. A later interruption
                    // is reported, never repaired by replaying committed text.
                    let identity = self.terminal_session.native_service_session_identity;
                    cx.spawn(async move |this, cx| {
                        if outcome.recv().await != Ok(crate::terminal::session::InputMethodOutcome::Written) {
                            let _ = this.update(cx, |this, cx| {
                                if this.terminal_session.native_service_session_identity == identity {
                                    this.status = Some("Input not confirmed. Check the shell before typing it again.".to_owned());
                                    this.status_intent = StatusIntent::Warning;
                                    cx.notify();
                                }
                            });
                        }
                    }).detach();
                }
                Err(refusal) => {
                    // Preserve the entire host string, including a direct emoji-picker commit
                    // with no preceding marked text. No prefix has been queued.
                    self.ime.replace_and_mark(None, text, None);
                    self.status = Some(refusal.to_string());
                    self.status_intent = StatusIntent::Warning;
                }
            }
        } else {
            self.ime.commit(text);
            if let Some(text) = self.ime.take_commit() {
                let translation = self.key_input_adapter.input_method_commit(text);
                self.send_key_translation(translation, cx);
            }
        }
        self.invalidate_preedit_layout();
        self.pending_accessibility_notifications
            .insert(AccessibilityNotification::Value);
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        new_text: &str,
        new_selected_range: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.synchronize_terminal_input_focus(window, cx)
            && !self.accepts_input_method_text(window, cx)
        {
            self.ime.cancel();
            self.invalidate_preedit_layout();
            return;
        }
        if self.ime.marked_text().is_none() {
            self.focus_handle.dispatch_action(
                &spaceterm_ui::InputMethodCompositionStarted,
                window,
                cx,
            );
        }
        self.ime
            .replace_and_mark(range, new_text, new_selected_range);
        self.input_method_generation = Some(self.current_input_generation());
        self.invalidate_preedit_layout();
        self.pending_accessibility_notifications
            .insert(AccessibilityNotification::Value);
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        if let Some(marked_text) = self.ime.marked_text() {
            let position = self.screen.cursor.position?;
            let columns = self.screen.rows.first()?.len();
            let cell = self.presented_cell_size();
            let layout = layout_preedit(
                marked_text,
                usize::from(position.row),
                usize::from(position.column),
                columns,
                range_utf16.end,
            );
            return Some(ime_candidate_bounds(
                element_bounds,
                px(cell.width),
                px(cell.height),
                layout.caret,
            ));
        }
        // Accessibility publication is demand-paced. Its insertion offset remains the native
        // document identity, but only the submitted frame can locate that insertion on screen.
        if range_utf16.is_empty()
            && range_utf16 == self.accessibility.cursor_range()
            && self.accessibility.selection_range().is_none()
            && !self.screen.selection_present
        {
            let presented = self.presented_input_geometry?;
            if presented.session_epoch != self.terminal_session.session_epoch
                || presented.selection_present
            {
                return None;
            }
            let cursor = presented.cursor?;
            return Some(Bounds::new(
                point(
                    presented.grid.origin.x + px(f32::from(cursor.column) * presented.cell.width),
                    presented.grid.origin.y + px(f32::from(cursor.row) * presented.cell.height),
                ),
                size(px(0.0), px(presented.cell.height)),
            ));
        }
        let grid = self.grid_bounds?;
        let cell = self.presented_cell_size();
        let geometry = AccessibilityGeometry::new(
            f32::from(grid.origin.x),
            f32::from(grid.origin.y),
            cell.width,
            cell.height,
        )?;
        let (x, y, width, height) = self.accessibility.bounds_for_range(range_utf16, geometry)?;
        Some(Bounds::new(
            point(px(x), px(y)),
            size(px(width), px(height)),
        ))
    }

    fn character_index_for_point(
        &mut self,
        point: gpui::Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        if self.ime.marked_text().is_some() {
            return Some(self.ime.selected_range().end);
        }
        let grid = self.grid_bounds?;
        let cell = self.presented_cell_size();
        let geometry = AccessibilityGeometry::new(
            f32::from(grid.origin.x),
            f32::from(grid.origin.y),
            cell.width,
            cell.height,
        )?;
        self.accessibility
            .index_for_point(f32::from(point.x), f32::from(point.y), geometry)
    }
}

impl Drop for TerminalPane {
    fn drop(&mut self) {
        self.close();
    }
}

impl Render for TerminalPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.refresh_permission_offer(cx);
        let appearance = super::appearance::shared_chrome(cx);
        let native_activity = self.current_activity(window, cx);
        self.update_application_activity(native_activity, cx);
        let pane = cx.entity().downgrade();
        let (terminal_input_focused, focus_gained) = self
            .sync_terminal_input_focus_with_activity_and_modal(
                window,
                native_activity,
                window_modal_is_open(window, cx),
                cx,
            );
        if focus_gained {
            self.wake_upload_pastes(cx);
        } else {
            self.flush_upload_pastes(cx);
        }
        self.flush_pending_file_insertion(cx);
        self.sync_paste_unconfirmed();
        self.sync_unsent_input();
        let surface_active = terminal_surface_active(self.product_focus, native_activity);
        let native_visibility = self
            .visibility_source
            .as_ref()
            .map(|source| source.current())
            .unwrap_or(WindowVisibility {
                minimized: false,
                occluded: true,
                live_resize: false,
            });
        let surface_visibility = SurfaceVisibility {
            application_active: native_activity.application_active,
            key_window: native_activity.operating_system_window_key,
            minimized: native_visibility.minimized,
            occluded: native_visibility.occluded,
            live_resize: native_visibility.live_resize,
            workspace_visible: self.product_focus.active_workspace,
            pane_visible: self.product_focus.active_tab && self.product_focus.pane_visible,
        };
        let was_presentable = self.render_lifecycle.can_present();
        let lifecycle_effects = self.render_lifecycle.update_visibility(surface_visibility);
        self.sync_session_presentability(was_presentable);
        if !lifecycle_effects.animations_active {
            self.stop_surface_animations();
        }
        self.sync_scrollbar(cx);
        if lifecycle_effects.request_redraw {
            cx.notify();
        }
        self.surface_active = surface_active;
        self.application_active = native_activity.application_active;
        if focus_gained {
            self.clear_attention(cx);
        }
        self.sync_presentation_blink(
            lifecycle_effects.animations_active,
            terminal_input_focused,
            cx,
        );
        if !self.render_lifecycle.can_present() {
            self.evict_presentation_resources(cx);
            return div().size_full().into_any_element();
        }
        let recovery_holds_presentation = self.recovery_holds_presentation();
        let mut display_screen = if recovery_holds_presentation {
            Arc::clone(&self.last_valid_screen)
        } else {
            Arc::clone(&self.screen)
        };
        let fallback_graphics = self
            .graphics_cache
            .read_with(cx, |cache, _| cache.last_presented());
        let recovery = self
            .recovery_retry_requested
            .filter(|recovery| self.pending_recovery == Some(*recovery))
            .filter(|recovery| {
                matches!(
                    recovery.action,
                    RecoveryAction::Presentation | RecoveryAction::RendererResources
                )
            });
        let presentation_generation = self.render_lifecycle.take_frame().or_else(|| {
            recovery.and_then(|_| self.render_lifecycle.retry_frame(display_screen.generation))
        });
        let graphics_attempt_allowed = !recovery_holds_presentation
            && presentation_generation == Some(display_screen.generation);
        let (graphics, graphics_attempt, graphics_attempted) =
            self.graphics_cache.update(cx, |cache, cx| {
                if !graphics_attempt_allowed {
                    return (cache.last_presented(), None, false);
                }
                match cache.sync(
                    display_screen.active_screen,
                    &display_screen.graphics,
                    window,
                    cx,
                ) {
                    Ok(preparation) => (preparation.graphics, Some(preparation.token), true),
                    Err(_) => (cache.last_presented(), None, true),
                }
            });
        if graphics_attempted && graphics_attempt.is_none() {
            if self.present_failure(
                TerminalFailure::resource("prepare-terminal-graphics"),
                true,
                Some(RecoveryAction::RendererResources),
            ) {
                cx.notify();
            }
            display_screen = Arc::clone(&self.last_valid_screen);
        }
        let presentation_operation = graphics_attempt.map(|_| {
            let operation = self.begin_operation(display_screen.generation, recovery);
            self.latest_presentation_operation = Some(operation.id);
            operation
        });
        let displaying_current = Arc::ptr_eq(&display_screen, &self.screen);
        let display_render_cache = if displaying_current {
            self.render_cache.clone()
        } else {
            self.fallback_render_cache.clone()
        };
        let projected_display_screen =
            ScreenSnapshot::projected_for_renderer(&display_screen, &self.appearance.terminal);
        // Screens and appearance set the surface as they arrive. A frame that falls back to an
        // earlier Screen, which only rendering decides, corrects it here.
        if self.surface_background != projected_display_screen.background {
            self.surface_background = projected_display_screen.background;
            cx.emit(TerminalPaneEvent::SurfaceBackgroundChanged);
        }
        let active_hovered_link = displaying_current
            .then(|| {
                active_hovered_link(
                    self.hovered_link.as_ref(),
                    self.screen.generation,
                    self.pointer_modifiers.platform,
                )
                .cloned()
            })
            .flatten();
        let link_preview_text = active_hovered_link
            .as_ref()
            .map(|link| link.target.value.clone());
        #[cfg(feature = "developer-tools")]
        let link_preview_text = link_preview_text.or_else(|| {
            // The Developer Workbench fixture exercises this readout without granting hover or
            // activation authority to its synthetic text.
            (displaying_current && self.product_focus.focused_pane)
                .then(|| super::developer_workbench::link_preview_fixture(cx))
                .flatten()
                .map(str::to_owned)
        });
        let native_context_actions = self.native_context_actions();
        let paste_confirmation = self.pending_paste;
        self.sync_scrollbar(cx);
        let scrollbar = self.scrollbar.clone();
        let pointer_uses_text_cursor = pointer_uses_text_cursor(
            display_screen.mouse_tracking,
            self.pointer_modifiers.shift,
            self.pointer_selection_policy(),
        );
        let preedit = displaying_current.then(|| self.preedit_layout()).flatten();
        let attention_visual = self.attention_visual;
        let find_spans = self
            .find_input
            .as_ref()
            .and_then(|_| display_screen.find.as_ref())
            .filter(|snapshot| snapshot.generation == self.find_generation)
            .map_or_else(|| Arc::from([]), |snapshot| snapshot.visible_spans.clone());
        let find_bar = self.render_find_bar(window, cx);
        let upload_capsule = self.render_upload_capsule(window, cx);
        // Every Pane-local surface below covers terminal cells. A panel that takes input is a
        // Notice; the hovered-link preview only reports, so it is the quieter Readout.
        let notice_shell = floating_shell(FloatingRole::Notice, cx);
        let readout_shell = floating_shell(FloatingRole::Readout, cx);
        let floating_colors = &appearance.floating_colors;
        let floating_control_colors = &appearance.floating_control_colors;
        let status = self.authoritative_status();
        // A Permission Request waits behind a paste confirmation and any Terminal Failure.
        let permission_request = self
            .lifecycle_dependencies
            .permission_setup
            .as_ref()
            .filter(|_| {
                !self.permission_request.is_empty()
                    && paste_confirmation.is_none()
                    && status.is_none()
            })
            .map(|setup| {
                permission_notice(
                    self.permission_offer,
                    &self.permission_request,
                    setup.read(cx),
                )
            });
        // The notice docks on the half of the Pane away from the cursor, so it never hides the
        // line a person types on.
        let permission_request_edge = match self.screen.cursor.position {
            Some(cursor) if usize::from(cursor.row) * 2 >= self.screen.rows.len() => {
                NoticeEdge::Top
            }
            _ => NoticeEdge::Bottom,
        };
        let permission_request_armed = self.show_permission_request(
            permission_request
                .is_some()
                .then_some(permission_request_edge),
            cx,
        );
        // The notice's shortcuts apply only once it accepts answers. Until then the keys reach the
        // program, which is what the person meant them for.
        let mut key_context = gpui::KeyContext::default();
        key_context.add(TERMINAL_KEY_CONTEXT);
        if permission_request_armed {
            key_context.add(TERMINAL_PERMISSION_REQUEST_KEY_CONTEXT);
        }
        // A failed Terminal Session reads as an error notice.
        let status_intent = match self.pane_state {
            PaneTerminalState::Failed { .. } => StatusIntent::Error,
            PaneTerminalState::Exited(_) | PaneTerminalState::Running => self.status_intent,
        };
        let (status_color, status_icon) = (
            status_intent.color(floating_control_colors),
            status_intent.glyph(appearance.capabilities.differentiate_without_color),
        );
        let diagnostics_available =
            self.pane_state.failure().is_some() && self.diagnostics.record_count() > 0;
        let recovery_available = self.pending_recovery.is_some();
        let unsent_typed = self.unsent_typed();
        let copy_pane = cx.entity().downgrade();
        let last_valid_frame_preserved = self.pane_state.last_valid_frame().is_some();
        let export_pane = cx.entity().downgrade();
        let report_pane = cx.entity().downgrade();
        let retry_pane = cx.entity().downgrade();
        let native_context_selector = format!(
            "terminal-native-context-copy-{}-open-{}-file-preview-{}-failure-{}-last-frame-{}",
            native_context_actions.copy,
            native_context_actions.open_link,
            native_context_actions.file_preview,
            diagnostics_available,
            last_valid_frame_preserved,
        );
        let grid_size = self.last_geometry.map_or_else(
            || {
                CellGridSize::new(
                    display_screen.rows.first().map_or(MIN_COLS, |row| {
                        u16::try_from(row.len()).unwrap_or(u16::MAX).max(MIN_COLS)
                    }),
                    u16::try_from(display_screen.rows.len())
                        .unwrap_or(u16::MAX)
                        .max(MIN_ROWS),
                )
            },
            TerminalGeometry::grid,
        );
        let terminal_grid = self.grid_presentation.render(
            &display_screen,
            display_render_cache,
            TerminalGridConfiguration {
                input_session_epoch: if displaying_current {
                    self.screen_session_epoch
                } else {
                    self.last_valid_screen_session_epoch
                },
                terminal_input_focused,
                terminal_fonts: self.terminal_fonts.clone(),
                terminal_appearance: Arc::clone(&self.appearance.terminal),
                font_family: self.font_family.clone(),
                font_size: px(self.font_size),
                line_height: px(self.line_height),
                cell_width: self.cell_width,
                grid_size,
                padding: {
                    let frame = super::workspace_frame::WorkspaceFrame::for_appearance(
                        super::appearance::chrome(cx),
                        cx,
                    );
                    TERMINAL_PADDING.within_pane(frame)
                },
                preedit,
                focus_handle: self.focus_handle.clone(),
                input: cx.entity(),
                blink_phase_visible: self.blink_phase_visible,
                scale_factor: window.scale_factor(),
                find_spans,
                graphics,
                presentation_operation,
                graphics_attempt,
                graphics_cache: self.graphics_cache.clone(),
                active_hyperlink: active_hovered_link
                    .as_ref()
                    .map(|hovered| (hovered.target.identity, hovered.cell)),
                counters: Arc::clone(&self.lifecycle_dependencies.counters),
                fallback: (presentation_operation.is_some()
                    && !Arc::ptr_eq(&display_screen, &self.last_valid_screen))
                .then(|| {
                    (
                        Arc::clone(&self.last_valid_screen),
                        self.last_valid_screen_session_epoch,
                        self.fallback_render_cache.clone(),
                        fallback_graphics,
                    )
                }),
            },
            cx,
        );
        let context_menu_target = self.context_menu.clone();
        let context_menu_actions = context_menu_target
            .as_ref()
            .map_or(native_context_actions, |menu| {
                self.context_menu_actions(menu)
            });
        let context_menu_available = self.context_menu_available();
        let context_menu_entries = terminal_context_menu_entries(
            context_menu_actions,
            self.interactive_input_available(),
            self.reading_available(),
            crate::desktop_profile::DesktopPresentation::get(cx),
        );
        let context_open_pane = pane.clone();
        let context_activation_pane = pane.clone();
        let context_activation_target = context_menu_target.clone();
        let context_lifecycle_pane = pane.clone();
        let context_target_size = self
            .grid_bounds
            .map_or(size(px(1.0), px(1.0)), |bounds| bounds.size);
        let context_menu = ContextMenu::new(
            "terminal-context-menu",
            "Context actions",
            div()
                .w(context_target_size.width)
                .h(context_target_size.height),
            context_menu_entries,
        )
        .target(ContextMenuTarget::new(
            gpui::accesskit::Role::Group,
            "Context actions",
        ))
        .size(MenuSize::Wide)
        .preserve_trigger_cursor()
        .disabled(!context_menu_available)
        .debug_selector("terminal-context-menu")
        .on_open_request(move |request, window, cx| {
            context_open_pane
                .update(cx, |pane, cx| {
                    pane.request_context_menu(request, window, cx)
                })
                .unwrap_or(false)
        })
        .on_activate(move |activation, window, cx| {
            let Some(target) = context_activation_target.clone() else {
                return;
            };
            let command = *activation.action();
            let _ = context_activation_pane.update(cx, |pane, cx| {
                pane.perform_context_menu_command(target, command, window, cx);
            });
        })
        .on_lifecycle(move |event, cx| {
            if matches!(event, MenuLifecycleEvent::Closed(_)) {
                let _ = context_lifecycle_pane.update(cx, |pane, cx| {
                    pane.context_menu_closed(cx);
                });
            }
        });

        let terminal_text = div()
            .on_children_prepainted(move |children, window, cx| {
                let Some(bounds) = children.first().copied() else {
                    return;
                };
                let _ = pane.update(cx, |pane, cx| {
                    pane.update_grid_bounds(TERMINAL_PADDING.grid_bounds(bounds), cx);
                    pane.sync_native_accessibility(window, terminal_input_focused);
                });
            })
            .id("terminal-text")
            .size_full()
            .child(terminal_grid);
        let pane_root = div()
            .debug_selector(move || native_context_selector.clone())
            .id("terminal-pane")
            .debug_selector(|| "terminal-pane".to_owned())
            .font(appearance.typography.style(TextRole::Body).font.clone())
            .relative()
            .size_full()
            .overflow_hidden()
            .when(pointer_uses_text_cursor, |root| root.cursor_text())
            .when(!pointer_uses_text_cursor, |root| root.cursor_default())
            .when(active_hovered_link.is_some(), |root| root.cursor_pointer())
            .key_context(key_context)
            .track_focus(&self.focus_handle);
        // A Pane registers no handler for an operation its Terminal Session lacks, so menus and
        // shortcuts present that operation as unavailable.
        self.accessibility_element
            .decorate(pane_root)
            .on_action(cx.listener(Self::set_up_permission_request))
            .on_action(cx.listener(Self::decline_permission_request_action))
            .when(
                self.terminal_session
                    .session_factory
                    .file_insertion_capabilities()
                    == TerminalLocalFileCapabilities::Enabled
                    && self.interactive_input_available(),
                |root| root.on_drop(cx.listener(Self::insert_dropped_files)),
            )
            // A Pane on another Machine takes no local path. It uploads the drop instead, when
            // that Machine's SpaceTerm Core takes Transfers.
            .when(
                self.terminal_session.session_factory.accepts_uploads()
                    && self.interactive_input_available(),
                |root| root.on_drop(cx.listener(Self::upload_dropped_files)),
            )
            // The owning server clears its Terminal Session for the client whose input it takes.
            .when(self.interactive_input_available(), |root| {
                root.on_action(cx.listener(Self::clear_screen_and_scrollback))
            })
            .when(self.reading_available(), |root| {
                root.on_action(cx.listener(Self::copy_selection))
                    .on_action(cx.listener(Self::edit_copy))
                    .on_action(cx.listener(Self::scroll_page_up))
                    .on_action(cx.listener(Self::scroll_page_down))
                    .on_action(cx.listener(Self::scroll_to_top))
                    .on_action(cx.listener(Self::scroll_to_bottom))
                    .on_action(cx.listener(Self::open_find))
                    .on_action(cx.listener(Self::find_next))
                    .on_action(cx.listener(Self::find_previous))
                    .on_action(cx.listener(Self::close_find))
            })
            .when(self.interactive_input_available(), |root| {
                root.on_action(cx.listener(Self::paste_clipboard))
                    .on_action(cx.listener(Self::edit_paste))
            })
            .on_action(cx.listener(Self::show_character_palette))
            .on_action(cx.listener(Self::export_diagnostics))
            .on_action(cx.listener(Self::increase_font_size))
            .on_action(cx.listener(Self::decrease_font_size))
            .on_action(cx.listener(Self::reset_font_size))
            .on_key_down(cx.listener(Self::on_key_down))
            .on_key_up(cx.listener(Self::on_key_up))
            .on_modifiers_changed(cx.listener(Self::on_modifiers_changed))
            .on_any_mouse_down(cx.listener(Self::on_mouse_down))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_scroll(cx.listener(Self::on_scroll_wheel))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up(MouseButton::Middle, cx.listener(Self::on_mouse_up))
            .on_mouse_up(MouseButton::Right, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up_out))
            .on_mouse_up_out(MouseButton::Middle, cx.listener(Self::on_mouse_up_out))
            .on_mouse_up_out(MouseButton::Right, cx.listener(Self::on_mouse_up_out))
            // The context target lies under the Pane's other contents, so assistive point queries
            // and pointers reach the terminal text and controls above it first.
            .child(
                div()
                    .absolute()
                    .left(px(TERMINAL_SIDE_INSET))
                    .right(px(TERMINAL_SIDE_INSET))
                    .top_0()
                    .bottom_0()
                    .child(context_menu),
            )
            .child(terminal_text)
            .child(scrollbar)
            .when_some(find_bar, |root, find_bar| root.child(find_bar))
            // A Terminal Failure or a paste confirmation speaks for the Pane first. An exited Pane
            // is closing, so it shows no capsule.
            .when_some(
                upload_capsule.filter(|_| {
                    paste_confirmation.is_none()
                        && status.is_none()
                        && !matches!(self.pane_state, PaneTerminalState::Exited(_))
                }),
                |root, capsule| root.child(capsule),
            )
            .when(self.upload_finished_announcement.is_some(), |root| {
                root.child(upload_capsule::FinishedAnnouncement)
            })
            .when(attention_visual, |root| {
                root.child(
                    div()
                        .debug_selector(|| "terminal-visual-bell".to_owned())
                        .absolute()
                        .inset_0()
                        .border_2()
                        .border_color(gpui_color(
                            projected_display_screen.configured_colors.visual_bell,
                        )),
                )
            })
            .when_some(
                link_preview_text.filter(|_| {
                    paste_confirmation.is_none() && status.is_none() && permission_request.is_none()
                }),
                |root, text| {
                    root.child(
                        readout_shell.mount(
                            div()
                                .debug_selector(|| "terminal-link-preview".to_owned())
                                .absolute()
                                .left(appearance.spacing(8.0))
                                .bottom(appearance.spacing(8.0))
                                .max_w(appearance.spacing(520.0))
                                .px(appearance.spacing(6.0))
                                .py(appearance.spacing(3.0))
                                .text_color(gpui_color(floating_colors.preview_foreground))
                                .chrome_text(appearance.typography.style(TextRole::Body))
                                .child(div().truncate().child(text)),
                        ),
                    )
                },
            )
            .when_some(permission_request, |root, notice| {
                root.child(render_permission_request(
                    notice,
                    permission_request_edge,
                    permission_request_armed,
                    cx.entity().downgrade(),
                    appearance.clone(),
                    notice_shell,
                ))
            })
            .when_some(
                status.filter(|_| paste_confirmation.is_none()),
                |root, status| {
                    // A definite width keeps GPUI's wrapped text measurement out of the
                    // intrinsic flex pass, which can retain a zero-width line layout.
                    let status_icon_size = appearance.icons.metrics(IconRole::Status).glyph_size;
                    let message_width = ChromeTypography::round_measurement_up(
                        appearance
                            .typography
                            .measure(TextRole::Body, &status, window),
                        window,
                    ) + status_icon_size
                        + appearance.spacing(8.0);
                    let action_width = if diagnostics_available {
                        appearance
                            .typography
                            .measure(TextRole::Body, "Export Diagnostics", window)
                            .max(appearance.typography.measure(
                                TextRole::Body,
                                "Report on GitHub",
                                window,
                            ))
                    } else if recovery_available {
                        appearance
                            .typography
                            .measure(TextRole::Body, "Try Again", window)
                    } else if unsent_typed.is_some() {
                        appearance.typography.measure(
                            TextRole::Body,
                            crate::updates::copy::pane::COPY_TYPED_TEXT,
                            window,
                        )
                    } else {
                        px(0.0)
                    };
                    let action_width = ChromeTypography::round_measurement_up(action_width, window);
                    let width = message_width.max(action_width)
                        + appearance.spacing(20.0)
                        + notice_shell.hairline() * 4.0;
                    let status_element = notice_shell.mount(
                        div()
                            .id("terminal-status")
                            .role(gpui::accesskit::Role::Status)
                            .aria_label("Terminal status")
                            .aria_description(status.clone())
                            .aria_value(status_intent.label())
                            .debug_selector(|| "terminal-status".to_owned())
                            .absolute()
                            .right(px(TERMINAL_SIDE_INSET))
                            .bottom_0()
                            .w(width)
                            .max_w(relative(0.94))
                            .text_color(gpui_color(floating_colors.text))
                            .chrome_text(appearance.typography.style(TextRole::Body))
                            .flex()
                            .flex_row()
                            .child(
                                div()
                                    .debug_selector(|| "terminal-status-intent".to_owned())
                                    .w(notice_shell.hairline() * 2.0)
                                    .flex_shrink_0()
                                    .bg(gpui_color(status_color)),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .flex_1()
                                    .px(appearance.spacing(10.0))
                                    .py(appearance.spacing(6.0))
                                    .flex()
                                    .flex_col()
                                    .gap(appearance.spacing(6.0))
                                    .child(
                                        div()
                                            .w_full()
                                            .flex()
                                            .items_start()
                                            .gap(appearance.spacing(8.0))
                                            .child(
                                                div()
                                                    .debug_selector(move || {
                                                        format!(
                                                            "terminal-status-glyph-{status_icon:?}"
                                                        )
                                                    })
                                                    .flex_none()
                                                    .child(Icon::new(
                                                        status_icon,
                                                        status_icon_size,
                                                        gpui_color(status_color),
                                                    )),
                                            )
                                            .child(
                                                div()
                                                    .debug_selector(|| {
                                                        "terminal-status-message".to_owned()
                                                    })
                                                    .min_w_0()
                                                    .flex_1()
                                                    .whitespace_normal()
                                                    .child(status),
                                            ),
                                    )
                                    .when(recovery_available, |status| {
                                        status.child(
                                            Button::new("retry-terminal-recovery", "Try Again")
                                                .variant(ButtonVariant::Link)
                                                .size(ButtonSize::Compact)
                                                .debug_selector("retry-terminal-recovery")
                                                .on_activate(move |_, window, cx| {
                                                    let _ = retry_pane.update(cx, |pane, cx| {
                                                        pane.retry_recovery(window, cx);
                                                    });
                                                }),
                                        )
                                    })
                                    .when(unsent_typed.is_some(), |status| {
                                        use crate::updates::copy::pane;
                                        status.child(
                                            Button::new("copy-typed-text", pane::COPY_TYPED_TEXT)
                                                .variant(ButtonVariant::Link)
                                                .size(ButtonSize::Compact)
                                                .accessibility_description(
                                                    pane::COPY_TYPED_TEXT_DESCRIPTION,
                                                )
                                                .debug_selector("copy-typed-text")
                                                .on_activate(move |_, _, cx| {
                                                    let _ = copy_pane.update(cx, |pane, cx| {
                                                        pane.copy_unsent(cx);
                                                    });
                                                }),
                                        )
                                    })
                                    .when(diagnostics_available, |status| {
                                        status
                                            .child(
                                                Button::new(
                                                    "report-terminal-failure",
                                                    "Report on GitHub",
                                                )
                                                .variant(ButtonVariant::Link)
                                                .size(ButtonSize::Compact)
                                                .debug_selector("report-terminal-failure")
                                                .tooltip(Tooltip::new(
                                                    "report-terminal-failure-tooltip",
                                                    "Open a GitHub issue draft",
                                                ))
                                                .on_activate(move |_, _, cx| {
                                                    let _ = report_pane.update(cx, |pane, cx| {
                                                        pane.report_failure(cx)
                                                    });
                                                }),
                                            )
                                            .child(
                                                Button::new(
                                                    "export-terminal-diagnostics",
                                                    "Export Diagnostics",
                                                )
                                                .variant(ButtonVariant::Link)
                                                .size(ButtonSize::Compact)
                                                .debug_selector("export-terminal-diagnostics")
                                                .on_activate(move |_, window, cx| {
                                                    let _ = export_pane.update(cx, |pane, cx| {
                                                        pane.export_diagnostics(
                                                            &ExportTerminalDiagnostics,
                                                            window,
                                                            cx,
                                                        );
                                                    });
                                                }),
                                            )
                                    }),
                            ),
                    );
                    root.child(status_element)
                },
            )
            .into_any_element()
    }
}

/// The status that says what became of kept input.
fn unsent_status(notice: &crate::terminal::core_session::unsent::UnsentNotice) -> &'static str {
    use crate::terminal::core_session::unsent::{Delivery, Interruption};
    crate::updates::copy::pane::reattached_input(
        notice.interruption == Interruption::Restart,
        notice.input.delivery == Delivery::NotSent,
    )
}

/// The offer a Permission Request notice shows, where, and since when.
struct PermissionRequestShowing {
    offer: Vec<SystemPermission>,
    kind: PermissionOffer,
    edge: NoticeEdge,
    since: Instant,
    /// Renders the notice again once it accepts answers.
    _arming: Task<()>,
}

/// What a Permission Request notice offers.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum PermissionOffer {
    /// Setting up permissions a program asked for.
    #[default]
    SetUp,
    /// Resuming a setup the person left early, from macOS 27.3.
    Continue,
    /// Reaching more than the apps the person chose, from macOS 27.3.
    MoreApps,
}

/// A Permission Request notice's words.
struct PermissionNotice {
    title: Option<SharedString>,
    message: String,
    /// The answer that opens the Permission Setup.
    answer: &'static str,
    /// Whether the notice also offers all apps.
    offers_all_apps: bool,
}

fn permission_notice(
    offer: PermissionOffer,
    permissions: &[SystemPermission],
    setup: &super::permission_setup::PermissionSetup,
) -> PermissionNotice {
    let copies = permissions
        .iter()
        .map(|permission| setup.copy(*permission))
        .collect::<Vec<_>>();
    let names = copies
        .iter()
        .map(|copy| copy.name)
        .collect::<Vec<_>>()
        .join(" and ");
    if !setup.guides_with_steps() {
        let purposes = copies
            .iter()
            .map(|copy| copy.purpose)
            .collect::<Vec<_>>()
            .join(" and ");
        let application =
            crate::application_identity::ApplicationIdentity::current().display_name();
        return PermissionNotice {
            title: None,
            message: format!(
                "A program requested {names} access. Allowing it lets programs in \
                 {application} {purposes}."
            ),
            answer: "Set Up\u{2026}",
            offers_all_apps: false,
        };
    }
    let several = permissions.len() > 1;
    let (title, message, answer) = match offer {
        PermissionOffer::SetUp => {
            let wants = permissions
                .iter()
                .map(|permission| match permission {
                    SystemPermission::ScreenRecording => "record your screen",
                    SystemPermission::Accessibility => "control other apps",
                })
                .collect::<Vec<_>>()
                .join(" and ");
            let holder = setup.holder_name();
            let steps = if several {
                " There are two permissions, and you can stop after either one."
            } else {
                ""
            };
            (
                format!("A program wants to {wants}"),
                format!(
                    "macOS gives this access to {holder}, so every program in your terminals on \
                     this Mac shares it.{steps}"
                ),
                "Set Up\u{2026}",
            )
        }
        // Switching App control turned off the apps the person had allowed.
        PermissionOffer::Continue if permissions.contains(&SystemPermission::Accessibility) => (
            "Setup isn\u{2019}t finished".to_owned(),
            format!("{names} {} off.", if several { "are" } else { "is" }),
            "Continue Setup\u{2026}",
        ),
        PermissionOffer::Continue => (
            "Setup isn\u{2019}t finished".to_owned(),
            format!("{names} is still off. Anything you already allowed stays on."),
            "Continue Setup\u{2026}",
        ),
        PermissionOffer::MoreApps => (
            "App control is on for the apps you chose".to_owned(),
            "A program asked for more, but didn\u{2019}t say what. If it couldn\u{2019}t reach \
             another app, add that app. If its typing or clicks didn\u{2019}t arrive, it needs \
             all apps."
                .to_owned(),
            "Add an App\u{2026}",
        ),
    };
    PermissionNotice {
        title: Some(title.into()),
        message,
        answer,
        offers_all_apps: offer == PermissionOffer::MoreApps && setup.can_replace_access(),
    }
}

/// The Pane edge a notice docks on.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum NoticeEdge {
    Top,
    Bottom,
}

/// Presents a Permission Request on the shared Notice surface. It never takes keyboard focus, and
/// its answers stay off until `armed`, so a program cannot redirect a click or keystroke by timing
/// a request.
fn render_permission_request(
    notice: PermissionNotice,
    edge: NoticeEdge,
    armed: bool,
    pane: gpui::WeakEntity<TerminalPane>,
    appearance: Arc<super::appearance::ChromeAppearance>,
    shell: FloatingShell,
) -> impl IntoElement {
    let floating_colors = &appearance.floating_colors;
    let decline_pane = pane.clone();
    let all_apps_pane = pane.clone();
    let PermissionNotice {
        title,
        message,
        answer,
        offers_all_apps,
    } = notice;
    let description = match &title {
        Some(title) => format!("{title}. {message}"),
        None => message.clone(),
    };

    shell.mount(
        div()
            .id("permission-request")
            .role(gpui::accesskit::Role::Group)
            .aria_label("Permission Request")
            .aria_description(SharedString::from(description))
            .debug_selector(|| "permission-request".to_owned())
            .chrome_text(appearance.typography.style(TextRole::Body))
            .absolute()
            .left(appearance.spacing(16.0))
            .right(appearance.spacing(16.0))
            .map(|notice| match edge {
                NoticeEdge::Top => notice.top(appearance.spacing(16.0)),
                NoticeEdge::Bottom => notice.bottom(appearance.spacing(16.0)),
            })
            .flex()
            .flex_col()
            .items_start()
            .gap(appearance.spacing(10.0))
            .px(appearance.spacing(12.0))
            .py(appearance.spacing(10.0))
            .text_color(gpui_color(floating_colors.text))
            .occlude()
            .child(
                div()
                    .debug_selector(|| "permission-request-message".to_owned())
                    .w_full()
                    .whitespace_normal()
                    .children(title.map(|title| {
                        div()
                            .chrome_text(appearance.typography.style(TextRole::BodyEmphasis))
                            .child(title)
                    }))
                    .child(message),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_wrap()
                    .justify_end()
                    .gap(appearance.spacing(8.0))
                    .child(
                        Button::new("permission-request-not-now", "Not Now")
                            .variant(ButtonVariant::Secondary)
                            .size(ButtonSize::Small)
                            .role(ButtonRole::Cancel)
                            .disabled(!armed)
                            .debug_selector("permission-request-not-now")
                            .on_activate(move |_, _, cx| {
                                let _ = decline_pane
                                    .update(cx, |pane, cx| pane.decline_permission_request(cx));
                            }),
                    )
                    .children(offers_all_apps.then(|| {
                        Button::new("permission-request-all-apps", "Use All Apps\u{2026}")
                            .variant(ButtonVariant::Secondary)
                            .size(ButtonSize::Small)
                            .disabled(!armed)
                            .debug_selector("permission-request-all-apps")
                            .on_activate(move |_, window, cx| {
                                let _ = all_apps_pane
                                    .update(cx, |pane, cx| pane.confirm_all_apps(window, cx));
                            })
                    }))
                    .child(
                        Button::new("permission-request-set-up", answer)
                            .variant(ButtonVariant::Primary)
                            .size(ButtonSize::Small)
                            .disabled(!armed)
                            .debug_selector("permission-request-set-up")
                            .on_activate(move |_, _, cx| {
                                let _ = pane
                                    .update(cx, |pane, cx| pane.set_up_requested_permissions(cx));
                            }),
                    ),
            ),
    )
}

fn measure_prepared_cell_width(
    window: &mut Window,
    prepared_font: &gpui::Font,
    font_size: f32,
) -> Pixels {
    let run = TextRun {
        len: 1,
        font: prepared_font.clone(),
        color: gpui::black(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    window
        .text_system()
        .shape_line("M".into(), px(font_size), &[run], None)
        .width
}

fn terminal_geometry(
    bounds: Bounds<Pixels>,
    cell_width: Pixels,
    line_height: f32,
    backing_scale: BackingScale,
) -> TerminalGeometry {
    let width = f32::from(bounds.size.width).max(f32::from(cell_width));
    let height = f32::from(bounds.size.height).max(line_height);

    TerminalGeometry::from_viewport(
        LogicalSize::new(width, height),
        LogicalCellSize::new(f32::from(cell_width), line_height),
        backing_scale,
        CellGridSize::new(MIN_COLS, MIN_ROWS),
    )
}

fn ime_candidate_bounds(
    element_bounds: Bounds<Pixels>,
    cell_width: Pixels,
    line_height: Pixels,
    caret: PreeditPosition,
) -> Bounds<Pixels> {
    let grid_left = element_bounds.left();
    Bounds::new(
        point(
            grid_left + cell_width * caret.column as f32,
            element_bounds.top() + line_height * caret.row as f32,
        ),
        size(cell_width, line_height),
    )
}

/// One run of a Terminal Session on a SpaceTerm Server: the server boot and the Session it
/// started. The server orders published metadata revisions only within one run.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct CoreSessionRun {
    pub(crate) boot: spaceterm_core::hierarchy::Id,
    pub(crate) session: spaceterm_core::hierarchy::Id,
}

/// The identity one Pane caption presents: where its Terminal Session runs, where it is, what it
/// runs, and how far along it reports being. The Pane Caption and the Tab item both read these
/// sanitized facts.
pub(crate) struct PaneCaptionFacts {
    pub(crate) origin: PaneOrigin,
    pub(crate) directory: SharedString,
    pub(crate) label: SharedString,
    /// The shell the Terminal Session runs, or empty until it says.
    pub(crate) shell: SharedString,
    /// The glyph the program reported for itself, replacing the Terminal Session's own.
    pub(crate) glyph: Option<SharedString>,
    pub(crate) running: bool,
    pub(crate) progress: super::terminal_status::TerminalProgress,
}

/// The account and machine one Pane runs on. `remote` is the Local or Remote classification, never
/// inferred from the spelling of `host`.
#[derive(Clone, Default, Eq, PartialEq)]
pub(crate) struct PaneOrigin {
    pub(crate) user: SharedString,
    pub(crate) host: SharedString,
    pub(crate) remote: bool,
}

impl PaneOrigin {
    /// The origin of a Pane that has published nothing yet, from the account its Machine's
    /// other Panes published. `remote` is another computer's Machine as its desktop names it,
    /// which names the host only when the Machine published none, as it does for a Pane's own
    /// Terminal Metadata.
    pub(crate) fn of_machine(user: Option<&str>, host: Option<&str>, remote: Option<&str>) -> Self {
        use crate::terminal::metadata::sanitize_title;
        Self {
            user: sanitize_title(user.unwrap_or_default()).into(),
            host: sanitize_title(short_hostname(host.or(remote).unwrap_or_default())).into(),
            remote: remote.is_some(),
        }
    }

    fn from_context(context: &crate::terminal::metadata::TerminalMetadataContext) -> Self {
        use crate::terminal::metadata::{TerminalOrigin, sanitize_title};

        match context.origin() {
            TerminalOrigin::Local { user, host } => Self {
                user: sanitize_title(user.unwrap_or_default()).into(),
                host: sanitize_title(short_hostname(host.unwrap_or_default())).into(),
                remote: false,
            },
            TerminalOrigin::Remote { user, host } => Self {
                user: sanitize_title(user.unwrap_or_default()).into(),
                host: sanitize_title(short_hostname(host)).into(),
                remote: true,
            },
        }
    }
}

/// Drops the multicast DNS suffix a host may append to a machine name.
fn short_hostname(host: &str) -> &str {
    host.strip_suffix(".local")
        .filter(|short| !short.is_empty())
        .unwrap_or(host)
}

use spaceterm_core::labels::compact_home_directory;

/// How a caption writes directory `path` of a Machine whose home is `home`: without the control
/// and invisible characters Terminal Metadata never carries, with the home abbreviated, and with
/// its own folder's name whole. A parent path too long to present keeps its leading folders and
/// marks where the rest was left out, so a long path never shows another folder's name as its
/// own. The text is for presentation only.
pub(crate) fn presented_directory(path: &str, home: Option<&str>) -> String {
    use spaceterm_core::pane::metadata::{MAX_DIRECTORY_CHARS, MAX_TITLE_CHARS, sanitize};
    let presentable = sanitize(path, MAX_DIRECTORY_CHARS);
    let directory = compact_home_directory(presentable.trim(), home);
    let trimmed = directory.trim_end_matches('/');
    let Some(separator) = trimmed.rfind('/') else {
        return directory.chars().take(MAX_TITLE_CHARS).collect();
    };
    let (parent, folder) = trimmed.split_at(separator + 1);
    let folder: String = folder.chars().take(MAX_TITLE_CHARS).collect();
    if parent.chars().count() <= MAX_TITLE_CHARS {
        return format!("{parent}{folder}");
    }
    let mut leading = String::new();
    let mut length = 0;
    for part in parent.split_inclusive('/') {
        let part_length = part.chars().count();
        // The mark and its separator take two characters.
        if length + part_length + 2 > MAX_TITLE_CHARS {
            break;
        }
        leading.push_str(part);
        length += part_length;
    }
    format!("{leading}\u{2026}/{folder}")
}

fn normalized_pane_title(reported_title: &str, fallback_title: &str) -> String {
    let reported = reported_title
        .trim()
        .chars()
        .filter(|character| !character.is_control())
        .take(MAX_PANE_TITLE_CHARACTERS)
        .collect::<String>();
    if !reported.is_empty() {
        return reported;
    }

    let fallback = fallback_title
        .trim()
        .chars()
        .filter(|character| !character.is_control())
        .take(MAX_PANE_TITLE_CHARACTERS)
        .collect::<String>();
    if fallback.is_empty() {
        "Terminal".to_owned()
    } else {
        fallback
    }
}

fn pointer_button(button: MouseButton) -> Option<PointerButton> {
    match button {
        MouseButton::Left => Some(PointerButton::Left),
        MouseButton::Middle => Some(PointerButton::Middle),
        MouseButton::Right => Some(PointerButton::Right),
        MouseButton::Navigate(_) => None,
    }
}

fn input_modifiers(modifiers: gpui::Modifiers) -> InputModifiers {
    InputModifiers {
        shift: modifiers.shift,
        alt: modifiers.alt,
        control: modifiers.control,
        platform: modifiers.platform,
        ..InputModifiers::default()
    }
}

fn pointer_uses_text_cursor(
    mouse_tracking: bool,
    shift: bool,
    shift_selection: ShiftSelectionPolicy,
) -> bool {
    !mouse_tracking || (shift && shift_selection == ShiftSelectionPolicy::OverrideApplicationMouse)
}

fn opens_terminal_context_menu(
    button: PointerButton,
    mouse_tracking: bool,
    shift: bool,
    shift_selection: ShiftSelectionPolicy,
) -> bool {
    button == PointerButton::Right
        && pointer_uses_text_cursor(mouse_tracking, shift, shift_selection)
}

fn terminal_surface_position(
    bounds: Bounds<Pixels>,
    position: gpui::Point<Pixels>,
    geometry: TerminalGeometry,
    allow_outside: bool,
) -> Option<SurfacePosition> {
    if !allow_outside && !bounds.contains(&position) {
        return None;
    }

    let local_x = f32::from(position.x - bounds.origin.x);
    let local_y = f32::from(position.y - bounds.origin.y);
    let backing = geometry.to_backing_position(LogicalPosition::new(local_x, local_y));
    let backing_grid = geometry.backing_grid_size();
    if !allow_outside
        && (backing.x < 0.0
            || backing.y < 0.0
            || backing.x >= backing_grid.width as f32
            || backing.y >= backing_grid.height as f32)
    {
        return None;
    }
    Some(SurfacePosition {
        x: backing.x,
        y: backing.y,
    })
}

fn hovered_link_for_generation(
    hovered: Option<&HoveredTerminalLink>,
    current_generation: crate::terminal::PresentationGeneration,
) -> Option<&HoveredTerminalLink> {
    hovered.filter(|hovered| hovered.generation == current_generation)
}

fn active_hovered_link(
    hovered: Option<&HoveredTerminalLink>,
    current_generation: crate::terminal::PresentationGeneration,
    platform_modifier: bool,
) -> Option<&HoveredTerminalLink> {
    platform_modifier
        .then(|| hovered_link_for_generation(hovered, current_generation))
        .flatten()
}

#[derive(Default)]
struct WheelAccumulator {
    horizontal: f32,
    vertical: f32,
}

impl WheelAccumulator {
    fn push(&mut self, horizontal: f32, vertical: f32, phase: WheelPhase) -> (i32, i32) {
        if phase == WheelPhase::GestureStarted {
            *self = Self::default();
        }
        self.horizontal += horizontal;
        self.vertical += vertical;
        let steps = (self.horizontal.trunc() as i32, self.vertical.trunc() as i32);
        self.horizontal -= steps.0 as f32;
        self.vertical -= steps.1 as f32;
        if matches!(
            phase,
            WheelPhase::GestureEnded
                | WheelPhase::GestureCancelled
                | WheelPhase::MomentumEnded
                | WheelPhase::MomentumCancelled
        ) {
            *self = Self::default();
        }
        steps
    }
}

/// Issues a new opaque authority whenever the facts that grant native focus change.
#[derive(Default)]
struct NativeFocusAuthority {
    presented: bool,
    facts: Option<(u64, u64)>,
    serial: u64,
}

impl NativeFocusAuthority {
    fn current(&mut self, facts: Option<(u64, u64)>) -> Option<u64> {
        if facts != self.facts {
            self.facts = facts;
            self.serial = self.serial.wrapping_add(1);
        }
        facts.map(|_| self.serial)
    }
}

#[cfg(test)]
#[path = "terminal_pane/tests.rs"]
mod tests;
