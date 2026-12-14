//! Process-wide shared workspace tab state across all browser windows.
//!
//! Under the synced-view model:
//! - Each workspace has a single authoritative [`TabList`] stored in [`SharedWorkspaceTabs`].
//! - Each window is a lightweight view storing `(active_workspace_id, active_tab_id)` (future-ready
//!   for multiple panes / Split View).
//! - Live (WebView-backed) tabs record which `window_id`'s `WebEngine` currently hosts them.

use std::collections::{HashMap, HashSet};

use nitium_core::tabs::{TabEntry, TabList};
use nitium_webview::controls::TabId;

/// Starting ID for lazy / internal / note tabs.
/// Kept well above engine-assigned `TabId`s (`1, 2, 3, ...`) so IDs never collide across windows.
pub(super) const INITIAL_LAZY_TAB_ID: TabId = 1_000_000;

#[derive(Debug)]
pub(crate) struct SharedWorkspaceTabs {
    /// Authoritative tab list (pinned + unpinned + closed-tab history) per workspace ID.
    pub(super) lists: HashMap<String, TabList>,
    /// Workspaces whose persisted session / `.tmt` pinned tabs have been loaded in this run.
    pub(super) loaded: HashSet<String>,
    /// Maps each live WebView `TabId` to the `window_id` whose `WebEngine` owns it.
    pub(super) live_owners: HashMap<TabId, u32>,
    /// Global monotonic counter for lazy / internal / note tab IDs.
    pub(super) next_lazy_id: TabId,
}

impl Default for SharedWorkspaceTabs {
    fn default() -> Self {
        Self::new()
    }
}

impl SharedWorkspaceTabs {
    pub(super) fn new() -> Self {
        Self {
            lists: HashMap::new(),
            loaded: HashSet::new(),
            live_owners: HashMap::new(),
            next_lazy_id: INITIAL_LAZY_TAB_ID,
        }
    }

    pub(super) fn next_lazy_id(&mut self) -> TabId {
        let id = self.next_lazy_id;
        self.next_lazy_id = self.next_lazy_id.wrapping_add(1);
        id
    }

    pub(super) fn list(&self, workspace_id: &str) -> Option<&TabList> {
        self.lists.get(workspace_id)
    }

    pub(super) fn list_mut(&mut self, workspace_id: &str) -> &mut TabList {
        self.lists.entry(workspace_id.to_string()).or_default()
    }

    /// Finds `(workspace_id, &TabEntry)` across all workspaces for `tab`.
    pub(super) fn find_tab(&self, tab: TabId) -> Option<(&str, &TabEntry)> {
        self.lists
            .iter()
            .find_map(|(ws_id, list)| list.get(tab).map(|entry| (ws_id.as_str(), entry)))
    }

    /// Returns the workspace ID containing `tab`, if any.
    pub(super) fn workspace_of(&self, tab: TabId) -> Option<String> {
        self.lists
            .iter()
            .find_map(|(ws_id, list)| list.get(tab).map(|_| ws_id.clone()))
    }

    pub(super) fn set_live_owner(&mut self, tab: TabId, window_id: u32) {
        self.live_owners.insert(tab, window_id);
    }

    pub(super) fn clear_live_owner(&mut self, tab: TabId) -> Option<u32> {
        self.live_owners.remove(&tab)
    }

    pub(super) fn live_owner(&self, tab: TabId) -> Option<u32> {
        self.live_owners.get(&tab).copied()
    }

    pub(super) fn replace_live_owner(&mut self, old_id: TabId, new_id: TabId, window_id: u32) {
        self.live_owners.remove(&old_id);
        self.live_owners.insert(new_id, window_id);
    }

    /// Returns `(workspace_id, TabId)` for every live tab currently hosted by `window_id`.
    pub(super) fn tabs_owned_by(&self, window_id: u32) -> Vec<(String, TabId)> {
        let owned_ids: Vec<TabId> = self
            .live_owners
            .iter()
            .filter_map(|(&tab, &owner)| (owner == window_id).then_some(tab))
            .collect();
        owned_ids
            .into_iter()
            .filter_map(|tab| self.workspace_of(tab).map(|ws_id| (ws_id, tab)))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_tabs_tracks_owners_and_workspaces() {
        let mut shared = SharedWorkspaceTabs::new();
        let lazy = shared.next_lazy_id();
        assert_eq!(lazy, INITIAL_LAZY_TAB_ID);
        assert_eq!(shared.next_lazy_id(), INITIAL_LAZY_TAB_ID + 1);

        shared.list_mut("work").push(10, "https://example.com/");
        shared.set_live_owner(10, 1);
        shared.list_mut("personal").push(11, "https://rust-lang.org/");
        shared.set_live_owner(11, 2);

        assert_eq!(shared.workspace_of(10).as_deref(), Some("work"));
        assert_eq!(shared.live_owner(10), Some(1));
        assert_eq!(shared.tabs_owned_by(1), vec![("work".to_string(), 10)]);
        assert_eq!(shared.tabs_owned_by(2), vec![("personal".to_string(), 11)]);

        shared.replace_live_owner(10, 20, 2);
        assert_eq!(shared.live_owner(10), None);
        assert_eq!(shared.live_owner(20), Some(2));
    }
}
