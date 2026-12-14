//! Live Pages (`nitium://live`) manager and media controller.
//!
//! Lists every page currently loaded in memory (`loaded == true`) across all workspaces,
//! lets the user jump to, unload to lazy ("Sleep"), mute, play/pause, or close pages.

use std::collections::HashSet;
use std::time::Instant;

use nitium_core::input::{self, InternalPage};
use nitium_webview::controls::TabId;
use slint::{ModelRc, SharedString, VecModel};

use crate::LivePageItem;

use super::BrowserApp;

fn format_idle_label(visible: bool, last_seen: Option<Instant>, now: Instant) -> String {
    if visible {
        return "Visible".to_string();
    }
    let Some(seen) = last_seen else {
        return "Loaded".to_string();
    };
    let secs = now.duration_since(seen).as_secs();
    if secs < 60 {
        "Just now".to_string()
    } else if secs < 3600 {
        format!("{}m ago", secs / 60)
    } else {
        format!("{}h ago", secs / 3600)
    }
}

impl BrowserApp {
    /// Populates `live_pages_list`, `live_media_list`, and `live_pages_count` on `LibraryLogic`.
    pub(super) fn populate_live_pages(&self, filter: &str) {
        let Some(library) = self.library() else {
            return;
        };
        let query = filter.trim().to_lowercase();
        let now = Instant::now();

        // Collect all tab IDs currently visible in any open window (excluding windows currently
        // showing a built-in chrome page such as `nitium://live`).
        let mut visible_tabs = HashSet::new();
        if self.active_internal_page.get().is_none()
            && let Some(id) = self.active_tab_id()
        {
            visible_tabs.insert(id);
        }
        self.for_each_peer(|peer| {
            if peer.active_internal_page.get().is_none()
                && let Some(id) = peer.active_tab_id()
            {
                visible_tabs.insert(id);
            }
        });

        // Gather workspace order and names.
        let ws_meta: Vec<(String, String)> = self
            .workspaces
            .borrow()
            .list()
            .iter()
            .map(|ws| (ws.id.clone(), ws.name.clone()))
            .collect();

        let last_active = self.tab_last_active.borrow();
        let shared = self.shared_tabs.borrow();

        let mut all_live = Vec::new();
        let mut media_items = Vec::new();
        let mut total_count = 0i32;
        let mut playing_count = 0i32;

        for (ws_id, ws_name) in &ws_meta {
            let Some(list) = shared.list(ws_id) else {
                continue;
            };
            for entry in list.entries() {
                if !entry.loaded || input::is_internal_url(&entry.url) {
                    continue;
                }
                total_count += 1;
                if entry.audible {
                    playing_count += 1;
                }
                let visible = visible_tabs.contains(&entry.id);
                let display_title = entry
                    .custom_title
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .or_else(|| (!entry.title.is_empty()).then_some(entry.title.as_str()))
                    .unwrap_or(entry.url.as_str());
                let media_title = entry
                    .media_title
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(display_title);
                let favicon = self.resolve_favicon(&entry.url);
                let has_favicon = favicon.is_some();
                let idle_label =
                    format_idle_label(visible, last_active.get(&entry.id).copied(), now);

                let item = LivePageItem {
                    tab_id: entry.id as i32,
                    workspace_id: ws_id.as_str().into(),
                    workspace_name: ws_name.as_str().into(),
                    title: display_title.into(),
                    media_title: media_title.into(),
                    url: input::display_url(&entry.url).into(),
                    pinned: entry.is_pinned(),
                    visible,
                    audible: entry.audible,
                    muted: entry.muted,
                    idle_label: idle_label.into(),
                    has_favicon,
                    favicon: favicon.unwrap_or_default(),
                };

                if entry.audible || entry.has_media || entry.muted {
                    media_items.push(item.clone());
                }

                let matches = query.is_empty()
                    || display_title.to_lowercase().contains(&query)
                    || entry.url.to_lowercase().contains(&query)
                    || ws_name.to_lowercase().contains(&query);
                if matches {
                    all_live.push(item);
                }
            }
        }
        drop(shared);
        drop(last_active);

        // Sort: visible first, then audible, then pinned, preserving workspace order.
        all_live.sort_by(|a, b| {
            b.visible
                .cmp(&a.visible)
                .then_with(|| b.audible.cmp(&a.audible))
                .then_with(|| b.pinned.cmp(&a.pinned))
        });

        // Sort media items: actively playing first, then paused/muted.
        media_items.sort_by(|a, b| b.audible.cmp(&a.audible).then_with(|| b.visible.cmp(&a.visible)));

        library.set_live_pages_count(total_count);
        library.set_media_playing_count(playing_count);
        library.set_live_pages_list(ModelRc::new(VecModel::from(all_live)));
        library.set_live_media_list(ModelRc::new(VecModel::from(media_items)));
    }

