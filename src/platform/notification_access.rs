//! The desktop's own notification authorization, which the Privacy section presents. The desktop
//! posts every notification, so this grant is its own and not SpaceTerm Core's: see ADR 0063.

/// What the desktop knows about posting notifications.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum NotificationAccessState {
    /// The person has not decided yet.
    NotDetermined,
    /// Notifications show as alerts or in Notification Center.
    Allowed,
    /// Provisional authorization: notifications show only in Notification Center, without alerts.
    Quiet,
    /// Allowed, but alerts and Notification Center are both off, so nothing shows.
    Hidden,
    Denied,
}

/// Content-free failures from reading, requesting, or opening notification authorization.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub(crate) enum NotificationAccessError {
    #[error("notification authorization is unavailable")]
    Unavailable,
    #[error("the system rejected the notification authorization operation")]
    Rejected,
}

pub(crate) type NotificationStateCompletion =
    Box<dyn FnOnce(Result<NotificationAccessState, NotificationAccessError>) + Send>;
pub(crate) type NotificationRequestCompletion =
    Box<dyn FnOnce(Result<(), NotificationAccessError>) + Send>;

/// Reads and recovers the desktop's notification authorization. Completions may run on any
/// thread.
pub(crate) trait NotificationAccess {
    fn read(&self, completion: NotificationStateCompletion);

    /// Asks the person to allow alerts, which shows the system prompt. Callers request only from
    /// `NotDetermined`, because the system shows its prompt once.
    fn request(&self, completion: NotificationRequestCompletion);

    /// Opens the desktop's own entry in the system's notification settings.
    fn open_settings(&self) -> Result<(), NotificationAccessError>;
}

#[cfg(test)]
pub(crate) mod testing {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    use super::*;

    type ReadResult = Result<NotificationAccessState, NotificationAccessError>;

    /// A capability whose answers the test controls. Reads answer at once; a request waits for the
    /// test to answer it.
    pub(crate) struct ScriptedNotificationAccess {
        pub(crate) state: Cell<ReadResult>,
        pub(crate) open_failure: Cell<Option<NotificationAccessError>>,
        pub(crate) pending: RefCell<Vec<NotificationRequestCompletion>>,
        pub(crate) reads: Cell<usize>,
        pub(crate) requests: Cell<usize>,
        pub(crate) opened: Cell<usize>,
    }

    impl ScriptedNotificationAccess {
        pub(crate) fn new(state: ReadResult) -> Rc<Self> {
            Rc::new(Self {
                state: Cell::new(state),
                open_failure: Cell::new(None),
                pending: RefCell::default(),
                reads: Cell::new(0),
                requests: Cell::new(0),
                opened: Cell::new(0),
            })
        }

        pub(crate) fn take_request(&self) -> NotificationRequestCompletion {
            self.pending
                .borrow_mut()
                .pop()
                .expect("a request should be awaiting its answer")
        }
    }

    impl NotificationAccess for ScriptedNotificationAccess {
        fn read(&self, completion: NotificationStateCompletion) {
            self.reads.set(self.reads.get() + 1);
            completion(self.state.get());
        }

        fn request(&self, completion: NotificationRequestCompletion) {
            self.requests.set(self.requests.get() + 1);
            self.pending.borrow_mut().push(completion);
        }

        fn open_settings(&self) -> Result<(), NotificationAccessError> {
            self.opened.set(self.opened.get() + 1);
            self.open_failure.get().map_or(Ok(()), Err)
        }
    }
}
