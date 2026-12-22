use gpui::Window;
#[cfg(test)]
use std::cell::Cell;

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub(crate) enum OperatingSystemWindowDragError {
    #[error("the application is unavailable")]
    Application,
    #[error("the current pointer event is not a primary mouse-down")]
    MouseDownEvent,
    #[error("the GPUI Operating-System Window view is unavailable")]
    NativeView,
    #[error("the Operating-System Window is unavailable")]
    NativeWindow,
}

pub(crate) trait OperatingSystemWindowDragPlatform {
    /// Called synchronously from the primary mouse-down callback.
    fn start_window_move(&self, window: &Window) -> Result<(), OperatingSystemWindowDragError>;
}

#[cfg(test)]
#[derive(Default)]
pub(crate) struct RecordingOperatingSystemWindowDragPlatform {
    move_requests: Cell<usize>,
    refuses_moves: Cell<bool>,
}

#[cfg(test)]
impl RecordingOperatingSystemWindowDragPlatform {
    pub(crate) fn refuse_moves(&self) {
        self.refuses_moves.set(true);
    }

    pub(crate) fn move_requests(&self) -> usize {
        self.move_requests.get()
    }
}

#[cfg(test)]
impl OperatingSystemWindowDragPlatform for RecordingOperatingSystemWindowDragPlatform {
    fn start_window_move(&self, _: &Window) -> Result<(), OperatingSystemWindowDragError> {
        self.move_requests.set(self.move_requests.get() + 1);
        if self.refuses_moves.get() {
            Err(OperatingSystemWindowDragError::NativeWindow)
        } else {
            Ok(())
        }
    }
}

pub(crate) trait WindowMovementFactory {
    fn create(&self) -> std::rc::Rc<dyn OperatingSystemWindowDragPlatform>;
}
