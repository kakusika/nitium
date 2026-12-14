//! Workspace switching, preloading, search, and `.tmt` persistence.

use nitium_core::input::{self, BLANK_URL};
use nitium_core::tabs::TabList;
use nitium_store::session::{Session, SessionTab, reconcile_workspace_session};
use nitium_store::workspaces::{Workspace, Workspaces};

use crate::WorkspaceInfo;

use super::BrowserApp;

impl BrowserApp {
    // -- Workspaces ---------------------------------------------------------

    pub(super) fn sync_workspaces_local(&self) {
        let active_id = self.active_workspace_id();
        let workspaces = self.workspaces.borrow();
        let active_name = workspaces
            .get(&active_id)
            .map_or("Default", |ws| ws.name.as_str());
        let shared = self.shared_tabs.borrow();
        let query = self.workspace_query.borrow().trim().to_lowercase();

        let rows: Vec<WorkspaceInfo> = workspaces
            .list()
            .iter()
            .filter(|ws| {
                query.is_empty()
                    || ws.name.to_lowercase().contains(&query)
                    || ws.id.to_lowercase().contains(&query)
            })
            .map(|ws| {
                let is_active = ws.id == active_id;
                let tab_count = shared.list(&ws.id).map_or(0, TabList::len);
                WorkspaceInfo {
                    id: ws.id.as_str().into(),
                    name: ws.name.as_str().into(),
                    active: is_active,
                    tab_count: tab_count as i32,
                }
            })
            .collect();
        drop(shared);
        self.workspaces_model.set_vec(rows);

        if let Some(browser) = self.browser() {
            browser.set_active_workspace_id(active_id.as_str().into());
            browser.set_active_workspace_name(active_name.into());
            if browser.get_active_page() == input::InternalPage::Bookmarks.id()
                && let Some(library) = self.library()
            {
                let filter = library.get_bookmarks_filter();
                self.populate_bookmarks(filter.as_str());
            }
        }
    }

    pub(super) fn sync_workspaces(&self) {
        self.sync_workspaces_local();
    }

    pub(super) fn sync_workspaces_all(&self) {
        self.sync_workspaces_local();
        self.for_each_peer(BrowserApp::sync_workspaces_local);
    }

    /// Ensures the active workspace has at least one tab and selects a tab for this window.
    ///
    /// When switching into a workspace already viewed by another window, prefers a tab not
    /// currently displayed in a peer window if one exists; otherwise pulls the workspace's
    /// remembered active tab (or creates a blank Start tab when empty).
    pub(super) fn activate_current_workspace_tab(&self) {
        let ws_id = self.active_workspace_id();
        self.ensure_workspace_loaded(&ws_id);
        self.rebuild_tabs_model();

        let is_empty = self.with_active_list(TabList::is_empty);
        if is_empty {
            self.open_tab(BLANK_URL, true);
            return;
        }

        // Collect tabs currently displayed in peer windows viewing this same workspace.
        let mut peer_active = std::collections::HashSet::new();
        self.for_each_peer(|peer| {
            if peer.active_workspace_id() == ws_id
                && let Some(id) = peer.active_tab_id()
            {
                peer_active.insert(id);
            }
        });

        let target_id = self.with_active_list(|list| {
            // Prefer the workspace's remembered active tab if it isn't currently shown in a peer.
            if let Some(id) = list.active_id()
                && !peer_active.contains(&id)
            {
                return Some(id);
            }
            // Otherwise prefer any tab not shown in a peer window.
            if let Some(entry) = list.entries().iter().find(|e| !peer_active.contains(&e.id)) {
                return Some(entry.id);
            }
            // Fall back to the remembered active tab (will pull it to this window).
            list.active_id().or_else(|| list.id_at(0))
        });

        if let Some(target_id) = target_id {
            self.select_tab(target_id);
        }
    }

    pub(super) fn save_workspace_file(&self, id: &str) {
        if let Some(profile) = &self.profile
            && let Err(err) = self.workspaces.borrow().save_workspace(profile, id)
        {
            eprintln!("nitium: cannot save workspace {id}: {err}");
        }
    }

