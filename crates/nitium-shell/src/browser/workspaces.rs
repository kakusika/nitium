//! Workspace switching, preloading, search, and `.tmt` persistence.

use nitium_core::input::{self, BLANK_URL};
use nitium_store::session::{Session, SessionTab, reconcile_workspace_session};
use nitium_core::tabs::TabList;
use nitium_store::workspaces::{Workspace, Workspaces};
use crate::WorkspaceInfo;

use super::BrowserApp;

impl BrowserApp {
    // -- Workspaces ---------------------------------------------------------

    pub(super) fn sync_workspaces(&self) {
        let workspaces = self.workspaces.borrow();
        let active_id = workspaces.active_id();
        let active_name = workspaces.active().name.as_str();
        let active_count = self.tab_list.borrow().len();
        let inactive = self.inactive_tabs.borrow();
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
                let tab_count = if is_active {
                    active_count
                } else {
                    inactive.get(&ws.id).map_or(0, TabList::len)
                };
                WorkspaceInfo {
                    id: ws.id.as_str().into(),
                    name: ws.name.as_str().into(),
                    active: is_active,
                    tab_count: tab_count as i32,
                }
            })
            .collect();
        self.workspaces_model.set_vec(rows);

        if let Some(browser) = self.browser() {
            browser.set_active_workspace_id(active_id.into());
            browser.set_active_workspace_name(active_name.into());
            if browser.get_active_page() == input::InternalPage::Bookmarks.id()
                && let Some(library) = self.library()
            {
                let filter = library.get_bookmarks_filter();
                self.populate_bookmarks(filter.as_str());
            }
        }
    }

    pub(super) fn activate_current_workspace_tab(&self) {
        self.rebuild_tabs_model();
        if self.tab_list.borrow().is_empty() {
            self.open_tab(BLANK_URL, true);
            return;
        }
        let target_id = {
            let list = self.tab_list.borrow();
            list.active_id().or_else(|| list.id_at(0))
        };
        if let Some(target_id) = target_id {
            let needs_load = self
                .tab_list
                .borrow()
                .get(target_id)
                .is_some_and(|e| !e.loaded && !input::is_internal_url(&e.url));
            if needs_load {
                self.select_tab(target_id);
            } else {
                self.show_tab(target_id, false);
            }
        }
    }

    pub(super) fn save_workspace_file(&self, id: &str) {
        if let Some(profile) = &self.profile
            && let Err(err) = self.workspaces.borrow().save_workspace(profile, id)
        {
            eprintln!("nitium: cannot save workspace {id}: {err}");
        }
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
                ws_title.map(str::to_string).or_else(|| tab.custom_title.clone()),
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
        let inactive_ids: Vec<String> = {
            let workspaces = self.workspaces.borrow();
            let active_id = workspaces.active_id();
            workspaces
                .list()
                .iter()
                .filter(|ws| ws.id != active_id)
                .map(|ws| ws.id.clone())
                .collect()
        };
        for id in inactive_ids {
            let list = self.take_or_load_workspace_tabs(&id);
            self.inactive_tabs.borrow_mut().insert(id, list);
        }
    }

    pub(super) fn take_or_load_workspace_tabs(&self, id: &str) -> TabList {
        if let Some(list) = self.inactive_tabs.borrow_mut().remove(id) {
            return list;
        }
        if !self.loaded_workspaces.borrow_mut().insert(id.to_string()) {
            return TabList::new();
        }
        let Some(profile) = &self.profile else {
            return TabList::new();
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
        self.build_lazy_tab_list(reconciled)
    }

    pub(super) fn select_workspace(&self, id: &str) {
        let old_active_id = {
            let workspaces = self.workspaces.borrow();
            if id == workspaces.active_id() || workspaces.get(id).is_none() {
                return;
            }
            workspaces.active_id().to_string()
        };

        self.save_session();

        let next_list = self.take_or_load_workspace_tabs(id);
        let old_list = std::mem::replace(&mut *self.tab_list.borrow_mut(), next_list);
        self.inactive_tabs
            .borrow_mut()
            .insert(old_active_id, old_list);
        self.workspaces.borrow_mut().select(id);
        self.touch_workspace_mru(id);

        self.activate_current_workspace_tab();
        self.sync_workspaces();
    }

    pub(super) fn create_workspace(&self, name: &str) {
        let id = self.workspaces.borrow_mut().create(name).id.clone();
        self.save_workspace_file(&id);
        self.select_workspace(&id);
    }

    pub(super) fn remove_workspace(&self, id: &str) {
        let was_active = self.workspaces.borrow().active_id() == id;
        let Some(next_active_id) = self.workspaces.borrow_mut().remove(id) else {
            return;
        };

        let removed_list = if was_active {
            let next_list = self.take_or_load_workspace_tabs(&next_active_id);
            std::mem::replace(&mut *self.tab_list.borrow_mut(), next_list)
        } else {
            self.inactive_tabs
                .borrow_mut()
                .remove(id)
                .unwrap_or_default()
        };
        self.loaded_workspaces.borrow_mut().remove(id);

        for entry in removed_list.entries() {
            self.discard_tab_controls(entry.id);
            if entry.loaded {
                self.with_engine(|engine| engine.close_tab(entry.id));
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
            self.touch_workspace_mru(&next_active_id);
            self.activate_current_workspace_tab();
        }
        self.sync_workspaces();
    }

    pub(super) fn switch_workspace_relative(&self, delta: isize) {
        if let Some(id) = self.workspaces.borrow().relative_id(delta).map(str::to_string) {
            self.select_workspace(&id);
        }
    }

    pub(super) fn rename_workspace(&self, id: &str, name: &str) {
        if self.workspaces.borrow_mut().rename(id, name) {
            self.save_workspace_file(id);
            self.sync_workspaces();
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
