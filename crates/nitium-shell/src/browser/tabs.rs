//! Tab lifecycle, lazy/idle tab management, pinning, sidebar folders, and drag reordering.

use std::collections::HashSet;
use std::time::Instant;

use nitium_webview::controls::TabId;
use nitium_core::input::{self, BLANK_URL, InternalPage};
use nitium_store::notes;
use nitium_core::tabs::{CloseOutcome, PinOutcome, TabEntry};
use nitium_core::unix_now;
use nitium_store::workspaces::PinnedTreeEntry;
use slint::{Model, SharedString};

use nitium_webview::DialogOwner;

use crate::{SidebarPinnedRow, TabInfo};

use super::BrowserApp;

impl BrowserApp {
    // -- Tabs ---------------------------------------------------------------

    pub(super) fn new_tab(&self) {
        self.open_tab(BLANK_URL, true);
    }

    /// Opens `url` (already resolved to an absolute URL) in a new tab.
    pub(super) fn open_tab(&self, url: &str, activate: bool) {
        if let Some(page) = InternalPage::from_url(url) {
            self.open_internal_page(page);
            return;
        }
        if let Some(note_id) = input::parse_note_id(url) {
            let note_url = input::note_url(note_id);
            let title = self
                .notes
                .borrow_mut()
                .get_or_create(note_id, self.profile.as_ref(), unix_now())
                .map(|n| n.display_title().to_string())
                .unwrap_or_else(|| notes::UNTITLED_NOTE_TITLE.to_string());
            let id = self.next_lazy_id();
            self.push_lazy_tab_row(id, &note_url, &title);
            self.sync_workspaces();
            if activate {
                self.select_tab(id);
            } else {
                self.save_session();
            }
            return;
        }
        let Some(tab) = self.engine.borrow().as_ref().map(|e| e.open_tab(url, false)) else {
            return;
        };
        self.shared_tabs
            .borrow_mut()
            .set_live_owner(tab, self.window_id);
        let is_only_tab = self.push_tab_row(tab, url) == 1;
        let ws_id = self.active_workspace_id();
        self.sync_workspaces();
        self.sync_peers_for_workspace(&ws_id);
        if activate || is_only_tab {
            self.select_tab(tab);
        } else {
            self.save_session();
        }
    }

    /// Displays a built-in chrome page (`nitium://settings`, `nitium://bookmarks`, etc.)
    /// in this window without adding a workspace tab. Clicking the same page button again
    /// toggles back to the underlying active tab.
    pub(super) fn open_internal_page(&self, page: InternalPage) {
        if self.active_internal_page.get() == Some(page) {
            self.leave_internal_page();
            return;
        }
        self.flush_dirty_notes();
        self.close_find();
        self.dismiss_popup();
        self.show_tooltip(None);
        self.set_ime_field(None);
        self.clear_suggestions();
        if let Some(w) = self.webview() {
            w.set_cursor("default".into());
        }

        self.active_internal_page.set(Some(page));
        self.reset_internal_page_ephemeral_ui(page);

        if let Some(browser) = self.browser() {
            browser.set_active_page(page.id().into());
            match page {
                InternalPage::Settings => {
                    self.sync_settings_ui();
                    self.sync_menu_editor_ui();
                }
                InternalPage::Bookmarks => {
                    if let Some(library) = self.library() {
                        let filter = library.get_bookmarks_filter();
                        self.populate_bookmarks(filter.as_str());
                    }
                }
                InternalPage::History => {
                    if let Some(library) = self.library() {
                        let filter = library.get_history_filter();
                        self.populate_history(filter.as_str());
                    }
                }
                InternalPage::Downloads => {
                    if let Some(library) = self.library() {
                        let filter = library.get_downloads_filter();
                        self.populate_downloads(filter.as_str());
                    }
                }
                InternalPage::Notes => {
                    if let Some(library) = self.library() {
                        let filter = library.get_notes_filter();
                        self.populate_notes(filter.as_str());
                    }
                }
                InternalPage::Live => {
                    self.refresh_live_pages();
                }
                InternalPage::Schedule => self.sync_schedule_ui(),
            }
        }
        self.rebuild_tabs_model();
        self.sync_active(true);
        self.refresh_dialog();
        if let Some(browser) = self.browser() {
            browser.invoke_focus_content();
        }
    }

    /// Closes the active built-in chrome page and returns to the underlying workspace tab.
    pub(super) fn leave_internal_page(&self) {
        if self.active_internal_page.take().is_none() {
            return;
        }
        let target = self
            .active_tab_id()
            .filter(|&id| self.with_active_list(|list| list.get(id).is_some()))
            .or_else(|| self.with_active_list(|list| list.active_id().or_else(|| list.id_at(0))));
        if let Some(id) = target {
            self.select_tab(id);
        } else {
            self.new_tab();
        }
    }

