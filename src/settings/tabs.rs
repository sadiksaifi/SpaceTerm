//! The Tab Settings: where a new Tab opens in the Tab strip.

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct TabPreferences {
    /// New Tab opens the Tab right after the Active Tab instead of after the last Tab.
    pub(crate) open_next_to_active_tab: bool,
}
