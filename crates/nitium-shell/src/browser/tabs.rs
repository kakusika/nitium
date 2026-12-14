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
            if activate {
                self.open_internal_page(page);
            } else {
                let id = self.next_lazy_id();
                self.push_lazy_tab_row(id, page.url(), page.title());
                self.sync_workspaces();
                self.save_session();
            }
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
        let is_only_tab = self.push_tab_row(tab, url) == 1;
        self.sync_workspaces();
        if activate || is_only_tab {
            self.select_tab(tab);
        } else {
            self.save_session();
        }
    }

    /// Switches to an existing tab for `page`, or opens a new internal tab for it.
    pub(super) fn open_internal_page(&self, page: InternalPage) {
        if let Some(existing_id) = self.tab_list.borrow().find_internal_page(page) {
            self.select_tab(existing_id);
            return;
        }
        self.reset_internal_page_ephemeral_ui(page);
        let id = self.next_lazy_id();
        self.push_lazy_tab_row(id, page.url(), page.title());
        self.sync_workspaces();
        self.select_tab(id);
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
        }
    }

    pub(super) fn next_lazy_id(&self) -> TabId {
        let id = self.lazy_id_counter.get();
        self.lazy_id_counter.set(id + 1);
        id
    }

    pub(super) fn push_tab_row(&self, tab: TabId, url: &str) -> usize {
        let mut list = self.tab_list.borrow_mut();
        list.push(tab, url);
        let entry = list.get(tab).expect("just pushed");
        self.tabs.push(self.to_tab_info(entry));
        list.len()
    }

    pub(super) fn push_lazy_tab_row(&self, tab: TabId, url: &str, title: &str) -> usize {
        let mut list = self.tab_list.borrow_mut();
        list.push_lazy(tab, url, title);
        let entry = list.get(tab).expect("just pushed");
        self.tabs.push(self.to_tab_info(entry));
        list.len()
    }

    pub(super) fn push_pinned_tab_row(&self, tab: TabId, url: &str, home_url: &str) -> usize {
        let mut list = self.tab_list.borrow_mut();
        let index = list.push_pinned(tab, url, home_url);
        let entry = &list.entries()[index];
        self.tabs.insert(index, self.to_tab_info(entry));
        list.len()
    }

    pub(super) fn push_lazy_pinned_tab_row(
        &self,
        tab: TabId,
        url: &str,
        title: &str,
        home_url: &str,
    ) -> usize {
        let mut list = self.tab_list.borrow_mut();
        let index = list.push_lazy_pinned(tab, url, title, home_url);
        let entry = &list.entries()[index];
        self.tabs.insert(index, self.to_tab_info(entry));
        list.len()
    }

    pub(super) fn rebuild_tabs_model(&self) {
        let rows: Vec<TabInfo> = self
            .tab_list
            .borrow()
            .entries()
            .iter()
            .map(|e| self.to_tab_info(e))
            .collect();
        self.tabs.set_vec(rows);
        self.rebuild_sidebar_pinned_rows();
    }

    pub(super) fn rebuild_sidebar_pinned_rows(&self) {
        let (ws_id, tree) = {
            let ws = self.workspaces.borrow();
            (ws.active_id().to_string(), ws.active().pinned_tree_entries())
        };
        let collapsed = self.collapsed_folders.borrow();
        let list = self.tab_list.borrow();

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
                    let Some(entry) = list.entries().iter().find(|e| {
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
        for entry in list.entries().iter().filter(|e| e.is_pinned()) {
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

    pub(super) fn select_tab(&self, tab: TabId) {
        let entry = self.tab_list.borrow().get(tab).cloned();
        let Some(entry) = entry else {
            return;
        };
        let active_changed = !entry.active;
        if input::is_internal_url(&entry.url) {
            self.show_tab(tab, false);
            if active_changed {
                self.save_session();
            }
            return;
        }
        let actual_id = if !entry.loaded {
            let live_id = self
                .engine
                .borrow()
                .as_ref()
                .map(|e| e.open_tab(&entry.url, false));
            if let Some(live_id) = live_id {
                let mut list = self.tab_list.borrow_mut();
                list.replace_id(tab, live_id);
                list.mark_loaded(live_id);
                drop(list);
                for i in 0..self.tabs.row_count() {
                    let mut row = self.tabs.row_data(i).expect("row in range");
                    if row.id == tab as i32 {
                        row.id = live_id as i32;
                        self.tabs.set_row_data(i, row);
                        break;
                    }
                }
                self.rebuild_sidebar_pinned_rows();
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
        }
    }

    /// Brings `tab` to the front. A blank tab gets the address bar's focus only when
    /// `address_if_blank` (tabs the user opened); any other tab focuses the page.
    pub(super) fn show_tab(&self, tab: TabId, address_if_blank: bool) {
        self.flush_dirty_notes();
        // Per-page state of the tab being left must not leak into the next one.
        self.close_find();
        self.dismiss_popup();
        self.show_tooltip(None);
        self.set_ime_field(None);
        if let Some(w) = self.webview() {
            w.set_cursor("default".into());
        }

        let prev_active = self.tab_list.borrow().active().map(|t| t.id);
        let Some(index) = self.tab_list.borrow_mut().select(tab) else {
            return;
        };
        {
            let now = Instant::now();
            let mut last = self.tab_last_active.borrow_mut();
            if let Some(prev) = prev_active {
                last.insert(prev, now);
            }
            last.insert(tab, now);
        }
        let (internal_page, note_id) = {
            let list = self.tab_list.borrow();
            let url = list.get(tab).map(|e| e.url.as_str()).unwrap_or("");
            (
                InternalPage::from_url(url),
                input::parse_note_id(url).map(str::to_string),
            )
        };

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

        let row = self.tabs.row_data(index).expect("row in range");
        let row_url = row.url.to_string();
        if input::display_url(&row_url).is_empty() {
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
        if self.should_open_in_image_viewer(&row_url) {
            self.open_image_viewer(&row_url);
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
            if address_if_blank && input::display_url(row.url.as_str()).is_empty() {
                browser.invoke_focus_address();
            } else {
                browser.invoke_focus_content();
            }
        }
    }

    /// Unloads background unpinned tabs that have been inactive longer than
    /// `tab_discard_timeout`, converting them back into lazy tabs to free Chromium
    /// renderer memory. They reload transparently when selected again.
    pub(super) fn discard_idle_tabs(&self) {
        let Some(timeout) = self.tab_discard_timeout else {
            return;
        };
        let now = Instant::now();

        // 1. Collect eligible loaded background tabs in the active workspace.
        let active_candidates: Vec<TabId> = {
            let last = self.tab_last_active.borrow();
            self.tab_list
                .borrow()
                .entries()
                .iter()
                .filter(|t| t.loaded && !t.active && !t.is_pinned() && !t.url.is_empty())
                .filter(|t| {
                    last.get(&t.id)
                        .is_some_and(|seen| now.duration_since(*seen) >= timeout)
                })
                .map(|t| t.id)
                .collect()
        };
        for old_id in active_candidates {
            let lazy_id = self.next_lazy_id();
            let discarded_idx = self.tab_list.borrow_mut().discard_to_lazy(old_id, lazy_id);
            if let Some(idx) = discarded_idx {
                self.discard_tab_controls(old_id);
                self.with_engine(|engine| engine.close_tab(old_id));
                if let Some(mut row) = self.tabs.row_data(idx) {
                    row.id = lazy_id as i32;
                    row.loading = false;
                    self.tabs.set_row_data(idx, row);
                }
            }
        }

        // 2. Also discard eligible loaded tabs living in inactive workspaces.
        let inactive_candidates: Vec<(String, TabId)> = {
            let last = self.tab_last_active.borrow();
            let inactive = self.inactive_tabs.borrow();
            inactive
                .iter()
                .flat_map(|(ws_id, list)| {
                    list.entries()
                        .iter()
                        .filter(|t| t.loaded && !t.is_pinned() && !t.url.is_empty())
                        .filter(|t| {
                            last.get(&t.id)
                                .is_some_and(|seen| now.duration_since(*seen) >= timeout)
                        })
                        .map(move |t| (ws_id.clone(), t.id))
                })
                .collect()
        };
        for (ws_id, old_id) in inactive_candidates {
            let lazy_id = self.next_lazy_id();
            let discarded = self
                .inactive_tabs
                .borrow_mut()
                .get_mut(&ws_id)
                .and_then(|list| {
                    // Inactive workspace tabs may still have `active = true` as their remembered
                    // selection; clear `active` temporarily so `discard_to_lazy` can unload them,
                    // then restore the active marker on the lazy tab.
                    let was_active = list.get(old_id).is_some_and(|t| t.active);
                    if was_active {
                        list.update(old_id, |t| t.active = false);
                    }
                    let idx = list.discard_to_lazy(old_id, lazy_id);
                    if was_active && idx.is_some() {
                        list.update(lazy_id, |t| t.active = true);
                    }
                    idx
                })
                .is_some();
            if discarded {
                self.discard_tab_controls(old_id);
                self.with_engine(|engine| engine.close_tab(old_id));
            }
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
            let list = self.tab_list.borrow();
            list.index_of(tab).map(|index| {
                let entry = &list.entries()[index];
                (index, entry.loaded, entry.active)
            })
        };
        let Some((index, is_loaded, was_active)) = snapshot else {
            self.close_inactive_tab(tab);
            return;
        };
        let outcome = self.tab_list.borrow_mut().close(tab);

        match outcome {
            CloseOutcome::NotFound => {}
            CloseOutcome::ResetPinned { id, home_url } => {
                if is_loaded {
                    if was_active {
                        self.close_find();
                        self.with_engine(|engine| engine.load_url(&home_url));
                    } else {
                        let prev_active = self.active_tab_id().filter(|&prev| {
                            self.tab_list.borrow().get(prev).is_some_and(|e| e.loaded)
                        });
                        self.with_engine(|engine| {
                            engine.activate_tab(id);
                            engine.load_url(&home_url);
                            if let Some(prev) = prev_active {
                                engine.activate_tab(prev);
                            }
                        });
                    }
                }
                self.update_row(id, |entry| entry.url = home_url);
                if was_active {
                    self.sync_active(true);
                }
                self.save_session();
                self.focus_page();
            }
            CloseOutcome::PinnedAtHome(_) => {
                self.focus_page();
            }
            CloseOutcome::LastClosed | CloseOutcome::StayedActive | CloseOutcome::SelectNext(_) => {
                self.discard_tab_controls(tab);
                if is_loaded {
                    self.with_engine(|engine| engine.close_tab(tab));
                }
                self.tabs.remove(index);
                self.sync_workspaces();

                match outcome {
                    CloseOutcome::LastClosed => {
                        self.save_session();
                        let _ = slint::quit_event_loop();
                    }
                    CloseOutcome::StayedActive => {
                        self.save_session();
                        self.focus_page();
                    }
                    CloseOutcome::SelectNext(next_id) => {
                        self.select_tab(next_id);
                    }
                    CloseOutcome::NotFound
                    | CloseOutcome::ResetPinned { .. }
                    | CloseOutcome::PinnedAtHome(_) => unreachable!(),
                }
            }
        }
    }

    pub(super) fn close_inactive_tab(&self, tab: TabId) {
        let closed = {
            let mut inactive = self.inactive_tabs.borrow_mut();
            let Some((ws_id, list)) = inactive
                .iter_mut()
                .find(|(_, list)| list.index_of(tab).is_some())
                .map(|(id, list)| (id.clone(), list))
            else {
                return;
            };
            let is_loaded = list.is_loaded(tab);
            let outcome = list.close(tab);
            match outcome {
                CloseOutcome::NotFound | CloseOutcome::PinnedAtHome(_) => None,
                CloseOutcome::ResetPinned { home_url, .. } => {
                    if !is_loaded {
                        list.update(tab, |entry| entry.url = home_url);
                    }
                    Some((ws_id, false, false))
                }
                CloseOutcome::LastClosed
                | CloseOutcome::StayedActive
                | CloseOutcome::SelectNext(_) => {
                    if let CloseOutcome::SelectNext(next_id) = outcome {
                        list.select(next_id);
                    }
                    Some((ws_id, is_loaded, true))
                }
            }
        };
        let Some((ws_id, is_loaded, removed)) = closed else {
            return;
        };
        if removed {
            self.discard_tab_controls(tab);
            if is_loaded {
                self.with_engine(|engine| engine.close_tab(tab));
            }
            self.sync_workspaces();
        }
        self.save_inactive_session(&ws_id);
    }

    pub(super) fn toggle_pin_tab(&self, tab: TabId) {
        let old_home_url = self
            .tab_list
            .borrow()
            .get(tab)
            .and_then(|entry| entry.pinned_home_url.clone());
        let Some(outcome) = self.tab_list.borrow_mut().toggle_pin(tab) else {
            return;
        };
        let home_url_change = match outcome {
            PinOutcome::Pinned { .. } => self
                .tab_list
                .borrow()
                .get(tab)
                .and_then(|entry| entry.pinned_home_url.clone())
                .map(|url| (true, url)),
            PinOutcome::Unpinned { .. } => old_home_url.map(|url| (false, url)),
        };
        if let Some((pinned, home_url)) = home_url_change {
            let (custom_title, note) = self
                .tab_list
                .borrow()
                .get(tab)
                .map(|entry| (entry.custom_title.clone(), entry.note.clone()))
                .unwrap_or((None, None));
            let active_id = {
                let mut workspaces = self.workspaces.borrow_mut();
                let active_id = workspaces.active_id().to_string();
                if let Some(ws) = workspaces.get_mut(&active_id) {
                    if pinned {
                        ws.add_pinned_with_meta(&home_url, custom_title, note);
                    } else {
                        ws.remove_pinned(&home_url);
                    }
                }
                active_id
            };
            self.save_workspace_file(&active_id);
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
        if !self
            .tab_list
            .borrow_mut()
            .set_tab_meta(tab, title_opt.clone(), note_opt.clone())
        {
            return;
        }
        let pinned_home = self
            .tab_list
            .borrow()
            .get(tab)
            .and_then(|e| e.pinned_home_url.clone());
        if let Some(home_url) = pinned_home {
            let active_id = {
                let mut workspaces = self.workspaces.borrow_mut();
                let active_id = workspaces.active_id().to_string();
                if let Some(ws) = workspaces.get_mut(&active_id) {
                    ws.set_pinned_meta(&home_url, title_opt, note_opt);
                }
                active_id
            };
            self.save_workspace_file(&active_id);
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
        let Some(url) = self
            .tab_list
            .borrow()
            .get(tab)
            .map(|entry| entry.url.clone())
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
        let to_close: Vec<TabId> = self
            .tab_list
            .borrow()
            .entries()
            .iter()
            .filter(|e| e.id != keep && !e.is_pinned())
            .map(|e| e.id)
            .collect();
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
        let ws_id = self.workspaces.borrow().active_id().to_string();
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
            let mut workspaces = self.workspaces.borrow_mut();
            let active_id = workspaces.active_id().to_string();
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
        self.save_workspace_file(&active_id);
        self.rebuild_sidebar_pinned_rows();
    }

    pub(super) fn move_folder(&self, src_path: &str, dest_parent_path: &str) {
        let dest = {
            let t = dest_parent_path.trim();
            if t.is_empty() { None } else { Some(t) }
        };
        let (active_id, new_path) = {
            let mut workspaces = self.workspaces.borrow_mut();
            let active_id = workspaces.active_id().to_string();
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

        self.save_workspace_file(&active_id);
        self.rebuild_tabs_model();
    }

    pub(super) fn rename_folder(&self, folder_path: &str, new_name: &str) {
        let active_id = {
            let mut workspaces = self.workspaces.borrow_mut();
            let active_id = workspaces.active_id().to_string();
            let changed = workspaces
                .get_mut(&active_id)
                .is_some_and(|ws| ws.rename_folder(folder_path, new_name));
            if !changed {
                return;
            }
            active_id
        };
        self.save_workspace_file(&active_id);
        self.rebuild_sidebar_pinned_rows();
    }

    pub(super) fn delete_folder(&self, folder_path: &str) {
        let active_id = {
            let mut workspaces = self.workspaces.borrow_mut();
            let active_id = workspaces.active_id().to_string();
            let changed = workspaces
                .get_mut(&active_id)
                .is_some_and(|ws| ws.delete_folder(folder_path));
            if !changed {
                return;
            }
            active_id
        };
        self.save_workspace_file(&active_id);
        self.rebuild_tabs_model();
    }

    pub(super) fn move_tab_to_folder(&self, tab: TabId, folder_path: &str) {
        // If an unpinned tab is dropped onto a folder, pin it first so it lives in the workspace.
        let already_pinned = self
            .tab_list
            .borrow()
            .get(tab)
            .is_some_and(TabEntry::is_pinned);
        if !already_pinned {
            self.toggle_pin_tab(tab);
        }
        let Some(home_url) = self
            .tab_list
            .borrow()
            .get(tab)
            .and_then(|e| e.pinned_home_url.clone())
        else {
            return;
        };
        let target = if folder_path.trim().is_empty() {
            None
        } else {
            Some(folder_path)
        };
        let active_id = {
            let mut workspaces = self.workspaces.borrow_mut();
            let active_id = workspaces.active_id().to_string();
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
        self.save_workspace_file(&active_id);
        self.rebuild_tabs_model();
        self.save_session();
    }

    pub(super) fn reorder_tab(&self, dragged: TabId, target: TabId) {
        if dragged == target {
            return;
        }
        let info = {
            let list = self.tab_list.borrow();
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
        };
        let Some((src_pinned, mut src_home, dst_pinned, dst_home)) = info else {
            return;
        };

        // Dragging an unpinned tab onto a pinned tab pins it and places it there.
        if !src_pinned && dst_pinned {
            self.toggle_pin_tab(dragged);
            src_home = self
                .tab_list
                .borrow()
                .get(dragged)
                .and_then(|e| e.pinned_home_url.clone());
        } else if src_pinned && !dst_pinned {
            // Dragging a pinned tab onto the unpinned area unpins it.
            self.toggle_pin_tab(dragged);
        }

        let moved = self.tab_list.borrow_mut().move_tab(dragged, target);
        if dst_pinned
            && let (Some(sh), Some(dh)) = (src_home.as_deref(), dst_home.as_deref())
        {
            let active_id = {
                let mut workspaces = self.workspaces.borrow_mut();
                let active_id = workspaces.active_id().to_string();
                if let Some(ws) = workspaces.get_mut(&active_id) {
                    ws.reorder_pinned(sh, dh);
                }
                active_id
            };
            self.save_workspace_file(&active_id);
            self.rebuild_tabs_model();
            self.save_session();
            return;
        }
        if moved {
            self.rebuild_tabs_model();
            self.save_session();
        }
    }


    pub(super) fn toggle_sidebar(&self) {
        if let Some(browser) = self.browser() {
            browser.set_sidebar_open(!browser.get_sidebar_open());
        }
    }

    pub(super) fn select_relative(&self, delta: isize) {
        let next = self.tab_list.borrow().relative_id(delta);
        if let Some(id) = next {
            self.select_tab(id);
        }
    }

    pub(super) fn select_index(&self, index: usize) {
        let next = self.tab_list.borrow().id_at(index);
        if let Some(id) = next {
            self.select_tab(id);
        }
    }

    pub(super) fn reopen_closed_tab(&self) {
        let url = self.tab_list.borrow_mut().pop_closed_url();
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
        let bm_note = bm
            .and_then(|b| b.note)
            .unwrap_or_default();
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
            active: entry.active,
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
        }
    }
}
