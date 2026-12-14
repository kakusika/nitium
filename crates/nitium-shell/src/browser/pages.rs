//! Built-in pages and popovers: bookmarks, history, and markdown notes.

use nitium_webview::controls::TabId;
use nitium_core::input::{self, InternalPage};
use nitium_store::notes;
use nitium_core::time::format_relative_timestamp;
use nitium_core::unix_now;
use slint::{Model, ModelRc, VecModel};

use crate::{BookmarkItem, HistoryItem, NoteItem};

use super::{BrowserApp, NOTE_AUTOSAVE_DEBOUNCE};

fn format_timestamp(unix_secs: u64) -> String {
    format_relative_timestamp(unix_secs, unix_now())
}

impl BrowserApp {
    // -- Bookmarks and suggestions -------------------------------------------

    pub(super) fn save_bookmarks(&self) {
        if let Some(profile) = &self.profile
            && let Err(err) = self.bookmarks.borrow().save(profile)
        {
            eprintln!("nitium: cannot save bookmarks: {err}");
        }
    }

    pub(super) fn open_bookmark_popover(&self) {
        let active = self
            .tab_list
            .borrow()
            .active()
            .map(|entry| (entry.url.clone(), entry.title.clone()));
        let Some((url, page_title)) = active else {
            return;
        };
        if !input::is_web_url(&url) || InternalPage::from_url(&url).is_some() {
            return;
        }
        let bookmark = {
            let mut bm = self.bookmarks.borrow_mut();
            if bm.get(&url).is_none() {
                bm.add(&url, &page_title, unix_now());
            }
            bm.get(&url).cloned()
        };
        let Some(bm) = bookmark else {
            return;
        };
        self.save_bookmarks();
        if let Some(library) = self.library() {
            library.set_bookmark_popover_url(bm.url.as_str().into());
            library.set_bookmark_popover_title(bm.title.as_str().into());
            library.set_bookmark_popover_note(bm.note.as_deref().unwrap_or("").into());
            library.set_bookmark_popover_tags(bm.tags.join(", ").into());
            library.set_bookmark_popover_open(true);
            if self
                .browser()
                .is_some_and(|b| b.get_active_page() == InternalPage::Bookmarks.id())
            {
                let filter = library.get_bookmarks_filter();
                self.populate_bookmarks(filter.as_str());
            }
        }
        self.sync_active(false);
        self.rebuild_tabs_model();
    }