    pub(super) fn reset_internal_page_ephemeral_ui(&self, page: InternalPage) {
        match page {
            InternalPage::Settings => {
                if let Some(settings_ui) = self.settings_ui() {
                    settings_ui.set_settings_status(SharedString::new());
                }
            }
            InternalPage::Bookmarks => {
                if let Some(library) = self.library() {
                    library.set_bookmarks_filter(SharedString::new());
                }
            }
            InternalPage::History => {
                if let Some(library) = self.library() {
                    library.set_history_filter(SharedString::new());
                }
            }
            InternalPage::Downloads => {
                if let Some(library) = self.library() {
                    library.set_downloads_filter(SharedString::new());
                }
            }
            InternalPage::Notes => {
                if let Some(library) = self.library() {
                    library.set_notes_filter(SharedString::new());
                }
            }
            InternalPage::Live => {
                if let Some(library) = self.library() {
                    library.set_live_pages_filter(SharedString::new());
                }
            }
            InternalPage::Schedule => self.reset_schedule_editor(),
        }
    }

    pub(super) fn next_lazy_id(&self) -> TabId {
        self.shared_tabs.borrow_mut().next_lazy_id()
    }

    pub(super) fn push_tab_row(&self, tab: TabId, url: &str) -> usize {
        let (len, row) = self.with_active_list_mut(|list| {
            list.push(tab, url);
            let entry = list.get(tab).expect("just pushed");
            (list.len(), self.to_tab_info(entry))
        });
        self.tabs.push(row);
        len
    }

    pub(super) fn push_lazy_tab_row(&self, tab: TabId, url: &str, title: &str) -> usize {
        let (len, row) = self.with_active_list_mut(|list| {
            list.push_lazy(tab, url, title);
            let entry = list.get(tab).expect("just pushed");
            (list.len(), self.to_tab_info(entry))
        });
        self.tabs.push(row);
        len
    }

    pub(super) fn push_pinned_tab_row(&self, tab: TabId, url: &str, home_url: &str) -> usize {
        let (index, len, row) = self.with_active_list_mut(|list| {
            let index = list.push_pinned(tab, url, home_url);
            let entry = &list.entries()[index];
            (index, list.len(), self.to_tab_info(entry))
        });
        self.tabs.insert(index, row);
        len
    }

    pub(super) fn push_lazy_pinned_tab_row(
        &self,
        tab: TabId,
        url: &str,
        title: &str,
        home_url: &str,
    ) -> usize {
        let (index, len, row) = self.with_active_list_mut(|list| {
            let index = list.push_lazy_pinned(tab, url, title, home_url);
            let entry = &list.entries()[index];
            (index, list.len(), self.to_tab_info(entry))
        });
        self.tabs.insert(index, row);
        len
    }

    pub(super) fn rebuild_tabs_model(&self) {
        let rows: Vec<TabInfo> = self.with_active_list(|list| {
            list.entries()
                .iter()
                .map(|e| self.to_tab_info(e))
                .collect()
        });
        self.tabs.set_vec(rows);
        self.rebuild_sidebar_pinned_rows();
    }

    pub(super) fn rebuild_sidebar_pinned_rows(&self) {
        let ws_id = self.active_workspace_id();
        let tree = self
            .workspaces
            .borrow()
            .get(&ws_id)
            .map(nitium_store::workspaces::Workspace::pinned_tree_entries)
            .unwrap_or_default();
        let collapsed = self.collapsed_folders.borrow();
        let entries: Vec<TabEntry> = self.with_active_list(|list| list.entries().to_vec());

        let is_ancestor_collapsed = |path: &str| -> bool {
            let mut acc = String::new();
            for seg in path.split('/') {
                if !acc.is_empty() {
                    acc.push('/');
                }
                acc.push_str(seg);
                if collapsed.contains(&format!("{ws_id}:{acc}")) {
                    return true;
                }
            }
            false
        };

        let mut rows = Vec::new();
        let mut matched_ids = HashSet::new();

        for item in tree {
            match item {
                PinnedTreeEntry::Folder { path, name, depth } => {
                    // Hide nested subfolders if any parent folder is collapsed.
                    if let Some((parent, _)) = path.rsplit_once('/')
                        && is_ancestor_collapsed(parent)
                    {
                        continue;
                    }
                    let is_collapsed = collapsed.contains(&format!("{ws_id}:{path}"));
                    rows.push(SidebarPinnedRow {
                        is_folder: true,
                        depth: depth as i32,
                        folder_path: path.into(),
                        folder_name: name.into(),
                        collapsed: is_collapsed,
                        tab: TabInfo::default(),
                    });
                }
                PinnedTreeEntry::Bookmark {
                    url,
                    folder_path,
                    depth,
                } => {
                    let Some(entry) = entries.iter().find(|e| {
                        e.pinned_home_url
                            .as_deref()
                            .map(input::without_fragment)
                            == Some(url.as_str())
                    }) else {
                        continue;
                    };
                    matched_ids.insert(entry.id);
                    if let Some(fp) = folder_path.as_deref()
                        && is_ancestor_collapsed(fp)
                    {
                        continue;
                    }
                    rows.push(SidebarPinnedRow {
                        is_folder: false,
                        depth: depth as i32,
                        folder_path: folder_path.unwrap_or_default().into(),
                        folder_name: SharedString::new(),
                        collapsed: false,
                        tab: self.to_tab_info(entry),
                    });
                }
            }
        }

        // Include any pinned tab not yet represented in the workspace tree at depth 0.
        for entry in entries.iter().filter(|e| e.is_pinned()) {
            if !matched_ids.contains(&entry.id) {
                rows.push(SidebarPinnedRow {
                    is_folder: false,
                    depth: 0,
                    folder_path: SharedString::new(),
                    folder_name: SharedString::new(),
                    collapsed: false,
                    tab: self.to_tab_info(entry),
                });
            }
        }

        self.sidebar_pinned_rows.set_vec(rows);
    }

