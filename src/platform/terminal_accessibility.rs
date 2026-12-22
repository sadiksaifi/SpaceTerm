//! Application-selected Terminal Accessibility construction and publication boundary.
use crate::terminal::{
    AccessibilityDemandSender, AccessibilityNotifications, AccessibilitySelectionSender,
    TerminalAccessibilityModel,
};
use gpui::{Bounds, Div, Pixels, Stateful, Window};

/// Owns one Pane's native accessibility resources. Dropping it retires those resources.
pub(crate) trait TerminalAccessibilityAdapter {
    /// Updates layout membership synchronously. Hidden elements must reject Selection requests.
    fn set_hierarchy(&mut self, presented: bool);
    /// Publishes current facts and returns notifications that could not yet be delivered.
    fn update(&mut self, update: TerminalAccessibilityUpdate<'_>) -> AccessibilityNotifications;
    /// Describes this Pane inside the Window's portable accessibility tree.
    /// Adapters whose native elements GPUI does not build attach them to this element's node.
    fn decorate(&self, pane: Stateful<Div>) -> Stateful<Div> {
        pane
    }
}

/// Selected by application composition and invoked once per Pane.
pub(crate) trait TerminalAccessibilityAdapterFactory {
    fn create(
        &self,
        window: &Window,
        model: TerminalAccessibilityModel,
        font: &crate::appearance::ResolvedFontDescriptor,
        font_size: Pixels,
    ) -> Box<dyn TerminalAccessibilityAdapter>;
}

pub(crate) struct TerminalAccessibilityUpdate<'a> {
    pub(crate) window: &'a Window,
    pub(crate) model: &'a TerminalAccessibilityModel,
    pub(crate) bounds: Option<Bounds<Pixels>>,
    pub(crate) cell_width: Pixels,
    pub(crate) line_height: Pixels,
    pub(crate) font: &'a crate::appearance::ResolvedFontDescriptor,
    pub(crate) font_size: Pixels,
    pub(crate) focused: bool,
    pub(crate) notifications: AccessibilityNotifications,
    pub(crate) selection_sender: Option<AccessibilitySelectionSender>,
    pub(crate) demand_sender: Option<AccessibilityDemandSender>,
    pub(crate) focus_sender: Option<AccessibilityFocusSender>,
}

/// Asks one Pane to take focus on behalf of an accessibility client. Requests carry no content
/// and coalesce until the Pane handles them. Each request carries the opaque focus authority the
/// Pane published with it, so the Pane rejects requests that outlive that authority.
#[derive(Clone, Debug)]
pub(crate) struct AccessibilityFocusSender {
    sender: async_channel::Sender<u64>,
    authority: u64,
}

impl AccessibilityFocusSender {
    pub(crate) fn channel() -> (Self, async_channel::Receiver<u64>) {
        let (sender, receiver) = async_channel::bounded(1);
        (
            Self {
                sender,
                authority: 0,
            },
            receiver,
        )
    }

    /// A sender whose requests name `authority`.
    pub(crate) fn with_authority(&self, authority: u64) -> Self {
        Self {
            sender: self.sender.clone(),
            authority,
        }
    }

    pub(crate) fn request(&self) {
        let _ = self.sender.try_send(self.authority);
    }
}

#[cfg(test)]
pub(crate) mod testing {
    use super::*;
    use crate::terminal::AccessibilityNotification;
    use gpui::{
        StatefulInteractiveElement,
        accesskit::{Action, Node, Role},
    };
    use std::{cell::RefCell, rc::Rc};

    /// Publishes each presented Pane in GPUI's tree as a Terminal whose one child carries its
    /// text, because test windows present no native text area.
    pub(crate) struct TreeAccessibilityFactory;

    impl TerminalAccessibilityAdapterFactory for TreeAccessibilityFactory {
        fn create(
            &self,
            _: &Window,
            model: TerminalAccessibilityModel,
            _: &crate::appearance::ResolvedFontDescriptor,
            _: Pixels,
        ) -> Box<dyn TerminalAccessibilityAdapter> {
            Box::new(TreeAccessibilityAdapter(Rc::new(RefCell::new(TreePane {
                presented: false,
                model,
                focus_sender: None,
            }))))
        }
    }

    struct TreePane {
        presented: bool,
        model: TerminalAccessibilityModel,
        focus_sender: Option<AccessibilityFocusSender>,
    }

    struct TreeAccessibilityAdapter(Rc<RefCell<TreePane>>);

    impl TerminalAccessibilityAdapter for TreeAccessibilityAdapter {
        fn set_hierarchy(&mut self, presented: bool) {
            let mut pane = self.0.borrow_mut();
            pane.presented = presented;
            pane.focus_sender = None;
        }

        fn update(
            &mut self,
            update: TerminalAccessibilityUpdate<'_>,
        ) -> AccessibilityNotifications {
            let mut pane = self.0.borrow_mut();
            pane.model = update.model.clone();
            pane.focus_sender = update.focus_sender.filter(|_| pane.presented);
            if let Some(demand) = update.demand_sender.filter(|_| pane.presented) {
                demand.request();
            }
            AccessibilityNotifications::default()
        }

