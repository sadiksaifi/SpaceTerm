//! Opening Operating-System Windows.
//!
//! GPUI creates a window after the request to open it returns. Code that must act on the new
//! window acts once it exists, and code that keeps one window of a kind asks whether one is
//! already opening before it opens another.
use std::marker::PhantomData;

use gpui::{App, Entity, Global, Render, Window, WindowHandle, WindowOptions};

/// GPUI could not create the window, such as while the application quits.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
#[error("the window did not open")]
pub(crate) struct WindowNotOpened;

type Waiting<V> = Box<dyn FnOnce(Result<WindowHandle<V>, WindowNotOpened>, &mut App)>;

/// The windows whose root view is `V` that are still opening, and the work waiting for them.
struct Opening<V: 'static> {
    requests: usize,
    waiting: Vec<Waiting<V>>,
    view: PhantomData<V>,
}

impl<V: 'static> Default for Opening<V> {
    fn default() -> Self {
        Self {
            requests: 0,
            waiting: Vec::new(),
            view: PhantomData,
        }
    }
}

impl<V: 'static> Global for Opening<V> {}

/// Opens a window whose root view `build` returns, then runs `opened` once GPUI has created the
/// window or failed to. Until then [`is_opening`] reports it and [`after_opening`] queues work for
/// it, which runs after `opened`.
pub(crate) fn open<V: Render>(
    cx: &mut App,
    options: WindowOptions,
    build: impl FnOnce(&mut Window, &mut App) -> Entity<V> + 'static,
    opened: impl FnOnce(Result<WindowHandle<V>, WindowNotOpened>, &mut App) + 'static,
) {
    let request = cx.open_window(options, build);
    cx.default_global::<Opening<V>>().requests += 1;
    cx.spawn(async move |cx| {
        let result = request.await.map_err(|_| WindowNotOpened);
        cx.update(|cx| finish(result, opened, cx));
    })
    .detach();
}

/// Ends one request to open a window of `V`: runs its `opened`, then the work waiting for a
/// window of `V`.
fn finish<V: 'static>(
    result: Result<WindowHandle<V>, WindowNotOpened>,
    opened: impl FnOnce(Result<WindowHandle<V>, WindowNotOpened>, &mut App),
    cx: &mut App,
) {
    let opening = cx.default_global::<Opening<V>>();
    opening.requests -= 1;
    // Work waits for the next window of its kind that opens. It learns of a failure only when no
    // other request could still open one.
    let waiting = if result.is_ok() || opening.requests == 0 {
        std::mem::take(&mut opening.waiting)
    } else {
        Vec::new()
    };
    opened(result, cx);
    for then in waiting {
        then(result, cx);
    }
}

/// Whether a window whose root view is `V` is opening.
pub(crate) fn is_opening<V: 'static>(cx: &App) -> bool {
    cx.try_global::<Opening<V>>()
        .is_some_and(|opening| opening.requests > 0)
}

/// Runs `then` with the next window whose root view is `V` once it opens, after the `opened` of
/// the request that opened it, or with the failure once every request for one has failed.
/// Returns false, and drops `then`, when no such window is opening.
pub(crate) fn after_opening<V: 'static>(
    cx: &mut App,
    then: impl FnOnce(Result<WindowHandle<V>, WindowNotOpened>, &mut App) + 'static,
) -> bool {
    if !is_opening::<V>(cx) {
        return false;
    }
    cx.global_mut::<Opening<V>>().waiting.push(Box::new(then));
    true
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use gpui::{AppContext as _, TestAppContext, WindowHandle};

    use super::*;

    struct Root;

    impl Render for Root {
        fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl gpui::IntoElement {
            gpui::Empty
        }
    }

    type Opened = Rc<RefCell<Option<Result<WindowHandle<Root>, WindowNotOpened>>>>;

    fn open_root(cx: &mut App, events: &Rc<RefCell<Vec<&'static str>>>) -> Opened {
        let result = Rc::new(RefCell::new(None));
        let opened = Rc::clone(&result);
        let events = Rc::clone(events);
        open(
            cx,
            WindowOptions::default(),
            |_, cx| cx.new(|_| Root),
            move |result, _| {
                events.borrow_mut().push("opened");
                *opened.borrow_mut() = Some(result);
            },
        );
        result
    }

    #[gpui::test]
    fn work_queued_while_a_window_opens_runs_after_it_opens(cx: &mut TestAppContext) {
        let events = Rc::new(RefCell::new(Vec::new()));
        let queued = Rc::new(RefCell::new(None));
        let result = cx.update(|cx| {
            assert!(!is_opening::<Root>(cx));
            let result = open_root(cx, &events);
            assert!(is_opening::<Root>(cx));
            assert!(cx.windows().is_empty(), "GPUI opens the window later");
            let events = Rc::clone(&events);
            let queued = Rc::clone(&queued);
            assert!(after_opening::<Root>(cx, move |window, _| {
                events.borrow_mut().push("queued");
                *queued.borrow_mut() = Some(window.unwrap());
            }));
            result
        });
        cx.run_until_parked();

        let window = result.borrow_mut().take().unwrap().unwrap();
        assert_eq!(*events.borrow(), ["opened", "queued"]);
        assert_eq!(*queued.borrow(), Some(window));
        cx.update(|cx| {
            assert!(!is_opening::<Root>(cx));
            assert!(!after_opening::<Root>(cx, |_, _| unreachable!()));
            assert_eq!(cx.windows(), [window.into()]);
        });
    }

    #[gpui::test]
    fn waiting_work_learns_of_a_failure_only_when_no_request_can_still_open_a_window(
        cx: &mut TestAppContext,
    ) {
        let seen = Rc::new(RefCell::new(Vec::new()));
        let wait = |cx: &mut App| {
            let seen = Rc::clone(&seen);
            assert!(after_opening::<Root>(cx, move |window, _| {
                seen.borrow_mut().push(window);
            }));
        };
        let window = WindowHandle::<Root>::new(gpui::WindowId::from(7));
        cx.update(|cx| {
            cx.default_global::<Opening<Root>>().requests = 2;
            wait(cx);
            finish::<Root>(Err(WindowNotOpened), |_, _| {}, cx);
            assert!(seen.borrow().is_empty(), "another request may still open one");
            finish(Ok(window), |_, _| {}, cx);
            assert_eq!(*seen.borrow(), [Ok(window)]);

            cx.default_global::<Opening<Root>>().requests = 1;
            wait(cx);
            finish::<Root>(Err(WindowNotOpened), |_, _| {}, cx);
            assert_eq!(*seen.borrow(), [Ok(window), Err(WindowNotOpened)]);
            assert!(!is_opening::<Root>(cx));
        });
    }
}