    /// Quietly switches this window away from `pulled_tab` when another window pulls it.
    pub(super) fn fallback_from_pulled_tab(&self, pulled_tab: TabId) {
        if self.active_tab_id() != Some(pulled_tab) {
            return;
        }
        let ws_id = self.active_workspace_id();
        let mut peer_active = HashSet::new();
        peer_active.insert(pulled_tab);
        self.for_each_peer(|peer| {
            if peer.active_workspace_id() == ws_id
                && let Some(id) = peer.active_tab_id()
            {
                peer_active.insert(id);
            }
        });
        let fallback = self.with_active_list(|list| {
            list.entries()
                .iter()
                .find(|e| !peer_active.contains(&e.id))
                .or_else(|| list.entries().iter().find(|e| e.id != pulled_tab))
                .map(|e| e.id)
        });
        self.active_tab_id.set(None);
        if let Some(next_id) = fallback {
            self.select_tab(next_id);
        } else {
            self.new_tab();
        }
    }

    pub(super) fn select_tab(&self, tab: TabId) {
        let entry = self.with_active_list(|list| list.get(tab).cloned());
        let Some(entry) = entry else {
            return;
        };
        let active_changed = !self.is_active(tab) || self.active_internal_page.get().is_some();
        let ws_id = self.active_workspace_id();

        // If another window is currently displaying `tab`, pull it here by switching that
        // peer window quietly to a fallback tab first.
        let displaying_peers: Vec<u32> = {
            let mut ids = Vec::new();
            self.for_each_peer(|peer| {
                if peer.active_tab_id() == Some(tab) {
                    ids.push(peer.window_id);
                }
            });
            ids
        };
        for peer_id in displaying_peers {
            if let Some(peer) = self.find_peer(peer_id) {
                peer.fallback_from_pulled_tab(tab);
            }
        }

        if input::is_internal_url(&entry.url) {
            self.show_tab(tab, false);
            if active_changed {
                self.save_session();
                self.save_open_windows();
            }
            return;
        }

        let live_owner = self.shared_tabs.borrow().live_owner(tab);
        let can_transfer = self
            .engine
            .borrow()
            .as_ref()
            .is_some_and(|e| e.supports_tab_transfer());

        let actual_id = if entry.loaded
            && let Some(owner_id) = live_owner
            && owner_id != self.window_id
            && can_transfer
        {
            // Lossless tab pull: transfer ownership of the existing live WebView to this window
            // without closing or reloading the page. `show_tab` -> `engine.activate_tab(tab)`
            // re-routes frames and resizes the WebView to this window's viewport.
            if let Some(owner) = self.find_peer(owner_id) {
                owner.discard_tab_controls(tab);
            }
            self.shared_tabs
                .borrow_mut()
                .set_live_owner(tab, self.window_id);
            tab
        } else if !entry.loaded || live_owner != Some(self.window_id) {
            // Either lazy (not yet loaded) or the engine does not support lossless transfer:
            // release any remote live WebView and open the URL in this window's engine.
            if let Some(owner_id) = live_owner
                && owner_id != self.window_id
            {
                if let Some(owner) = self.find_peer(owner_id) {
                    owner.discard_tab_controls(tab);
                    owner.with_engine(|engine| engine.close_tab(tab));
                }
                self.shared_tabs.borrow_mut().clear_live_owner(tab);
            }

            let live_id = self
                .engine
                .borrow()
                .as_ref()
                .map(|e| e.open_tab(&entry.url, false));
            if let Some(live_id) = live_id {
                {
                    let mut shared = self.shared_tabs.borrow_mut();
                    let list = shared.list_mut(&ws_id);
                    list.replace_id(tab, live_id);
                    list.mark_loaded(live_id);
                    shared.replace_live_owner(tab, live_id, self.window_id);
                }
                self.rebuild_tabs_model();
                self.sync_peers_for_workspace(&ws_id);
                live_id
            } else {
                tab
            }
        } else {
            tab
        };

        self.show_tab(actual_id, true);
        if active_changed {
            self.save_session();
            self.save_open_windows();
        }
    }

