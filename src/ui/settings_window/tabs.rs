use gpui::prelude::*;
use gpui::{AnyElement, Context};
use spaceterm_ui::{Switch, ToggleSize};

use super::{SettingsRowId, SettingsWindow};
use crate::settings::tabs::TabPreferences;

impl SettingsWindow {
    pub(super) fn render_open_tabs_next_to_active(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let row = SettingsRowId::OpenTabsNextToActive;
        let selector = "settings-open-tabs-next-to-active";
        let owner = cx.weak_entity();
        Switch::new(
            selector,
            row.descriptor().label(self.permission_access.naming()),
            self.editor.document().tabs.open_next_to_active_tab,
        )
        .size(ToggleSize::Regular)
        .label_hidden(true)
        .disabled(!self.editor.editable())
        .debug_selector(selector)
        .on_change(move |change, _, cx| {
            let value = change.requested();
            let _ = owner.update(cx, |settings, cx| {
                settings.edit(move |draft| draft.tabs.open_next_to_active_tab = value, cx);
            });
        })
        .into_any_element()
    }

    pub(super) fn tab_preference_differs(&self, row: SettingsRowId) -> Option<bool> {
        (row == SettingsRowId::OpenTabsNextToActive)
            .then(|| self.editor.document().tabs != TabPreferences::default())
    }

    pub(super) fn reset_tab_preference(&mut self, cx: &mut Context<Self>) {
        self.edit(|draft| draft.tabs = TabPreferences::default(), cx);
    }
}
