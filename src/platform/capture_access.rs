//! Portable authorization seam for the capture devices terminal programs use, such as voice and
//! video tools. Their grants belong to this machine's SpaceTerm Server.

/// A capture device whose grant programs in a Terminal Session inherit.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CaptureDevice {
    Microphone,
    Camera,
}

/// The server's current Operating-System authorization of one capture device.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CaptureAuthorization {
    NotDetermined,
    Restricted,
    Denied,
    Authorized,
}

/// Content-free failures from capture authorization and recovery operations.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub(crate) enum CaptureAccessError {
    #[error("capture access is unavailable")]
    PlatformUnavailable,
    #[error("the platform rejected capture permission recovery")]
    PlatformRejected,
}

pub(crate) type CaptureAuthorizationCompletion = Box<dyn FnOnce(CaptureAuthorization) + Send>;

pub(crate) type CaptureResetCompletion = Box<dyn FnOnce(Result<(), CaptureAccessError>) + Send>;

/// Capture authorization and its explicit recovery operations.
///
/// Callers request authorization only from `NotDetermined`. A denied decision is persistent, so
/// recovery opens the Operating System's privacy list for the device, or resets the decision so
/// the next request prompts again.
pub(crate) trait CaptureAccess {
    fn authorization(
        &self,
        device: CaptureDevice,
    ) -> Result<CaptureAuthorization, CaptureAccessError>;

    fn request_authorization(
        &self,
        device: CaptureDevice,
        completion: CaptureAuthorizationCompletion,
    ) -> Result<(), CaptureAccessError>;

    fn open_settings(&self, device: CaptureDevice) -> Result<(), CaptureAccessError>;

    /// Whether [`Self::reset`] can act on exactly the grant holder's own entry.
    fn can_reset(&self) -> bool;

    /// Forgets the Operating System's decision for one device and the grant holder only, so the
    /// device reads as not determined and the next request prompts again.
    ///
    /// The completion follows a verification, so a read made on completion reflects the reset. It
    /// may run on any thread.
    fn reset(
        &self,
        device: CaptureDevice,
        completion: CaptureResetCompletion,
    ) -> Result<(), CaptureAccessError>;
}

#[cfg(test)]
pub(crate) mod testing {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    use super::*;

    /// A capability whose authorization, failures, and pending decisions the test controls. It
    /// answers every device the same way and records which device each action named.
    pub(crate) struct ScriptedCaptureAccess {
        pub(crate) authorization: Cell<Result<CaptureAuthorization, CaptureAccessError>>,
        pub(crate) camera_authorization:
            Cell<Option<Result<CaptureAuthorization, CaptureAccessError>>>,
        pub(crate) request_failure: Cell<Option<CaptureAccessError>>,
        pub(crate) open_failure: Cell<Option<CaptureAccessError>>,
        pub(crate) pending: RefCell<Vec<CaptureAuthorizationCompletion>>,
        pub(crate) requests: Cell<usize>,
        pub(crate) opened: Cell<usize>,
        pub(crate) devices: RefCell<Vec<CaptureDevice>>,
        pub(crate) resettable: Cell<bool>,
        pub(crate) reset_failure: Cell<Option<CaptureAccessError>>,
        pub(crate) resets: RefCell<Vec<CaptureDevice>>,
        pub(crate) pending_resets: RefCell<Vec<CaptureResetCompletion>>,
    }

    impl ScriptedCaptureAccess {
        pub(crate) fn new(
            authorization: Result<CaptureAuthorization, CaptureAccessError>,
        ) -> Rc<Self> {
            Rc::new(Self {
                authorization: Cell::new(authorization),
                camera_authorization: Cell::new(None),
                request_failure: Cell::new(None),
                open_failure: Cell::new(None),
                pending: RefCell::default(),
                requests: Cell::new(0),
                opened: Cell::new(0),
                devices: RefCell::default(),
                resettable: Cell::new(true),
                reset_failure: Cell::new(None),
                resets: RefCell::default(),
                pending_resets: RefCell::default(),
            })
        }

        pub(crate) fn take_reset(&self) -> CaptureResetCompletion {
            self.pending_resets
                .borrow_mut()
                .pop()
                .expect("a reset should be awaiting its result")
        }

        pub(crate) fn take_completion(&self) -> CaptureAuthorizationCompletion {
            self.pending
                .borrow_mut()
                .pop()
                .expect("a request should be awaiting its decision")
        }
    }

    impl CaptureAccess for ScriptedCaptureAccess {
        fn authorization(
            &self,
            device: CaptureDevice,
        ) -> Result<CaptureAuthorization, CaptureAccessError> {
            if device == CaptureDevice::Camera {
                self.camera_authorization
                    .get()
                    .unwrap_or_else(|| self.authorization.get())
            } else {
                self.authorization.get()
            }
        }

        fn request_authorization(
            &self,
            device: CaptureDevice,
            completion: CaptureAuthorizationCompletion,
        ) -> Result<(), CaptureAccessError> {
            self.requests.set(self.requests.get() + 1);
            self.devices.borrow_mut().push(device);
            if let Some(error) = self.request_failure.get() {
                return Err(error);
            }
            self.pending.borrow_mut().push(completion);
            Ok(())
        }

        fn open_settings(&self, device: CaptureDevice) -> Result<(), CaptureAccessError> {
            self.opened.set(self.opened.get() + 1);
            self.devices.borrow_mut().push(device);
            self.open_failure.get().map_or(Ok(()), Err)
        }

        fn can_reset(&self) -> bool {
            self.resettable.get()
        }

        fn reset(
            &self,
            device: CaptureDevice,
            completion: CaptureResetCompletion,
        ) -> Result<(), CaptureAccessError> {
            self.resets.borrow_mut().push(device);
            if let Some(error) = self.reset_failure.get() {
                return Err(error);
            }
            self.pending_resets.borrow_mut().push(completion);
            Ok(())
        }
    }
}