    /// Brings `tab` to the front in this window. A blank tab gets the address bar's focus only
    /// when `address_if_blank` (tabs the user opened); any other tab focuses the page.
    pub(super) fn show_tab(&self, tab: TabId, address_if_blank: bool) {
        self.active_internal_page.set(None);
        self.flush_dirty_notes();
        // Per-page state of the tab being left must not leak into the next one.
        self.close_find();
        self.dismiss_popup();
        self.show_tooltip(None);
        self.set_ime_field(None);
        if let Some(w) = self.webview() {
            w.set_cursor("default".into());
        }

        let prev_active = self.active_tab_id();
        let Some(index) = self.with_active_list_mut(|list| list.select(tab)) else {
            return;
        };
        self.active_tab_id.set(Some(tab));
        {
            let now = Instant::now();
            let mut last = self.tab_last_active.borrow_mut();
            if let Some(prev) = prev_active {
                last.insert(prev, now);
            }
            last.insert(tab, now);
        }
        let (internal_page, note_id, entry_url) = self.with_active_list(|list| {
            let url = list.get(tab).map(|e| e.url.as_str()).unwrap_or("");
            (
                InternalPage::from_url(url),
                input::parse_note_id(url).map(str::to_string),
                url.to_string(),
            )
        });

        for i in 0..self.tabs.row_count() {
            let mut row = self.tabs.row_data(i).expect("row in range");
            let active = i == index;
            if row.active != active {
                row.active = active;
                self.tabs.set_row_data(i, row);
            }
        }
        self.rebuild_sidebar_pinned_rows();
        self.clear_suggestions();

        if let Some(page) = internal_page {
            if let Some(browser) = self.browser() {
                browser.set_active_page(page.id().into());
                match page {
                    InternalPage::Settings => self.sync_settings_ui(),
                    InternalPage::Bookmarks => {
                        if let Some(library) = self.library() {
                            let filter = library.get_bookmarks_filter();
                            self.populate_bookmarks(filter.as_str());
                        }
                    }
                    InternalPage::History => {
                        if let Some(library) = self.library() {
                            let filter = library.get_history_filter();
                            self.populate_history(filter.as_str());
                        }
                    }
                    InternalPage::Downloads => {
                        if let Some(library) = self.library() {
                            let filter = library.get_downloads_filter();
                            self.populate_downloads(filter.as_str());
                        }
                    }
                    InternalPage::Notes => {
                        if let Some(library) = self.library() {
                            let filter = library.get_notes_filter();
                            self.populate_notes(filter.as_str());
                        }
                    }
                    InternalPage::Live => {
                        self.refresh_live_pages();
                    }
                    InternalPage::Schedule => self.sync_schedule_ui(),
                }
            }
            self.sync_active(true);
            self.refresh_dialog();
            if let Some(browser) = self.browser() {
                browser.invoke_focus_content();
            }
            return;
        }

        if let Some(note_id) = note_id {
            self.sync_note_editor_ui(&note_id);
            self.sync_active(true);
            self.refresh_dialog();
            return;
        }

        if input::display_url(&entry_url).is_empty() {
            if let Some(browser) = self.browser() {
                browser.set_active_page("start".into());
            }
            self.with_engine(|engine| engine.activate_tab(tab));
            self.populate_start_page();
            self.sync_active(true);
            self.refresh_dialog();
            if let Some(browser) = self.browser() {
                browser.invoke_focus_content();
            }
            return;
        }
        if self.should_open_in_image_viewer(&entry_url) {
            self.open_image_viewer(&entry_url);
            self.sync_active(true);
            self.refresh_dialog();
            if let Some(browser) = self.browser() {
                browser.invoke_focus_content();
            }
            return;
        }

        if let Some(browser) = self.browser() {
            browser.set_active_page(SharedString::new());
        }
        self.with_engine(|engine| engine.activate_tab(tab));
        self.sync_active(true);
        self.refresh_dialog();

        if let Some(browser) = self.browser() {
            if address_if_blank && input::display_url(&entry_url).is_empty() {
                browser.invoke_focus_address();
            } else {
                browser.invoke_focus_content();
            }
        }
    }

    /// Unloads background unpinned tabs owned by this window that have been inactive longer than
    /// `tab_discard_timeout`, converting them back into lazy tabs to free renderer memory.
    /// They reload transparently when selected again.
    pub(super) fn discard_idle_tabs(&self) {
        let Some(timeout) = self.tab_discard_timeout else {
            return;
        };
        let now = Instant::now();

        let candidates: Vec<(String, TabId)> = {
            let last = self.tab_last_active.borrow();
            let shared = self.shared_tabs.borrow();
            shared
                .tabs_owned_by(self.window_id)
                .into_iter()
                .filter(|(_, tab_id)| !self.is_active(*tab_id))
                .filter(|(ws_id, tab_id)| {
                    shared
                        .list(ws_id)
                        .and_then(|list| list.get(*tab_id))
                        .is_some_and(|t| t.loaded && !t.is_pinned() && !t.url.is_empty())
                })
                .filter(|(_, tab_id)| {
                    last.get(tab_id)
                        .is_some_and(|seen| now.duration_since(*seen) >= timeout)
                })
                .collect()
        };

        let mut affected_workspaces = HashSet::new();
        for (ws_id, old_id) in candidates {
            let lazy_id = self.next_lazy_id();
            let discarded = {
                let mut shared = self.shared_tabs.borrow_mut();
                let list = shared.list_mut(&ws_id);
                let was_active = list.get(old_id).is_some_and(|t| t.active);
                if was_active {
                    list.update(old_id, |t| t.active = false);
                }
                let idx = list.discard_to_lazy(old_id, lazy_id);
                if was_active && idx.is_some() {
                    list.update(lazy_id, |t| t.active = true);
                }
                if idx.is_some() {
                    shared.clear_live_owner(old_id);
                    true
                } else {
                    false
                }
            };
            if discarded {
                self.discard_tab_controls(old_id);
                self.with_engine(|engine| engine.close_tab(old_id));
                affected_workspaces.insert(ws_id);
            }
        }

        let active_ws = self.active_workspace_id();
        for ws_id in affected_workspaces {
            if ws_id == active_ws {
                self.rebuild_tabs_model();
            }
            self.sync_peers_for_workspace(&ws_id);
        }
    }

