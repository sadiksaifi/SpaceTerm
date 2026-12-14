//! Opening Operating-System Windows.
//!
//! GPUI creates a window after the request to open it returns. Code that must act on the new
//! window acts once it exists, and code that keeps one window of a kind asks whether one is
//! already opening before it opens another. Code that decides from the client's windows alone,
//! such as the last-window policy, waits until no regular window is opening.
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

type Settled = Box<dyn FnOnce(&mut App)>;

/// The regular windows of every kind that are still opening, and the work waiting for none to be.
#[derive(Default)]
struct RegularOpening {
    requests: usize,
    waiting: Vec<Settled>,
}

impl Global for RegularOpening {}

/// Whether a window keeps the client reachable while it is open.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Reach {
    /// A window the client presents for its own sake, such as a Workspace Window or Settings.
    Regular,
    /// A window that exists only for a moment of another flow, such as a quit warning's host.
    Temporary,
}

/// Opens a regular window whose root view `build` returns, then runs `opened` once GPUI has
/// created the window or failed to. Until then [`is_opening`] reports it, [`after_opening`] queues
/// work for it, which runs after `opened`, and [`after_regular_windows_open`] waits for it.
pub(crate) fn open<V: Render>(
    cx: &mut App,
    options: WindowOptions,
    build: impl FnOnce(&mut Window, &mut App) -> Entity<V> + 'static,
    opened: impl FnOnce(Result<WindowHandle<V>, WindowNotOpened>, &mut App) + 'static,
) {
    open_with_reach(cx, Reach::Regular, options, build, opened);
}

/// Opens a window like [`open`] that exists only for a moment of another flow, such as a quit
/// warning's host, so [`after_regular_windows_open`] does not wait for it.
pub(crate) fn open_temporary<V: Render>(
    cx: &mut App,
    options: WindowOptions,
    build: impl FnOnce(&mut Window, &mut App) -> Entity<V> + 'static,
    opened: impl FnOnce(Result<WindowHandle<V>, WindowNotOpened>, &mut App) + 'static,
) {
    open_with_reach(cx, Reach::Temporary, options, build, opened);
}

fn open_with_reach<V: Render>(
    cx: &mut App,
    reach: Reach,
    options: WindowOptions,
    build: impl FnOnce(&mut Window, &mut App) -> Entity<V> + 'static,
    opened: impl FnOnce(Result<WindowHandle<V>, WindowNotOpened>, &mut App) + 'static,
) {
    let request = cx.open_window(options, build);
    cx.default_global::<Opening<V>>().requests += 1;
    if reach == Reach::Regular {
        cx.default_global::<RegularOpening>().requests += 1;
    }
    cx.spawn(async move |cx| {
        let result = request.await.map_err(|_| WindowNotOpened);
        cx.update(|cx| finish(result, reach, opened, cx));
    })
    .detach();
}

/// Ends one request to open a window of `V`: runs its `opened`, then the work waiting for a
/// window of `V`, then, once it was the last regular window opening, the work waiting for that.
fn finish<V: 'static>(
    result: Result<WindowHandle<V>, WindowNotOpened>,
    reach: Reach,
    opened: impl FnOnce(Result<WindowHandle<V>, WindowNotOpened>, &mut App),
    cx: &mut App,
) {
    if reach == Reach::Regular {
        cx.default_global::<RegularOpening>().requests -= 1;
    }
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
    // The work above may have started another regular window, which this work then waits for.
    let regular = cx.default_global::<RegularOpening>();
    if reach == Reach::Regular && regular.requests == 0 {
        for then in std::mem::take(&mut regular.waiting) {
            then(cx);
        }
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

/// Runs `then` once no regular window of any kind is opening, after the `opened` and waiting work
/// of the last one, whether it opened or failed to. Returns false, and drops `then`, when none is
/// opening.
pub(crate) fn after_regular_windows_open(
    cx: &mut App,
    then: impl FnOnce(&mut App) + 'static,
) -> bool {
    if !cx
        .try_global::<RegularOpening>()
        .is_some_and(|regular| regular.requests > 0)
    {
        return false;
    }
    cx.global_mut::<RegularOpening>()
        .waiting
        .push(Box::new(then));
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
        fn render(
            &mut self,
            _: &mut Window,
            _: &mut gpui::Context<Self>,
        ) -> impl gpui::IntoElement {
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
            finish::<Root>(Err(WindowNotOpened), Reach::Temporary, |_, _| {}, cx);
            assert!(
                seen.borrow().is_empty(),
                "another request may still open one"
            );
            finish(Ok(window), Reach::Temporary, |_, _| {}, cx);
            assert_eq!(*seen.borrow(), [Ok(window)]);

            cx.default_global::<Opening<Root>>().requests = 1;
            wait(cx);
            finish::<Root>(Err(WindowNotOpened), Reach::Temporary, |_, _| {}, cx);
            assert_eq!(*seen.borrow(), [Ok(window), Err(WindowNotOpened)]);
            assert!(!is_opening::<Root>(cx));
        });
    }

    #[gpui::test]
    fn work_waiting_for_regular_windows_runs_once_the_last_one_opens(cx: &mut TestAppContext) {
        let events = Rc::new(RefCell::new(Vec::new()));
        cx.update(|cx| {
            assert!(!after_regular_windows_open(cx, |_| unreachable!()));
            open_temporary(
                cx,
                WindowOptions::default(),
                |_, cx| cx.new(|_| Root),
                |_, _| {},
            );
            assert!(
                !after_regular_windows_open(cx, |_| unreachable!()),
                "a temporary window keeps nothing waiting"
            );
            open_root(cx, &events);
            open_root(cx, &events);
            let events = Rc::clone(&events);
            assert!(after_regular_windows_open(cx, move |cx| {
                events.borrow_mut().push("settled");
                assert_eq!(cx.windows().len(), 3);
            }));
        });
        cx.run_until_parked();

        assert_eq!(*events.borrow(), ["opened", "opened", "settled"]);
        cx.update(|cx| assert!(!after_regular_windows_open(cx, |_| unreachable!())));
    }

    #[gpui::test]
    fn work_waiting_for_regular_windows_runs_once_every_one_failed(cx: &mut TestAppContext) {
        let settled = Rc::new(RefCell::new(0));
        cx.update(|cx| {
            cx.default_global::<Opening<Root>>().requests = 2;
            cx.default_global::<RegularOpening>().requests = 2;
            let counted = Rc::clone(&settled);
            assert!(after_regular_windows_open(cx, move |_| {
                *counted.borrow_mut() += 1;
            }));
            finish::<Root>(Err(WindowNotOpened), Reach::Regular, |_, _| {}, cx);
            assert_eq!(
                *settled.borrow(),
                0,
                "another regular window may still open"
            );
            finish::<Root>(Err(WindowNotOpened), Reach::Regular, |_, _| {}, cx);
            assert_eq!(*settled.borrow(), 1);
            assert!(!after_regular_windows_open(cx, |_| unreachable!()));
        });
    }
}