        fn decorate(&self, pane: Stateful<Div>) -> Stateful<Div> {
            if !self.0.borrow().presented {
                return pane;
            }
            let text = Rc::clone(&self.0);
            let focus = Rc::clone(&self.0);
            pane.role(Role::Terminal)
                .aria_label("Terminal Pane")
                .a11y_synthetic_children(move |builder| {
                    let mut run = Node::new(Role::TextRun);
                    run.set_value(text.borrow().model.text());
                    builder.push_child(builder.synthetic_node_id(()), run);
                })
                .on_a11y_action(Action::Focus, move |_, _, _| {
                    if let Some(sender) = &focus.borrow().focus_sender {
                        sender.request();
                    }
                })
        }
    }

    #[derive(Clone, Default)]
    pub(crate) struct RecordingAccessibilityFactory {
        pub(crate) records: Rc<RefCell<Vec<Rc<RefCell<AccessibilityRecord>>>>>,
    }

    pub(crate) struct AccessibilityRecord {
        pub(crate) model: TerminalAccessibilityModel,
        pub(crate) font_family: String,
        pub(crate) font: crate::appearance::ResolvedFontDescriptor,
        pub(crate) font_size: Pixels,
        pub(crate) bounds: Option<Bounds<Pixels>>,
        pub(crate) cell_width: Pixels,
        pub(crate) line_height: Pixels,
        pub(crate) hierarchy: Vec<bool>,
        pub(crate) presented: bool,
        pub(crate) visible: bool,
        pub(crate) focused: bool,
        pub(crate) delivered: AccessibilityNotifications,
        pub(crate) selection_sender: Option<AccessibilitySelectionSender>,
        pub(crate) demand_sender: Option<AccessibilityDemandSender>,
        pub(crate) dropped: bool,
    }

    impl TerminalAccessibilityAdapterFactory for RecordingAccessibilityFactory {
        fn create(
            &self,
            _: &Window,
            model: TerminalAccessibilityModel,
            font: &crate::appearance::ResolvedFontDescriptor,
            font_size: Pixels,
        ) -> Box<dyn TerminalAccessibilityAdapter> {
            let record = Rc::new(RefCell::new(AccessibilityRecord {
                model,
                font_family: font.primary_family.clone(),
                font: font.clone(),
                font_size,
                bounds: None,
                cell_width: gpui::px(1.0),
                line_height: gpui::px(1.0),
                hierarchy: Vec::new(),
                presented: false,
                visible: false,
                focused: false,
                delivered: AccessibilityNotifications::default(),
                selection_sender: None,
                demand_sender: None,
                dropped: false,
            }));
            self.records.borrow_mut().push(Rc::clone(&record));
            Box::new(RecordingAccessibilityAdapter(record))
        }
    }

    struct RecordingAccessibilityAdapter(Rc<RefCell<AccessibilityRecord>>);

    impl TerminalAccessibilityAdapter for RecordingAccessibilityAdapter {
        fn set_hierarchy(&mut self, presented: bool) {
            let mut record = self.0.borrow_mut();
            record.hierarchy.push(presented);
            record.presented = presented;
            record.visible &= presented;
            record.focused &= presented;
            if !presented {
                record.selection_sender = None;
                record.demand_sender = None;
            }
        }

        fn update(
            &mut self,
            update: TerminalAccessibilityUpdate<'_>,
        ) -> AccessibilityNotifications {
            let _ = update.window;
            let mut record = self.0.borrow_mut();
            let was_focused = record.focused;
            record.model = update.model.clone();
            record.font_family = update.font.primary_family.clone();
            record.font = update.font.clone();
            record.font_size = update.font_size;
            record.bounds = update.bounds;
            record.cell_width = update.cell_width;
            record.line_height = update.line_height;
            record.selection_sender = update.selection_sender.filter(|_| record.presented);
            record.demand_sender = update.demand_sender.filter(|_| record.presented);
            record.visible = record.presented && update.bounds.is_some();
            record.focused = record.visible && update.focused;
            record.delivered = AccessibilityNotifications::default();
            if !record.visible {
                return update.notifications;
            }
            record.delivered = update
                .notifications
                .without(AccessibilityNotification::Focus);
            if record.focused
                && (!was_focused
                    || update
                        .notifications
                        .contains(AccessibilityNotification::Focus))
            {
                record.delivered.insert(AccessibilityNotification::Focus);
            }
            AccessibilityNotifications::default()
        }
    }

    impl Drop for RecordingAccessibilityAdapter {
        fn drop(&mut self) {
            let mut record = self.0.borrow_mut();
            record.dropped = true;
            record.presented = false;
            record.visible = false;
            record.focused = false;
            record.selection_sender = None;
            record.demand_sender = None;
        }
    }
}