    pub(super) fn discard_tab_controls(&self, tab: TabId) {
        self.tab_last_active.borrow_mut().remove(&tab);
        // Questions from a closed/detached page can no longer be answered; dropping them dismisses them.
        self.dialogs
            .borrow_mut()
            .retain(|(owner, _)| *owner != DialogOwner::Tab(tab));
        self.file_pickers.borrow_mut().retain(|(owner, _)| *owner != tab);
        let asked_by_tab = self
            .color_picker
            .borrow()
            .as_ref()
            .is_some_and(|(owner, _)| *owner == tab);
        if asked_by_tab {
            self.answer_color_picker(None);
        }
    }

    pub(super) fn close_tab(&self, tab: TabId) {
        let snapshot = {
            let shared = self.shared_tabs.borrow();
            shared.find_tab(tab).map(|(ws_id, entry)| {
                (
                    ws_id.to_string(),
                    entry.loaded,
                    shared.live_owner(tab),
                )
            })
        };
        let Some((ws_id, is_loaded, live_owner)) = snapshot else {
            return;
        };

        let in_this_workspace = ws_id == self.active_workspace_id();
        let was_active_here = self.is_active(tab);
        let outcome = self
            .shared_tabs
            .borrow_mut()
            .list_mut(&ws_id)
            .close(tab);

        match outcome {
            CloseOutcome::NotFound => {}
            CloseOutcome::ResetPinned { id, home_url } => {
                if is_loaded {
                    if let Some(owner_id) = live_owner {
                        if owner_id == self.window_id {
                            if was_active_here {
                                self.close_find();
                                self.with_engine(|engine| engine.load_url(&home_url));
                            } else {
                                let prev_active = self.active_tab_id().filter(|&prev| {
                                    self.shared_tabs.borrow().live_owner(prev)
                                        == Some(self.window_id)
                                });
                                self.with_engine(|engine| {
                                    engine.activate_tab(id);
                                    engine.load_url(&home_url);
                                    if let Some(prev) = prev_active {
                                        engine.activate_tab(prev);
                                    }
                                });
                            }
                        } else if let Some(owner) = self.find_peer(owner_id) {
                            let owner_active = owner.is_active(id);
                            if owner_active {
                                owner.close_find();
                                owner.with_engine(|engine| engine.load_url(&home_url));
                            } else {
                                let prev_active = owner.active_tab_id().filter(|&prev| {
                                    owner.shared_tabs.borrow().live_owner(prev) == Some(owner_id)
                                });
                                owner.with_engine(|engine| {
                                    engine.activate_tab(id);
                                    engine.load_url(&home_url);
                                    if let Some(prev) = prev_active {
                                        engine.activate_tab(prev);
                                    }
                                });
                            }
                        }
                    }
                }
                self.update_row(id, |entry| entry.url = home_url);
                if was_active_here {
                    self.sync_active(true);
                }
                self.save_workspace_session(&ws_id);
                if in_this_workspace {
                    self.focus_page();
                }
            }
            CloseOutcome::PinnedAtHome(_) => {
                if in_this_workspace {
                    self.focus_page();
                }
            }
            CloseOutcome::LastClosed | CloseOutcome::StayedActive | CloseOutcome::SelectNext(_) => {
                self.shared_tabs.borrow_mut().clear_live_owner(tab);
                if is_loaded {
                    match live_owner {
                        Some(owner_id) if owner_id == self.window_id => {
                            self.discard_tab_controls(tab);
                            self.with_engine(|engine| engine.close_tab(tab));
                        }
                        Some(owner_id) => {
                            if let Some(owner) = self.find_peer(owner_id) {
                                owner.discard_tab_controls(tab);
                                owner.with_engine(|engine| engine.close_tab(tab));
                            }
                        }
                        None => {
                            self.discard_tab_controls(tab);
                        }
                    }
                } else {
                    self.discard_tab_controls(tab);
                }

                // Collect any peer windows that were displaying the closed tab.
                let affected_peers: Vec<u32> = {
                    let mut ids = Vec::new();
                    self.for_each_peer(|peer| {
                        if peer.active_tab_id() == Some(tab) {
                            ids.push(peer.window_id);
                        }
                    });
                    ids
                };

                if in_this_workspace {
                    self.rebuild_tabs_model();
                }
                self.sync_workspaces();
                self.sync_peers_for_workspace(&ws_id);

                // Handle this window if it was showing the closed tab.
                if was_active_here {
                    self.active_tab_id.set(None);
                    match outcome {
                        CloseOutcome::LastClosed => {
                            if self.live_window_count() <= 1 {
                                self.save_workspace_session(&ws_id);
                                let _ = slint::quit_event_loop();
                                return;
                            }
                            self.new_tab();
                        }
                        CloseOutcome::SelectNext(next_id) => {
                            self.select_tab(next_id);
                        }
                        CloseOutcome::StayedActive => {
                            let fallback = self.with_active_list(|list| {
                                list.active_id().or_else(|| list.id_at(0))
                            });
                            if let Some(next_id) = fallback {
                                self.select_tab(next_id);
                            } else {
                                self.new_tab();
                            }
                        }
                        CloseOutcome::NotFound
                        | CloseOutcome::ResetPinned { .. }
                        | CloseOutcome::PinnedAtHome(_) => unreachable!(),
                    }
                } else {
                    if let CloseOutcome::SelectNext(next_id) = outcome {
                        self.shared_tabs
                            .borrow_mut()
                            .list_mut(&ws_id)
                            .select(next_id);
                    }
                    self.save_workspace_session(&ws_id);
                    if in_this_workspace {
                        self.focus_page();
                    }
                }

                // Switch any peer windows that were displaying the closed tab to a fallback.
                for peer_id in affected_peers {
                    if let Some(peer) = self.find_peer(peer_id) {
                        peer.active_tab_id.set(None);
                        peer.activate_current_workspace_tab();
                    }
                }
            }
        }
    }