    pub(super) fn save_bookmark_popover(&self, title: &str, note: &str, tags_csv: &str) {
        let Some(browser) = self.library() else {
            return;
        };
        let url = browser.get_bookmark_popover_url().to_string();
        if url.is_empty() {
            browser.set_bookmark_popover_open(false);
            return;
        }
        let tags: Vec<String> = tags_csv
            .split(',')
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
            .collect();
        let note_opt = {
            let trimmed = note.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed)
            }
        };
        {
            let mut bm = self.bookmarks.borrow_mut();
            bm.rename(&url, title);
            bm.set_note(&url, note_opt);
            bm.set_tags(&url, tags);
        }
        self.save_bookmarks();
        browser.set_bookmark_popover_open(false);
        if self
            .browser()
            .is_some_and(|b| b.get_active_page() == InternalPage::Bookmarks.id())
        {
            let filter = browser.get_bookmarks_filter();
            self.populate_bookmarks(filter.as_str());
        }
        self.sync_active(false);
        self.rebuild_tabs_model();
    }

    pub(super) fn remove_bookmark_popover(&self) {
        let Some(browser) = self.library() else {
            return;
        };
        let url = browser.get_bookmark_popover_url().to_string();
        if !url.is_empty() {
            self.bookmarks.borrow_mut().remove(&url);
            self.save_bookmarks();
        }
        browser.set_bookmark_popover_open(false);
        if self
            .browser()
            .is_some_and(|b| b.get_active_page() == InternalPage::Bookmarks.id())
        {
            let filter = browser.get_bookmarks_filter();
            self.populate_bookmarks(filter.as_str());
        }
        self.sync_active(false);
        self.rebuild_tabs_model();
    }

    pub(super) fn toggle_bookmark(&self) {
        let active = self
            .tab_list
            .borrow()
            .active()
            .map(|entry| (entry.url.clone(), entry.title.clone()));
        let Some((url, title)) = active else {
            return;
        };
        if InternalPage::from_url(&url).is_some() {
            return;
        }
        self.bookmarks
            .borrow_mut()
            .toggle(&url, &title, unix_now());
        if let Some(profile) = &self.profile {
            if let Err(err) = self.bookmarks.borrow().save(profile) {
                eprintln!("nitium: cannot save bookmarks: {err}");
            }
        }
        self.sync_active(false);
        if let Some(browser) = self.browser()
            && browser.get_active_page() == InternalPage::Bookmarks.id()
            && let Some(library) = self.library()
        {
            let filter = library.get_bookmarks_filter();
            self.populate_bookmarks(filter.as_str());
        }
    }


    // -- Bookmarks page ------------------------------------------------------

    pub(super) fn filter_bookmarks(&self, query: &str) {
        self.populate_bookmarks(query);
    }

    pub(super) fn populate_bookmarks(&self, query: &str) {
        let Some(browser) = self.library() else {
            return;
        };
        let b = self.bookmarks.borrow();
        let entries = if query.trim().is_empty() {
            b.items_by_added()
        } else {
            b.search(query, 100)
        };
        let items: Vec<BookmarkItem> = entries
            .into_iter()
            .map(|entry| BookmarkItem {
                url: entry.url.as_str().into(),
                title: entry.title.as_str().into(),
            })
            .collect();
        browser.set_bookmarks_list(ModelRc::new(VecModel::from(items)));
    }

    pub(super) fn open_bookmark(&self, url: &str) {
        self.navigate(url);
    }

    pub(super) fn open_bookmark_new_tab(&self, url: &str) {
        self.open_tab(url, true);
    }

    pub(super) fn remove_bookmark(&self, url: &str) {
        self.bookmarks.borrow_mut().remove(url);
        if let Some(profile) = &self.profile {
            if let Err(err) = self.bookmarks.borrow().save(profile) {
                eprintln!("nitium: cannot save bookmarks: {err}");
            }
        }
        self.sync_active(false);
        if let Some(browser) = self.library() {
            let filter = browser.get_bookmarks_filter();
            self.populate_bookmarks(filter.as_str());
        }
    }

    // -- History page --------------------------------------------------------

    pub(super) fn filter_history(&self, query: &str) {
        self.populate_history(query);
    }

    pub(super) fn populate_history(&self, query: &str) {
        let Some(browser) = self.library() else {
            return;
        };
        let h = self.history.borrow();
        let entries = if query.trim().is_empty() {
            h.recent(200)
        } else {
            h.suggest(query, 100)
        };
        let items: Vec<HistoryItem> = entries
            .into_iter()
            .map(|entry| HistoryItem {
                url: entry.url.into(),
                title: entry.title.into(),
                date_label: format_timestamp(entry.last_visit).into(),
                visits: entry.visits as i32,
            })
            .collect();
        browser.set_history_list(ModelRc::new(VecModel::from(items)));
    }

    pub(super) fn open_history_item(&self, url: &str) {
        self.navigate(url);
    }

    pub(super) fn open_history_new_tab(&self, url: &str) {
        self.open_tab(url, true);
    }

    pub(super) fn remove_history_item(&self, url: &str) {
        self.history.borrow_mut().remove(url);
        if let Some(browser) = self.library() {
            let filter = browser.get_history_filter();
            self.populate_history(filter.as_str());
        }
    }

    // -- Notes (`nitium://notes` & `nitium://note/<id>`) ---------------------

    pub(super) fn populate_notes(&self, query: &str) {
        let Some(browser) = self.library() else {
            return;
        };
        let store = self.notes.borrow();
        let items: Vec<NoteItem> = store
            .search(query)
            .into_iter()
            .map(|note| NoteItem {
                id: note.id.clone().into(),
                title: note.display_title().into(),
                preview: note.preview().into(),
                date_label: notes::format_display_date(note.updated_at).into(),
            })
            .collect();
        browser.set_notes_list(ModelRc::new(VecModel::from(items)));
    }

    pub(super) fn sync_note_editor_ui(&self, note_id: &str) {
        let note = self
            .notes
            .borrow_mut()
            .get_or_create(note_id, self.profile.as_ref(), unix_now());
        if let Some(browser) = self.browser() {
            browser.set_active_page("note".into());
        }
        let Some(library) = self.library() else {
            return;
        };
        if let Some(note) = note {
            library.set_active_note_id(note.id.into());
            library.set_active_note_title(note.title.into());
            library.set_active_note_body(note.body.into());
            library.set_active_note_status("Saved".into());
        }
    }

    pub(super) fn create_and_open_note(&self) {
        let note = self
            .notes
            .borrow_mut()
            .create(self.profile.as_ref(), unix_now());
        let url = input::note_url(&note.id);
        self.open_tab(&url, true);
    }

    pub(super) fn open_note_by_id(&self, note_id: &str, in_new_tab: bool) {
        if !notes::is_valid_note_id(note_id) {
            return;
        }
        let url = input::note_url(note_id);
        if in_new_tab {
            self.open_tab(&url, true);
        } else if let Some(existing_id) = self.tab_list.borrow().find_by_url(&url) {
            self.select_tab(existing_id);
        } else {
            self.navigate(&url);
        }
    }

    pub(super) fn edit_active_note(&self, title: Option<String>, body: Option<String>) {
        let Some(browser) = self.library() else {
            return;
        };
        let note_id = browser.get_active_note_id().to_string();
        if note_id.is_empty() {
            return;
        }
        let updated_display_title = {
            let mut store = self.notes.borrow_mut();
            store
                .update(&note_id, title, body, unix_now())
                .map(|n| n.display_title().to_string())
        };
        let Some(display_title) = updated_display_title else {
            return;
        };

        // Keep open tabs displaying this note in sync with its updated title.
        let note_url = input::note_url(&note_id);
        {
            let mut list = self.tab_list.borrow_mut();
            let matching: Vec<TabId> = list
                .entries()
                .iter()
                .filter(|e| e.url.eq_ignore_ascii_case(&note_url))
                .map(|e| e.id)
                .collect();
            for tab_id in matching {
                if let Some((idx, entry)) = list.update(tab_id, |e| e.title = display_title.clone())
                {
                    self.tabs.set_row_data(idx, self.to_tab_info(entry));
                }
            }
            drop(list);
            self.rebuild_sidebar_pinned_rows();
        }
        self.sync_active(false);

        self.dirty_notes.borrow_mut().insert(note_id);
        browser.set_active_note_status("Saving…".into());
        let weak = self.weak_self.clone();
        self.note_autosave
            .start(slint::TimerMode::SingleShot, NOTE_AUTOSAVE_DEBOUNCE, move || {
                if let Some(this) = weak.upgrade() {
                    this.flush_dirty_notes();
                }
            });
    }

    pub(super) fn flush_dirty_notes(&self) {
        let dirty: Vec<String> = self.dirty_notes.borrow_mut().drain().collect();
        if dirty.is_empty() {
            return;
        }
        if let Some(profile) = self.profile.as_ref() {
            let store = self.notes.borrow();
            for id in &dirty {
                if let Err(err) = store.save_note(profile, id) {
                    eprintln!("nitium: cannot save note {id}: {err}");
                }
            }
        }
        if let Some(browser) = self.browser()
            && let Some(library) = self.library()
        {
            if browser.get_active_page() == "note" {
                library.set_active_note_status("Saved".into());
            } else if browser.get_active_page() == InternalPage::Notes.id() {
                let filter = library.get_notes_filter();
                self.populate_notes(filter.as_str());
            }
        }
    }

    pub(super) fn delete_active_note(&self) {
        let Some(browser) = self.library() else {
            return;
        };
        let note_id = browser.get_active_note_id().to_string();
        if !note_id.is_empty() {
            self.delete_note_by_id(&note_id);
        }
    }

    pub(super) fn delete_note_by_id(&self, note_id: &str) {
        self.dirty_notes.borrow_mut().remove(note_id);
        self.notes
            .borrow_mut()
            .delete(self.profile.as_ref(), note_id);
        let note_url = input::note_url(note_id);

        // Close any tabs showing the deleted note (falling back to Notes list if it was the active tab).
        let matching_tabs: Vec<TabId> = self
            .tab_list
            .borrow()
            .entries()
            .iter()
            .filter(|e| e.url.eq_ignore_ascii_case(&note_url))
            .map(|e| e.id)
            .collect();
        for tab_id in matching_tabs {
            let is_only = self.tab_list.borrow().len() <= 1;
            if is_only {
                self.navigate(InternalPage::Notes.url());
            } else {
                self.close_tab(tab_id);
            }
        }
        if let Some(browser) = self.browser()
            && browser.get_active_page() == InternalPage::Notes.id()
            && let Some(library) = self.library()
        {
            let filter = library.get_notes_filter();
            self.populate_notes(filter.as_str());
        }
    }

    pub(super) fn clear_all_history(&self) {
        self.clear_history();
        if let Some(browser) = self.library() {
            let filter = browser.get_history_filter();
            self.populate_history(filter.as_str());
        }
    }

}