    pub(super) fn toggle_media_popover(&self) {
        let Some(library) = self.library() else {
            return;
        };
        let next = !library.get_media_popover_open();
        library.set_media_popover_open(next);
        if next {
            self.refresh_live_pages();
        }
    }

    pub(super) fn refresh_live_pages(&self) {
        self.with_engine(|engine| engine.probe_media_states());
        let filter = self
            .library()
            .map(|l| l.get_live_pages_filter().to_string())
            .unwrap_or_default();
        self.populate_live_pages(&filter);
    }

    pub(super) fn refresh_live_pages_if_open(&self) {
        let Some(library) = self.library() else {
            return;
        };
        let live_open = self
            .browser()
            .is_some_and(|b| b.get_active_page() == InternalPage::Live.id());
        let popover_open = library.get_media_popover_open();
        if live_open || popover_open {
            let filter = library.get_live_pages_filter().to_string();
            self.populate_live_pages(&filter);
        } else {
            // Keep the toolbar playing-indicator dot accurate even when closed.
            let playing = {
                let shared = self.shared_tabs.borrow();
                let mut count = 0i32;
                for ws in self.workspaces.borrow().list() {
                    if let Some(list) = shared.list(&ws.id) {
                        for entry in list.entries() {
                            if entry.loaded && entry.audible && !input::is_internal_url(&entry.url)
                            {
                                count += 1;
                            }
                        }
                    }
                }
                count
            };
            library.set_media_playing_count(playing);
        }
    }

    pub(super) fn refresh_live_pages_all(&self) {
        self.refresh_live_pages_if_open();
        self.for_each_peer(BrowserApp::refresh_live_pages_if_open);
    }

    pub(super) fn handle_media_state(
        &self,
        tab: TabId,
        playing: bool,
        has_media: bool,
        title: Option<String>,
    ) {
        self.update_row(tab, |entry| {
            entry.audible = playing;
            entry.has_media = has_media || playing;
            entry.media_title = title;
        });
        self.refresh_live_pages_all();
    }

    pub(super) fn jump_to_live_page(&self, workspace_id: &str, tab: TabId) {
        if self.active_workspace_id() != workspace_id {
            if self.workspaces.borrow().get(workspace_id).is_none() {
                return;
            }
            let old_ws = self.active_workspace_id();
            self.save_workspace_session(&old_ws);
            self.ensure_workspace_loaded(workspace_id);
            *self.active_workspace_id.borrow_mut() = workspace_id.to_string();
            self.active_tab_id.set(None);
            self.touch_workspace_mru(workspace_id);
            self.rebuild_tabs_model();
            self.sync_workspaces_local();
        }
        self.select_tab(tab);
    }