    pub(super) fn toggle_pin_tab(&self, tab: TabId) {
        let old_home_url = self.with_active_list(|list| {
            list.get(tab)
                .and_then(|entry| entry.pinned_home_url.clone())
        });
        let Some(outcome) = self.with_active_list_mut(|list| list.toggle_pin(tab)) else {
            return;
        };
        let home_url_change = match outcome {
            PinOutcome::Pinned { .. } => self
                .with_active_list(|list| {
                    list.get(tab)
                        .and_then(|entry| entry.pinned_home_url.clone())
                })
                .map(|url| (true, url)),
            PinOutcome::Unpinned { .. } => old_home_url.map(|url| (false, url)),
        };
        let active_id = self.active_workspace_id();
        if let Some((pinned, home_url)) = home_url_change {
            let (custom_title, note) = self
                .with_active_list(|list| {
                    list.get(tab)
                        .map(|entry| (entry.custom_title.clone(), entry.note.clone()))
                })
                .unwrap_or((None, None));
            {
                let mut workspaces = self.workspaces.borrow_mut();
                if let Some(ws) = workspaces.get_mut(&active_id) {
                    if pinned {
                        ws.add_pinned_with_meta(&home_url, custom_title, note);
                    } else {
                        ws.remove_pinned(&home_url);
                    }
                }
            }
            self.save_workspace_and_sync_peers(&active_id);
        } else {
            self.sync_peers_for_workspace(&active_id);
        }
        self.rebuild_tabs_model();
        self.sync_active(false);
        self.save_session();
    }

    pub(super) fn toggle_pin_active_tab(&self) {
        if let Some(id) = self.active_tab_id() {
            self.toggle_pin_tab(id);
        }
    }

    pub(super) fn update_tab_meta(&self, tab: TabId, custom_title: &str, note: &str) {
        let title_opt = Some(custom_title.trim().to_string()).filter(|s| !s.is_empty());
        let note_opt = Some(note.trim().to_string()).filter(|s| !s.is_empty());
        if !self.with_active_list_mut(|list| list.set_tab_meta(tab, title_opt.clone(), note_opt.clone()))
        {
            return;
        }
        let pinned_home = self.with_active_list(|list| {
            list.get(tab).and_then(|e| e.pinned_home_url.clone())
        });
        let active_id = self.active_workspace_id();
        if let Some(home_url) = pinned_home {
            {
                let mut workspaces = self.workspaces.borrow_mut();
                if let Some(ws) = workspaces.get_mut(&active_id) {
                    ws.set_pinned_meta(&home_url, title_opt, note_opt);
                }
            }
            self.save_workspace_and_sync_peers(&active_id);
        } else {
            self.sync_peers_for_workspace(&active_id);
        }
        self.rebuild_tabs_model();
        self.sync_active(false);
        self.save_session();
    }

    pub(super) fn reload_tab(&self, tab: TabId) {
        if self.active_tab_id() != Some(tab) {
            self.select_tab(tab);
        }
        self.with_web_engine(|engine| engine.reload());
    }

    pub(super) fn duplicate_tab(&self, tab: TabId) {
        let Some(url) = self.with_active_list(|list| list.get(tab).map(|entry| entry.url.clone()))
        else {
            return;
        };
        if let Some(note_id) = nitium_core::input::parse_note_id(&url) {
            self.open_note_by_id(note_id, true);
        } else if let Some(page) = InternalPage::from_url(&url) {
            self.open_internal_page(page);
        } else {
            self.open_tab(&url, true);
        }
    }