    /// Saves the workspace `.tmt` file and refreshes every peer window viewing `id`.
    pub(super) fn save_workspace_and_sync_peers(&self, id: &str) {
        self.save_workspace_file(id);
        self.sync_peers_for_workspace(id);
        self.sync_bookmark_bar_all();
    }

    pub(super) fn touch_workspace_mru(&self, id: &str) {
        if let Some(profile) = &self.profile
            && let Err(err) = nitium_store::session::touch_workspace_used(profile, id)
        {
            eprintln!("nitium: cannot update workspace MRU for {id}: {err}");
        }
    }

    pub(super) fn resolve_restored_tab_meta(
        &self,
        workspace_id: &str,
        tab: &SessionTab,
    ) -> (Option<String>, Option<String>) {
        if let Some(home_url) = tab.pinned_home_url.as_deref()
            && let Some((ws_title, ws_note)) = self
                .workspaces
                .borrow()
                .get(workspace_id)
                .and_then(|ws| ws.pinned_meta(home_url))
        {
            return (
                ws_title
                    .map(str::to_string)
                    .or_else(|| tab.custom_title.clone()),
                ws_note.map(str::to_string).or_else(|| tab.note.clone()),
            );
        }
        (tab.custom_title.clone(), tab.note.clone())
    }

    pub(super) fn build_lazy_tab_list(&self, session: Session) -> TabList {
        let mut list = TabList::new();
        if !session.closed_urls.is_empty() {
            list.restore_closed_urls(session.closed_urls);
        }
        let mut active_tab_id = None;
        for (index, tab) in session.tabs.iter().enumerate() {
            let lazy_id = self.next_lazy_id();
            if let Some(home_url) = tab.pinned_home_url.as_deref() {
                list.push_lazy_pinned(lazy_id, &tab.url, &tab.title, home_url);
            } else {
                list.push_lazy(lazy_id, &tab.url, &tab.title);
            }
            let (meta_title, meta_note) = self.resolve_restored_tab_meta(&session.workspace_id, tab);
            if meta_title.is_some() || meta_note.is_some() {
                list.set_tab_meta(lazy_id, meta_title, meta_note);
            }
            if index == session.active {
                active_tab_id = Some(lazy_id);
            }
        }
        if let Some(active_id) = active_tab_id {
            list.select(active_id);
        }
        list
    }

    /// Loads lazy tab metadata (without creating live WebViews) for every inactive workspace
    /// so workspace tab counts are accurate immediately at startup.
    pub(super) fn preload_inactive_workspaces(&self) {
        let active_id = self.active_workspace_id();
        let inactive_ids: Vec<String> = {
            let workspaces = self.workspaces.borrow();
            workspaces
                .list()
                .iter()
                .filter(|ws| ws.id != active_id)
                .map(|ws| ws.id.clone())
                .collect()
        };
        for id in inactive_ids {
            self.ensure_workspace_loaded(&id);
        }
    }

    /// Ensures workspace `id`'s persisted session and `.tmt` pinned tabs are loaded into
    /// `shared_tabs` (no-op if already loaded).
    pub(super) fn ensure_workspace_loaded(&self, id: &str) {
        {
            let mut shared = self.shared_tabs.borrow_mut();
            if !shared.loaded.insert(id.to_string()) {
                return;
            }
        }
        let Some(profile) = &self.profile else {
            return;
        };
        let restore_session = self.settings.borrow().restore_session;
        let session = if restore_session {
            Session::load_workspace(profile, id)
        } else {
            Session::default().with_workspace(id)
        };
        let pinned_urls = self
            .workspaces
            .borrow()
            .get(id)
            .map(Workspace::pinned_urls)
            .unwrap_or_default();
        let reconciled = reconcile_workspace_session(session, &pinned_urls);
        let list = self.build_lazy_tab_list(reconciled);
        self.shared_tabs
            .borrow_mut()
            .lists
            .insert(id.to_string(), list);
    }