    /// Unloads a single live WebView back to a lazy tab (freeing renderer memory while
    /// keeping the page in its workspace). No-op if the page is currently visible in any window.
    pub(super) fn sleep_live_page(&self, workspace_id: &str, tab: TabId) -> bool {
        let mut visible =
            self.active_internal_page.get().is_none() && self.active_tab_id() == Some(tab);
        self.for_each_peer(|peer| {
            if peer.active_internal_page.get().is_none() && peer.active_tab_id() == Some(tab) {
                visible = true;
            }
        });
        if visible {
            return false;
        }

        let owner_id = self.shared_tabs.borrow().live_owner(tab);
        let lazy_id = self.next_lazy_id();
        let discarded = {
            let mut shared = self.shared_tabs.borrow_mut();
            let list = shared.list_mut(workspace_id);
            if list.unload_to_lazy(tab, lazy_id).is_some() {
                shared.clear_live_owner(tab);
                true
            } else {
                false
            }
        };
        if !discarded {
            return false;
        }

        match owner_id {
            Some(id) if id == self.window_id => {
                self.discard_tab_controls(tab);
                self.with_engine(|engine| engine.close_tab(tab));
            }
            Some(id) => {
                if let Some(peer) = self.find_peer(id) {
                    peer.discard_tab_controls(tab);
                    peer.with_engine(|engine| engine.close_tab(tab));
                }
            }
            None => {
                self.discard_tab_controls(tab);
            }
        }

        if self.active_workspace_id() == workspace_id {
            self.rebuild_tabs_model();
        }
        self.sync_peers_for_workspace(workspace_id);
        self.refresh_live_pages_all();
        true
    }

    /// Unloads every live WebView across all workspaces that is not currently visible in any window.
    pub(super) fn sleep_all_inactive_pages(&self) {
        let mut visible_tabs = HashSet::new();
        if self.active_internal_page.get().is_none()
            && let Some(id) = self.active_tab_id()
        {
            visible_tabs.insert(id);
        }
        self.for_each_peer(|peer| {
            if peer.active_internal_page.get().is_none()
                && let Some(id) = peer.active_tab_id()
            {
                visible_tabs.insert(id);
            }
        });

        let targets: Vec<(String, TabId)> = {
            let shared = self.shared_tabs.borrow();
            shared
                .lists
                .iter()
                .flat_map(|(ws_id, list)| {
                    list.entries()
                        .iter()
                        .filter(|e| {
                            e.loaded
                                && !input::is_internal_url(&e.url)
                                && !visible_tabs.contains(&e.id)
                        })
                        .map(move |e| (ws_id.clone(), e.id))
                })
                .collect()
        };

        for (ws_id, tab_id) in targets {
            self.sleep_live_page(&ws_id, tab_id);
        }
    }

    pub(super) fn close_live_page(&self, _workspace_id: &str, tab: TabId) {
        self.close_tab(tab);
        self.refresh_live_pages_all();
    }

    pub(super) fn toggle_mute_tab(&self, tab: TabId) {
        let (owner_id, new_muted) = {
            let shared = self.shared_tabs.borrow();
            let Some((_, entry)) = shared.find_tab(tab) else {
                return;
            };
            (shared.live_owner(tab), !entry.muted)
        };
        self.update_row(tab, |entry| entry.muted = new_muted);
        match owner_id {
            Some(id) if id == self.window_id => {
                self.with_engine(|engine| engine.set_tab_muted(tab, new_muted));
            }
            Some(id) => {
                if let Some(peer) = self.find_peer(id) {
                    peer.with_engine(|engine| engine.set_tab_muted(tab, new_muted));
                }
            }
            None => {}
        }
        self.refresh_live_pages_all();
    }

    pub(super) fn toggle_media_live_page(&self, tab: TabId) {
        let owner_id = self.shared_tabs.borrow().live_owner(tab);
        match owner_id {
            Some(id) if id == self.window_id => {
                self.with_engine(|engine| engine.toggle_tab_media(tab));
            }
            Some(id) => {
                if let Some(peer) = self.find_peer(id) {
                    peer.with_engine(|engine| engine.toggle_tab_media(tab));
                }
            }
            None => {}
        }
    }

    pub(super) fn filter_live_pages(&self, query: &str) {
        if let Some(library) = self.library() {
            library.set_live_pages_filter(SharedString::from(query));
        }
        self.populate_live_pages(query);
    }
}