    pub(super) fn close_other_tabs(&self, keep: TabId) {
        let to_close: Vec<TabId> = self.with_active_list(|list| {
            list.entries()
                .iter()
                .filter(|e| e.id != keep && !e.is_pinned())
                .map(|e| e.id)
                .collect()
        });
        if to_close.is_empty() {
            return;
        }
        if self.active_tab_id() != Some(keep) {
            self.select_tab(keep);
        }
        for id in to_close {
            self.close_tab(id);
        }
    }

    pub(super) fn toggle_folder(&self, folder_path: &str) {
        let ws_id = self.active_workspace_id();
        let key = format!("{ws_id}:{folder_path}");
        {
            let mut collapsed = self.collapsed_folders.borrow_mut();
            if !collapsed.remove(&key) {
                collapsed.insert(key);
            }
        }
        self.rebuild_sidebar_pinned_rows();
    }

    pub(super) fn create_folder(&self, name: &str) {
        self.create_subfolder("", name);
    }

    pub(super) fn create_subfolder(&self, parent_path: &str, name: &str) {
        let parent = {
            let t = parent_path.trim();
            if t.is_empty() { None } else { Some(t) }
        };
        let active_id = {
            let active_id = self.active_workspace_id();
            let mut workspaces = self.workspaces.borrow_mut();
            let created = workspaces
                .get_mut(&active_id)
                .and_then(|ws| ws.create_folder_in(parent, name));
            if created.is_none() {
                return;
            }
            active_id
        };
        // Expand parent folder so the new subfolder is immediately visible.
        if let Some(p) = parent {
            self.collapsed_folders
                .borrow_mut()
                .remove(&format!("{active_id}:{p}"));
        }
        self.save_workspace_and_sync_peers(&active_id);
        self.rebuild_sidebar_pinned_rows();
    }

    pub(super) fn move_folder(&self, src_path: &str, dest_parent_path: &str) {
        let dest = {
            let t = dest_parent_path.trim();
            if t.is_empty() { None } else { Some(t) }
        };
        let (active_id, new_path) = {
            let active_id = self.active_workspace_id();
            let mut workspaces = self.workspaces.borrow_mut();
            let Some(new_path) = workspaces
                .get_mut(&active_id)
                .and_then(|ws| ws.move_folder(src_path, dest))
            else {
                return;
            };
            (active_id, new_path)
        };

        // Expand destination parent and migrate any collapsed-state keys under `src_path`.
        {
            let mut collapsed = self.collapsed_folders.borrow_mut();
            if let Some(p) = dest {
                collapsed.remove(&format!("{active_id}:{p}"));
            }
            let old_prefix = format!("{active_id}:{src_path}");
            let old_child_prefix = format!("{old_prefix}/");
            let new_prefix = format!("{active_id}:{new_path}");
            let migrated: Vec<(String, String)> = collapsed
                .iter()
                .filter_map(|k| {
                    if k == &old_prefix {
                        Some((k.clone(), new_prefix.clone()))
                    } else if let Some(rest) = k.strip_prefix(&old_child_prefix) {
                        Some((k.clone(), format!("{new_prefix}/{rest}")))
                    } else {
                        None
                    }
                })
                .collect();
            for (old_k, new_k) in migrated {
                collapsed.remove(&old_k);
                collapsed.insert(new_k);
            }
        }

        self.save_workspace_and_sync_peers(&active_id);
        self.rebuild_tabs_model();
    }

    pub(super) fn rename_folder(&self, folder_path: &str, new_name: &str) {
        let active_id = {
            let active_id = self.active_workspace_id();
            let mut workspaces = self.workspaces.borrow_mut();
            let changed = workspaces
                .get_mut(&active_id)
                .is_some_and(|ws| ws.rename_folder(folder_path, new_name));
            if !changed {
                return;
            }
            active_id
        };
        self.save_workspace_and_sync_peers(&active_id);
        self.rebuild_sidebar_pinned_rows();
    }

    pub(super) fn delete_folder(&self, folder_path: &str) {
        let active_id = {
            let active_id = self.active_workspace_id();
            let mut workspaces = self.workspaces.borrow_mut();
            let changed = workspaces
                .get_mut(&active_id)
                .is_some_and(|ws| ws.delete_folder(folder_path));
            if !changed {
                return;
            }
            active_id
        };
        self.save_workspace_and_sync_peers(&active_id);
        self.rebuild_tabs_model();
    }