    pub(super) fn select_workspace(&self, id: &str) {
        let old_active_id = self.active_workspace_id();
        if id == old_active_id || self.workspaces.borrow().get(id).is_none() {
            return;
        }

        self.save_workspace_session(&old_active_id);
        self.ensure_workspace_loaded(id);

        *self.active_workspace_id.borrow_mut() = id.to_string();
        self.active_tab_id.set(None);
        self.touch_workspace_mru(id);

        self.activate_current_workspace_tab();
        self.sync_workspaces_local();
        self.sync_bookmark_bar_local();
        self.save_open_windows();
    }

    pub(super) fn create_workspace(&self, name: &str) {
        let id = self.workspaces.borrow_mut().create(name).id.clone();
        self.shared_tabs.borrow_mut().loaded.insert(id.clone());
        self.save_workspace_file(&id);
        self.select_workspace(&id);
        self.for_each_peer(BrowserApp::sync_workspaces_local);
    }

    pub(super) fn handle_workspace_removed_in_peer(&self, removed_id: &str, fallback_id: &str) {
        if self.active_workspace_id() == removed_id {
            *self.active_workspace_id.borrow_mut() = fallback_id.to_string();
            self.active_tab_id.set(None);
            self.activate_current_workspace_tab();
        }
        self.sync_workspaces_local();
    }

    pub(super) fn remove_workspace(&self, id: &str) {
        let was_active = self.active_workspace_id() == id;
        let Some(next_active_id) = self.workspaces.borrow_mut().remove(id) else {
            return;
        };

        let removed_list = {
            let mut shared = self.shared_tabs.borrow_mut();
            shared.loaded.remove(id);
            let list = shared.lists.remove(id).unwrap_or_default();
            for entry in list.entries() {
                shared.clear_live_owner(entry.id);
            }
            list
        };

        for entry in removed_list.entries() {
            if entry.loaded {
                // Close the live WebView on whichever window owns it (this window or a peer).
                self.discard_tab_controls(entry.id);
                self.with_engine(|engine| engine.close_tab(entry.id));
                self.for_each_peer(|peer| {
                    peer.discard_tab_controls(entry.id);
                    peer.with_engine(|engine| engine.close_tab(entry.id));
                });
            }
        }

        if let Some(profile) = &self.profile {
            if let Err(err) = Workspaces::delete_workspace_file(profile, id) {
                eprintln!("nitium: cannot delete workspace {id}: {err}");
            }
            if let Err(err) = nitium_store::session::delete_workspace_state(profile, id) {
                eprintln!("nitium: cannot delete workspace session {id}: {err}");
            }
        }

        if was_active {
            *self.active_workspace_id.borrow_mut() = next_active_id.clone();
            self.active_tab_id.set(None);
            self.touch_workspace_mru(&next_active_id);
            self.activate_current_workspace_tab();
        }
        self.sync_workspaces_local();
        self.for_each_peer(|peer| peer.handle_workspace_removed_in_peer(id, &next_active_id));
        self.save_open_windows();
    }

    pub(super) fn switch_workspace_relative(&self, delta: isize) {
        if let Some(id) = self.relative_workspace_id(delta) {
            self.select_workspace(&id);
        }
    }

    pub(super) fn rename_workspace(&self, id: &str, name: &str) {
        if self.workspaces.borrow_mut().rename(id, name) {
            self.save_workspace_file(id);
            self.sync_workspaces_all();
        }
    }

    pub(super) fn workspace_search_changed(&self, query: &str) {
        *self.workspace_query.borrow_mut() = query.to_string();
        self.sync_workspaces();
    }

    pub(super) fn workspace_search_accept(&self, query: &str) {
        let trimmed = query.trim();
        let first_match = {
            let workspaces = self.workspaces.borrow();
            let q = trimmed.to_lowercase();
            workspaces
                .list()
                .iter()
                .find(|ws| {
                    q.is_empty()
                        || ws.name.to_lowercase().contains(&q)
                        || ws.id.to_lowercase().contains(&q)
                })
                .map(|ws| ws.id.clone())
        };
        *self.workspace_query.borrow_mut() = String::new();
        if let Some(id) = first_match {
            self.select_workspace(&id);
        } else if !trimmed.is_empty() {
            self.create_workspace(trimmed);
        } else {
            self.sync_workspaces();
        }
    }
}