    pub(super) fn move_tab_to_folder(&self, tab: TabId, folder_path: &str) {
        // If an unpinned tab is dropped onto a folder, pin it first so it lives in the workspace.
        let already_pinned =
            self.with_active_list(|list| list.get(tab).is_some_and(TabEntry::is_pinned));
        if !already_pinned {
            self.toggle_pin_tab(tab);
        }
        let Some(home_url) =
            self.with_active_list(|list| list.get(tab).and_then(|e| e.pinned_home_url.clone()))
        else {
            return;
        };
        let target = if folder_path.trim().is_empty() {
            None
        } else {
            Some(folder_path)
        };
        let active_id = {
            let active_id = self.active_workspace_id();
            let mut workspaces = self.workspaces.borrow_mut();
            if let Some(ws) = workspaces.get_mut(&active_id) {
                ws.move_pinned_to_folder(&home_url, target);
            }
            active_id
        };
        // Expand destination folder so the moved tab is immediately visible.
        if let Some(fp) = target {
            self.collapsed_folders
                .borrow_mut()
                .remove(&format!("{active_id}:{fp}"));
        }
        self.save_workspace_and_sync_peers(&active_id);
        self.rebuild_tabs_model();
        self.save_session();
    }

    pub(super) fn reorder_tab(&self, dragged: TabId, target: TabId) {
        if dragged == target {
            return;
        }
        let info = self.with_active_list(|list| {
            let src = list.get(dragged);
            let dst = list.get(target);
            match (src, dst) {
                (Some(s), Some(d)) => Some((
                    s.is_pinned(),
                    s.pinned_home_url.clone(),
                    d.is_pinned(),
                    d.pinned_home_url.clone(),
                )),
                _ => None,
            }
        });
        let Some((src_pinned, mut src_home, dst_pinned, dst_home)) = info else {
            return;
        };

        // Dragging an unpinned tab onto a pinned tab pins it and places it there.
        if !src_pinned && dst_pinned {
            self.toggle_pin_tab(dragged);
            src_home = self.with_active_list(|list| {
                list.get(dragged).and_then(|e| e.pinned_home_url.clone())
            });
        } else if src_pinned && !dst_pinned {
            // Dragging a pinned tab onto the unpinned area unpins it.
            self.toggle_pin_tab(dragged);
        }

        let moved = self.with_active_list_mut(|list| list.move_tab(dragged, target));
        let active_id = self.active_workspace_id();
        if dst_pinned
            && let (Some(sh), Some(dh)) = (src_home.as_deref(), dst_home.as_deref())
        {
            {
                let mut workspaces = self.workspaces.borrow_mut();
                if let Some(ws) = workspaces.get_mut(&active_id) {
                    ws.reorder_pinned(sh, dh);
                }
            }
            self.save_workspace_and_sync_peers(&active_id);
            self.rebuild_tabs_model();
            self.save_session();
            return;
        }
        if moved {
            self.rebuild_tabs_model();
            self.sync_peers_for_workspace(&active_id);
            self.save_session();
        }
    }

    pub(super) fn toggle_sidebar(&self) {
        if let Some(browser) = self.browser() {
            browser.set_sidebar_open(!browser.get_sidebar_open());
        }
    }

    pub(super) fn select_relative(&self, delta: isize) {
        let current = self.active_tab_id();
        let next = self.with_active_list(|list| {
            let len = list.len();
            if len == 0 {
                return None;
            }
            let cur_idx = current
                .and_then(|id| list.index_of(id))
                .or_else(|| list.active_index())
                .unwrap_or(0) as isize;
            let next_idx = (cur_idx + delta).rem_euclid(len as isize) as usize;
            list.id_at(next_idx)
        });
        if let Some(id) = next {
            self.select_tab(id);
        }
    }

    pub(super) fn select_index(&self, index: usize) {
        let next = self.with_active_list(|list| list.id_at(index));
        if let Some(id) = next {
            self.select_tab(id);
        }
    }

    pub(super) fn reopen_closed_tab(&self) {
        let url = self.with_active_list_mut(|list| list.pop_closed_url());
        if let Some(url) = url {
            self.open_tab(&url, true);
        }
    }

    pub(super) fn to_tab_info(&self, entry: &TabEntry) -> TabInfo {
        let favicon = self.resolve_favicon(&entry.url);
        let has_favicon = favicon.is_some();
        let bm = self.bookmarks.borrow().get(&entry.url).cloned();
        let bm_title = bm
            .as_ref()
            .map(|b| b.title.trim())
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let bm_note = bm.and_then(|b| b.note).unwrap_or_default();
        // Cascade display title: tab custom title > bookmark title > page title.
        let display_title = entry
            .custom_title
            .as_deref()
            .or(bm_title.as_deref())
            .unwrap_or(entry.title.as_str());
        let has_note = entry.note.is_some() || !bm_note.is_empty();
        TabInfo {
            id: entry.id as i32,
            title: display_title.into(),
            url: entry.url.as_str().into(),
            loading: entry.loading,
            active: self.active_internal_page.get().is_none() && self.is_active(entry.id),
            can_go_back: entry.can_go_back,
            can_go_forward: entry.can_go_forward,
            pinned: entry.is_pinned(),
            is_note: input::parse_note_id(&entry.url).is_some(),
            has_favicon,
            favicon: favicon.unwrap_or_default(),
            custom_title: entry.custom_title.as_deref().unwrap_or("").into(),
            note: entry.note.as_deref().unwrap_or("").into(),
            has_note,
            bookmark_note: bm_note.into(),
            audible: entry.audible,
            muted: entry.muted,
        }
    }
}
